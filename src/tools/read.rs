//! read_page, read_logs, read_screenshot.

use serde_json::{Value, json};

use super::{ToolResult, UNTRUSTED, current_page, failure, header, snapshot, text};
use crate::browser::{Browser, NetEntry, POST_DATA_CHARS, REF_ATTR, error_text, short_url};
use crate::format::page as paginate;
use crate::js;

pub async fn page(
    browser: &mut Browser,
    scope: Option<&str>,
    offset: usize,
) -> Result<ToolResult, String> {
    let page = match current_page(browser).await {
        Ok(page) => page,
        Err(answer) => return Ok(answer),
    };
    let Some(lines) = snapshot(browser, &page, scope).await? else {
        return Ok(failure(format!(
            "{} is not on the page any more; call read_page without ref for fresh refs.",
            scope.unwrap_or("")
        )));
    };
    let head = format!("{}\n{UNTRUSTED}", header(browser, &page).await);
    if lines.is_empty() {
        return Ok(text(format!(
            "{head}\n(the page shows no text or controls)"
        )));
    }
    Ok(text(format!("{head}\n{}", paginate(&lines, offset))))
}

pub struct LogsRequest {
    pub network: bool,
    pub filter: Option<String>,
    pub request: Option<i64>,
    pub all: bool,
    pub offset: usize,
}

/// Content types whose bodies are shown.
fn textual(content_type: &str) -> bool {
    let lower = content_type.to_lowercase();
    [
        "json",
        "text",
        "xml",
        "javascript",
        "html",
        "csv",
        "graphql",
        "x-www-form-urlencoded",
    ]
    .iter()
    .any(|t| lower.contains(t))
}

fn request_line(e: &NetEntry, base: &str) -> String {
    let result = match (&e.failure, e.status) {
        (Some(failure), _) => format!("failed {failure}"),
        (None, Some(status)) => status.to_string(),
        (None, None) => "pending".into(),
    };
    let ms = e.ms.map(|ms| format!(" {ms}ms")).unwrap_or_default();
    format!(
        "#{} {} {result} {}{ms} {}",
        e.id,
        e.method,
        e.kind,
        short_url(&e.url, base)
    )
}

pub async fn logs(browser: &mut Browser, request: LogsRequest) -> Result<ToolResult, String> {
    let page = match current_page(browser).await {
        Ok(page) => page,
        Err(answer) => return Ok(answer),
    };
    let url = browser.url(&page);
    let (net, problems, navigated) = {
        let state = browser.shared.state();
        let Some(tab) = state.tab(&page) else {
            return Ok(failure(
                "This tab is not tracked; open the page again with act_page.",
            ));
        };
        let net: Vec<NetEntry> = tab.net.iter().cloned().collect();
        let problems: Vec<(u64, String)> = tab
            .problems
            .iter()
            .map(|p| (p.seq, p.text.clone()))
            .collect();
        (net, problems, tab.navigated)
    };
    let since = if request.all { 0 } else { navigated };
    if let Some(id) = request.request {
        let Some(entry) = net.iter().find(|e| e.id as i64 == id) else {
            return Ok(failure(format!(
                "No request #{id} on this tab (only the last 500 are kept)."
            )));
        };
        return Ok(text(detail(browser, entry, &url).await));
    }
    if request.network {
        let filter = request.filter.as_deref().filter(|f| !f.is_empty());
        let lines: Vec<String> = net
            .iter()
            .filter(|e| e.seq > since && filter.is_none_or(|f| e.url.contains(f)))
            .map(|e| request_line(e, &url))
            .collect();
        if lines.is_empty() {
            let matching = filter
                .map(|f| format!(" matching \"{f}\""))
                .unwrap_or_default();
            return Ok(text(format!(
                "No requests{matching} since the page loaded."
            )));
        }
        return Ok(text(format!(
            "{UNTRUSTED}\n{}",
            paginate(&lines, request.offset)
        )));
    }
    let mut lines = browser.events_since(since);
    lines.extend(
        problems
            .into_iter()
            .filter(|(seq, _)| *seq > since)
            .map(|(_, t)| t),
    );
    let count = net.iter().filter(|e| e.seq > since).count();
    if lines.is_empty() {
        return Ok(text(format!(
            "No problems since the page loaded ({count} requests; network: true lists them)."
        )));
    }
    Ok(text(format!(
        "{UNTRUSTED}\n{}\n({count} requests since the page loaded; network: true lists them)",
        paginate(&lines, request.offset)
    )))
}

