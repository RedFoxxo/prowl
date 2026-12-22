//! One browser for the session, started on first use. Every page and iframe load goes
//! through `sites`: a site that is not allowed is never requested.
//!
//! The guard: the browser and every tab and iframe auto-attach new targets paused
//! (`waitForDebuggerOnStart`). Each new target gets `Fetch` interception of its document
//! requests before it runs, so its first request, every redirect hop and every later
//! navigation is checked before it leaves the browser.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

use crate::cdp::{self, Cdp, Event};
use crate::fetch;
use crate::js;
use crate::network::{self, Conditions, Rule};
use crate::process::{self, Process};
use crate::sites::{Refusal, Sites};

/// prowl's in-page code (`src/inpage.js`): one object expression.
pub const INPAGE: &str = include_str!("inpage.js");
/// Attribute holding an element's ref, so the same element keeps the same ref between reads.
pub const REF_ATTR: &str = "data-prowl-ref";

const VIEWPORT: (u32, u32) = (1280, 800);
const KEEP_PROBLEMS: usize = 200;
const KEEP_REQUESTS: usize = 500;
/// A request open this long no longer holds up settling.
const LONG_REQUEST: Duration = Duration::from_millis(1500);
/// How much of a request's payload is kept (read_logs shows no more).
pub const POST_DATA_CHARS: usize = 2000;
/// Request failures that are not the site's fault: our own block, or a load the page cancelled.
const QUIET_FAILURES: [&str; 3] = ["ERR_BLOCKED_BY_CLIENT", "ERR_ABORTED", "NS_BINDING_ABORTED"];
const NO_SCREEN: &str = "There is no screen to show the browser on (no DISPLAY or WAYLAND_DISPLAY, e.g. over SSH), so it runs hidden.";
const SHARED_PROFILE: &str = "Another prowl session is using the browser profile, so this one runs in a fresh profile without its logins.";
/// What a navigation may take before the step fails.
const NAVIGATION: Duration = Duration::from_secs(30);

/// Chrome's switches, as Playwright starts Chromium: no first-run screens, no background
/// traffic, no throttling of hidden tabs, popups allowed (they are guarded). Chrome's
/// sandbox stays on unless it cannot run (see `Browser::sandbox_off`).
const SWITCHES: &[&str] = &[
    "--disable-field-trial-config",
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-back-forward-cache",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-component-extensions-with-background-pages",
    "--disable-component-update",
    "--no-default-browser-check",
    "--disable-default-apps",
    "--disable-dev-shm-usage",
    "--disable-extensions",
    "--enable-features=CDPScreenshotNewSurface",
    "--allow-pre-commit-input",
    "--disable-hang-monitor",
    "--disable-ipc-flooding-protection",
    "--disable-popup-blocking",
    "--disable-prompt-on-repost",
    "--disable-renderer-backgrounding",
    "--force-color-profile=srgb",
    "--metrics-recording-only",
    "--no-first-run",
    "--password-store=basic",
    "--use-mock-keychain",
    "--no-service-autorun",
    "--export-tagged-pdf",
    "--disable-search-engine-choice-screen",
    "--unsafely-disable-devtools-self-xss-warnings",
    "--disable-infobars",
    "--disable-sync",
    "--enable-unsafe-swiftshader",
];
const DISABLED_FEATURES: &[&str] = &[
    "AvoidUnnecessaryBeforeUnloadCheckSync",
    "DestroyProfileOnBrowserClose",
    "DialMediaRouteProvider",
    "GlobalMediaControls",
    "HttpsUpgrades",
    "LensOverlay",
    "MediaRouter",
    "PaintHolding",
    "ThirdPartyStoragePartitioning",
    "BlockOriginHeaderModificationOnRedirect",
    "AvoidCorsURLLoaderRestartOnRedirect",
    "Translate",
    "AutoDeElevate",
    "OptimizationHints",
    "NetworkTimeServiceQuerying",
    "AimEnabled",
];

/// The first line of an error, as answers show it.
pub fn error_text(error: &str) -> String {
    error.lines().next().unwrap_or("").to_string()
}

#[cfg(unix)]
fn running_as_root() -> bool {
    // SAFETY: geteuid has no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}

/// Whether Chrome's start failed because its sandbox could not be set up.
fn sandbox_failure(error: &str) -> bool {
    error.to_lowercase().contains("sandbox")
}

/// Linux needs an X or Wayland display for a window; macOS and Windows always have one.
fn has_screen() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    !cfg!(target_os = "linux") || set("DISPLAY") || set("WAYLAND_DISPLAY")
}

/// Something the user would want to hear about: a console error, a failed request, a blocked page.
#[derive(Clone)]
pub struct Note {
    pub seq: u64,
    pub text: String,
}

#[derive(Clone)]
pub struct NetEntry {
    pub id: u64,
    pub seq: u64,
    pub method: String,
    pub url: String,
    pub kind: String,
    pub started: Instant,
    pub status: Option<u16>,
    pub failure: Option<String>,
    pub ms: Option<u128>,
    pub content_type: Option<String>,
    pub post_data: Option<String>,
    pub has_post_data: bool,
    pub responded: bool,
    /// Where to ask for the request's payload and the response body.
    pub session: String,
    pub request_id: String,
}

impl NetEntry {
    /// Document, fetch and XHR requests count for settling, until they answer or have been
    /// open so long that they are a stream or a long poll, not a page still loading. `slowed`
    /// is the latency `throttle` adds on purpose: such a request is not a stream.
    fn pending(&self, slowed: Duration) -> bool {
        matches!(self.kind.as_str(), "document" | "fetch" | "xhr")
            && self.ms.is_none()
            && !self.responded
            && self.started.elapsed() < LONG_REQUEST + slowed
    }
}

impl Tab {
    /// Requests that settling waits for.
    fn pending(&self) -> usize {
        // The emulated latency applies on the way out and on the way back.
        let slowed = Duration::from_millis(self.conditions.latency_ms.saturating_mul(2));
        self.net.iter().filter(|e| e.pending(slowed)).count()
    }
}

pub struct Tab {
    pub target: String,
    pub session: String,
    pub url: String,
    pub problems: VecDeque<Note>,
    pub net: VecDeque<NetEntry>,
    /// `seq` when the main frame last navigated.
    pub navigated: u64,
    /// The main frame's document, and the last document that reached DOMContentLoaded.
    loader: String,
    ready_loader: String,
    /// Counts loads and same-document navigations, to wait for the next one.
    loads: u64,
    /// Counts downloads this tab started: a navigation that became one ends there.
    downloads: u64,
    /// The tab has shown a real page, not only about:blank or an error page.
    shown: bool,
    /// Its guard is on (interception, events, the mutation watch).
    guarded: bool,
    /// What `act_page` set up for this tab's network; gone with the tab.
    rules: Vec<Rule>,
    conditions: Conditions,
}

/// Everything the browser's events change, read by the tools.
#[derive(Default)]
pub struct State {
    seq: u64,
    net_id: u64,
    events: VecDeque<Note>,
    pub tabs: Vec<Tab>,
    current: Option<String>,
    dialog: Option<(bool, Option<String>)>,
    /// Sessions of iframes in their own process → the tab target they belong to.
    frames: HashMap<String, String>,
    /// New tabs being set up and downloads being saved, for settling.
    busy: usize,
    /// Running downloads: guid → (file name, url, tab target).
    downloads: HashMap<String, (String, String, Option<String>)>,
    /// New tabs are announced, except those prowl opens itself.
    quiet_tabs: bool,
    /// Tabs closed because their guard could not be turned on.
    unguarded: Vec<String>,
}

impl State {
    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn event(&mut self, text: String) {
        let seq = self.next();
        self.events.push_back(Note { seq, text });
        if self.events.len() > KEEP_PROBLEMS {
            self.events.pop_front();
        }
    }

