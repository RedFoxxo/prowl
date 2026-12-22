//! act_page: steps in order, stopping at the first that fails, answered with what changed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::args::Args;
use super::{ToolResult, UNTRUSTED, element_ref, failure, header, snapshot, text};
use crate::browser::{Browser, INPAGE, REF_ATTR, error_text};
use crate::format::{diff_lines, paginate};
use crate::network::Rule;
use crate::sites::{has_scheme, host_of, is_local_host};
use crate::{js, keys};

pub const DESCRIPTION: &str = "Run steps in the browser, in order, stopping at the first that fails: goto url, click/fill/type/press/select/check/uncheck/hover/upload/scroll ref, wait for text or ms, back, forward, reload, tab index, close_tab, dialog (how to answer the next confirm or prompt; they are dismissed otherwise), show/hide the browser window (show it so the user signs in to a service themselves instead of giving you their password), mock (answer requests matching url with status, headers, body; they never reach the server; scripts and stylesheets are not mocked, and a mocked page runs no scripts), block url, offline, throttle (ms latency, kbps), reset_network (they affect the current tab until reset or closed; a mock never opens a site that is not allowed). Local sites (localhost, 127.0.0.1) open freely; any other site only after grant_site. Answers with what changed on the page (or the new page after a navigation), new console errors, failed requests and downloads.";

const ACTIONS: [&str; 25] = [
    "goto",
    "click",
    "fill",
    "type",
    "press",
    "select",
    "check",
    "uncheck",
    "hover",
    "upload",
    "scroll",
    "wait",
    "back",
    "forward",
    "reload",
    "tab",
    "close_tab",
    "dialog",
    "show",
    "hide",
    "mock",
    "block",
    "offline",
    "throttle",
    "reset_network",
];

/// Budget for the page printed after a navigation; read_page pages through the rest.
const NAV_CHARS: usize = 6_000;
/// Changes are listed up to this size; beyond it the answer says to read the page.
const DIFF_CHARS: usize = 4_000;
/// How long an element may take to become ready for a step, as Playwright's default.
const TIMEOUT: Duration = Duration::from_secs(5);

pub fn step_schema() -> Value {
    json!({ "type": "object", "properties": {
        "do": { "type": "string", "enum": ACTIONS },
        "ref": { "description": "Element ref from read_page", "type": "string", "pattern": "^e\\d+$" },
        "url": { "description": "goto: address · mock/block: text the request URL contains, * matches anything", "type": "string" },
        "value": { "description": "fill/type: text · select: option label or value · press: key, e.g. Enter, Control+A · wait: text to appear · scroll: up, down, top, bottom · dialog: prompt answer", "type": "string" },
        "files": { "description": "upload: local file paths", "type": "array", "items": { "type": "string" } },
        "ms": { "description": "wait: milliseconds, or the timeout for value", "type": "integer", "minimum": 0, "maximum": 30000 },
        "index": { "description": "tab: tab number", "type": "integer", "minimum": 0 },
        "accept": { "description": "dialog: accept (true) or dismiss the next dialog", "type": "boolean" },
        "double": { "description": "click: double click", "type": "boolean" },
        "status": { "description": "mock: HTTP status (default 200)", "type": "integer", "minimum": 100, "maximum": 599 },
        "headers": { "description": "mock: response headers", "type": "object", "additionalProperties": { "type": "string" } },
        "body": { "description": "mock: response body", "type": "string" },
        "kbps": { "description": "throttle: bandwidth in kilobits per second", "type": "integer", "minimum": 1 },
        "on": { "description": "offline: true (default) or false", "type": "boolean" },
    }, "required": ["do"] })
}

pub struct Step {
    action: &'static str,
    element: Option<String>,
    url: Option<String>,
    value: Option<String>,
    files: Option<Vec<String>>,
    ms: Option<u64>,
    index: Option<usize>,
    accept: Option<bool>,
    double: bool,
    status: Option<u16>,
    headers: Vec<(String, String)>,
    body: Option<String>,
    kbps: Option<u64>,
    on: Option<bool>,
}

