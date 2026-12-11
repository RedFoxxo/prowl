//! prowl against a real headless Chrome and a small site on 127.0.0.1. Chrome resolves
//! every host to it, so `http://site.test:PORT` is "another site" for the consent rules
//! while no request leaves the machine. Tests check what a user would notice: what an
//! answer contains and leaves out, which pages load or are blocked, and what the page ends
//! up showing.
//!
//! They use prowl's own browser, downloaded into PROWL_HOME on first use.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::browser::{Browser, Options};
use crate::sites::Sites;
use crate::tools::{self, ToolResult};

/// Browsers running at once: each is a few hundred MB.
static SLOTS: Semaphore = Semaphore::const_new(3);

struct Site {
    port: u16,
    /// Every request the server got, as "host path".
    requests: Arc<Mutex<Vec<String>>>,
}

impl Site {
    fn local(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn other(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}{path}", self.port)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.requests.lock().unwrap().clear();
    }
}

fn app(port: u16) -> String {
    let external = format!("http://site.test:{port}/page");
    format!(
        r#"<!doctype html><title>App</title>
<h1>Orders</h1>
<p hidden>Secret hidden text</p>
<div style="display:none">Also hidden</div>
<label>Email <input id="email"></label>
<label for="pw">Password</label><input id="pw" type="password">
<label><input type="checkbox" id="agree"> I agree</label>
<select id="size"><option>Small</option><option>Large</option></select>
<button id="save">Save</button>
<button id="del">Delete</button>
<button disabled>Send</button>
<ul><li>First item</li><li>Second item</li></ul>
<table><tr><th>Name</th><th>Qty</th></tr><tr><td>Apple</td><td>3</td></tr></table>
<a href="{external}">External</a>
<a href="/redir">Redirect away</a>
<button id="pop">Popup</button>
<button id="tab">Open tab</button>
<button id="popaway">Popup redirect</button>
<a href="/file">Download</a>
<div id="out"></div>
<script>
save.onclick = async () => {{ out.textContent = 'Saved!'; console.error('boom'); await fetch('/api/fail', {{ method: 'POST', body: '{{"qty":3}}' }}) }}
del.onclick = () => {{ out.textContent = confirm('Delete everything?') ? 'Deleted' : 'Kept' }}
pop.onclick = () => window.open('{external}')
tab.onclick = () => window.open('/rerender')
popaway.onclick = () => window.open('http://site.test:{port}/away')
</script>"#
    )
}

fn page(
    path: &str,
    host: &str,
    port: u16,
) -> (u16, &'static str, Vec<(&'static str, String)>, String) {
    let html = |body: String| (200, "text/html", Vec::new(), body);
    match path {
        "/api/fail" => (500, "application/json", Vec::new(), r#"{"error":"nope"}"#.into()),
        // /redir goes to site.test, /away (on site.test) goes on to other.test.
        "/redir" | "/away" => {
            let to = if path == "/redir" { "site" } else { "other" };
            (302, "text/plain", vec![("location", format!("http://{to}.test:{port}/page"))], String::new())
        }
        "/file" => (
            200,
            "text/plain",
            vec![("content-disposition", r#"attachment; filename="report.txt""#.into())],
            "hello".into(),
        ),
        "/page" => html(format!("<!doctype html><title>External</title><h1>External page on {host}</h1>")),
        "/app" => html(app(port)),
        "/embed" => html(format!(
            r#"<!doctype html><title>Embed</title><h1>Embed</h1><iframe title="Other" src="http://site.test:{port}/page"></iframe>"#
        )),
        "/rerender" => html(
            r#"<!doctype html><title>Rerender</title><div id="box"><button id="b">Old</button></div>
<script>b.onclick = () => { box.innerHTML = '<button>New</button>' }</script>"#
                .into(),
        ),
        _ => (404, "text/html", Vec::new(), "not found".into()),
    }
}

async fn start_site() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut byte).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&byte[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&head).to_string();
                let target = text.split_whitespace().nth(1).unwrap_or("/");
                let path = target.split('?').next().unwrap_or("/").to_string();
                let host = text
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("Host: ")
                            .or_else(|| l.strip_prefix("host: "))
                    })
                    .unwrap_or("")
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .to_string();
                seen.lock().unwrap().push(format!("{host} {path}"));
                let (status, kind, headers, body) = page(&path, &host, port);
                let mut answer = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n",
                    body.len()
                );
                for (name, value) in headers {
                    answer.push_str(&format!("{name}: {value}\r\n"));
                }
                answer.push_str("\r\n");
                answer.push_str(&body);
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Site { port, requests }
}

