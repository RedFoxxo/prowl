# Plan: prowl 2.0 in Rust

Written 2026-12-04, after porting burrow, pounce, kit and perch. It records
what was researched and decided before the port. Built in 2.0.0 (2026-12-11)
as planned, except: the answers were compared with the TypeScript build by
running both on the same pages instead of recording transcripts. The pipe
works on Linux, macOS and Windows (`--remote-debugging-pipe` with
`--remote-debugging-io-pipes` there): CI runs the browser tests on all three.
Attaching to an open browser (below) is not built yet.

## Why

- prowl's Node.js process takes 150 MB when idle (measured on Linux with
  1.0.0). The browser's own memory, about 360 MB, stays either way.
- prowl is the last of our servers that needs Node.js at run time.
- Talking to Chrome directly makes the consent guard simpler than it is with
  Playwright (see "The guard").

## Decisions

| Question | Decision |
|---|---|
| Playwright replacement | None. A thin client for the Chrome DevTools Protocol (CDP), written in prowl: JSON messages, ids, sessions. Like the MCP client in perch's `src/linux.rs`. |
| Transport to prowl's own browser | The debugging pipe (`--remote-debugging-pipe`): no open port. Messages are JSON ending in a zero byte. |
| Which browser | One pinned full "Chrome for Testing" build, downloaded on first use and checked against a SHA-256 written in prowl (Google publishes none: compute it when pinning). Full Chrome, not the headless shell: one download serves hidden (`--headless=new`) and shown mode. |
| In-memory restart (`show`/`hide` while another session holds the profile) | Carries cookies and local storage, as 1.x does. |
| Attaching to a browser that is already open | Yes, as a second, opt-in mode, after the port is solid. Switched on by a setting (`PROWL_ATTACH`), not by a tool step: the session uses either prowl's own browser or the user's, decided before it starts. |
| Release tooling | As burrow, pounce, kit and perch: install scripts, release workflow, `prowl.mcpb`, MCP Registry, crate `prowl-mcp` if `prowl` is taken. |

Rejected:

- `playwright` crates for Rust: they start Playwright's Node driver.
- `chromiumoxide` 0.9.1: last release February 2026, no pipe support (its
  issue #294).
- `headless_chrome`: thread-based, not async.
- WebDriver (`thirtyfour`, `fantoccini`): needs chromedriver as a second
  program and cannot intercept navigations.
- Using whatever Chrome is installed as prowl's own browser: versions drift,
  and the tests would run on something else.

## What prowl uses from Playwright today

Read from `src/` of 1.0.0. The port has to replace exactly this:

- **Start:** `launch`, `launchPersistentContext`, headless or headed, viewport
  1280×800, service workers blocked, downloads accepted, `storageState`.
- **Guard:** `addInitScript`, `context.route` for navigations, plus CDP
  `Fetch` for redirect hops, plus holding a new tab's first load.
- **Events:** console, page errors, requests and responses (with bodies and
  post data for `read_logs`), main-frame navigation, dialogs, downloads, new
  and closed tabs.
- **Steps:** click (single, double), fill, type, press, select, check,
  uncheck, hover, upload, scroll, wait for text, goto, back, forward, reload.
- **Already CDP:** the screenshot (`Page.captureScreenshot` with a clip).
- **Chromium download:** `playwright-core`'s CLI.

`src/browser/inpage.ts` (the page snapshot with refs, the mutation watch) is
prowl's own code that runs in the page. It stays: compile it to JavaScript
once, embed the text, and keep its tests.

## The guard

The consent rule is the reason prowl exists: a site that is not allowed never
receives a request. 1.x needs three mechanisms for it, because Playwright's
`route` does not see redirect hops and a new tab loads before it can be
guarded.

With CDP one mechanism covers everything:

1. `Target.setAutoAttach { autoAttach: true, waitForDebuggerOnStart: true, flatten: true }`
   on the browser, and again on every page and iframe session.
2. On each new target: `Fetch.enable` with
   `{ urlPattern: "*", resourceType: "Document", requestStage: "Request" }`,
   then `Runtime.runIfWaitingForDebugger`. The target's first request is
   already intercepted.
3. On `Fetch.requestPaused`: `Fetch.continueRequest` for an allowed URL,
   `Fetch.failRequest { errorReason: "BlockedByClient" }` otherwise.

**Tried on 2026-12-04** with a 120-line script against Playwright's installed
Chromium (headless shell 159) over the pipe, and a local server counting what
reached a "blocked" host:

| Case | Requests that reached the blocked host | Intercepted |
|---|---|---|
| Redirect to a blocked host | 0 | yes |
| Iframe from a blocked host | 0 | yes |
| Popup to a blocked host | 0 | yes |
| Popup that redirects to a blocked host | 0 | yes |

An allowed iframe on another site (which Chrome runs in its own process) that
then navigates to a blocked host is covered by an e2e test (0 requests).

## Order of work

1. **Record first.** Scripted scenarios through the TypeScript prowl against
   `tests/fixture.ts`, with a real Chromium, saving every answer (ports,
   request ids and times normalised). The Rust prowl replays them against the
   same pages. Unlike the other ports, both sides use a real browser.
2. **Prove the pipe on Linux, macOS and Windows in CI** before anything else:
   start the pinned Chrome, send `Browser.getVersion`, close. On Unix the
   browser reads file descriptor 3 and writes 4. On Windows Chrome takes
   `--remote-debugging-io-pipes=<read>,<write>` with two inherited handles;
   chromedp (Go) does this with Chrome 154. Not yet done from Rust. Fallback
   if it fails: a local port, which other users of the same machine could
   connect to, so only as a last resort.
3. **Read side:** the snapshot script through `Runtime.evaluate`, paging,
   `read_screenshot`.
4. **The guard**, with the existing tests that check the fixture server never
   got a request for a blocked host.
5. **Steps.** Playwright waits until an element is visible, stable and not
   covered. Do that with a small in-page check (scroll into view, hit test at
   the click point, retry up to 5 s) and CDP input events
   (`Input.dispatchMouseEvent`, `Input.insertText`,
   `Input.dispatchKeyEvent`, `DOM.setFileInputFiles`). Key names such as
   `Control+A` need a key table: port Playwright's (Apache-2.0, keep the
   notice). This is where subtle differences are most likely.