    pub fn tab(&self, target: &str) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.target == target)
    }

    fn tab_mut(&mut self, target: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.target == target)
    }

    /// The tab a session belongs to: its own page session or one of its iframes'.
    fn tab_of_session(&self, session: &str) -> Option<usize> {
        let target = self.frames.get(session);
        self.tabs
            .iter()
            .position(|t| t.session == session || Some(&t.target) == target)
    }

    fn problem(&mut self, index: usize, text: &str) {
        let seq = self.next();
        let problems = &mut self.tabs[index].problems;
        problems.push_back(Note {
            seq,
            text: js::cut(text, 500),
        });
        if problems.len() > KEEP_PROBLEMS {
            problems.pop_front();
        }
    }

    fn remove_tab(&mut self, target: &str) {
        self.tabs.retain(|t| t.target != target);
        self.frames.retain(|_, t| t != target);
        if self.current.as_deref() == Some(target) {
            self.current = self.tabs.last().map(|t| t.target.clone());
        }
    }
}

/// What lives as long as prowl: the allowed sites, the events, the tabs of the browser
/// that runs now.
pub struct Shared {
    pub sites: RwLock<Sites>,
    state: Mutex<State>,
    changed: Notify,
    /// Tests: make the interception setup of new targets fail.
    #[cfg(test)]
    break_guard: std::sync::atomic::AtomicBool,
}