#[derive(Default)]
struct Setup {
    allow: Vec<String>,
    profile_dir: Option<PathBuf>,
    downloads_dir: Option<PathBuf>,
    no_screen: bool,
}

/// A headless browser, in memory unless given a profile folder, every host mapped to 127.0.0.1.
fn test_browser(setup: Setup) -> Browser {
    Browser::new(
        Sites::new(&setup.allow),
        Options {
            profile_dir: setup.profile_dir,
            downloads_dir: setup.downloads_dir,
            headed: false,
            args: vec![
                "--host-resolver-rules=MAP * 127.0.0.1".into(),
                "--disable-features=HttpsUpgrades,HttpsFirstBalancedModeAutoEnable".into(),
            ],
            screen: setup.no_screen.then_some(false),
        },
    )
}

async fn call(browser: &mut Browser, tool: &str, args: Value) -> ToolResult {
    crate::install_tls();
    tools::call(browser, tool, &args).await
}

async fn act(browser: &mut Browser, steps: Value) -> String {
    call(browser, "act_page", json!({ "steps": steps }))
        .await
        .text()
}

async fn read(browser: &mut Browser) -> String {
    call(browser, "read_page", json!({})).await.text()
}

/// The ref on the line that contains `line`.
fn ref_of(text: &str, line: &str) -> String {
    let found = text.lines().find(|l| l.contains(line));
    found
        .and_then(|l| l.split('[').nth(1))
        .and_then(|l| l.split(' ').next())
        .filter(|r| r.starts_with('e'))
        .unwrap_or_else(|| panic!("no ref for {line} in:\n{text}"))
        .to_string()
}

/// Runs a test with a slot, a site, and the browser closed at the end.
macro_rules! scenario {
    ($name:ident, |$site:ident| $body:block) => {
        #[tokio::test]
        async fn $name() {
            let _slot = SLOTS.acquire().await.unwrap();
            let $site = start_site().await;
            $body
        }
    };
}

scenario!(
    reads_headings_controls_lists_and_tables_and_leaves_hidden_text_out,
    |site| {
        let mut b = test_browser(Setup::default());
        let opened = call(
            &mut b,
            "act_page",
            json!({ "steps": [{ "do": "goto", "url": site.local("/app") }] }),
        )
        .await;
        assert!(!opened.is_error, "{}", opened.text());
        let text = read(&mut b).await;
        assert!(text.contains("# Orders"), "{text}");
        for want in [
            r#"textbox "Email"]"#,
            r#"checkbox "I agree" unchecked]"#,
            r#"combobox = "Small" options: Small | Large]"#,
            "- First item",
            "Apple | 3",
        ] {
            assert!(text.contains(want), "{want} in {text}");
        }
        assert!(!text.contains("Secret hidden text"));
        assert!(!text.contains("Also hidden"));
        b.close().await;
    }
);

