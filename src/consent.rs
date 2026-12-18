//! Asking the user through the client before `grant_site` opens a site (MCP elicitation).
//!
//! A client of 2025-11-25 or earlier that declared `elicitation` in `initialize` is asked with a
//! request prowl sends itself ([`Consent::Ask`]). A client of 2026-07-28 that lists `elicitation`
//! among its capabilities is asked with the multi round-trip pattern: the call answers
//! `input_required` and the client retries it with its `inputResponses` ([`Consent::Retry`]).
//! Any other client keeps the old behaviour: the client's approval rules on the tool name.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// How the user is asked about one `grant_site` call.
pub enum Consent {
    /// The client cannot be asked: its approval rules on the tool name are the consent.
    Unasked,
    /// Send `elicitation/create` and wait for the client's answer.
    Ask(Elicitor),
    /// Stateless: the client's `inputResponses` of this retry, none on the first round.
    Retry(Option<Value>),
}

/// What the user chose.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow,
    Deny,
    Dismissed,
}

/// Does a client's `elicitation` capability include forms? (An empty object means forms only.)
pub fn supports_forms(capabilities: &Value) -> bool {
    match capabilities.get("elicitation") {
        Some(Value::Object(modes)) => modes.is_empty() || modes.contains_key("form"),
        _ => false,
    }
}

/// The `elicitation/create` parameters asking whether to open `host`.
pub fn request(host: &str, reason: Option<&str>) -> Value {
    let mut message =
        format!("Allow the browser to open {host} and its subdomains until prowl stops?");
    if let Some(reason) = reason {
        // The reason is the model's own words: one short line, marked as such.
        let line: String = reason
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(200)
            .collect();
        if !line.trim().is_empty() {
            message.push_str(&format!("\nThe assistant says: {}", line.trim()));
        }
    }
    json!({
        "mode": "form",
        "message": message,
        "requestedSchema": {
            "type": "object",
            "properties": { "choice": {
                "type": "string",
                "title": "Open this site?",
                "enum": ["allow", "deny"],
                "enumNames": ["Allow for this session", "Deny"],
            } },
            "required": ["choice"],
        },
    })
}

/// Reads the client's `ElicitResult`. Only an accepted form that chose "allow" allows.
pub fn verdict(result: &Value) -> Verdict {
    match result.get("action").and_then(Value::as_str) {
        Some("accept") => {
            if result.pointer("/content/choice").and_then(Value::as_str) == Some("allow") {
                Verdict::Allow
            } else {
                Verdict::Deny
            }
        }
        Some("decline") => Verdict::Deny,
        _ => Verdict::Dismissed,
    }
}

#[derive(Default)]
struct PendingState {
    waiting: HashMap<String, oneshot::Sender<Option<Value>>>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<PendingState>,
    next: AtomicU64,
}

/// Sends requests to the client and routes its answers back by id.
#[derive(Clone)]
pub struct Elicitor {
    out: mpsc::UnboundedSender<String>,
    shared: Arc<Shared>,
}

/// Forgets a request nobody waits for any more (its call was cancelled).
struct Forget<'a>(&'a Shared, String);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.waiting.remove(&self.1);
        }
    }
}

impl Elicitor {
    pub fn new(out: mpsc::UnboundedSender<String>) -> Self {
        Elicitor {
            out,
            shared: Arc::default(),
        }
    }

    /// Asks the client; its `result`, or None when it answered with an error or is gone.
    pub async fn ask(&self, params: Value) -> Option<Value> {
        let id = format!(
            "prowl-{}",
            self.shared.next.fetch_add(1, Ordering::Relaxed) + 1
        );
        let (sender, receiver) = oneshot::channel();
        {
            let mut state = self.shared.state.lock().ok()?;
            if state.closed {
                return None;
            }
            state.waiting.insert(id.clone(), sender);
        }
        let _forget = Forget(&self.shared, id.clone());
        let line =
            json!({ "jsonrpc": "2.0", "id": id, "method": "elicitation/create", "params": params });
        self.out.send(line.to_string()).ok()?;
        receiver.await.ok().flatten()
    }

    /// Hands the client's answer to the call waiting for it. False when it was not ours.
    pub fn answer(&self, id: &Value, message: &Value) -> bool {
        let Some(id) = id.as_str() else { return false };
        let sender = self
            .shared
            .state
            .lock()
            .ok()
            .and_then(|mut state| state.waiting.remove(id));
        let Some(sender) = sender else { return false };
        let _ = sender.send(message.get("result").cloned());
        true
    }

    /// The client is gone: every waiting call stops waiting, and no new one starts.
    pub fn close(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.closed = true;
            state.waiting.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_accepted_allow_allows() {
        let said = |action: &str, choice: Option<&str>| {
            let mut result = json!({ "action": action });
            if let Some(choice) = choice {
                result["content"] = json!({ "choice": choice });
            }
            verdict(&result)
        };
        assert_eq!(said("accept", Some("allow")), Verdict::Allow);
        assert_eq!(said("accept", Some("deny")), Verdict::Deny);
        assert_eq!(said("accept", None), Verdict::Deny);
        assert_eq!(said("decline", None), Verdict::Deny);
        assert_eq!(said("cancel", None), Verdict::Dismissed);
        assert_eq!(verdict(&json!({})), Verdict::Dismissed);
    }

    #[test]
    fn forms_are_what_the_client_must_support() {
        assert!(supports_forms(&json!({ "elicitation": {} })));
        assert!(supports_forms(&json!({ "elicitation": { "form": {} } })));
        assert!(!supports_forms(&json!({ "elicitation": { "url": {} } })));
        assert!(!supports_forms(&json!({})));
    }

    #[test]
    fn shows_the_host_and_a_one_line_reason() {
        let asked = request("site.test", Some("to read\nthe docs"));
        let message = asked["message"].as_str().unwrap();
        assert!(message.contains("site.test"), "{message}");
        assert!(
            message.ends_with("The assistant says: to read the docs"),
            "{message}"
        );
        assert!(
            !request("site.test", None)["message"]
                .as_str()
                .unwrap()
                .contains("assistant")
        );
    }
}
