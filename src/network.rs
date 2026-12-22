//! What `act_page` can do to a tab's network: answer requests itself (`mock`), fail them
//! (`block`), go offline, or slow the connection down. Rules live on the tab and go with it.
//!
//! Requests are matched while paused by the same Fetch interception that guards documents; the
//! consent check for documents runs first and is never skipped.

use serde_json::{Value, json};

/// The resource types (as `Fetch.requestPaused` names them) a mock may answer. A mock never
/// supplies anything the browser runs or applies by itself (scripts, style sheets, workers).
const MOCKABLE: [&str; 11] = [
    "Document",
    "XHR",
    "Fetch",
    "Preflight",
    "Image",
    "Font",
    "Media",
    "TextTrack",
    "Manifest",
    "EventSource",
    // `navigator.sendBeacon`: a mocked tracking call must not reach the real server.
    "Ping",
];

/// Added to every mocked document: the body is the model's, and running it would be
/// `exec_script` under another name. Not `sandbox`, which would also stop the timers
/// prowl's own in-page code needs.
const NO_SCRIPTS: (&str, &str) = (
    "content-security-policy",
    "script-src 'none'; object-src 'none'",
);

/// A rule for requests whose URL matches `pattern`.
#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    Mock {
        pattern: String,
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    Block {
        pattern: String,
    },
}

impl Rule {
    pub fn pattern(&self) -> &str {
        match self {
            Rule::Mock { pattern, .. } | Rule::Block { pattern } => pattern,
        }
    }

    /// The Fetch call that handles a paused request this rule matched.
    pub fn handling(&self, request_id: &str, resource_type: &str) -> (&'static str, Value) {
        match self {
            Rule::Block { .. } => (
                "Fetch.failRequest",
                json!({ "requestId": request_id, "errorReason": "Failed" }),
            ),
            Rule::Mock {
                status,
                headers,
                body,
                ..
            } => {
                let mut headers = headers.clone();
                let has = |name: &str, list: &[(String, String)]| {
                    list.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
                };
                if !has("content-type", &headers) && !body.is_empty() {
                    let json = body.trim_start().starts_with(['{', '[']);
                    let kind = if json {
                        "application/json"
                    } else {
                        "text/plain"
                    };
                    headers.push(("content-type".into(), kind.into()));
                }
                // A mock for another origin's API must pass the page's CORS check, preflight included.
                if !has("access-control-allow-origin", &headers) {
                    headers.push(("access-control-allow-origin".into(), "*".into()));
                    headers.push(("access-control-allow-methods".into(), "*".into()));
                    headers.push(("access-control-allow-headers".into(), "*".into()));
                }
                // Several policies only restrict further, so the mock's own cannot loosen it.
                // First, so that no odd header of the mock can cut it off.
                if resource_type == "Document" {
                    headers.insert(0, (NO_SCRIPTS.0.into(), NO_SCRIPTS.1.into()));
                }
                let headers: Vec<Value> = headers
                    .iter()
                    .map(|(name, value)| json!({ "name": name, "value": value }))
                    .collect();
                (
                    "Fetch.fulfillRequest",
                    json!({
                        "requestId": request_id,
                        "responseCode": status,
                        "responseHeaders": headers,
                        "body": base64(body.as_bytes()),
                    }),
                )
            }
        }
    }
}

/// Does `url` contain `pattern`, where `*` stands for any characters?
pub fn url_matches(pattern: &str, url: &str) -> bool {
    let mut rest = url;
    for part in pattern.split('*').filter(|p| !p.is_empty()) {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// The newest rule that matches wins, so a later `mock` overrides an earlier one. For a type
/// that is not mocked, mock rules do not exist.
pub fn rule_for<'a>(rules: &'a [Rule], url: &str, resource_type: &str) -> Option<&'a Rule> {
    let mockable = MOCKABLE.contains(&resource_type);
    rules
        .iter()
        .rev()
        .filter(|r| mockable || !matches!(r, Rule::Mock { .. }))
        .find(|r| url_matches(r.pattern(), url))
}

/// Connection conditions of a tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Conditions {
    pub offline: bool,
    pub latency_ms: u64,
    pub kbps: Option<u64>,
}

impl Conditions {
    /// The `Network.emulateNetworkConditions` parameters (-1: no limit).
    pub fn params(&self) -> Value {
        let bytes = self.kbps.map_or(-1, |k| (k * 1024 / 8) as i64);
        json!({
            "offline": self.offline,
            "latency": self.latency_ms,
            "downloadThroughput": bytes,
            "uploadThroughput": bytes,
        })
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_text_anywhere_in_the_url_and_stars_for_any_characters() {
        let url = "http://localhost:3000/api/orders/12?x=1";
        assert!(url_matches("/api/orders", url));
        assert!(url_matches("api/*/12", url));
        assert!(url_matches("http://*:3000/*orders*", url));
        assert!(!url_matches("/api/users", url));
        assert!(!url_matches("12/*orders", url));
    }

    #[test]
    fn the_newest_matching_rule_wins() {
        let rules = [
            Rule::Block {
                pattern: "/api".into(),
            },
            Rule::Mock {
                pattern: "/api/a".into(),
                status: 200,
                headers: vec![],
                body: String::new(),
            },
        ];
        assert!(matches!(
            rule_for(&rules, "http://x/api/a", "Fetch"),
            Some(Rule::Mock { .. })
        ));
        assert!(matches!(
            rule_for(&rules, "http://x/api/b", "Fetch"),
            Some(Rule::Block { .. })
        ));
        assert!(rule_for(&rules, "http://x/other", "Fetch").is_none());
        for kind in ["Script", "Stylesheet", "Other", ""] {
            assert!(
                matches!(
                    rule_for(&rules, "http://x/api/a", kind),
                    Some(Rule::Block { .. })
                ),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_mock_carries_its_body_in_base64_with_a_type_and_cors_headers() {
        let mock = Rule::Mock {
            pattern: "/x".into(),
            status: 404,
            headers: vec![],
            body: r#"{"a":1}"#.into(),
        };
        let (method, params) = mock.handling("r1", "Fetch");
        assert_eq!(method, "Fetch.fulfillRequest");
        assert_eq!(params["responseCode"], 404);
        assert_eq!(params["body"], "eyJhIjoxfQ==");
        let headers = params["responseHeaders"].to_string();
        assert!(
            headers.contains("application/json") && headers.contains("access-control-allow-origin")
        );
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64(b""), "");
    }

    #[test]
    fn conditions_become_chrome_throughput_in_bytes() {
        let slow = Conditions {
            offline: false,
            latency_ms: 300,
            kbps: Some(80),
        };
        assert_eq!(slow.params()["downloadThroughput"], 10240);
        assert_eq!(Conditions::default().params()["uploadThroughput"], -1);
    }
}
