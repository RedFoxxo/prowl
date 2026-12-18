//! MCP over stdio: one JSON-RPC message per line. prowl only serves tools, so it answers
//! `initialize`, `server/discover`, `ping`, `tools/list` and `tools/call`, and stops a call the
//! client cancels (`notifications/cancelled`) without answering it.
//!
//! Both eras of the protocol are served. A client of 2025-11-25 or earlier opens with
//! `initialize`; a client of 2026-07-28 or later sends no handshake and names its version in
//! each request's `_meta`, and gets `resultType`, the server's identity and cache hints back.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::AbortHandle;

use crate::browser::Browser;
use crate::consent::{self, Consent, Elicitor};
use crate::tools::{self, Answer};

const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [
    LATEST_PROTOCOL_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];
/// Revisions without the `initialize` handshake: each request names its version in `_meta`.
const STATELESS_PROTOCOL_VERSIONS: [&str; 1] = ["2026-07-28"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
/// How long a stateless client may keep the tool list: it never changes while prowl runs.
const LIST_TTL_MS: u64 = 3_600_000;

fn reply(id: Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

fn error(id: Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

fn server_info() -> Value {
    json!({ "name": "prowl", "version": env!("CARGO_PKG_VERSION") })
}

/// Every version served: the stateless ones first, then those that open with `initialize`.
fn all_versions() -> Vec<&'static str> {
    STATELESS_PROTOCOL_VERSIONS
        .iter()
        .chain(SUPPORTED_PROTOCOL_VERSIONS.iter())
        .copied()
        .collect()
}

/// The protocol version a request names in its `_meta` (2026-07-28 and later), if any.
fn requested_version(params: &Value) -> Option<&str> {
    params.get("_meta")?.get(VERSION_KEY)?.as_str()
}

/// A result as a stateless request gets it: marked complete and naming the server.
fn stateless(mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    if !result["_meta"].is_object() {
        result["_meta"] = json!({});
    }
    result["_meta"][SERVER_INFO_KEY] = server_info();
    result
}

/// A result asking the client for input; it retries the call with `inputResponses`.
fn input_required(requests: Value) -> Value {
    let mut result = json!({ "resultType": "input_required", "inputRequests": requests });
    result["_meta"] = json!({ SERVER_INFO_KEY: server_info() });
    result
}

/// A result that may be cached: a stateless client keeps it for [`LIST_TTL_MS`].
fn cacheable(mut result: Value) -> Value {
    result["ttlMs"] = json!(LIST_TTL_MS);
    result["cacheScope"] = json!("private");
    stateless(result)
}

/// Serves until stdin closes.
pub async fn serve(browser: Arc<Mutex<Browser>>) {
    serve_on(tokio::io::stdin(), tokio::io::stdout(), browser).await;
}

async fn serve_on(
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin + Send + 'static,
    browser: Arc<Mutex<Browser>>,
) {
    // The list is built once and says the same on every request.
    let listed = tools::list();
    let (out, mut lines_out) = mpsc::unbounded_channel::<String>();
    let (closed, mut stdin_closed) = oneshot::channel::<()>();
    let writer = tokio::spawn(async move {
        let mut open = true;
        loop {
            let line = tokio::select! {
                biased;
                line = lines_out.recv() => line,
                // Sent once every call asked for is answered: what is queued still goes out.
                _ = &mut stdin_closed, if open => {
                    open = false;
                    lines_out.close();
                    continue;
                }
            };
            let Some(line) = line else { break };
            let written = async {
                output.write_all(line.as_bytes()).await?;
                output.write_all(b"\n").await?;
                output.flush().await
            };
            if written.await.is_err() {
                break;
            }
        }
    });

    let elicitor = Elicitor::new(out.clone());
    // Set by `initialize`: may a call ask the user through this client?
    let mut legacy_client_asks = false;
    let mut calls = Vec::new();
    // Calls still running, by request id, so a cancellation can stop one.
    let running: Arc<std::sync::Mutex<HashMap<String, AbortHandle>>> = Arc::default();
    let mut lines = BufReader::new(input).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            let _ = out.send(error(Value::Null, -32700, "Parse error"));
            continue;
        };
        if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
            let asked = message.pointer("/params/requestId");
            let handle = asked.and_then(|id| running.lock().ok()?.remove(&id.to_string()));
            if let Some(handle) = handle {
                handle.abort();
            }
            continue;
        }
        // The client's answers to what prowl asked go to the call waiting for them.
        if message.get("method").is_none()
            && let Some(id) = message.get("id")
        {
            elicitor.answer(id, &message);
            continue;
        }
        // Notifications (no id) need nothing back.
        let (Some(method), Some(id)) = (
            message.get("method").and_then(Value::as_str),
            message.get("id").cloned(),
        ) else {
            continue;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        // A version in `_meta` makes the request stateless (2026-07-28); none keeps the old era.
        let modern = match requested_version(&params) {
            Some(asked) if STATELESS_PROTOCOL_VERSIONS.contains(&asked) => true,
            // An older version named in `_meta` is served as that era: no handshake needed.
            Some(asked) if SUPPORTED_PROTOCOL_VERSIONS.contains(&asked) => false,
            Some(asked) if method != "initialize" => {
                let refused = json!({ "jsonrpc": "2.0", "id": id, "error": {
                    "code": UNSUPPORTED_PROTOCOL_VERSION,
                    "message": "Unsupported protocol version",
                    "data": { "supported": all_versions(), "requested": asked },
                } });
                let _ = out.send(refused.to_string());
                continue;
            }
            _ => false,
        };
        match method {
            "server/discover" => {
                let result = json!({
                    "supportedVersions": all_versions(),
                    "capabilities": { "tools": {} },
                });
                let _ = out.send(reply(id, cacheable(result)));
            }
            "initialize" => {
                let asked = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                legacy_client_asks = params
                    .get("capabilities")
                    .is_some_and(consent::supports_forms);
                let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&asked) {
                    asked
                } else {
                    LATEST_PROTOCOL_VERSION
                };
                let result = json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": server_info(),
                });
                let _ = out.send(reply(id, result));
            }
            // Gone in 2026-07-28, still answered: legacy clients need it.
            "ping" => {
                let _ = out.send(reply(id, json!({})));
            }
            "tools/list" => {
                let result = if modern {
                    cacheable(listed.clone())
                } else {
                    listed.clone()
                };
                let _ = out.send(reply(id, result));
            }
            "tools/call" => {
                let Some(name) = params
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    let _ = out.send(error(
                        id,
                        -32602,
                        "Invalid params: tools/call needs a tool name",
                    ));
                    continue;
                };
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                let consent = if modern {
                    let capabilities =
                        params.pointer("/_meta/io.modelcontextprotocol~1clientCapabilities");
                    if capabilities.is_some_and(consent::supports_forms) {
                        Consent::Retry(params.get("inputResponses").cloned())
                    } else {
                        Consent::Unasked
                    }
                } else if legacy_client_asks {
                    Consent::Ask(elicitor.clone())
                } else {
                    Consent::Unasked
                };
                let (browser, out) = (browser.clone(), out.clone());
                let run = tokio::spawn(async move {
                    // One call at a time: they share one browser and its current tab.
                    let mut browser = browser.lock().await;
                    tools::call_asking(&mut browser, &name, &args, &consent).await
                });
                let key = id.to_string();
                if let Ok(mut running) = running.lock() {
                    running.insert(key.clone(), run.abort_handle());
                }
                calls.retain(|call: &tokio::task::JoinHandle<()>| !call.is_finished());
                let running = running.clone();
                calls.push(tokio::spawn(async move {
                    let finished = run.await;
                    if let Ok(mut running) = running.lock() {
                        running.remove(&key);
                    }
                    // A cancelled call gets no answer. A panic in one tool answers that call
                    // with an error instead of leaving it unanswered.
                    let result = match finished {
                        Ok(result) => result,
                        Err(e) if e.is_cancelled() => return,
                        Err(_) => Answer::Done(tools::failure("prowl: internal error")),
                    };
                    let result = match result {
                        Answer::InputRequired(requests) => {
                            let _ = out.send(reply(id, input_required(requests)));
                            return;
                        }
                        Answer::Done(result) => result,
                    };
                    let result = if modern {
                        stateless(result.to_json())
                    } else {
                        result.to_json()
                    };
                    let _ = out.send(reply(id, result));
                }));
            }
            _ => {
                let _ = out.send(error(id, -32601, "Method not found"));
            }
        }
    }
    // The client is gone: answers already queued go out; the caller closes the browser.
    // Calls already asked for are answered: they are quick, or end at their own timeouts; one
    // waiting for the user stops waiting, since nobody is left to answer.
    elicitor.close();
    for call in calls {
        let _ = call.await;
    }
    let _ = closed.send(());
    let _ = writer.await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::Options;
    use crate::sites::Sites;
    use tokio::io::AsyncReadExt;

    /// A client that writes its requests and closes at once (a pipe, a script) still gets its answers.
    #[tokio::test]
    async fn answers_what_was_asked_before_stdin_closed() {
        let requests = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"pipe","version":"0"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_page","arguments":{}}}"#,
            "\n",
        );
        let (output, mut written) = tokio::io::duplex(64 * 1024);
        let options = Options {
            profile_dir: None,
            downloads_dir: None,
            upload_dir: None,
            headed: false,
            args: Vec::new(),
            screen: None,
        };
        let browser = Arc::new(Mutex::new(Browser::new(Sites::new(&[]), options)));
        serve_on(requests.as_bytes(), output, browser).await;
        let mut answers = String::new();
        written.read_to_string(&mut answers).await.unwrap();
        let mut answers: Vec<Value> = answers
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        answers.sort_by_key(|a| a["id"].as_u64());
        assert_eq!(answers.len(), 3);
        assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "prowl");
        assert_eq!(answers[1]["result"]["tools"].as_array().unwrap().len(), 6);
        assert_eq!(answers[2]["result"]["isError"], true);
    }

    /// A call the client cancels stops and gets no answer; the others are answered.
    #[tokio::test]
    async fn a_cancelled_call_is_stopped_and_not_answered() {
        let requests = concat!(
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_page","arguments":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#,
            "\n",
        );
        let (output, mut written) = tokio::io::duplex(64 * 1024);
        let options = Options {
            profile_dir: None,
            downloads_dir: None,
            upload_dir: None,
            headed: false,
            args: Vec::new(),
            screen: None,
        };
        let browser = Arc::new(Mutex::new(Browser::new(Sites::new(&[]), options)));
        // The call waits for the browser, which this test holds: only a cancellation ends it.
        let held = browser.lock().await;
        let served = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            serve_on(requests.as_bytes(), output, browser.clone()),
        )
        .await;
        assert!(served.is_ok(), "the cancelled call kept the server waiting");
        drop(held);
        let mut text = String::new();
        written.read_to_string(&mut text).await.unwrap();
        let answers: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(answers.len(), 1, "{text}");
        assert_eq!(answers[0]["id"], 8);
    }

    async fn exchange(requests: &[Value]) -> (Vec<Value>, Option<String>) {
        let input: String = requests.iter().map(|r| format!("{r}\n")).collect();
        let (output, mut written) = tokio::io::duplex(1 << 20);
        let options = Options {
            profile_dir: None,
            downloads_dir: None,
            upload_dir: None,
            headed: false,
            args: Vec::new(),
            screen: None,
        };
        let browser = Arc::new(Mutex::new(Browser::new(Sites::new(&[]), options)));
        serve_on(input.as_bytes(), output, browser).await;
        let mut text = String::new();
        written.read_to_string(&mut text).await.unwrap();
        let mut answers: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        answers.sort_by_key(|a| a["id"].as_u64());
        (answers, None)
    }

    #[tokio::test]
    async fn a_stateless_tool_call_is_marked_complete() {
        let mut call = meta("2026-07-28");
        call["name"] = json!("no_such_tool");
        call["arguments"] = json!({});
        let (answers, _) =
            exchange(&[json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":call})]).await;
        assert_eq!(answers[0]["result"]["isError"], true);
        assert_eq!(answers[0]["result"]["resultType"], "complete");
        assert_eq!(
            answers[0]["result"]["_meta"][SERVER_INFO_KEY]["name"],
            "prowl"
        );
    }

    fn meta(version: &str) -> Value {
        json!({ "_meta": {
            VERSION_KEY: version,
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": { "name": "modern", "version": "0" },
        } })
    }

    #[tokio::test]
    async fn a_stateless_client_discovers_and_lists_without_a_handshake() {
        let (answers, name) = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":meta("2026-07-28")}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":meta("2026-07-28")}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":meta("1900-01-01")}),
        ])
        .await;
        let discovered = &answers[0]["result"];
        assert_eq!(discovered["supportedVersions"], json!(all_versions()));
        assert_eq!(discovered["supportedVersions"][0], "2026-07-28");
        assert_eq!(discovered["capabilities"], json!({ "tools": {} }));
        assert_eq!(discovered["resultType"], "complete");
        assert_eq!(discovered["_meta"][SERVER_INFO_KEY]["name"], "prowl");
        let listed = &answers[1]["result"];
        assert!(listed["tools"].is_array());
        assert_eq!(listed["ttlMs"], LIST_TTL_MS);
        assert_eq!(listed["cacheScope"], "private");
        let refused = &answers[2]["error"];
        assert_eq!(refused["code"], UNSUPPORTED_PROTOCOL_VERSION);
        assert_eq!(refused["data"]["requested"], "1900-01-01");
        let _ = name;
    }

    #[tokio::test]
    async fn an_older_version_in_meta_is_served_as_that_era() {
        let answers = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{VERSION_KEY:"2025-11-25"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
        ])
        .await;
        let (answers, _) = answers;
        assert!(answers[0]["result"]["tools"].is_array());
        assert!(answers[0]["result"].get("resultType").is_none());
        assert_eq!(answers[1]["result"], json!({}));
    }

    /// A client that can be driven line by line: what prowl wrote, and what it is sent.
    struct Client {
        sent: tokio::io::DuplexStream,
        read: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        shared: Arc<crate::browser::Shared>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Client {
        fn start() -> Client {
            let (sent, input) = tokio::io::duplex(1 << 20);
            let (output, written) = tokio::io::duplex(1 << 20);
            let options = Options {
                profile_dir: None,
                downloads_dir: None,
                upload_dir: None,
                headed: false,
                args: Vec::new(),
                screen: None,
            };
            let browser = Arc::new(Mutex::new(Browser::new(Sites::new(&[]), options)));
            let shared = browser.try_lock().unwrap().shared.clone();
            let server = tokio::spawn(serve_on(input, output, browser));
            Client {
                sent,
                read: BufReader::new(written).lines(),
                shared,
                server,
            }
        }

        async fn send(&mut self, message: Value) {
            self.sent
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn receive(&mut self) -> Value {
            let line =
                tokio::time::timeout(std::time::Duration::from_secs(5), self.read.next_line())
                    .await
                    .expect("prowl said nothing")
                    .unwrap()
                    .expect("prowl closed");
            serde_json::from_str(&line).unwrap()
        }

        async fn allowed(&self, url: &str) -> bool {
            self.shared.sites.read().unwrap().allows(url)
        }
    }

    fn grant_call(id: u64, site: &str) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
            "name":"grant_site","arguments":{"site":site,"reason":"to read the docs"}}})
    }

    fn initialize(capabilities: Value) -> Value {
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":capabilities,
            "clientInfo":{"name":"t","version":"0"}}})
    }

    /// Initializes, calls grant_site, answers the question prowl sends with `response`.
    async fn legacy_grant(response: Option<Value>) -> (Value, bool) {
        let mut client = Client::start();
        client.send(initialize(json!({ "elicitation": {} }))).await;
        client.receive().await;
        client.send(grant_call(2, "docs.test")).await;
        let asked = client.receive().await;
        assert_eq!(asked["method"], "elicitation/create");
        assert_eq!(asked["params"]["mode"], "form");
        let message = asked["params"]["message"].as_str().unwrap();
        assert!(
            message.contains("docs.test") && message.contains("to read the docs"),
            "{message}"
        );
        // Nothing is allowed while the user has not answered.
        assert!(!client.allowed("https://docs.test/").await);
        match response {
            Some(result) => {
                client
                    .send(json!({"jsonrpc":"2.0","id":asked["id"],"result":result}))
                    .await;
            }
            None => {
                client
                    .send(json!({"jsonrpc":"2.0","id":asked["id"],"error":{"code":-32601,"message":"no"}}))
                    .await;
            }
        }
        let answer = client.receive().await;
        assert_eq!(answer["id"], 2);
        let allowed = client.allowed("https://docs.test/").await;
        (answer["result"].clone(), allowed)
    }

    #[tokio::test]
    async fn a_legacy_client_that_accepts_allows_the_site() {
        let (answer, allowed) = legacy_grant(Some(
            json!({"action":"accept","content":{"choice":"allow"}}),
        ))
        .await;
        assert!(answer.get("isError").is_none(), "{answer}");
        assert!(
            answer["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Allowed docs.test")
        );
        assert!(allowed);
    }

    #[tokio::test]
    async fn a_legacy_client_that_declines_cancels_or_chooses_deny_allows_nothing() {
        for (response, said) in [
            (json!({"action":"decline"}), "did not allow docs.test"),
            (
                json!({"action":"cancel"}),
                "dismissed the question about docs.test",
            ),
            (
                json!({"action":"accept","content":{"choice":"deny"}}),
                "did not allow docs.test",
            ),
            (json!({"action":"accept"}), "did not allow docs.test"),
        ] {
            let (answer, allowed) = legacy_grant(Some(response)).await;
            assert_eq!(answer["isError"], true, "{answer}");
            assert!(
                answer["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(said),
                "{answer}"
            );
            assert!(!allowed);
        }
    }

    #[tokio::test]
    async fn a_legacy_client_that_errors_on_the_question_allows_nothing() {
        let (answer, allowed) = legacy_grant(None).await;
        assert_eq!(answer["isError"], true);
        assert!(
            answer["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("could not be asked")
        );
        assert!(!allowed);
    }

    #[tokio::test]
    async fn a_legacy_client_that_closes_while_asked_ends_the_call() {
        let mut client = Client::start();
        client
            .send(initialize(json!({ "elicitation": { "form": {} } })))
            .await;
        client.receive().await;
        client.send(grant_call(2, "docs.test")).await;
        assert_eq!(client.receive().await["method"], "elicitation/create");
        client.sent.shutdown().await.unwrap();
        let answer = client.receive().await;
        assert_eq!(answer["result"]["isError"], true);
        client.server.await.unwrap();
    }

    #[tokio::test]
    async fn a_legacy_client_without_elicitation_is_not_asked() {
        for capabilities in [json!({}), json!({ "elicitation": { "url": {} } })] {
            let mut client = Client::start();
            client.send(initialize(capabilities)).await;
            client.receive().await;
            client.send(grant_call(2, "docs.test")).await;
            let answer = client.receive().await;
            assert_eq!(answer["id"], 2, "{answer}");
            assert!(answer["result"].get("isError").is_none(), "{answer}");
            assert!(client.allowed("https://docs.test/").await);
        }
    }

    fn modern_call(id: u64, site: &str, capabilities: Value, responses: Option<Value>) -> Value {
        let mut params = meta("2026-07-28");
        params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = capabilities;
        params["name"] = json!("grant_site");
        params["arguments"] = json!({ "site": site, "reason": "to read the docs" });
        if let Some(responses) = responses {
            params["inputResponses"] = responses;
        }
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params})
    }

    #[tokio::test]
    async fn a_stateless_client_is_asked_with_input_required_and_its_retry_decides() {
        let mut client = Client::start();
        client
            .send(modern_call(
                1,
                "docs.test",
                json!({ "elicitation": {} }),
                None,
            ))
            .await;
        let first = client.receive().await["result"].clone();
        assert_eq!(first["resultType"], "input_required", "{first}");
        let requests = first["inputRequests"].as_object().unwrap();
        assert_eq!(requests.len(), 1);
        let (key, asked) = requests.iter().next().unwrap();
        assert_eq!(asked["method"], "elicitation/create");
        assert!(
            asked["params"]["message"]
                .as_str()
                .unwrap()
                .contains("docs.test")
        );
        assert!(!client.allowed("https://docs.test/").await);

        // Declined, then cancelled, then accepted: only the last allows.
        for (response, allowed) in [
            (json!({"action":"decline"}), false),
            (json!({"action":"cancel"}), false),
            (
                json!({"action":"accept","content":{"choice":"allow"}}),
                true,
            ),
        ] {
            let responses = json!({ key.as_str(): response });
            client
                .send(modern_call(
                    2,
                    "docs.test",
                    json!({ "elicitation": { "form": {} } }),
                    Some(responses),
                ))
                .await;
            let answer = client.receive().await["result"].clone();
            assert_eq!(answer["resultType"], "complete", "{answer}");
            assert_eq!(answer.get("isError").is_none(), allowed, "{answer}");
            assert_eq!(client.allowed("https://docs.test/").await, allowed);
        }
    }

    #[tokio::test]
    async fn an_answer_about_one_site_does_not_allow_another() {
        let mut client = Client::start();
        let capabilities = json!({ "elicitation": {} });
        client
            .send(modern_call(1, "docs.test", capabilities.clone(), None))
            .await;
        let first = client.receive().await["result"].clone();
        let key = first["inputRequests"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        let responses = json!({ key: {"action":"accept","content":{"choice":"allow"}} });
        client
            .send(modern_call(2, "evil.test", capabilities, Some(responses)))
            .await;
        let answer = client.receive().await["result"].clone();
        assert_eq!(answer["resultType"], "input_required", "{answer}");
        assert!(!client.allowed("https://evil.test/").await);
        assert!(!client.allowed("https://docs.test/").await);
    }

    #[tokio::test]
    async fn a_stateless_client_without_elicitation_is_not_asked() {
        let mut client = Client::start();
        client
            .send(modern_call(1, "docs.test", json!({}), None))
            .await;
        let answer = client.receive().await["result"].clone();
        assert_eq!(answer["resultType"], "complete", "{answer}");
        assert!(answer.get("isError").is_none(), "{answer}");
        assert!(client.allowed("https://docs.test/").await);
    }
}