pub fn parse(args: &Args) -> Result<Vec<Step>, String> {
    args.only(&["steps"])?;
    let list = args
        .required("steps")?
        .as_array()
        .ok_or_else(|| "steps: expected an array".to_string())?;
    if list.is_empty() {
        return Err("steps: needs at least 1 step".into());
    }
    if list.len() > 30 {
        return Err("steps: at most 30 steps".into());
    }
    let mut steps = Vec::with_capacity(list.len());
    for (i, item) in list.iter().enumerate() {
        let Some(map) = item.as_object() else {
            return Err(format!("steps.{i}: expected an object"));
        };
        let step = Args::at(map, format!("steps.{i}"));
        step.only(&[
            "do", "ref", "url", "value", "files", "ms", "index", "accept", "double", "status",
            "headers", "body", "kbps", "on",
        ])?;
        let headers = match step.get("headers") {
            None => Vec::new(),
            Some(headers) => {
                let wrong = || format!("{}: expected text values", step.name("headers"));
                let map = headers.as_object().ok_or_else(wrong)?;
                map.iter()
                    .map(|(k, v)| {
                        v.as_str()
                            .map(|v| (k.clone(), v.to_string()))
                            .ok_or_else(wrong)
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        step.required("do")?;
        let files = match step.get("files") {
            None => None,
            Some(files) => {
                let wrong = || format!("{}: expected a list of paths", step.name("files"));
                let list = files.as_array().ok_or_else(wrong)?;
                Some(
                    list.iter()
                        .map(|f| f.as_str().map(String::from).ok_or_else(wrong))
                        .collect::<Result<Vec<_>, _>>()?,
                )
            }
        };
        steps.push(Step {
            action: step.choice("do", &ACTIONS)?.unwrap_or("goto"),
            element: element_ref(&step, "ref")?,
            url: step.string("url")?.map(String::from),
            value: step.string("value")?.map(String::from),
            files,
            ms: step.integer("ms", 0.0, 30_000.0)?.map(|n| n as u64),
            index: step.integer("index", 0.0, f64::MAX)?.map(|n| n as usize),
            accept: step.boolean("accept")?,
            double: step.boolean("double")?.unwrap_or(false),
            status: step.integer("status", 100.0, 599.0)?.map(|n| n as u16),
            headers,
            body: step.string("body")?.map(String::from),
            kbps: step.integer("kbps", 1.0, f64::MAX)?.map(|n| n as u64),
            on: step.boolean("on")?,
        });
    }
    Ok(steps)
}

/// A URL to open: scheme added when missing (http for local hosts, https otherwise).
fn target(url: &str) -> String {
    // "localhost:4200" has no scheme; "about:blank" and "https://…" do.
    let lower = url.to_lowercase();
    let schemes = [
        "about:",
        "data:",
        "blob:",
        "file:",
        "javascript:",
        "chrome:",
    ];
    if has_scheme(url) || schemes.iter().any(|s| lower.starts_with(s)) {
        return url.to_string();
    }
    // The host as a browser reads it: "[::1]:3000" and "127.1:3000" included.
    let local = url::Url::parse(&format!("http://{url}")).is_ok_and(|u| {
        matches!(u.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)))
            || is_local_host(&host_of(&u))
    });
    let scheme = if local { "http" } else { "https" };
    format!("{scheme}://{url}")
}

fn need<T: Clone>(value: &Option<T>, what: &str) -> Result<T, String> {
    value.clone().ok_or_else(|| format!("needs {what}"))
}

fn gone(r: &str) -> String {
    format!("{r} is not on the page any more; call read_page for fresh refs")
}

/// Turns what an in-page helper answered into an error, when it says one.
fn refused(answer: &Value, r: &str) -> Result<(), String> {
    if answer.get("gone").is_some() {
        return Err(gone(r));
    }
    if answer.get("disabled").is_some() {
        return Err(format!(
            "{r} is disabled; check what the page needs first (read_page)"
        ));
    }
    if let Some(error) = answer.get("error").and_then(Value::as_str) {
        return Err(format!("{r} {error}"));
    }
    Ok(())
}

/// Asks an in-page helper until it is ready (no `retry`), up to the step timeout.
async fn until_ready(
    browser: &Browser,
    page: &str,
    function: &str,
    args: &[Value],
    r: &str,
) -> Result<Value, String> {
    let deadline = Instant::now() + TIMEOUT;
    let mut delays = [0u64, 20, 100, 100].into_iter();
    loop {
        let answer = browser.inpage(page, function, args).await?;
        refused(&answer, r)?;
        let Some(why) = answer.get("retry").and_then(Value::as_str) else {
            return Ok(answer);
        };
        if Instant::now() >= deadline {
            return Err(format!(
                "Timeout {}ms exceeded: {r} {why}",
                TIMEOUT.as_millis()
            ));
        }
        let pause = Duration::from_millis(delays.next().unwrap_or(500));
        tokio::time::sleep(pause.min(deadline - Instant::now())).await;
    }
}

/// The middle of an element that is visible, still and (with `hit`) not covered.
async fn point(
    browser: &Browser,
    page: &str,
    r: &str,
    action: &str,
    hit: bool,
) -> Result<(f64, f64), String> {
    let answer = until_ready(
        browser,
        page,
        "point",
        &[json!(REF_ATTR), json!(r), json!(action), json!(hit)],
        r,
    )
    .await?;
    let at = |k: &str| answer.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    Ok((at("x"), at("y")))
}

async fn mouse(
    browser: &Browser,
    page: &str,
    kind: &str,
    x: f64,
    y: f64,
    count: u32,
) -> Result<(), String> {
    let mut params = json!({ "type": kind, "x": x, "y": y });
    if kind != "mouseMoved" {
        params["button"] = json!("left");
        params["buttons"] = json!(if kind == "mousePressed" { 1 } else { 0 });
        params["clickCount"] = json!(count);
    }
    browser
        .call(page, "Input.dispatchMouseEvent", params)
        .await
        .map(|_| ())
}

async fn click(browser: &Browser, page: &str, r: &str, double: bool) -> Result<(), String> {
    let (x, y) = point(browser, page, r, "click", true).await?;
    mouse(browser, page, "mouseMoved", x, y, 0).await?;
    for count in 1..=if double { 2 } else { 1 } {
        mouse(browser, page, "mousePressed", x, y, count).await?;
        mouse(browser, page, "mouseReleased", x, y, count).await?;
    }
    Ok(())
}

/// A key or combination such as "Enter" or "Control+A", as Playwright presses it.
async fn press(browser: &Browser, page: &str, combo: &str) -> Result<(), String> {
    let names = keys::split(combo)?;
    let mut held = 0;
    for name in &names {
        let d = keys::describe(name, held)?;
        if let Some(bit) = keys::modifier(&d.key) {
            held |= bit;
        }
        let params = json!({
            "type": if d.text.is_empty() { "rawKeyDown" } else { "keyDown" },
            "modifiers": held,
            "windowsVirtualKeyCode": d.key_code,
            "code": d.code,
            "key": d.key,
            "text": d.text,
            "unmodifiedText": d.text,
            "autoRepeat": false,
            "location": d.location,
            "isKeypad": d.location == keys::KEYPAD_LOCATION,
            "commands": keys::commands(held, d.code),
        });
        browser.call(page, "Input.dispatchKeyEvent", params).await?;
    }
    for name in names.iter().rev() {
        let d = keys::describe(name, held)?;
        if let Some(bit) = keys::modifier(&d.key) {
            held &= !bit;
        }
        let params = json!({
            "type": "keyUp",
            "modifiers": held,
            "key": d.key,
            "windowsVirtualKeyCode": d.key_code,
            "code": d.code,
            "location": d.location,
            "isKeypad": d.location == keys::KEYPAD_LOCATION,
        });
        browser.call(page, "Input.dispatchKeyEvent", params).await?;
    }
    Ok(())
}

/// Types text into the focused element: a key press per character of the US layout, the
/// others inserted as text.
async fn type_text(browser: &Browser, page: &str, value: &str) -> Result<(), String> {
    for c in value.chars() {
        if keys::typable(c) {
            press(browser, page, &c.to_string()).await?;
        } else {
            browser
                .call(page, "Input.insertText", json!({ "text": c.to_string() }))
                .await?;
        }
    }
    Ok(())
}

async fn focus(browser: &Browser, page: &str, r: &str) -> Result<(), String> {
    let answer = browser
        .inpage(page, "focus", &[json!(REF_ATTR), json!(r)])
        .await?;
    refused(&answer, r)
}

async fn set_checked(browser: &Browser, page: &str, r: &str, want: bool) -> Result<(), String> {
    let state = |answer: Value| -> Result<bool, String> {
        refused(&answer, r)?;
        answer
            .get("checked")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{r} is not a checkbox or radio button"))
    };
    let args = [json!(REF_ATTR), json!(r)];
    if state(browser.inpage(page, "checked", &args).await?)? == want {
        return Ok(());
    }
    click(browser, page, r, false).await?;
    if state(browser.inpage(page, "checked", &args).await?)? != want {
        return Err(format!("{r} did not change when clicked"));
    }
    Ok(())
}

/// The folder uploads may come from: PROWL_UPLOAD_DIR or the working directory, resolved.
/// Not a whole drive or the home folder: a client that starts prowl there would expose everything.
fn upload_root(set: Option<&Path>) -> Result<PathBuf, String> {
    let home = ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|v| std::env::var_os(v).filter(|h| !h.is_empty()))
        .and_then(|h| std::fs::canonicalize(h).ok());
    resolve_upload_root(set, home.as_deref())
}

fn resolve_upload_root(set: Option<&Path>, home: Option<&Path>) -> Result<PathBuf, String> {
    let wanted = match set {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let root = std::fs::canonicalize(&wanted)
        .map_err(|_| format!("the upload folder {} does not exist", wanted.display()))?;
    if root.parent().is_none() || home == Some(root.as_path()) {
        return Err(format!(
            "uploads are limited to one folder, and {} is too broad (a drive root or the home folder); set PROWL_UPLOAD_DIR to the folder that holds the files",
            root.display()
        ));
    }
    Ok(root)
}

/// A file to upload, inside `root`: relative names count from it, links are resolved first.
fn upload_path(root: &Path, file: &str) -> Result<PathBuf, String> {
    let path = std::fs::canonicalize(root.join(file))
        .map_err(|_| format!("no file {}", root.join(file).display()))?;
    if !path.starts_with(root) {
        return Err(format!(
            "{file} is outside the upload folder {}; uploads are limited to it (PROWL_UPLOAD_DIR)",
            root.display()
        ));
    }
    if !path.is_file() {
        return Err(format!("no file {}", path.display()));
    }
    Ok(path)
}

async fn upload(browser: &Browser, page: &str, r: &str, files: &[String]) -> Result<(), String> {
    let root = upload_root(browser.upload_dir())?;
    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        paths.push(upload_path(&root, file)?.display().to_string());
    }
    let found = browser
        .call(
            page,
            "Runtime.evaluate",
            json!({ "expression": format!("({INPAGE}).find({}, {})", json!(REF_ATTR), json!(r)) }),
        )
        .await?;
    let Some(object) = found.pointer("/result/objectId").and_then(Value::as_str) else {
        return Err(gone(r));
    };
    let kind = browser
        .call(
            page,
            "Runtime.callFunctionOn",
            json!({
                "objectId": object,
                "functionDeclaration": format!("function () {{ return ({INPAGE}).fileInput(this) }}"),
                "returnByValue": true,
            }),
        )
        .await?;
    let kind = kind
        .pointer("/result/value")
        .cloned()
        .unwrap_or(Value::Null);
    refused(&kind, r)?;
    if kind.get("multiple").and_then(Value::as_bool) == Some(false) && paths.len() > 1 {
        return Err(format!("{r} takes one file"));
    }
    browser
        .call(
            page,
            "DOM.setFileInputFiles",
            json!({ "files": paths, "objectId": object }),
        )
        .await
        .map(|_| ())
}

async fn wait_for_text(browser: &Browser, page: &str, value: &str, ms: u64) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        // A navigation can replace the document between two looks: look again.
        if let Ok(Value::Bool(true)) = browser.inpage(page, "hasText", &[json!(value)]).await {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("\"{value}\" did not appear within {ms} ms"));
        }
        tokio::time::sleep(Duration::from_millis(100).min(deadline - Instant::now())).await;
    }
}