scenario!(
    keeps_an_element_under_the_same_ref_and_never_shows_a_password,
    |site| {
        let mut b = test_browser(Setup::default());
        act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let first = read(&mut b).await;
        let pw = ref_of(&first, r#"textbox "Password""#);
        act(
            &mut b,
            json!([{ "do": "fill", "ref": pw, "value": "hunter2" }]),
        )
        .await;
        let second = read(&mut b).await;
        assert_eq!(ref_of(&second, r#"textbox "Password""#), pw);
        assert!(second.contains(r#"= "•••""#), "{second}");
        assert!(!second.contains("hunter2 ") && !second.contains("\"hunter2\""));
        b.close().await;
    }
);

scenario!(
    answers_with_what_changed_the_console_error_and_the_failed_request,
    |site| {
        let mut b = test_browser(Setup::default());
        let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let text = act(
            &mut b,
            json!([{ "do": "click", "ref": ref_of(&page, r#"button "Save""#) }]),
        )
        .await;
        assert!(text.contains("✓ click"), "{text}");
        assert!(text.contains("+ Saved!"), "{text}");
        assert!(text.contains("console error: boom"), "{text}");
        assert!(text.contains("POST /api/fail → 500 (request #"), "{text}");
        // Chrome's own "Failed to load resource" console line would say the same thing twice.
        assert!(!text.contains("Failed to load resource"), "{text}");
        // The full page is not sent again after a small change.
        assert!(!text.contains("# Orders"), "{text}");
        b.close().await;
    }
);

scenario!(fills_checks_and_selects_in_one_call, |site| {
    let mut b = test_browser(Setup::default());
    let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
    let text = act(
        &mut b,
        json!([
            { "do": "fill", "ref": ref_of(&page, r#"textbox "Email""#), "value": "a@b.c" },
            { "do": "check", "ref": ref_of(&page, r#"checkbox "I agree""#) },
            { "do": "select", "ref": ref_of(&page, "combobox"), "value": "Large" },
        ]),
    )
    .await;
    assert!(text.contains(r#"textbox "Email" = "a@b.c"]"#), "{text}");
    assert!(text.contains(r#"checkbox "I agree" checked]"#), "{text}");
    assert!(text.contains(r#"combobox = "Large""#), "{text}");
    b.close().await;
});

scenario!(types_and_presses_keys_like_a_keyboard, |site| {
    let mut b = test_browser(Setup::default());
    let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
    let email = ref_of(&page, r#"textbox "Email""#);
    let text = act(
        &mut b,
        json!([
            { "do": "type", "ref": email, "value": "old" },
            { "do": "press", "ref": email, "value": "ControlOrMeta+A" },
            { "do": "type", "value": "Zoë@x" },
            { "do": "press", "value": "Backspace" },
        ]),
    )
    .await;
    assert!(text.contains(r#"textbox "Email" = "Zoë@"]"#), "{text}");
    let unknown = act(&mut b, json!([{ "do": "press", "value": "Hyper+Q" }])).await;
    assert!(
        unknown.contains(r#"✗ press "Hyper+Q": Unknown key: "Hyper""#),
        "{unknown}"
    );
    b.close().await;
});

scenario!(
    stops_at_the_first_failing_step_and_says_a_stale_ref_needs_a_fresh_read,
    |site| {
        let mut b = test_browser(Setup::default());
        let page = act(
            &mut b,
            json!([{ "do": "goto", "url": site.local("/rerender") }]),
        )
        .await;
        let old = ref_of(&page, r#"button "Old""#);
        let text = act(
        &mut b,
        json!([{ "do": "click", "ref": old }, { "do": "click", "ref": old }, { "do": "reload" }]),
    )
    .await;
        assert!(
            text.contains(&format!("✗ click {old}: {old} is not on the page any more")),
            "{text}"
        );
        assert!(text.contains("(1 later steps not run)"), "{text}");
        b.close().await;
    }
);

scenario!(says_at_once_that_a_disabled_control_is_disabled, |site| {
    let mut b = test_browser(Setup::default());
    let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
    let send = ref_of(&page, r#"button "Send" disabled"#);
    let started = Instant::now();
    let text = act(&mut b, json!([{ "do": "click", "ref": send }])).await;
    assert!(
        text.contains(&format!("✗ click {send}: {send} is disabled")),
        "{text}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    b.close().await;
});

scenario!(
    dismisses_a_confirm_unless_a_dialog_step_accepts_it,
    |site| {
        let mut b = test_browser(Setup::default());
        let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let del = ref_of(&page, r#"button "Delete""#);
        let dismissed = act(&mut b, json!([{ "do": "click", "ref": del }])).await;
        assert!(
            dismissed.contains(r#"confirm dialog "Delete everything?" dismissed"#),
            "{dismissed}"
        );
        assert!(dismissed.contains("+ Kept"), "{dismissed}");
        let accepted = act(
            &mut b,
            json!([{ "do": "dialog", "accept": true }, { "do": "click", "ref": del }]),
        )
        .await;
        assert!(accepted.contains("accepted"), "{accepted}");
        assert!(accepted.contains("+ Deleted"), "{accepted}");
        b.close().await;
    }
);

scenario!(opens_a_local_address_typed_without_a_scheme, |site| {
    let mut b = test_browser(Setup::default());
    let text = act(
        &mut b,
        json!([{ "do": "goto", "url": format!("localhost:{}/app", site.port) }]),
    )
    .await;
    assert!(
        text.contains(&format!("http://localhost:{}/app", site.port)),
        "{text}"
    );
    assert!(text.contains("# Orders"), "{text}");
    b.close().await;
});

scenario!(
    refuses_another_site_until_granted_then_allows_it_and_its_subdomains,
    |site| {
        let mut b = test_browser(Setup::default());
        let refused = act(
            &mut b,
            json!([{ "do": "goto", "url": site.other("site.test", "/page") }]),
        )
        .await;
        assert!(
            refused.contains("site.test is not allowed yet"),
            "{refused}"
        );
        assert!(
            refused.contains(r#"grant_site with "site.test""#),
            "{refused}"
        );
        assert!(!refused.contains("External page"));
        assert!(
            !call(&mut b, "grant_site", json!({ "site": "site.test" }))
                .await
                .is_error
        );
        let granted = act(
            &mut b,
            json!([{ "do": "goto", "url": site.other("site.test", "/page") }]),
        )
        .await;
        assert!(
            granted.contains("# External page on site.test"),
            "{granted}"
        );
        let sub = act(
            &mut b,
            json!([{ "do": "goto", "url": site.other("sub.site.test", "/page") }]),
        )
        .await;
        assert!(sub.contains("# External page on sub.site.test"), "{sub}");
        let other = act(
            &mut b,
            json!([{ "do": "goto", "url": site.other("other.test", "/page") }]),
        )
        .await;
        assert!(other.contains("other.test is not allowed yet"), "{other}");
        b.close().await;
    }
);

scenario!(
    blocks_links_redirects_and_popups_before_any_request_reaches_the_site,
    |site| {
        let mut b = test_browser(Setup::default());
        site.clear();
        let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let link = act(
            &mut b,
            json!([{ "do": "click", "ref": ref_of(&page, r#"link "External""#) }]),
        )
        .await;
        assert!(link.contains("blocked http://site.test"), "{link}");
        assert!(!link.contains("External page"), "{link}");

        act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let again = read(&mut b).await;
        let redirect = act(
            &mut b,
            json!([{ "do": "click", "ref": ref_of(&again, r#"link "Redirect away""#) }]),
        )
        .await;
        assert!(redirect.contains("blocked http://site.test"), "{redirect}");
        assert!(!redirect.contains("External page"), "{redirect}");

        act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let third = read(&mut b).await;
        let popup = act(
            &mut b,
            json!([{ "do": "click", "ref": ref_of(&third, r#"button "Popup""#) }]),
        )
        .await;
        assert!(popup.contains("blocked http://site.test"), "{popup}");
        assert!(!popup.contains("External page"), "{popup}");
        // The empty tab the popup left is closed, and the app is current again.
        let one = b
            .wait(Duration::from_secs(5), |s| {
                (s.tabs.len() == 1).then_some(())
            })
            .await;
        assert!(one.is_some(), "{popup}");
        assert!(read(&mut b).await.contains("# Orders"));

        let reached: Vec<String> = site
            .requests()
            .into_iter()
            .filter(|r| r.starts_with("site.test "))
            .collect();
        assert!(reached.is_empty(), "{reached:?}");
        b.close().await;
    }
);

scenario!(
    answers_at_once_when_a_goto_is_redirected_to_a_site_that_is_not_allowed,
    |site| {
        let mut b = test_browser(Setup::default());
        call(&mut b, "grant_site", json!({ "site": "site.test" })).await;
        // The browser starts (and downloads, the first time) before the clock does.
        b.page().await.unwrap();
        let started = Instant::now();
        let text = act(
            &mut b,
            json!([{ "do": "goto", "url": site.other("site.test", "/away") }]),
        )
        .await;
        assert!(text.contains("blocked http://other.test"), "{text}");
        assert!(started.elapsed() < Duration::from_secs(5));
        b.close().await;
    }
);

scenario!(follows_a_redirect_to_a_site_once_it_is_granted, |site| {
    let mut b = test_browser(Setup::default());
    call(&mut b, "grant_site", json!({ "site": "site.test" })).await;
    let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
    let text = act(
        &mut b,
        json!([{ "do": "click", "ref": ref_of(&page, r#"link "Redirect away""#) }]),
    )
    .await;
    assert!(text.contains("# External page on site.test"), "{text}");
    b.close().await;
});

scenario!(allows_sites_from_prowl_allow_without_a_grant, |site| {
    let mut b = test_browser(Setup {
        allow: vec!["site.test".into()],
        ..Setup::default()
    });
    let text = act(
        &mut b,
        json!([{ "do": "goto", "url": site.other("site.test", "/page") }]),
    )
    .await;
    assert!(text.contains("# External page on site.test"), "{text}");
    b.close().await;
});

scenario!(
    opens_a_new_tab_on_an_allowed_site_and_closes_it_quickly,
    |site| {
        let mut b = test_browser(Setup::default());
        let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let text = act(
            &mut b,
            json!([{ "do": "click", "ref": ref_of(&page, r#"button "Open tab""#) }]),
        )
        .await;
        assert!(text.contains("new tab 1 opened"), "{text}");
        assert!(text.contains(r#"button "Old"]"#), "{text}");
        assert_eq!(b.tabs().len(), 2);
        let started = Instant::now();
        let closed = act(&mut b, json!([{ "do": "close_tab" }])).await;
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(closed.contains("# Orders"), "{closed}");
        assert_eq!(b.tabs().len(), 1);
        b.close().await;
    }
);

scenario!(
    stops_a_new_tab_on_a_granted_site_from_redirecting_to_one_that_is_not,
    |site| {
        let mut b = test_browser(Setup::default());
        site.clear();
        call(&mut b, "grant_site", json!({ "site": "site.test" })).await;
        let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let started = Instant::now();
        let text = act(
            &mut b,
            json!([{ "do": "click", "ref": ref_of(&page, r#"button "Popup redirect""#) }]),
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(text.contains("blocked http://other.test"), "{text}");
        let requests = site.requests();
        assert!(
            requests.contains(&"site.test /away".to_string()),
            "{requests:?}"
        );
        assert!(
            !requests.iter().any(|r| r.starts_with("other.test ")),
            "{requests:?}"
        );
        b.close().await;
    }
);

scenario!(
    blocks_an_iframe_from_a_site_that_is_not_allowed_and_loads_it_once_granted,
    |site| {
        let mut b = test_browser(Setup::default());
        site.clear();
        let blocked = act(
            &mut b,
            json!([{ "do": "goto", "url": site.local("/embed") }]),
        )
        .await;
        assert!(
            blocked.contains("blocked iframe http://site.test"),
            "{blocked}"
        );
        assert!(!site.requests().iter().any(|r| r.starts_with("site.test ")));
        call(&mut b, "grant_site", json!({ "site": "site.test" })).await;
        act(&mut b, json!([{ "do": "reload" }])).await;
        assert!(
            site.requests().contains(&"site.test /page".to_string()),
            "{:?}",
            site.requests()
        );
        b.close().await;
    }
);

/// A folder of its own under the system's temporary folder, removed by the test.
fn scratch(kind: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prowl-test-{kind}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

scenario!(
    saves_a_download_under_the_downloads_folder_and_says_where,
    |site| {
        let dir = scratch("downloads");
        let mut b = test_browser(Setup {
            downloads_dir: Some(dir.clone()),
            ..Setup::default()
        });
        let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let link = ref_of(&page, r#"link "Download""#);
        let first = act(&mut b, json!([{ "do": "click", "ref": link }])).await;
        let want = format!(
            "downloaded report.txt from {} to {} (5 bytes)",
            site.local("/file"),
            dir.join("report.txt").display()
        );
        assert!(first.contains(&want), "{first}");
        assert_eq!(
            std::fs::read_to_string(dir.join("report.txt")).unwrap(),
            "hello"
        );
        // A second download of the same name does not overwrite the first.
        let second = act(&mut b, json!([{ "do": "click", "ref": link }])).await;
        assert!(
            second.contains(&dir.join("report (1).txt").display().to_string()),
            "{second}"
        );
        b.close().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }
);

scenario!(
    stays_hidden_with_the_same_page_when_there_is_no_screen,
    |site| {
        let mut b = test_browser(Setup {
            no_screen: true,
            ..Setup::default()
        });
        act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let text = act(&mut b, json!([{ "do": "show" }])).await;
        assert!(
            text.contains("✗ show: There is no screen to show the browser on"),
            "{text}"
        );
        assert!(!b.headed());
        assert!(read(&mut b).await.contains("# Orders"));
        b.close().await;
    }
);

scenario!(
    carries_tabs_cookies_and_storage_when_an_in_memory_browser_restarts,
    |site| {
        let mut b = test_browser(Setup::default());
        act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let set =
            "document.cookie = 'who=me; max-age=600'; localStorage.setItem('k', 'v'); return 1";
        call(&mut b, "exec_script", json!({ "code": set })).await;
        b.restart(false).await.unwrap();
        let read_back = "return document.cookie + ' ' + localStorage.getItem('k')";
        let after = call(&mut b, "exec_script", json!({ "code": read_back })).await;
        assert!(
            after.text().starts_with(r#""who=me v""#),
            "{}",
            after.text()
        );
        let page = b.page().await.unwrap();
        assert_eq!(b.url(&page), site.local("/app"));
        b.close().await;
    }
);

scenario!(
    lists_failed_requests_and_shows_one_with_its_payload_and_body,
    |site| {
        let mut b = test_browser(Setup::default());
        let page = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        act(
            &mut b,
            json!([{ "do": "click", "ref": ref_of(&page, r#"button "Save""#) }]),
        )
        .await;
        let problems = call(&mut b, "read_logs", json!({})).await.text();
        assert!(problems.contains("console error: boom"), "{problems}");
        let id: u64 = problems
            .split("request #")
            .nth(1)
            .and_then(|r| r.split(')').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{problems}"));
        let detail = call(&mut b, "read_logs", json!({ "request": id }))
            .await
            .text();
        assert!(detail.contains(r#"sent: {"qty":3}"#), "{detail}");
        assert!(detail.contains(r#"body: {"error":"nope"}"#), "{detail}");
        let network = call(
            &mut b,
            "read_logs",
            json!({ "network": true, "filter": "/api/" }),
        )
        .await
        .text();
        let line = network
            .lines()
            .find(|l| l.contains("/api/fail"))
            .unwrap_or_else(|| panic!("{network}"));
        assert!(
            line.starts_with('#')
                && line.contains(" POST 500 fetch ")
                && line.ends_with("ms /api/fail"),
            "{line}"
        );
        b.close().await;
    }
);

scenario!(
    pictures_the_viewport_within_max_edge_and_states_the_token_cost,
    |site| {
        let mut b = test_browser(Setup::default());
        act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        let shot = call(&mut b, "read_screenshot", json!({ "maxEdge": 640 })).await;
        assert!(
            shot.text().contains("640×400 px · about 342 tokens"),
            "{}",
            shot.text()
        );
        let image = shot.content.iter().find_map(|c| match c {
            tools::Content::Image { data, .. } => Some(data.clone()),
            tools::Content::Text(_) => None,
        });
        // A PNG, base64: its signature starts "iVBORw0KGgo".
        assert!(image.is_some_and(|d| d.starts_with("iVBORw0KGgo")));
        b.close().await;
    }
);

scenario!(runs_a_script_in_the_page_and_returns_its_value, |site| {
    let mut b = test_browser(Setup::default());
    act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
    let title = call(
        &mut b,
        "exec_script",
        json!({ "code": "return document.title" }),
    )
    .await;
    assert!(title.text().contains("\"App\""), "{}", title.text());
    let object = call(
        &mut b,
        "exec_script",
        json!({ "code": "return { b: 1, a: [true, null] }" }),
    )
    .await;
    assert!(
        object.text().starts_with(r#"{"b":1,"a":[true,null]}"#),
        "{}",
        object.text()
    );
    let thrown = call(
        &mut b,
        "exec_script",
        json!({ "code": "throw new TypeError('nope')" }),
    )
    .await;
    assert!(
        thrown.is_error && thrown.text().contains("The script failed: TypeError: nope"),
        "{}",
        thrown.text()
    );
    b.close().await;
});

fn lock_holder(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prowl.lock")).unwrap_or_default()
}

scenario!(
    uses_a_fresh_profile_while_another_running_prowl_holds_the_profile,
    |site| {
        let dir = scratch("profile");
        #[cfg(unix)]
        {
            // The test runner's parent process stands in for another prowl session.
            std::fs::write(
                dir.join("prowl.lock"),
                unsafe { libc::getppid() }.to_string(),
            )
            .unwrap();
            let mut b = test_browser(Setup {
                profile_dir: Some(dir.clone()),
                ..Setup::default()
            });
            let held = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
            assert!(
                held.contains("Another prowl session is using the browser profile"),
                "{held}"
            );
            b.close().await;
        }
        // A lock left by a process that is gone is taken over, and released on close.
        std::fs::write(dir.join("prowl.lock"), "999999999").unwrap();
        let mut b = test_browser(Setup {
            profile_dir: Some(dir.clone()),
            ..Setup::default()
        });
        let taken = act(&mut b, json!([{ "do": "goto", "url": site.local("/app") }])).await;
        assert!(!taken.contains("Another prowl session"), "{taken}");
        assert_eq!(lock_holder(&dir), std::process::id().to_string());
        b.close().await;
        assert!(!dir.join("prowl.lock").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
);

scenario!(says_how_to_start_when_no_page_is_open, |site| {
    let mut b = test_browser(Setup::default());
    let answer = call(&mut b, "read_page", json!({})).await;
    assert!(answer.is_error);
    assert!(answer.text().contains("act_page"));
    let _ = &site;
});
