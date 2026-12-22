# CLAUDE.md

Guidance for working in this repository.

## What this is

**prowl** is a browser MCP server (stdio). It lets an assistant test local
apps and, only with the user's consent, browse other sites, while keeping the
assistant's context small.

prowl is generic: it must not mention or depend on any other plugin, tool or
company workflow.

Status: version 2.0.0, the Rust rewrite of the TypeScript 1.0.0 (Playwright)
with the same tools and answers. Released as one executable (GitHub Release
binaries, install scripts, Claude Desktop bundle, crates.io `prowl-mcp`);
clients run `prowl`. The browser is not part of prowl: it downloads one
checked Chrome for Testing build on first use. `docs/rust-port-plan.md`
records the port's research and what is still open (attach mode).

## The consent rule

This is the reason prowl exists. Every change must keep it:

- Local hosts (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`, `0.0.0.0`)
  and `PROWL_ALLOW` sites open freely. Any other site opens only after
  `grant_site`, for the rest of the session; nothing is remembered on disk.
- The check is in the browser, before any request leaves it, for pages and
  iframes alike. The browser session and every tab and iframe session
  auto-attach new targets paused (`waitForDebuggerOnStart`, flat sessions).
  Each new target that can show a page (a page, an iframe, anything but a
  worker, shared worker, service worker or worklet) gets `Fetch.enable` for its
  `Document` requests before `Runtime.runIfWaitingForDebugger`, so its first
  load, every redirect hop and every later navigation pauses in
  `Fetch.requestPaused` and is continued or failed (`BlockedByClient`). The
  guard fails closed: when `Fetch.enable` errors the target is not resumed and
  its tab is closed (`refuse_unguarded`), and `Browser::guarded` never hands out
  such a tab. A popup's tab that only ever tried to show a blocked page is
  closed again.
- `Page.frameNavigated` sends a page that got there anyway to `about:blank`,
  and `act_page` refuses `goto` before loading.
- Tests check the fixture server never got a request for a blocked host.
- One process per profile: an OS lock (`File::try_lock`) on `prowl.lock` in the
  profile folder; the pid in it is only for people. A second session runs in
  memory and says so; a crash frees the lock.
- When the client declared elicitation, `grant_site` also asks the user through
  it (`src/consent.rs`) and grants only on an explicit accept of "allow"; mocks
  and blocks (`src/network.rs`) run after the Document consent check, never
  instead of it.
- A mock never supplies anything the browser runs by itself: a mocked Document
  gets a `Content-Security-Policy` that stops every script, and mocks answer no
  Script, Stylesheet, worker ("Other") or unknown request (`src/network.rs`). A
  page that runs what it fetches still runs mocked data (README "Limits").
- `grant_site` is the only `grant_` tool. Clients ask the user before it runs;
  its description tells the assistant to call it only after the user agreed.
- Non-web schemes (`file:`, `data:`, `chrome:` …) are never opened.
- Subresources (images, scripts, XHR) are not gated, otherwise sites break;
  `exec_script` is not gated either, so it is denied by default. `<link
  rel=prefetch>`, WebSockets, beacons and preconnect hints are not gated
  either (README "Limits"); a Fetch pattern cannot tell prefetch from `fetch()`.
- `upload` reads only inside `PROWL_UPLOAD_DIR` (default: the working
  directory), links resolved; `/` and the home folder are refused as that root.
- No debugging port: Chrome talks over the pipe only (`--remote-debugging-pipe`
  on fds 3 and 4, `--remote-debugging-io-pipes` with inherited handles on
  Windows).

## Rules every change keeps

- **Tool names, parameters and env vars are a contract** with clients'
  approval rules: never rename or remove one in a 2.x release.
  `tests/golden/tools.json` pins the tool list.
- **Few tools.** A test in `src/tools/mod.rs` caps names, descriptions and
  schemas at 8,000 characters.
- **Text first.** Pages are lines (`src/inpage.js`), at most `PAGE_CHARS`
  (12,000) characters per answer, then a `[more: …]` footer.
- **Changes, not pages.** `act_page` answers with a line diff; the page is
  printed (6,000 characters) only after a navigation.
- **Pictures last.** `read_screenshot` is the only tool returning an image,
  size-capped, with its token cost.
- **The browser is pinned and checked.** `src/fetch.rs` names one Chrome for
  Testing version and the SHA-256 of each system's zip; only move it forward
  (a profile a newer Chrome opened cannot be opened by an older one).

## Stack

Rust (edition 2024, stable, 1.89 or newer): `tokio` (current-thread runtime),
`serde`/`serde_json` (`preserve_order`), `reqwest` with rustls and aws-lc-rs (the
browser download; post-quantum key exchange), `aws-lc-rs` (SHA-256), `zip`, `url`, `libc` (Unix) and
`windows-sys` (Windows) for the pipe and the lock. No MCP SDK and no CDP
crate: `src/mcp.rs` wires the tools into the shared `mcp-den` crate (the MCP
protocol layer) and `src/cdp.rs` is a thin CDP client. Add a crate only for a concrete need these cannot meet.

The version lives only in `Cargo.toml`. Commands, moving to a new Chrome for
Testing and releasing: `DEVELOPMENT.md`.

## Architecture

```
src/
  main.rs       `prowl` (stdio server; closes the browser on exit or SIGTERM), `prowl install`, --version, --help
  mcp.rs        the den wiring: `den::Handler` for the tools (one call at a time, they share one browser), `Server::new("prowl", ..)` with the tool list, `OnClose::Finish`; protocol, eras, cancellation and panic safety are den's
  config.rs     PROWL_ALLOW, PROWL_HEADED, PROWL_PROFILE_DIR, PROWL_DOWNLOADS_DIR, PROWL_UPLOAD_DIR (defaults under PROWL_HOME)
  consent.rs    asking the user through the client before grant_site (MCP elicitation, both eras: den's `Peer::request`, or `Reply::InputRequired` and `Call::input_responses`)
  network.rs    act_page's mock, block, offline and throttle rules: URL matching, Fetch answers
  sites.rs      which sites may open: local, always allowed, granted
  fetch.rs      the pinned Chrome for Testing: version, SHA-256 per system, download and unpack into PROWL_HOME
  process.rs    starting Chrome with the debugging pipe; the profile lock
  cdp.rs        the CDP client: zero-terminated JSON over the pipe, answers by id, events with their session
  browser.rs    Browser: lazy start, the guard, tabs, console and network log, dialogs, downloads,
                show/hide (restart, carrying cookies and local storage in memory), navigation waits, settle
  inpage.js     prowl's code in the page, one object: the snapshot walker, the mutation watch, element
                checks for steps (visible, still, not covered), fill, select, text search
  keys.rs       Playwright's US keyboard layout and key rules (Apache-2.0, notice in the file)
  format.rs     paging and the line diff
  js.rs         UTF-16 lengths and cuts, number text: where JavaScript and Rust differ
  tools/        mod.rs (list, call, header, snapshot), args.rs, read.rs, act.rs, grant.rs (grant_site, exec_script)
  e2e.rs        (test) the tools against real headless Chrome and a fixture site
tests/golden/   tools.json, the released tools/list
```

- `inpage.js` is one object expression sent with every call
  (`(<file>).snapshot({...})`): every function must be self-contained, and
  reach its siblings only through `this`.
- Refs are a `data-prowl-ref` attribute, so an element keeps its ref while it
  lives; a re-rendered element gets a new one and old refs fail with a hint.
- Steps on an element wait up to 5 s until it is visible, not moving and (for
  clicks and hovers) not covered, then send CDP input events at its middle.
  Keys follow Playwright's table and rules (`keys.rs`).
- JavaScript dialogs are dismissed unless an `act_page` `dialog` step said to
  accept the next one. Alerts are accepted.
- Answers keep the TypeScript build's text. Use `js.rs` for every length or
  cut that reaches an answer (UTF-16 units, as JavaScript counted).

## Tests

`cargo test` runs unit tests and `src/e2e.rs`: a small site on 127.0.0.1, and
headless Chrome with every host mapped to it, so `site.test` is "another
site" without network access. At most three browsers run at once. The tests
use the pinned Chrome in `PROWL_HOME` and download it first when missing.
Tests check what a user would notice: what an answer contains and leaves out,
which pages load or are blocked, and what the page ends up showing. Bug fixes
start with a failing test.