/// Runs one step; a short note for the answer, if any.
async fn run_step(browser: &mut Browser, page: &str, s: &Step) -> Result<Option<String>, String> {
    let element = || {
        s.element
            .clone()
            .ok_or_else(|| format!("{} needs ref", s.action))
    };
    match s.action {
        "goto" => {
            let url = target(&need(&s.url, "url")?);
            let refusal = browser.shared.sites.read().unwrap().check(&url).err();
            if let Some(refusal) = refusal {
                return Err(match refusal.host {
                    Some(host) => format!(
                        "{}. Ask the user whether to open {host}; only if they agree, call grant_site with \"{host}\" and retry",
                        refusal.reason
                    ),
                    None => refusal.reason,
                });
            }
            browser.goto(page, &url).await?;
        }
        "click" => click(browser, page, &element()?, s.double).await?,
        "fill" => {
            let r = element()?;
            let value = need(&s.value, "value")?;
            let ready = until_ready(
                browser,
                page,
                "fill",
                &[json!(REF_ATTR), json!(r), json!(value)],
                &r,
            )
            .await?;
            if ready.get("insert").is_some() {
                if value.is_empty() {
                    press(browser, page, "Delete").await?;
                } else {
                    browser
                        .call(page, "Input.insertText", json!({ "text": value }))
                        .await?;
                }
            }
        }
        "type" => {
            let value = need(&s.value, "value")?;
            if let Some(r) = &s.element {
                focus(browser, page, r).await?;
            }
            type_text(browser, page, &value).await?;
        }
        "press" => {
            let key = need(&s.value, "value (a key)")?;
            if let Some(r) = &s.element {
                focus(browser, page, r).await?;
            }
            press(browser, page, &key).await?;
        }
        "select" => {
            let r = element()?;
            let value = need(&s.value, "value")?;
            let answer = browser
                .inpage(page, "select", &[json!(REF_ATTR), json!(r), json!(value)])
                .await?;
            refused(&answer, &r)?;
            if answer.get("missing").is_some() {
                return Err(format!("no option \"{value}\""));
            }
        }
        "check" | "uncheck" => set_checked(browser, page, &element()?, s.action == "check").await?,
        "hover" => {
            let r = element()?;
            let (x, y) = point(browser, page, &r, "hover", true).await?;
            mouse(browser, page, "mouseMoved", x, y, 0).await?;
        }
        "upload" => upload(browser, page, &element()?, &need(&s.files, "files")?).await?,
        "scroll" => {
            if let Some(r) = &s.element {
                let answer = browser
                    .inpage(page, "scrollTo", &[json!(REF_ATTR), json!(r)])
                    .await?;
                refused(&answer, r)?;
                return Ok(None);
            }
            let where_ = s.value.clone().unwrap_or_else(|| "down".into());
            if !["up", "down", "top", "bottom"].contains(&where_.as_str()) {
                return Err("value must be up, down, top or bottom".into());
            }
            browser.inpage(page, "scrollPage", &[json!(where_)]).await?;
        }
        "wait" => match &s.value {
            Some(value) => {
                wait_for_text(
                    browser,
                    page,
                    value,
                    s.ms.unwrap_or(TIMEOUT.as_millis() as u64),
                )
                .await?
            }
            None => tokio::time::sleep(Duration::from_millis(need(&s.ms, "value or ms")?)).await,
        },
        "back" => {
            if !browser.history(page, -1).await? {
                return Ok(Some("no earlier page".into()));
            }
        }
        "forward" => {
            if !browser.history(page, 1).await? {
                return Ok(Some("no later page".into()));
            }
        }
        "reload" => browser.reload(page).await?,
        "tab" => browser.switch_to(need(&s.index, "index")?)?,
        "close_tab" => browser.close_tab(page).await?,
        "dialog" => browser.answer_next_dialog(s.accept.unwrap_or(true), s.value.clone()),
        "show" | "hide" => {
            browser.set_headed(s.action == "show").await?;
            if s.action == "show" {
                return Ok(Some(
                    "the browser window is open; the user can sign in or look there, then tell you when done".into(),
                ));
            }
        }
        "mock" => {
            let pattern = pattern(&s.url, s.action)?;
            browser
                .add_rule(
                    page,
                    Rule::Mock {
                        pattern,
                        status: s.status.unwrap_or(200),
                        headers: s.headers.clone(),
                        body: s.body.clone().unwrap_or_default(),
                    },
                )
                .await?;
        }
        "block" => {
            let pattern = pattern(&s.url, s.action)?;
            browser.add_rule(page, Rule::Block { pattern }).await?;
        }
        "offline" => {
            let offline = s.on.unwrap_or(true);
            browser
                .set_conditions(page, |c| c.offline = offline)
                .await?;
            return Ok(Some(if offline { "on" } else { "off" }.into()));
        }
        "throttle" => {
            if s.ms.is_none() && s.kbps.is_none() {
                return Err("throttle needs ms and/or kbps".into());
            }
            let (latency, kbps) = (s.ms.unwrap_or(0), s.kbps);
            browser
                .set_conditions(page, |c| {
                    c.latency_ms = latency;
                    c.kbps = kbps;
                })
                .await?;
        }
        "reset_network" => browser.reset_network(page).await?,
        _ => unreachable!("parse accepts only ACTIONS"),
    }
    Ok(None)
}

