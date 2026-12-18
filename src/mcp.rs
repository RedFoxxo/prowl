//! MCP over stdio, served by the shared `den` crate (both eras of the protocol, cancellation,
//! panic safety, elicitation plumbing). What stays here is prowl's: the tool list, one call at a
//! time because the calls share one browser, and how `grant_site` asks the user.

use std::sync::Arc;

use den::{Call, Handler, OnClose, Reply, Server};
use tokio::sync::Mutex;

use crate::browser::Browser;
use crate::consent::Consent;
use crate::tools::{self, Answer};

struct Tools {
    browser: Arc<Mutex<Browser>>,
}

impl Handler for Tools {
    async fn call(self: Arc<Self>, call: Call) -> Reply {
        let consent = Consent::of(&call);
        // One call at a time: they share one browser and its current tab.
        let mut browser = self.browser.lock().await;
        match tools::call_asking(&mut browser, &call.name, &call.arguments, &consent).await {
            Answer::Done(result) => Reply::Done(result.to_json()),
            Answer::InputRequired(requests) => den::InputRequired::requests(requests).into(),
        }
    }
}

fn server() -> Server {
    // The list is built once and says the same on every request. Calls already asked for are
    // answered when the client closes: they are quick, or end at their own timeouts.
    Server::new("prowl", env!("CARGO_PKG_VERSION"), tools::list()).on_close(OnClose::Finish)
}

/// Serves until stdin closes.
pub async fn serve(browser: Arc<Mutex<Browser>>) {
    server().serve(Arc::new(Tools { browser })).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::Options;
    use crate::sites::Sites;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

    async fn serve_on(
        input: impl tokio::io::AsyncRead + Unpin,
        output: impl tokio::io::AsyncWrite + Unpin + Send + 'static,
        browser: Arc<Mutex<Browser>>,
    ) {
        server()
            .serve_on(input, output, Arc::new(Tools { browser }))
            .await;
    }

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

    fn meta(version: &str) -> Value {
        json!({ "_meta": {
            VERSION_KEY: version,
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": { "name": "modern", "version": "0" },
        } })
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