impl Shared {
    pub fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while the state was held must not make every later call panic too.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Cookies and local storage carried when an in-memory browser restarts (show/hide).
struct Carry {
    cookies: Value,
    /// Origin → its local storage items.
    storage: HashMap<String, Value>,
}

pub struct Options {
    /// Profile folder kept between sessions; None runs in memory.
    pub profile_dir: Option<PathBuf>,
    /// Where downloads are saved; None refuses them.
    pub downloads_dir: Option<PathBuf>,
    /// The only folder uploads may come from; None means the working directory.
    pub upload_dir: Option<PathBuf>,
    /// Start with the window shown.
    pub headed: bool,
    /// Extra Chrome switches (tests map test hosts to 127.0.0.1).
    pub args: Vec<String>,
    /// Whether a window can be shown; None looks at the environment.
    pub screen: Option<bool>,
}

/// A running browser.
struct Live {
    cdp: Cdp,
    process: Process,
    events: JoinHandle<()>,
    /// The profile lock this process holds, released on close.
    lock: Option<process::ProfileLock>,
    /// Folders removed on close: an in-memory profile, the downloads being received.
    temporary: Vec<PathBuf>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.events.abort();
        self.process.kill();
        for dir in &self.temporary {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub struct Browser {
    pub shared: Arc<Shared>,
    options: Options,
    headed: bool,
    live: Option<Live>,
    carry: Option<Carry>,
    /// Chrome runs without its sandbox: as root it cannot start with it, and where the
    /// system forbids it (containers, locked-down user namespaces) a start that failed
    /// on it is repeated without.
    sandbox_off: bool,
    /// Said in every answer header, e.g. when the profile was in use.
    pub notice: Option<String>,
}

/// Distinct names for temporary folders of this process.
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

fn temporary_dir(kind: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!(
        "prowl-{kind}-{}-{}",
        std::process::id(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    Ok(dir)
}

impl Browser {
    pub fn new(sites: Sites, options: Options) -> Browser {
        Browser {
            shared: Arc::new(Shared {
                sites: RwLock::new(sites),
                state: Mutex::new(State::default()),
                changed: Notify::new(),
                #[cfg(test)]
                break_guard: std::sync::atomic::AtomicBool::new(false),
            }),
            headed: options.headed,
            options,
            live: None,
            carry: None,
            sandbox_off: running_as_root(),
            notice: None,
        }
    }

    fn has_screen(&self) -> bool {
        self.options.screen.unwrap_or_else(has_screen)
    }

    pub fn started(&self) -> bool {
        self.live.is_some()
    }

    #[cfg(test)]
    pub fn headed(&self) -> bool {
        self.headed
    }

    /// Tests: from now on the guard of every new tab and frame fails to start.
    #[cfg(test)]
    pub fn break_guard(&self) {
        self.shared.break_guard.store(true, Ordering::Relaxed);
    }

    /// The folder uploads may come from, when it was set.
    pub fn upload_dir(&self) -> Option<&Path> {
        self.options.upload_dir.as_deref()
    }

    pub fn seq(&self) -> u64 {
        self.shared.state().seq
    }

    fn cdp(&self) -> Result<&Cdp, String> {
        self.live
            .as_ref()
            .map(|l| &l.cdp)
            .ok_or_else(|| cdp::CLOSED.to_string())
    }

    /// Blocked pages, new tabs, dialogs and downloads after `since`.
    pub fn events_since(&self, since: u64) -> Vec<String> {
        let state = self.shared.state();
        state
            .events
            .iter()
            .filter(|e| e.seq > since)
            .map(|e| e.text.clone())
            .collect()
    }

    /// Console errors, page errors and failed requests of every tab after `since`.
    pub fn problems_since(&self, since: u64) -> Vec<String> {
        let state = self.shared.state();
        let mut found: Vec<&Note> = state
            .tabs
            .iter()
            .flat_map(|t| t.problems.iter())
            .filter(|p| p.seq > since)
            .collect();
        found.sort_by_key(|p| p.seq);
        found.into_iter().map(|p| p.text.clone()).collect()
    }

    /// The tabs in order: target and URL.
    pub fn tabs(&self) -> Vec<(String, String)> {
        let state = self.shared.state();
        state
            .tabs
            .iter()
            .map(|t| (t.target.clone(), t.url.clone()))
            .collect()
    }

    pub fn url(&self, target: &str) -> String {
        self.shared
            .state()
            .tab(target)
            .map(|t| t.url.clone())
            .unwrap_or_default()
    }

    pub fn is_open(&self, target: &str) -> bool {
        self.live.as_ref().is_some_and(|l| l.cdp.is_open())
            && self.shared.state().tab(target).is_some()
    }

    fn session(&self, target: &str) -> Result<String, String> {
        self.shared
            .state()
            .tab(target)
            .map(|t| t.session.clone())
            .ok_or_else(|| "the tab is closed".to_string())
    }

    /// Sends a command to a tab.
    pub async fn call(&self, target: &str, method: &str, params: Value) -> Result<Value, String> {
        let session = self.session(target)?;
        self.cdp()?.send(Some(&session), method, params).await
    }

    /// Sends a command to the session a request was seen on.
    pub async fn call_session(
        &self,
        session: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.cdp()?.send(Some(session), method, params).await
    }

    /// Runs `expression` in the tab's page and returns its result as a remote object
    /// (`type`, `value` …); a thrown error is `Err` with its message.
    pub async fn evaluate_raw(&self, target: &str, expression: &str) -> Result<Value, String> {
        let mut answer = self
            .call(
                target,
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        if let Some(details) = answer.get("exceptionDetails") {
            return Err(exception_text(details));
        }
        Ok(answer
            .get_mut("result")
            .map(Value::take)
            .unwrap_or(Value::Null))
    }

    /// The value `expression` evaluates to in the page.
    pub async fn evaluate(&self, target: &str, expression: &str) -> Result<Value, String> {
        let result = self.evaluate_raw(target, expression).await?;
        Ok(
            match result.get("unserializableValue").and_then(Value::as_str) {
                Some("Infinity") => json!(f64::MAX),
                Some(_) => Value::Null,
                None => result.get("value").cloned().unwrap_or(Value::Null),
            },
        )
    }

    /// Calls a function of `src/inpage.js` with JSON arguments.
    pub async fn inpage(
        &self,
        target: &str,
        function: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        let args: Vec<String> = args.iter().map(Value::to_string).collect();
        self.evaluate(
            target,
            &format!("({INPAGE}).{function}({})", args.join(", ")),
        )
        .await
    }

    pub async fn title(&self, target: &str) -> String {
        match self.evaluate(target, "document.title").await {
            Ok(Value::String(title)) => title,
            _ => String::new(),
        }
    }

    /// The current tab, starting the browser or opening a tab when needed; its guard is on.
    pub async fn page(&mut self) -> Result<String, String> {
        self.ensure().await?;
        let current = {
            let mut state = self.shared.state();
            let current = state.current.clone().filter(|c| state.tab(c).is_some());
            let current = current.or_else(|| state.tabs.last().map(|t| t.target.clone()));
            state.current = current.clone();
            current
        };
        let target = match current {
            Some(target) => target,
            None => self.new_tab().await?,
        };
        self.guarded(&target).await?;
        Ok(target)
    }

    /// Opens an empty tab that is not announced; its target once it is attached.
    async fn new_tab(&self) -> Result<String, String> {
        self.shared.state().quiet_tabs = true;
        let created = self
            .cdp()?
            .send(None, "Target.createTarget", json!({ "url": "about:blank" }))
            .await;
        let target = created.and_then(|c| {
            c.get("targetId")
                .and_then(Value::as_str)
                .map(String::from)
                .ok_or_else(|| "the browser opened no tab".to_string())
        });
        let target = match target {
            Ok(target) => target,
            Err(e) => {
                self.shared.state().quiet_tabs = false;
                return Err(e);
            }
        };
        let attached = self
            .wait(Duration::from_secs(10), |state| {
                state.tab(&target).map(|_| ())
            })
            .await;
        let mut state = self.shared.state();
        state.quiet_tabs = false;
        attached.ok_or_else(|| "the new tab did not open".to_string())?;
        state.current = Some(target.clone());
        Ok(target)
    }

    /// Waits until the tab's guard is on (or it closed). A tab whose guard did not come on
    /// is never used: that would be a tab the consent rule does not cover.
    async fn guarded(&self, target: &str) -> Result<(), String> {
        let found = self
            .wait(Duration::from_secs(10), |state| {
                if state.unguarded.iter().any(|t| t == target) {
                    return Some(false);
                }
                match state.tab(target) {
                    Some(tab) if !tab.guarded => None,
                    _ => Some(true),
                }
            })
            .await;
        match found {
            Some(true) => Ok(()),
            _ => Err("the tab could not be set up to check the sites it opens, so prowl did not use it; try again".into()),
        }
    }

    /// Waits until `check` finds something, the browser closed, or `timeout` passed.
    pub async fn wait<T>(
        &self,
        timeout: Duration,
        mut check: impl FnMut(&State) -> Option<T>,
    ) -> Option<T> {
        let deadline = tokio::time::Instant::now() + timeout;
        let open = || self.live.as_ref().is_some_and(|l| l.cdp.is_open());
        loop {
            let notified = self.shared.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(found) = check(&self.shared.state()) {
                return Some(found);
            }
            if !open() {
                return None;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }

    /// Adds a mock or block rule to a tab's network.
    pub async fn add_rule(&self, target: &str, rule: Rule) -> Result<(), String> {
        self.change_tab(target, |tab| tab.rules.push(rule))?;
        self.reinterpret(target).await
    }

    /// Changes a tab's connection (offline, latency, bandwidth).
    pub async fn set_conditions(
        &self,
        target: &str,
        change: impl FnOnce(&mut Conditions),
    ) -> Result<(), String> {
        self.change_tab(target, |tab| change(&mut tab.conditions))?;
        self.emulate(target).await
    }

    /// Undoes every rule and condition of a tab's network.
    pub async fn reset_network(&self, target: &str) -> Result<(), String> {
        self.change_tab(target, |tab| {
            tab.rules.clear();
            tab.conditions = Conditions::default();
        })?;
        self.reinterpret(target).await?;
        self.emulate(target).await
    }

    fn change_tab(&self, target: &str, change: impl FnOnce(&mut Tab)) -> Result<(), String> {
        let mut state = self.shared.state();
        let tab = state.tab_mut(target).ok_or("the tab is closed")?;
        change(tab);
        Ok(())
    }

    async fn emulate(&self, target: &str) -> Result<(), String> {
        let params = self
            .shared
            .state()
            .tab(target)
            .map(|t| t.conditions.params())
            .ok_or("the tab is closed")?;
        self.call(target, "Network.emulateNetworkConditions", params)
            .await
            .map(|_| ())
    }

    /// Tells the tab and its out-of-process frames which requests to pause. A tab that cannot
    /// be told is closed: it would run with a different interception than prowl thinks.
    async fn reinterpret(&self, target: &str) -> Result<(), String> {
        let patterns = interception(&self.shared, Some(target));
        let sessions: Vec<String> = {
            let state = self.shared.state();
            let tab = state.tab(target).ok_or("the tab is closed")?;
            std::iter::once(tab.session.clone())
                .chain(
                    state
                        .frames
                        .iter()
                        .filter(|(_, owner)| owner.as_str() == target)
                        .map(|(session, _)| session.clone()),
                )
                .collect()
        };
        for session in sessions {
            let sent = self
                .call_session(&session, "Fetch.enable", patterns.clone())
                .await;
            if let Err(why) = sent {
                let _ = self.close_tab(target).await;
                return Err(format!(
                    "the network rules could not be applied ({}), so the tab was closed",
                    error_text(&why)
                ));
            }
        }
        Ok(())
    }

    /// Closes a tab and waits until it is gone.
    pub async fn close_tab(&self, target: &str) -> Result<(), String> {
        self.cdp()?
            .send(None, "Target.closeTarget", json!({ "targetId": target }))
            .await?;
        self.wait(Duration::from_secs(5), |state| match state.tab(target) {
            Some(_) => None,
            None => Some(()),
        })
        .await;
        Ok(())
    }

    pub fn switch_to(&self, index: usize) -> Result<(), String> {
        let mut state = self.shared.state();
        let Some(target) = state.tabs.get(index).map(|t| t.target.clone()) else {
            return Err(format!(
                "no tab {index}; tabs are 0–{}",
                state.tabs.len() as i64 - 1
            ));
        };
        state.current = Some(target);
        Ok(())
    }

    /// How the next JavaScript dialog (confirm, prompt, beforeunload) is answered.
    pub fn answer_next_dialog(&self, accept: bool, text: Option<String>) {
        self.shared.state().dialog = Some((accept, text));
    }

    /// Opens a URL in the tab and waits until its document is loaded (DOMContentLoaded).
    pub async fn goto(&self, target: &str, url: &str) -> Result<(), String> {
        let downloads = self.shared.state().tab(target).map_or(0, |t| t.downloads);
        let answer = self
            .call(target, "Page.navigate", json!({ "url": url }))
            .await?;
        if let Some(error) = answer
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
        {
            return Err(format!("{error} at {url}"));
        }
        let Some(loader) = answer.get("loaderId").and_then(Value::as_str) else {
            return Ok(());
        };
        let loaded = self
            .wait(NAVIGATION, |state| match state.tab(target) {
                None => Some(()),
                Some(tab) if tab.ready_loader == loader || tab.downloads > downloads => Some(()),
                Some(_) => None,
            })
            .await;
        loaded.ok_or_else(|| format!("Timeout {}ms exceeded", NAVIGATION.as_millis()))
    }

    /// Goes back (-1) or forward (1) in the tab's history; false when there is no such page.
    pub async fn history(&self, target: &str, delta: i64) -> Result<bool, String> {
        let history = self
            .call(target, "Page.getNavigationHistory", json!({}))
            .await?;
        let index = history
            .get("currentIndex")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            + delta;
        let entry = usize::try_from(index)
            .ok()
            .and_then(|i| history.get("entries")?.as_array()?.get(i))
            .and_then(|e| e.get("id"))
            .cloned();
        let Some(entry) = entry else {
            return Ok(false);
        };
        self.load(
            target,
            "Page.navigateToHistoryEntry",
            json!({ "entryId": entry }),
        )
        .await?;
        Ok(true)
    }

    pub async fn reload(&self, target: &str) -> Result<(), String> {
        self.load(target, "Page.reload", json!({})).await
    }

    /// Sends a command that loads a page and waits for the load (or a same-document change).
    async fn load(&self, target: &str, method: &str, params: Value) -> Result<(), String> {
        let (loads, downloads) = self
            .shared
            .state()
            .tab(target)
            .map_or((0, 0), |t| (t.loads, t.downloads));
        self.call(target, method, params).await?;
        let loaded = self
            .wait(NAVIGATION, |state| match state.tab(target) {
                None => Some(()),
                Some(tab) if tab.loads > loads || tab.downloads > downloads => Some(()),
                Some(_) => None,
            })
            .await;
        loaded.ok_or_else(|| format!("Timeout {}ms exceeded", NAVIGATION.as_millis()))
    }

    /// Waits until the page stops loading and changing, new tabs are set up and downloads
    /// saved (at most `max`).
    pub async fn settle(&self, target: &str, max: Duration) {
        let end = tokio::time::Instant::now() + max;
        let left = || end.saturating_duration_since(tokio::time::Instant::now());
        let idle = |state: &State| (state.busy == 0).then_some(());
        self.wait(left(), idle).await;
        // An error page (a blocked or failed load) has nothing left to wait for.
        let url = self.url(target);
        if self.is_open(target) && !url.starts_with("chrome-error:") {
            self.wait(left(), |state| match state.tab(target) {
                Some(tab) if tab.ready_loader != tab.loader => None,
                _ => Some(()),
            })
            .await;
            while !left().is_zero() && self.is_open(target) {
                let inflight = self.shared.state().tab(target).map_or(0, Tab::pending);
                let quiet = self
                    .inpage(target, "quiet", &[])
                    .await
                    .ok()
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                if inflight == 0 && (quiet < 0.0 || quiet >= 250.0) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100).min(left())).await;
            }
        }
        // A click that opens a tab announces it only while the page settles.
        self.wait(left(), idle).await;
    }

    /// Shows or hides the browser window by restarting it, keeping the open tabs and the
    /// logins. Without a screen (e.g. over SSH) it stays hidden and says so.
    pub async fn set_headed(&mut self, headed: bool) -> Result<(), String> {
        if headed == self.headed && self.started() {
            return Ok(());
        }
        if headed && !self.has_screen() {
            return Err(NO_SCREEN.into());
        }
        self.restart(headed).await
    }

    /// Restarts the browser, hidden or shown, and opens its tabs again.
    pub async fn restart(&mut self, headed: bool) -> Result<(), String> {
        let (urls, current) = {
            let state = self.shared.state();
            let sites = self.shared.sites.read().unwrap();
            let current = state
                .current
                .as_ref()
                .and_then(|c| state.tabs.iter().position(|t| &t.target == c))
                .unwrap_or(0);
            let urls: Vec<String> = state
                .tabs
                .iter()
                .map(|t| t.url.clone())
                .filter(|u| u != "about:blank" && sites.allows(u))
                .collect();
            (urls, current)
        };
        self.carry = match self.live.as_ref() {
            Some(live) if live.lock.is_none() => Some(self.collect_carry().await),
            _ => None,
        };
        self.close().await;
        self.headed = headed;
        let mut failure = None;
        if let Err(error) = self.ensure().await {
            if !headed {
                return Err(error);
            }
            // The display is there but Chrome could not open a window on it: go on hidden.
            failure = Some(format!(
                "The browser window could not be opened ({}); it keeps running hidden.",
                error_text(&error)
            ));
            self.headed = false;
            self.ensure().await?;
        }
        let storage = self.carry.take().map(|c| c.storage).unwrap_or_default();
        for (i, url) in urls.iter().enumerate() {
            let first = self.shared.state().tabs.first().map(|t| t.target.clone());
            let target = match first {
                Some(first) if i == 0 => first,
                _ => self.new_tab().await?,
            };
            self.guarded(&target).await?;
            let restore = self.restore_storage(&target, url, &storage).await;
            let _ = self.goto(&target, url).await;
            if let Some(identifier) = restore {
                let _ = self
                    .call(
                        &target,
                        "Page.removeScriptToEvaluateOnNewDocument",
                        json!({ "identifier": identifier }),
                    )
                    .await;
            }
        }
        {
            let mut state = self.shared.state();
            if let Some(target) = state.tabs.get(current).map(|t| t.target.clone()) {
                state.current = Some(target);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Cookies and the local storage of the open tabs' origins.
    async fn collect_carry(&self) -> Carry {
        let cookies = match self.cdp() {
            Ok(cdp) => cdp
                .send(None, "Storage.getCookies", json!({}))
                .await
                .ok()
                .and_then(|c| c.get("cookies").cloned())
                .unwrap_or(Value::Null),
            Err(_) => Value::Null,
        };
        let mut storage = HashMap::new();
        for (target, _) in self.tabs() {
            if let Ok(found) = self.inpage(&target, "storage", &[]).await
                && let Some(origin) = found.get("origin").and_then(Value::as_str)
                && found
                    .get("items")
                    .and_then(Value::as_array)
                    .is_some_and(|i| !i.is_empty())
            {
                storage.insert(origin.to_string(), found["items"].clone());
            }
        }
        Carry { cookies, storage }
    }

    /// Before a restored tab loads `url`: puts its origin's local storage back as the page
    /// starts. The script's identifier, to remove it after that load.
    async fn restore_storage(
        &self,
        target: &str,
        url: &str,
        storage: &HashMap<String, Value>,
    ) -> Option<String> {
        let origin = url::Url::parse(url).ok()?.origin().ascii_serialization();
        let items = storage.get(&origin)?;
        let source = format!(
            "(() => {{ if (location.origin !== {}) return; try {{ for (const [k, v] of {items}) localStorage.setItem(k, v) }} catch {{}} }})()",
            json!(origin)
        );
        self.call(
            target,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
        )
        .await
        .ok()?
        .get("identifier")
        .and_then(Value::as_str)
        .map(String::from)
    }

    /// Starts the browser unless it runs; a browser that closed is started again.
    async fn ensure(&mut self) -> Result<(), String> {
        if let Some(live) = &self.live {
            if live.cdp.is_open() {
                return Ok(());
            }
            self.close().await;
        }
        let downloaded = fetch::installed().is_none();
        let program = fetch::chrome().await?;
        let mut started = self.launch(&program).await;
        if let Err(error) = &started
            && !self.sandbox_off
            && sandbox_failure(error)
        {
            self.sandbox_off = true;
            self.notice = Some(
                "Chrome's sandbox cannot start on this system, so the browser runs without it."
                    .into(),
            );
            started = self.launch(&program).await;
        }
        started?;
        if downloaded {
            self.shared.state().event(
                "Chrome for Testing was downloaded for prowl (first use on this machine)".into(),
            );
        }
        Ok(())
    }

    async fn launch(&mut self, program: &Path) -> Result<(), String> {
        if self.headed && !self.has_screen() {
            self.headed = false;
            self.notice = Some(NO_SCREEN.into());
        }
        let Some(profile) = self.options.profile_dir.clone() else {
            return self.start_in_memory(program).await;
        };
        // Chrome does not always refuse a profile another browser has open; two at once can corrupt it.
        let Some(lock) = process::lock_profile(&profile)? else {
            self.notice = Some(SHARED_PROFILE.into());
            return self.start_in_memory(program).await;
        };
        match self.start(program, &profile, Some(lock), Vec::new()).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let held = [
                    "ProcessSingleton",
                    "SingletonLock",
                    "already in use",
                    "profile in use",
                ];
                if !held.iter().any(|h| error.contains(h)) {
                    return Err(error);
                }
                self.notice = Some(SHARED_PROFILE.into());
                self.start_in_memory(program).await
            }
        }
    }

    async fn start_in_memory(&mut self, program: &Path) -> Result<(), String> {
        let profile = temporary_dir("profile")?;
        self.start(program, &profile.clone(), None, vec![profile])
            .await
    }

    async fn start(
        &mut self,
        program: &Path,
        profile: &Path,
        lock: Option<process::ProfileLock>,
        mut temporary: Vec<PathBuf>,
    ) -> Result<(), String> {
        let incoming = temporary_dir("downloads")?;
        temporary.push(incoming.clone());
        let args = self.args(profile);
        let (process, read, write) = match process::spawn(program, &args) {
            Ok(started) => started,
            Err(e) => {
                for dir in &temporary {
                    let _ = std::fs::remove_dir_all(dir);
                }
                return Err(e);
            }
        };
        let (cdp, events) = Cdp::start(read, write);
        let shared = self.shared.clone();
        let handler = cdp.clone();
        let downloads = self.options.downloads_dir.clone();
        let events = tokio::spawn(run_events(
            events,
            handler,
            shared,
            downloads,
            incoming.clone(),
        ));
        let mut live = Live {
            cdp: cdp.clone(),
            process,
            events,
            lock,
            temporary,
        };
        if let Err(error) = cdp.send(None, "Browser.getVersion", json!({})).await {
            // The pipe closes when Chrome exits; its stderr says why.
            tokio::time::sleep(Duration::from_millis(200)).await;
            live.process.kill();
            let why = live.process.stderr_tail();
            return Err(if why.trim().is_empty() {
                format!("the browser did not start ({error})")
            } else {
                format!("the browser did not start: {}", why.trim())
            });
        }
        {
            let mut state = self.shared.state();
            state.tabs.clear();
            state.frames.clear();
            state.current = None;
            state.busy = 0;
            state.downloads.clear();
            state.unguarded.clear();
        }
        let setup = [
            cdp.send(
                None,
                "Browser.setDownloadBehavior",
                json!({ "behavior": "allowAndName", "downloadPath": incoming, "eventsEnabled": true }),
            ),
            cdp.send(
                None,
                "Target.setAutoAttach",
                json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
            ),
            // For Target.targetCrashed: a second word of a crash, where the page's own
            // Inspector.targetCrashed does not arrive (seen on Windows).
            cdp.send(None, "Target.setDiscoverTargets", json!({ "discover": true })),
        ];
        for call in setup {
            call.await?;
        }
        if let Some(carry) = &self.carry
            && carry.cookies.as_array().is_some_and(|c| !c.is_empty())
        {
            let _ = cdp
                .send(
                    None,
                    "Storage.setCookies",
                    json!({ "cookies": carry.cookies }),
                )
                .await;
        }
        self.live = Some(live);
        // The tab Chrome starts with; auto-attach reports it.
        let first = self
            .wait(Duration::from_secs(5), |state| {
                state.tabs.first().map(|t| t.target.clone())
            })
            .await;
        if first.is_none() {
            self.new_tab().await?;
        }
        Ok(())
    }

    fn args(&self, profile: &Path) -> Vec<String> {
        let mut args: Vec<String> = SWITCHES.iter().map(|s| s.to_string()).collect();
        // Chrome reads only the last --disable-features: one list with ours and the caller's.
        let mut disabled: Vec<String> = DISABLED_FEATURES.iter().map(|s| s.to_string()).collect();
        for extra in &self.options.args {
            match extra.strip_prefix("--disable-features=") {
                Some(more) => disabled.extend(more.split(',').map(String::from)),
                None => args.push(extra.clone()),
            }
        }
        args.push(format!("--disable-features={}", disabled.join(",")));
        if self.sandbox_off {
            args.push("--no-sandbox".into());
        }
        if self.headed {
            let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
            // Chrome needs to be told to use Wayland when there is no X server.
            if cfg!(target_os = "linux") && !set("DISPLAY") && set("WAYLAND_DISPLAY") {
                args.push("--ozone-platform=wayland".into());
            }
        } else {
            args.extend([
                "--headless".into(),
                "--hide-scrollbars".into(),
                "--mute-audio".into(),
            ]);
        }
        args.push(format!("--user-data-dir={}", profile.display()));
        args.push("about:blank".into());
        args
    }

    /// Closes the browser; closing flushes the profile, so logins survive to the next session.
    pub async fn close(&mut self) {
        let Some(mut live) = self.live.take() else {
            return;
        };
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            live.cdp.send(None, "Browser.close", json!({})),
        )
        .await;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !live.process.exited() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        drop(live);
        let mut state = self.shared.state();
        state.tabs.clear();
        state.frames.clear();
        state.current = None;
        state.busy = 0;
        state.downloads.clear();
    }
}

/// The message of a thrown error, as `Error.message` (or the thrown value).
pub fn exception_text(details: &Value) -> String {
    let exception = details.get("exception");
    let description = exception
        .and_then(|e| e.get("description"))
        .and_then(Value::as_str);
    if let Some(description) = description {
        return description.lines().next().unwrap_or("").to_string();
    }
    if let Some(value) = exception.and_then(|e| e.get("value")) {
        return value
            .as_str()
            .map_or_else(|| value.to_string(), String::from);
    }
    details
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("the script failed")
        .to_string()
}

/// `Error.message` of a page error: the description's first line without "Name: ".
fn page_error(details: &Value) -> String {
    let exception = details.get("exception");
    let class = exception
        .and_then(|e| e.get("className"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let text = exception_text(details);
    match text.strip_prefix(class).and_then(|t| t.strip_prefix(": ")) {
        Some(message) if !class.is_empty() => message.to_string(),
        _ => text,
    }
}

/// How a console argument reads, as Playwright's `renderPreview`: values as they are, plain
/// objects and arrays from their preview, anything else by its description.
fn console_arg(arg: &Value) -> String {
    if arg.get("type").and_then(Value::as_str) == Some("undefined") {
        return "undefined".into();
    }
    if let Some(value) = arg.get("value") {
        return value
            .as_str()
            .map_or_else(|| value.to_string(), String::from);
    }
    if let Some(text) = arg.get("unserializableValue").and_then(Value::as_str) {
        return text.to_string();
    }
    let description = arg.get("description").and_then(Value::as_str).unwrap_or("");
    let properties = arg.pointer("/preview/properties").and_then(Value::as_array);
    let entry = |p: &Value| (text(p, "/name").to_string(), text(p, "/value").to_string());
    if let Some(properties) = properties {
        if description == "Object" {
            let tokens: Vec<String> = properties
                .iter()
                .map(entry)
                .map(|(n, v)| format!("{n}: {v}"))
                .collect();
            return format!("{{{}}}", tokens.join(", "));
        }
        if arg.get("subtype").and_then(Value::as_str) == Some("array") {
            let mut items: Vec<(i64, String)> = properties
                .iter()
                .map(entry)
                .filter_map(|(n, v)| n.parse::<i64>().ok().filter(|i| *i >= 0).map(|i| (i, v)))
                .collect();
            items.sort_by_key(|(i, _)| *i);
            let mut tokens = Vec::new();
            let mut last = -1;
            for (index, value) in items {
                match index - last - 1 {
                    0 => {}
                    1 => tokens.push("empty".to_string()),
                    n => tokens.push(format!("empty x {n}")),
                }
                tokens.push(value);
                last = index;
            }
            return format!("[{}]", tokens.join(", "));
        }
    }
    description.to_string()
}

fn blocked_text(url: &str, refusal: &Refusal, iframe: bool) -> String {
    let head = format!(
        "blocked {}{url}: {}",
        if iframe { "iframe " } else { "" },
        refusal.reason
    );
    match &refusal.host {
        Some(host) => {
            format!("{head}. Ask the user; only if they agree, call grant_site with \"{host}\"")
        }
        None => head,
    }
}

/// A URL on the page's own origin as its path; others in full. Capped for one line.
pub fn short_url(url: &str, base: &str) -> String {
    let mut shown = url.to_string();
    if let (Ok(u), Ok(b)) = (url::Url::parse(url), url::Url::parse(base))
        && u.origin() == b.origin()
        && u.origin().is_tuple()
    {
        shown = format!(
            "{}{}",
            u.path(),
            u.query().map(|q| format!("?{q}")).unwrap_or_default()
        );
    }
    js::cut(&shown, 150)
}

/// Reads the browser's events until it closes, keeping `shared` up to date.
async fn run_events(
    mut events: mpsc::UnboundedReceiver<Event>,
    cdp: Cdp,
    shared: Arc<Shared>,
    downloads: Option<PathBuf>,
    incoming: PathBuf,
) {
    let handler = Handler {
        cdp,
        shared: shared.clone(),
        downloads,
        incoming,
    };
    while let Some(event) = events.recv().await {
        // One odd event must not end the watching: the tabs would stop being tracked and guarded.
        let handled =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler.handle(event)));
        if handled.is_err() {
            eprintln!("prowl: an event of the browser could not be handled");
        }
        shared.changed.notify_waiters();
    }
    shared.changed.notify_waiters();
}

struct Handler {
    cdp: Cdp,
    shared: Arc<Shared>,
    downloads: Option<PathBuf>,
    incoming: PathBuf,
}

/// A string parameter of an event.
fn text<'a>(params: &'a Value, pointer: &str) -> &'a str {
    params
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or("")
}

impl Handler {
    /// Sends a command whose answer nobody needs.
    fn fire(&self, session: Option<&str>, method: &str, params: Value) {
        let sent = self.cdp.send(session, method, params);
        tokio::spawn(async move {
            let _ = sent.await;
        });
    }

    fn handle(&self, event: Event) {
        let session = event.session.as_deref();
        let p = &event.params;
        match event.method.as_str() {
            "Target.attachedToTarget" => self.attached(session, p),
            "Target.detachedFromTarget" => {
                let gone = text(p, "/sessionId");
                let mut state = self.shared.state();
                if let Some(target) = state
                    .tabs
                    .iter()
                    .find(|t| t.session == gone)
                    .map(|t| t.target.clone())
                {
                    state.remove_tab(&target);
                }
                state.frames.remove(gone);
            }
            "Fetch.requestPaused" => self.paused(session, p),
            "Inspector.targetCrashed" => self.crashed(session),
            "Target.targetCrashed" => {
                let target = text(p, "/targetId");
                let session = self.shared.state().tab(target).map(|t| t.session.clone());
                self.crashed(session.as_deref());
            }
            "Page.frameNavigated" => self.navigated(session, p),
            "Page.navigatedWithinDocument" => {
                let mut state = self.shared.state();
                if let Some(i) = session.and_then(|s| state.tab_of_session(s))
                    && state.tabs[i].target == text(p, "/frameId")
                {
                    state.tabs[i].url = text(p, "/url").to_string();
                    state.tabs[i].loads += 1;
                }
            }
            "Page.lifecycleEvent" if text(p, "/name") == "DOMContentLoaded" => {
                let mut state = self.shared.state();
                if let Some(i) = session.and_then(|s| state.tab_of_session(s))
                    && state.tabs[i].target == text(p, "/frameId")
                {
                    state.tabs[i].ready_loader = text(p, "/loaderId").to_string();
                    state.tabs[i].loads += 1;
                }
            }
            "Page.javascriptDialogOpening" => self.dialog(session, p),
            "Runtime.consoleAPICalled" => {
                let kind = text(p, "/type");
                if kind != "error" && kind != "warning" {
                    return;
                }
                let args: Vec<String> = p
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(console_arg).collect())
                    .unwrap_or_default();
                self.problem(session, &format!("console {kind}: {}", args.join(" ")));
            }
            "Log.entryAdded" => {
                let level = text(p, "/entry/level");
                let message = text(p, "/entry/text");
                // Chrome logs every failed request again as "Failed to load resource"; the request line already says it.
                if (level == "error" || level == "warning")
                    && !message.starts_with("Failed to load resource")
                {
                    self.problem(session, &format!("console {level}: {message}"));
                }
            }
            "Runtime.exceptionThrown" => {
                let message = page_error(p.get("exceptionDetails").unwrap_or(&Value::Null));
                self.problem(session, &format!("page error: {message}"));
            }
            "Network.requestWillBeSent" => self.request(session, p),
            "Network.responseReceived" => self.response(session, p),
            "Network.loadingFinished" => {
                self.finish(session, text(p, "/requestId"), None);
            }
            "Network.loadingFailed" => {
                let failure = text(p, "/errorText");
                let failure = if failure.is_empty() {
                    "failed"
                } else {
                    failure
                };
                self.finish(session, text(p, "/requestId"), Some(failure));
            }
            "Browser.downloadWillBegin" => self.download_begins(p),
            "Browser.downloadProgress" => self.download_progress(p),
            _ => {}
        }
    }

    /// A tab's page process died: close the tab instead of leaving calls to wait for it.
    fn crashed(&self, session: Option<&str>) {
        let mut state = self.shared.state();
        let Some(i) = session.and_then(|s| state.tabs.iter().position(|t| t.session == s)) else {
            return;
        };
        let target = state.tabs[i].target.clone();
        let url = state.tabs[i].url.clone();
        state.event(format!(
            "the page {url} crashed and its tab was closed; open it again with goto"
        ));
        state.remove_tab(&target);
        drop(state);
        self.fire(None, "Target.closeTarget", json!({ "targetId": target }));
    }

    fn problem(&self, session: Option<&str>, message: &str) {
        let mut state = self.shared.state();
        if let Some(i) = session.and_then(|s| state.tab_of_session(s)) {
            state.problem(i, message);
        }
    }

    /// A new target, paused until its guard is on.
    fn attached(&self, parent: Option<&str>, p: &Value) {
        let session = text(p, "/sessionId").to_string();
        let target = text(p, "/targetInfo/targetId").to_string();
        match text(p, "/targetInfo/type") {
            "page" if parent.is_none() => {
                let mut state = self.shared.state();
                if state.tab(&target).is_some() {
                    drop(state);
                    self.fire(
                        None,
                        "Target.detachFromTarget",
                        json!({ "sessionId": session }),
                    );
                    return;
                }
                let announce = !state.tabs.is_empty() && !state.quiet_tabs;
                let navigated = state.seq;
                state.tabs.push(Tab {
                    target: target.clone(),
                    session: session.clone(),
                    url: text(p, "/targetInfo/url").to_string(),
                    problems: VecDeque::new(),
                    net: VecDeque::new(),
                    navigated,
                    loader: String::new(),
                    ready_loader: String::new(),
                    loads: 0,
                    downloads: 0,
                    shown: false,
                    guarded: false,
                    rules: Vec::new(),
                    conditions: Conditions::default(),
                });
                state.current = Some(target.clone());
                if announce {
                    let index = state.tabs.len() - 1;
                    state.event(format!(
                        "new tab {index} opened and is now current (tab 0 is the first)"
                    ));
                }
                state.busy += 1;
                drop(state);
                self.guard_page(session, target);
            }
            // Workers load no pages: let them run, and leave them.
            "worker" | "shared_worker" | "service_worker" | "worklet" => {
                let resumed =
                    self.cdp
                        .send(Some(&session), "Runtime.runIfWaitingForDebugger", json!({}));
                let detach = self.cdp.clone();
                let parent = parent.map(String::from);
                tokio::spawn(async move {
                    let _ = resumed.await;
                    let _ = detach
                        .send(
                            parent.as_deref(),
                            "Target.detachFromTarget",
                            json!({ "sessionId": session }),
                        )
                        .await;
                });
            }
            // Iframes, and any other kind of target that can show a page: guarded like a frame.
            _ => {
                let mut state = self.shared.state();
                let owner = parent
                    .and_then(|s| state.tab_of_session(s))
                    .map(|i| state.tabs[i].target.clone());
                if let Some(owner) = owner {
                    state.frames.insert(session.clone(), owner);
                }
                drop(state);
                self.guard_frame(session, target);
            }
        }
    }

    /// What a new target's guard asks `Fetch.enable` for. It must succeed before the target
    /// is resumed: a target that runs without it is not covered by the consent rule.
    fn interception(&self, owner: Option<&str>) -> Value {
        interception(&self.shared, owner)
    }

    fn guard_page(&self, session: String, target: String) {
        let c = self.cdp.clone();
        let interception = c.send(
            Some(&session),
            "Fetch.enable",
            self.interception(Some(&target)),
        );
        let shared = self.shared.clone();
        tokio::spawn(async move {
            let s = Some(session.as_str());
            let (width, height) = VIEWPORT;
            let watch = format!("({INPAGE}).watch()");
            let enabled = interception.await;
            if let Err(why) = enabled {
                refuse_unguarded(&c, &shared, &target, "tab", &why);
                return;
            }
            let calls = [
                c.send(s, "Page.enable", json!({})),
                c.send(s, "Inspector.enable", json!({})),
                c.send(s, "Page.setLifecycleEventsEnabled", json!({ "enabled": true })),
                c.send(s, "Runtime.enable", json!({})),
                c.send(s, "Network.enable", json!({})),
                c.send(s, "Log.enable", json!({})),
                c.send(s, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": watch })),
                c.send(
                    s,
                    "Emulation.setDeviceMetricsOverride",
                    json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false }),
                ),
                c.send(s, "Network.setBypassServiceWorker", json!({ "bypass": true })),
                c.send(s, "Target.setAutoAttach", auto_attach()),
                c.send(s, "Runtime.evaluate", json!({ "expression": watch })),
                c.send(s, "Runtime.runIfWaitingForDebugger", json!({})),
            ];
            for call in calls {
                let _ = call.await;
            }
            let mut state = shared.state();
            if let Some(tab) = state.tab_mut(&target) {
                tab.guarded = true;
            }
            state.busy = state.busy.saturating_sub(1);
            drop(state);
            shared.changed.notify_waiters();
        });
    }

    fn guard_frame(&self, session: String, target: String) {
        let c = self.cdp.clone();
        let owner = self.shared.state().frames.get(&session).cloned();
        let interception = c.send(
            Some(&session),
            "Fetch.enable",
            self.interception(owner.as_deref()),
        );
        let shared = self.shared.clone();
        tokio::spawn(async move {
            let s = Some(session.as_str());
            if let Err(why) = interception.await {
                // The frame stays paused; its tab goes, so nothing of it loads unchecked.
                let owner = shared.state().frames.get(&session).cloned();
                match owner {
                    Some(owner) => refuse_unguarded(&c, &shared, &owner, "frame", &why),
                    None => {
                        let _ = c
                            .send(None, "Target.closeTarget", json!({ "targetId": target }))
                            .await;
                    }
                }
                return;
            }
            let calls = [
                c.send(s, "Runtime.enable", json!({})),
                c.send(s, "Network.enable", json!({})),
                c.send(s, "Log.enable", json!({})),
                c.send(s, "Target.setAutoAttach", auto_attach()),
                c.send(s, "Runtime.runIfWaitingForDebugger", json!({})),
            ];
            for call in calls {
                let _ = call.await;
            }
        });
    }

    /// A request held until it is checked: documents against the allowed sites, always, and
    /// then (or for other requests, while the tab has rules) against the tab's mock and block rules.
    fn paused(&self, session: Option<&str>, p: &Value) {
        let url = text(p, "/request/url");
        let request = json!({ "requestId": text(p, "/requestId") });
        // Only a request that says it is not a document skips the consent check.
        let kind = text(p, "/resourceType");
        let refusal = if kind.is_empty() || kind == "Document" {
            self.shared.sites.read().unwrap().check(url).err()
        } else {
            None
        };
        let Some(refusal) = refusal else {
            let rule = session.and_then(|s| {
                let state = self.shared.state();
                let tab = state.tab_of_session(s).or_else(|| {
                    let owner = state.frames.get(s)?;
                    state.tabs.iter().position(|t| &t.target == owner)
                })?;
                network::rule_for(&state.tabs[tab].rules, url, kind).cloned()
            });
            match rule {
                Some(rule) => {
                    let (method, params) = rule.handling(text(p, "/requestId"), kind);
                    self.fire(session, method, params);
                }
                None => self.fire(session, "Fetch.continueRequest", request),
            }
            return;
        };
        let mut request = request;
        request["errorReason"] = json!("BlockedByClient");
        self.fire(session, "Fetch.failRequest", request);
        let mut state = self.shared.state();
        let index = session.and_then(|s| state.tab_of_session(s));
        let main = index.filter(|&i| {
            let tab = &state.tabs[i];
            Some(tab.session.as_str()) == session && tab.target == text(p, "/frameId")
        });
        state.event(blocked_text(url, &refusal, main.is_none()));
        // A new tab that only ever tried to show a blocked page is closed again.
        let Some(i) = main else { return };
        if state.tabs[i].shown || state.tabs.len() < 2 {
            return;
        }
        let target = state.tabs[i].target.clone();
        state.busy += 1;
        drop(state);
        let close = self
            .cdp
            .send(None, "Target.closeTarget", json!({ "targetId": target }));
        let shared = self.shared.clone();
        tokio::spawn(async move {
            let _ = close.await;
            let mut state = shared.state();
            state.remove_tab(&target);
            state.event(
                "that tab only showed a blocked page and was closed; the page before it is current again".into(),
            );
            state.busy = state.busy.saturating_sub(1);
            drop(state);
            shared.changed.notify_waiters();
        });
    }

    fn navigated(&self, session: Option<&str>, p: &Value) {
        if p.pointer("/frame/parentId").is_some() {
            return;
        }
        let url = format!("{}{}", text(p, "/frame/url"), text(p, "/frame/urlFragment"));
        let mut state = self.shared.state();
        let Some(i) = session.and_then(|s| state.tab_of_session(s)) else {
            return;
        };
        if state.tabs[i].target != text(p, "/frame/id") {
            return;
        }
        let seq = state.next();
        let tab = &mut state.tabs[i];
        tab.navigated = seq;
        tab.url = url.clone();
        tab.loader = text(p, "/frame/loaderId").to_string();
        if url != "about:blank" && !url.starts_with("chrome-error:") {
            tab.shown = true;
        }
        let session = tab.session.clone();
        // Every load is checked before it is requested; this catches a page that got here some other way.
        let refusal = self.shared.sites.read().unwrap().check(&url).err();
        if let Some(refusal) = refusal
            && !url.starts_with("chrome-error:")
        {
            state.event(blocked_text(&url, &refusal, false));
            drop(state);
            self.fire(
                Some(&session),
                "Page.navigate",
                json!({ "url": "about:blank" }),
            );
        }
    }

    fn dialog(&self, session: Option<&str>, p: &Value) {
        let mut state = self.shared.state();
        let choice = state.dialog.take();
        let kind = text(p, "/type");
        // Alerts only have OK. Anything that asks is refused unless an act_page step said otherwise.
        let accept = kind == "alert" || choice.as_ref().is_some_and(|c| c.0);
        let shown = format!(
            "{kind} dialog \"{}\"",
            js::slice_units(text(p, "/message"), 200)
        );
        state.event(if accept {
            format!("{shown} accepted")
        } else {
            format!("{shown} dismissed; to accept it, put {{\"do\":\"dialog\",\"accept\":true}} before the step that opens it")
        });
        drop(state);
        let mut answer = json!({ "accept": accept });
        if accept && let Some(text) = choice.and_then(|c| c.1) {
            answer["promptText"] = json!(text);
        }
        self.fire(session, "Page.handleJavaScriptDialog", answer);
    }

    fn request(&self, session: Option<&str>, p: &Value) {
        let Some(session) = session else { return };
        let url = text(p, "/request/url");
        // Data URLs load nothing, and the browser's own favicon fetch is not the page's.
        let favicon = text(p, "/type") == "Other"
            && url::Url::parse(url).is_ok_and(|u| u.path() == "/favicon.ico");
        if url.starts_with("data:") || favicon {
            return;
        }
        let request_id = text(p, "/requestId");
        // A redirect goes on under the same id: the earlier hop ends with the redirect's status.
        if let Some(status) = p
            .pointer("/redirectResponse/status")
            .and_then(Value::as_u64)
        {
            let mut state = self.shared.state();
            if let Some(i) = state.tab_of_session(session)
                && let Some(entry) =
                    state.tabs[i].net.iter_mut().rev().find(|e| {
                        e.request_id == request_id && e.session == session && e.ms.is_none()
                    })
            {
                entry.status = Some(status as u16);
                entry.responded = true;
            }
            drop(state);
            self.finish(Some(session), request_id, None);
        }
        let mut state = self.shared.state();
        let Some(i) = state.tab_of_session(session) else {
            return;
        };
        state.net_id += 1;
        let id = state.net_id;
        let seq = state.next();
        let entry = NetEntry {
            id,
            seq,
            method: text(p, "/request/method").to_string(),
            url: url.to_string(),
            kind: text(p, "/type").to_lowercase(),
            started: Instant::now(),
            status: None,
            failure: None,
            ms: None,
            content_type: None,
            post_data: p
                .pointer("/request/postData")
                .and_then(Value::as_str)
                .map(|data| js::cut(data, POST_DATA_CHARS)),
            has_post_data: p
                .pointer("/request/hasPostData")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            responded: false,
            session: session.to_string(),
            request_id: request_id.to_string(),
        };
        let tab = &mut state.tabs[i];
        tab.net.push_back(entry);
        if tab.net.len() > KEEP_REQUESTS {
            tab.net.pop_front();
        }
    }

    fn response(&self, session: Option<&str>, p: &Value) {
        let Some(session) = session else { return };
        let request_id = text(p, "/requestId");
        let mut state = self.shared.state();
        let Some(i) = state.tab_of_session(session) else {
            return;
        };
        let page = state.tabs[i].url.clone();
        let Some(entry) = state.tabs[i]
            .net
            .iter_mut()
            .rev()
            .find(|e| e.request_id == request_id && e.session == session)
        else {
            return;
        };
        let status = p
            .pointer("/response/status")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u16;
        entry.status = Some(status);
        entry.responded = true;
        entry.content_type = p
            .pointer("/response/headers")
            .and_then(Value::as_object)
            .and_then(|h| {
                h.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            })
            .and_then(|(_, v)| v.as_str())
            .map(String::from);
        if status >= 400 {
            let line = format!(
                "{} {} → {status} (request #{})",
                entry.method,
                short_url(&entry.url, &page),
                entry.id
            );
            state.problem(i, &line);
        }
    }

    fn finish(&self, session: Option<&str>, request_id: &str, failure: Option<&str>) {
        let Some(session) = session else { return };
        let mut state = self.shared.state();
        let Some(i) = state.tab_of_session(session) else {
            return;
        };
        let page = state.tabs[i].url.clone();
        let tab = &mut state.tabs[i];
        let Some(entry) = tab
            .net
            .iter_mut()
            .rev()
            .find(|e| e.request_id == request_id && e.session == session && e.ms.is_none())
        else {
            return;
        };
        entry.ms = Some(entry.started.elapsed().as_millis());
        let Some(failure) = failure else { return };
        entry.failure = Some(failure.to_string());
        let line = format!(
            "{} {} failed: {failure} (request #{})",
            entry.method,
            short_url(&entry.url, &page),
            entry.id
        );
        if !QUIET_FAILURES.iter().any(|q| failure.contains(q)) {
            state.problem(i, &line);
        }
    }

    fn download_begins(&self, p: &Value) {
        let guid = text(p, "/guid").to_string();
        let suggested = text(p, "/suggestedFilename");
        let name = suggested
            .rsplit(['/', '\\'])
            .next()
            .filter(|n| !n.is_empty() && *n != "." && *n != "..")
            .unwrap_or("download")
            .to_string();
        let url = text(p, "/url").to_string();
        let frame = text(p, "/frameId");
        let mut state = self.shared.state();
        let owner = state.tabs.iter_mut().find(|t| t.target == frame);
        let owner = owner.map(|tab| {
            tab.downloads += 1;
            tab.target.clone()
        });
        if self.downloads.is_none() {
            state.event(format!(
                "download of {name} refused (no downloads folder set)"
            ));
            drop(state);
            self.fire(None, "Browser.cancelDownload", json!({ "guid": guid }));
            return;
        }
        state.busy += 1;
        state.downloads.insert(guid, (name, url, owner));
    }

    fn download_progress(&self, p: &Value) {
        let done = text(p, "/state");
        if done != "completed" && done != "canceled" {
            return;
        }
        let guid = text(p, "/guid");
        let mut state = self.shared.state();
        let Some((name, url, _)) = state.downloads.remove(guid) else {
            return;
        };
        state.busy = state.busy.saturating_sub(1);
        let (Some(dir), "completed") = (&self.downloads, done) else {
            state.event(format!("download of {name} failed: canceled"));
            return;
        };
        let event = match save(&self.incoming.join(guid), dir, &name) {
            Ok((path, size)) => format!(
                "downloaded {name} from {url} to {} ({size} bytes)",
                path.display()
            ),
            Err(why) => format!("download of {name} failed: {why}"),
        };
        state.event(event);
    }
}

/// A new target whose interception could not be turned on is not resumed: its tab is closed
/// and never used. A target that was already gone needs nothing.
/// The patterns a session asks `Fetch.enable` for: documents always, and every request of a tab
/// while `act_page` rules (mock, block) are active on it. The consent check applies to documents
/// only, and runs before any rule.
fn interception(shared: &Shared, owner: Option<&str>) -> Value {
    #[cfg(test)]
    if shared.break_guard.load(Ordering::Relaxed) {
        return json!({ "patterns": "not a list" });
    }
    let ruled = owner.is_some_and(|t| shared.state().tab(t).is_some_and(|t| !t.rules.is_empty()));
    if ruled {
        json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] })
    } else {
        json!({ "patterns": [{ "urlPattern": "*", "resourceType": "Document", "requestStage": "Request" }] })
    }
}