6. **Logs, downloads, dialogs, tabs, show/hide**
   (`Runtime.consoleAPICalled`, `Runtime.exceptionThrown`, `Network.*`,
   `Page.javascriptDialogOpening`, `Browser.setDownloadBehavior`).
7. **Release tooling**, then the mamami-ai browser plugin.

Size: 1.x is about 1,550 lines of TypeScript. Expect 3,500 to 4,500 lines of
Rust, about half of kit.

## The pinned browser

- Source: Chrome for Testing,
  <https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json>.
  It has `chrome` builds for linux64, linux-arm64, mac-arm64, mac-x64, win32
  and win64.
- Size on 2026-12-04 (Stable 158): 208 MB for linux64 (the headless shell is
  132 MB). Playwright 1.64.1 keeps about 680 MB on disk for Chromium and its
  headless shell.
- The downloads are zip files: prowl needs a zip reader.
- Chrome 136 and later ignore the debugging switches on the default data
  folder. prowl always passes its own `--user-data-dir` (`~/.prowl/profile`),
  so this does not apply.
- A profile written by a newer Chrome cannot be opened by an older one: only
  move the pin forward.

## Attaching to a browser that is already open

Possible since Chrome 144 (Edge too), without restarting the browser:

- The user turns on remote debugging at `chrome://inspect/#remote-debugging`.
- Chrome writes `DevToolsActivePort` (port, then the browser socket's path)
  into the profile folder; each browser has its own
  (`~/.config/google-chrome`, `~/.config/thorium`, …).
- Only the browser socket works (`ws://127.0.0.1:<port>/devtools/browser/<id>`);
  `/json/*` answers 404 and page sockets 403.
- Every new connection shows "Allow remote debugging?" in the browser. One
  connection per session, a timeout while the dialog is open, and no retry
  (a retry is another dialog).
- Errors from before attaching are replayed (`Runtime.enable`, `Log.enable`);
  earlier network requests are not.

Sources: <https://developer.chrome.com/blog/remote-debugging-port>,
<https://developer.chrome.com/docs/devtools/agents/get-started/configuration>,
<https://kumak.dev/connect-to-existing-chrome-session>.

Rules for attach mode:

- prowl is a guest: it reads and acts only in tabs it opened, or one the user
  hands over. It never pauses or intercepts the user's other tabs, and on
  exit it detaches without closing anything.
- Every tab prowl controls has the guard on. Handing over an existing tab
  needs its site granted first, like opening it.
- `show`/`hide`, prowl's profile and its lock, and prowl's downloads folder
  do not apply.
- It needs a WebSocket client next to the pipe; the rest of the code is
  shared.

Open before building it:

- Does Thorium (158 on the maintainer's machine) keep the switch?
- Can a popup opened by a prowl tab be stopped before its first request
  without auto-attaching browser-wide (which would touch the user's tabs)?
  If not, attach mode refuses popups instead of running with a weaker guard.
