//! grant_site and exec_script: the two tools clients ask about or deny.

use serde_json::Value;

use super::{ToolResult, UNTRUSTED, current_page, failure, text};
use crate::browser::Browser;
use crate::js;

pub fn grant_site(browser: &Browser, site: &str) -> ToolResult {
    let mut sites = browser.shared.sites.write().unwrap();
    let granted = match sites.grant(site) {
        Ok(granted) => granted,
        Err(reason) => return failure(reason),
    };
    let mut list = vec!["local hosts".to_string()];
    list.extend(sites.always().iter().cloned());
    list.extend(
        sites
            .granted()
            .iter()
            .map(|s| format!("{s} (this session)")),
    );
    text(format!(
        "Allowed {granted} and its subdomains until this session ends.\nAllowed now: {}",
        list.join(", ")
    ))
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
