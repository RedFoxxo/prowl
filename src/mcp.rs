//! MCP over stdio: one JSON-RPC message per line. prowl only serves tools, so it answers
//! `initialize`, `ping`, `tools/list` and `tools/call`.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::browser::Browser;
use crate::tools;

const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [
    LATEST_PROTOCOL_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];

fn reply(id: Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

fn error(id: Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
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

    let mut calls = Vec::new();
    let mut lines = BufReader::new(input).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            let _ = out.send(error(Value::Null, -32700, "Parse error"));
            continue;
        };
        // Notifications (no id) and the client's answers (no method) need nothing back.
        let (Some(method), Some(id)) = (
            message.get("method").and_then(Value::as_str),
            message.get("id").cloned(),
        ) else {
            continue;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                let asked = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&asked) {
                    asked
                } else {
                    LATEST_PROTOCOL_VERSION
                };
                let result = json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": { "name": "prowl", "version": env!("CARGO_PKG_VERSION") },
                });
                let _ = out.send(reply(id, result));
            }
            "ping" => {
                let _ = out.send(reply(id, json!({})));
            }
            "tools/list" => {
                let _ = out.send(reply(id, listed.clone()));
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
                let (browser, out) = (browser.clone(), out.clone());
                calls.push(tokio::spawn(async move {
                    // A panic in one tool answers that call with an error instead of leaving it unanswered.
                    let run = tokio::spawn(async move {
                        // One call at a time: they share one browser and its current tab.
                        let mut browser = browser.lock().await;
                        tools::call(&mut browser, &name, &args).await
                    });
                    let result = run
                        .await
                        .unwrap_or_else(|_| tools::failure("prowl: internal error"));
                    let _ = out.send(reply(id, result.to_json()));
                }));
            }
            _ => {
                let _ = out.send(error(id, -32601, "Method not found"));
            }
        }
    }
    // The client is gone: answers already queued go out; the caller closes the browser.
    // Calls already asked for are answered: they are quick, or end at their own timeouts.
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
}