fn refuse_unguarded(c: &Cdp, shared: &Arc<Shared>, tab: &str, what: &str, why: &str) {
    let gone = why.contains("not found") || why.contains("closed") || why.contains("No target");
    if !gone {
        let close = c.send(None, "Target.closeTarget", json!({ "targetId": tab }));
        tokio::spawn(async move {
            let _ = close.await;
        });
    }
    let mut state = shared.state();
    if !gone {
        state.unguarded.push(tab.to_string());
        state.event(format!(
            "a {what} could not be guarded ({}), so it was closed instead of loading unchecked",
            error_text(why)
        ));
    }
    state.busy = state.busy.saturating_sub(usize::from(what == "tab"));
    drop(state);
    shared.changed.notify_waiters();
}

fn auto_attach() -> Value {
    json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true })
}

/// Moves a received download into `dir` under a name that is not taken yet: "report.txt",
/// then "report (1).txt". The path and the size.
fn save(received: &Path, dir: &Path, name: &str) -> Result<(PathBuf, u64), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let (stem, ext) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    let mut path = dir.join(name);
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    if std::fs::rename(received, &path).is_err() {
        // Another file system: copy, then remove what was received.
        std::fs::copy(received, &path).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(received);
    }
    let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
    Ok((path, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch_started(ago: Duration) -> NetEntry {
        NetEntry {
            id: 1,
            seq: 1,
            method: "POST".into(),
            url: "http://127.0.0.1/api".into(),
            kind: "fetch".into(),
            started: Instant::now() - ago,
            status: None,
            failure: None,
            ms: None,
            content_type: None,
            post_data: None,
            has_post_data: false,
            responded: false,
            session: String::new(),
            request_id: String::new(),
        }
    }

    /// A request slowed down on purpose by `throttle` is still a page loading, not a stream.
    #[test]
    fn throttled_latency_extends_the_wait_for_a_slow_request() {
        let entry = fetch_started(Duration::from_millis(2000));
        assert!(
            !entry.pending(Duration::ZERO),
            "a plain 2 s request is a stream"
        );
        assert!(entry.pending(Duration::from_millis(1500) * 2));
    }

    #[test]
    fn shortens_urls_on_the_page_origin_only() {
        assert_eq!(
            short_url("http://a.test:1/x?y=1", "http://a.test:1/page"),
            "/x?y=1"
        );
        assert_eq!(
            short_url("http://b.test/x", "http://a.test/"),
            "http://b.test/x"
        );
    }

    #[test]
    fn saves_a_download_under_a_free_name() {
        let dir = std::env::temp_dir().join(format!("prowl-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for _ in 0..2 {
            let received = dir.join("incoming");
            std::fs::write(&received, "hello").unwrap();
            save(&received, &dir.join("out"), "report.txt").unwrap();
        }
        assert!(dir.join("out/report.txt").exists());
        assert!(dir.join("out/report (1).txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_page_errors_as_their_message() {
        let details = json!({ "exception": { "type": "object", "subtype": "error", "className": "TypeError", "description": "TypeError: x is not a function\n    at a.js:1" } });
        assert_eq!(page_error(&details), "x is not a function");
        assert_eq!(
            page_error(&json!({ "exception": { "type": "string", "value": "boom" } })),
            "boom"
        );
    }

    #[test]
    fn runs_chrome_in_its_sandbox_unless_that_cannot_start() {
        let options = || Options {
            profile_dir: None,
            downloads_dir: None,
            upload_dir: None,
            headed: false,
            args: Vec::new(),
            screen: None,
        };
        let mut browser = Browser::new(Sites::new(&[]), options());
        browser.sandbox_off = false;
        let args = browser.args(Path::new("/p"));
        assert!(!args.iter().any(|a| a == "--no-sandbox"));
        browser.sandbox_off = true;
        assert!(
            browser
                .args(Path::new("/p"))
                .iter()
                .any(|a| a == "--no-sandbox")
        );
        assert!(sandbox_failure("No usable sandbox! Update your kernel"));
        assert!(!sandbox_failure("the browser did not start: disk full"));
    }
}
