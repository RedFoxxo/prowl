//! grant_site and exec_script: the two tools clients ask about or deny.

use serde_json::{Value, json};

use super::{Answer, ToolResult, UNTRUSTED, current_page, failure, text};
use crate::browser::Browser;
use crate::consent::{self, Consent, Verdict};
use crate::js;
use crate::sites::accepted_site;

/// Opens `site` for this session, after the user said yes through the client when it can ask.
pub async fn grant_site(
    browser: &Browser,
    site: &str,
    reason: Option<&str>,
    consent: &Consent,
) -> Answer {
    let host = {
        let sites = browser.shared.sites.read().unwrap();
        match accepted_site(site) {
            // A site that is already open needs no question.
            Ok(host) if sites.allows(&format!("https://{host}/")) => None,
            Ok(host) => Some(host),
            Err(reason) => return Answer::Done(failure(reason)),
        }
    };
    if let Some(host) = host {
        let verdict = match consent {
            Consent::Unasked => Verdict::Allow,
            Consent::Ask(peer) => match consent::ask(peer, consent::request(&host, reason)).await {
                Some(result) => consent::verdict(&result),
                None => {
                    return Answer::Done(failure(format!(
                        "The user could not be asked about {host}, so nothing was allowed."
                    )));
                }
            },
            Consent::Retry(responses) => {
                // The key names the host, so an answer about one site never allows another.
                let key = format!("grant:{host}");
                match responses.as_ref().and_then(|r| r.get(&key)) {
                    Some(result) => consent::verdict(result),
                    None => {
                        let asked = json!({ "method": "elicitation/create", "params": consent::request(&host, reason) });
                        return Answer::InputRequired(json!({ key: asked }));
                    }
                }
            }
        };
        match verdict {
            Verdict::Allow => {}
            Verdict::Deny => {
                return Answer::Done(failure(format!(
                    "The user did not allow {host}. Do not ask again unless they bring it up."
                )));
            }
            Verdict::Dismissed => {
                return Answer::Done(failure(format!(
                    "The user dismissed the question about {host}; nothing was allowed."
                )));
            }
        }
    }
    let mut sites = browser.shared.sites.write().unwrap();
    let granted = match sites.grant(site) {
        Ok(granted) => granted,
        Err(reason) => return Answer::Done(failure(reason)),
    };
    let mut list = vec!["local hosts".to_string()];
    list.extend(sites.always().iter().cloned());
    list.extend(
        sites
            .granted()
            .iter()
            .map(|s| format!("{s} (this session)")),
    );
    Answer::Done(text(format!(
        "Allowed {granted} and its subdomains until this session ends.\nAllowed now: {}",
        list.join(", ")
    )))
}

pub async fn exec_script(browser: &mut Browser, code: &str) -> Result<ToolResult, String> {
    let page = match current_page(browser).await {
        Ok(page) => page,
        Err(answer) => return Ok(answer),
    };
    let result = match browser
        .evaluate_raw(&page, &format!("(async () => {{\n{code}\n}})()"))
        .await
    {
        Ok(result) => result,
        Err(error) => return Ok(failure(format!("The script failed: {error}"))),
    };
    if result.get("type").and_then(Value::as_str) == Some("undefined") {
        return Ok(text("(no value returned)"));
    }
    let json = match (result.get("value"), result.get("unserializableValue")) {
        (Some(value), _) => value.to_string(),
        (None, Some(Value::String(special))) => special.clone(),
        _ => result
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("null")
            .to_string(),
    };
    let size = js::units(&json);
    let shown = if size > 8000 {
        format!("{}… ({size} characters)", js::slice_units(&json, 7999))
    } else {
        json
    };
    Ok(text(format!("{shown}\n{UNTRUSTED}")))
}
