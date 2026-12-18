//! Asking the user through the client before `grant_site` opens a site (MCP elicitation).
//!
//! A client of 2025-11-25 or earlier that declared `elicitation` in `initialize` is asked with a
//! request sent through den's `Peer` ([`Consent::Ask`]). A client of 2026-07-28 that lists `elicitation`
//! among its capabilities is asked with the multi round-trip pattern: the call answers
//! `input_required` and the client retries it with its `inputResponses` ([`Consent::Retry`]).
//! Any other client keeps the old behaviour: the client's approval rules on the tool name.

use serde_json::{Value, json};

/// How the user is asked about one `grant_site` call.
pub enum Consent {
    /// The client cannot be asked: its approval rules on the tool name are the consent.
    Unasked,
    /// Send `elicitation/create` and wait for the client's answer.
    Ask(den::Peer),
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

impl Consent {
    /// How this call may ask: by den's request (handshake era), by `input_required` (stateless),
    /// or not at all when the client cannot show a form.
    pub fn of(call: &den::Call) -> Consent {
        if !call.can_elicit_forms() {
            Consent::Unasked
        } else if call.stateless {
            Consent::Retry(call.input_responses.clone())
        } else {
            Consent::Ask(call.peer.clone())
        }
    }
}

/// Asks the client; its `result`, or None when it answered with an error or is gone.
pub async fn ask(peer: &den::Peer, params: Value) -> Option<Value> {
    peer.request("elicitation/create", params).await.ok()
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