/// The URL pattern of a mock or block step.
fn pattern(url: &Option<String>, action: &str) -> Result<String, String> {
    match url.as_deref() {
        Some(url) if !url.is_empty() => Ok(url.to_string()),
        _ => Err(format!(
            "{action} needs url (text the request URL contains)"
        )),
    }
}

fn label(s: &Step) -> String {
    let short = |v: &str| js::slice_units(v, 40).to_string();
    let detail = if let Some(url) = &s.url {
        url.clone()
    } else if let Some(r) = &s.element {
        match &s.value {
            Some(v) => format!("{r} \"{}\"", short(v)),
            None => r.clone(),
        }
    } else if let Some(v) = &s.value {
        format!("\"{}\"", short(v))
    } else if let Some(index) = s.index {
        index.to_string()
    } else if s.action == "throttle" {
        let ms = s.ms.map(|ms| format!("{ms} ms"));
        let kbps = s.kbps.map(|k| format!("{k} kbps"));
        [ms, kbps]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ")
    } else if let Some(ms) = s.ms {
        ms.to_string()
    } else {
        String::new()
    };
    if detail.is_empty() {
        s.action.to_string()
    } else {
        format!("{} {detail}", s.action)
    }
}

pub async fn run(browser: &mut Browser, steps: Vec<Step>) -> ToolResult {
    let start = browser.seq();
    let mut page = match browser.page().await {
        Ok(page) => page,
        Err(e) => return failure(error_text(&e)),
    };
    let allowed = |browser: &Browser, page: &str| {
        browser
            .shared
            .sites
            .read()
            .unwrap()
            .allows(&browser.url(page))
    };
    // A first step that opens a page makes the "before" of the diff useless: that page is printed.
    let opens_page = steps.first().is_some_and(|s| s.action == "goto");
    let before = if !opens_page && allowed(browser, &page) {
        snapshot(browser, &page, None)
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let start_url = browser.url(&page);
    let start_page = page.clone();
    let mut results = Vec::new();
    let mut first_failed = false;
    for (i, s) in steps.iter().enumerate() {
        match run_step(browser, &page, s).await {
            Ok(note) => results.push(format!(
                "✓ {}{}",
                label(s),
                note.map(|n| format!(": {n}")).unwrap_or_default()
            )),
            Err(error) => {
                first_failed |= i == 0;
                results.push(format!("✗ {}: {}", label(s), error_text(&error)));
                if i < steps.len() - 1 {
                    results.push(format!("({} later steps not run)", steps.len() - 1 - i));
                }
                break;
            }
        }
        page = match browser.page().await {
            Ok(page) => page,
            Err(e) => return failure(error_text(&e)),
        };
        browser.settle(&page, TIMEOUT).await;
    }
    page = match browser.page().await {
        Ok(page) => page,
        Err(e) => return failure(error_text(&e)),
    };
    browser.settle(&page, TIMEOUT).await;

    let mut out = vec![header(browser, &page).await];
    out.extend(results);
    let events = browser.events_since(start);
    let problems = browser.problems_since(start);
    // Events and problems quote the page (console text, dialogs, URLs): the marker comes first.
    let mut marked = false;
    if !events.is_empty() || !problems.is_empty() {
        out.push(UNTRUSTED.into());
        marked = true;
    }
    out.extend(events.into_iter().map(|e| format!("! {e}")));
    if !problems.is_empty() {
        out.push(format!("problems ({}):", problems.len()));
        out.extend(problems.iter().take(20).map(|p| format!("- {p}")));
        if problems.len() > 20 {
            out.push(format!("- … {} more: read_logs", problems.len() - 20));
        }
    }
    if !allowed(browser, &page) {
        return text(out.join("\n"));
    }
    let Ok(Some(after)) = snapshot(browser, &page, None).await else {
        out.push("(the page could not be read; call read_page)".into());
        return text(out.join("\n"));
    };
    if !marked {
        out.push(UNTRUSTED.into());
    }
    // Without a "before", a first goto that failed left the page as it was.
    if opens_page && first_failed {
        out.push("no visible change".into());
        return text(out.join("\n"));
    }
    if opens_page || page != start_page || browser.url(&page) != start_url {
        out.push("page:".into());
        out.push(paginate(&after, 0, NAV_CHARS, "read_page offset="));
        return text(out.join("\n"));
    }
    let (added, removed) = diff_lines(&before, &after);
    let changes: Vec<String> = removed
        .iter()
        .map(|l| format!("- {l}"))
        .chain(added.iter().map(|l| format!("+ {l}")))
        .collect();
    let size: usize = changes.iter().map(|l| js::units(l) + 1).sum();
    if changes.is_empty() {
        out.push("no visible change".into());
    } else if size > DIFF_CHARS {
        out.push(format!(
            "the page changed a lot ({} lines added, {} removed): call read_page",
            added.len(),
            removed.len()
        ));
    } else {
        out.push("changes:".into());
        out.extend(changes);
    }
    text(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_scheme_a_typed_address_lacks() {
        assert_eq!(target("localhost:4200/x"), "http://localhost:4200/x");
        assert_eq!(target("127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(target("10.0.0.5/app"), "http://10.0.0.5/app");
        assert_eq!(target("github.com/RedFoxxo"), "https://github.com/RedFoxxo");
        assert_eq!(target("https://a.test/"), "https://a.test/");
        assert_eq!(target("about:blank"), "about:blank");
        assert_eq!(target("[::1]:3000/x"), "http://[::1]:3000/x");
        assert_eq!(target("127.1:3000"), "http://127.1:3000");
        assert_eq!(target("app.localhost:3000"), "http://app.localhost:3000");
        assert_eq!(target("localhost@evil.com"), "https://localhost@evil.com");
    }

    #[test]
    fn uploads_come_from_one_folder_and_not_from_a_whole_drive_or_the_home_folder() {
        let root = std::env::temp_dir().join(format!("prowl-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("in")).unwrap();
        std::fs::write(root.join("in/a.txt"), "a").unwrap();
        std::fs::write(root.join("secret.txt"), "s").unwrap();
        let folder = std::fs::canonicalize(root.join("in")).unwrap();
        assert!(upload_path(&folder, "a.txt").is_ok());
        assert!(upload_path(&folder, &folder.join("a.txt").display().to_string()).is_ok());
        let outside = upload_path(&folder, "../secret.txt").unwrap_err();
        assert!(outside.contains("outside the upload folder"), "{outside}");
        let absolute = folder.parent().unwrap().join("secret.txt");
        assert!(upload_path(&folder, &absolute.display().to_string()).is_err());
        assert!(
            upload_path(&folder, "missing.txt")
                .unwrap_err()
                .starts_with("no file")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("secret.txt"), root.join("in/link.txt")).unwrap();
            assert!(
                upload_path(&folder, "link.txt")
                    .unwrap_err()
                    .contains("outside")
            );
        }
        let home = std::fs::canonicalize(&root).unwrap();
        let broad = resolve_upload_root(Some(&root), Some(&home)).unwrap_err();
        assert!(broad.contains("too broad"), "{broad}");
        assert!(resolve_upload_root(Some(Path::new("/")), None).is_err());
        assert_eq!(
            resolve_upload_root(Some(&folder), Some(&home)).unwrap(),
            folder
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