/// One request in full: what was sent, and the response body when it is text.
async fn detail(browser: &Browser, entry: &NetEntry, base: &str) -> String {
    let mut out = vec![request_line(entry, base), format!("url: {}", entry.url)];
    let mut sent = entry.post_data.clone();
    if sent.is_none() && entry.has_post_data {
        sent = browser
            .call_session(
                &entry.session,
                "Network.getRequestPostData",
                json!({ "requestId": entry.request_id }),
            )
            .await
            .ok()
            .and_then(|p| p.get("postData").and_then(Value::as_str).map(String::from));
    }
    if let Some(sent) = sent.filter(|s| !s.is_empty()) {
        out.push(format!("sent: {}", js::cut(&sent, POST_DATA_CHARS)));
    }
    let content_type = entry.content_type.clone().unwrap_or_default();
    if entry.responded && !content_type.is_empty() {
        out.push(format!("content-type: {content_type}"));
    }
    if entry.responded && textual(&content_type) {
        let body = browser
            .call_session(
                &entry.session,
                "Network.getResponseBody",
                json!({ "requestId": entry.request_id }),
            )
            .await
            .map(|b| {
                let body = b.get("body").and_then(Value::as_str).unwrap_or("");
                if b.get("base64Encoded").and_then(Value::as_bool) == Some(true) {
                    decode_base64(body)
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .unwrap_or_default()
                } else {
                    body.to_string()
                }
            })
            .unwrap_or_else(|e| format!("(body not available: {})", error_text(&e)));
        let size = js::units(&body);
        let shown = if size > 6000 {
            format!("{}… ({size} characters)", js::slice_units(&body, 5999))
        } else {
            body
        };
        out.push(format!("body: {shown}"));
    } else if entry.responded {
        out.push("body: not text, not shown".into());
    }
    out.push(UNTRUSTED.into());
    out.join("\n")
}

/// Standard base64, as the browser sends binary bodies.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = text
        .bytes()
        .filter(|c| !c.is_ascii_whitespace() && *c != b'=')
        .collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= value(*c)? << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len().max(1)]);
    }
    Some(out)
}

pub async fn screenshot(
    browser: &mut Browser,
    scope: Option<&str>,
    max_edge: f64,
    jpeg: bool,
) -> Result<ToolResult, String> {
    let page = match current_page(browser).await {
        Ok(page) => page,
        Err(answer) => return Ok(answer),
    };
    let number = |v: &Value, key: &str| v.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let box_ = match scope {
        Some(scope) => {
            let found = browser
                .inpage(&page, "frame", &[json!(REF_ATTR), json!(scope)])
                .await?;
            if found.get("gone").is_some() {
                return Ok(failure(format!(
                    "{scope} is not on the page any more; call read_page for fresh refs."
                )));
            }
            if number(&found, "width") < 1.0 || number(&found, "height") < 1.0 {
                return Ok(failure(format!("{scope} has no visible box to picture.")));
            }
            found
        }
        None => browser.inpage(&page, "viewport", &[]).await?,
    };
    let (x, y, width, height) = (
        number(&box_, "x"),
        number(&box_, "y"),
        number(&box_, "width"),
        number(&box_, "height"),
    );
    let scale = (max_edge / width.max(height)).min(1.0);
    let mut params = json!({
        "format": if jpeg { "jpeg" } else { "png" },
        "clip": { "x": x, "y": y, "width": width, "height": height, "scale": scale },
    });
    if jpeg {
        params["quality"] = json!(80);
    }
    let shot = browser
        .call(&page, "Page.captureScreenshot", params)
        .await?;
    let data = shot
        .get("data")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let (w, h) = ((width * scale).round(), (height * scale).round());
    // Anthropic's estimate for image input: width × height / 750 tokens.
    let tokens = (w * h / 750.0).ceil();
    let head = header(browser, &page).await;
    Ok(ToolResult {
        content: vec![
            super::Content::Text(format!(
                "{head}\n{} · {}×{} px · about {} tokens",
                scope.unwrap_or("viewport"),
                js::num(w),
                js::num(h),
                js::num(tokens)
            )),
            super::Content::Image {
                data,
                mime_type: if jpeg { "image/jpeg" } else { "image/png" },
            },
        ],
        is_error: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64_bodies() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("aGk=").unwrap(), b"hi");
        assert_eq!(decode_base64("YWJj").unwrap(), b"abc");
        assert!(decode_base64("a*b=").is_none());
    }
}
