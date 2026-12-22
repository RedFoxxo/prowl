# Changelog

Versions follow [Semantic Versioning](https://semver.org/). The version lives in
`Cargo.toml` and is reported by `prowl --version` and to MCP clients in the
server handshake.

## 2.1.1 — 2026-12-22

- **Security: a mocked page or script no longer runs code.** A mocked page runs no
  scripts (prowl adds a `Content-Security-Policy` to it), and scripts, style
  sheets and workers always come from the server. Before, `mock` could run
  model-written JavaScript on any allowed site, localhost included. A page that
  itself runs what it fetches still does so with mocked data (README "Limits").

## 2.1.0 — 2026-12-18

- TLS prefers post-quantum key exchange (X25519MLKEM768) with aws-lc-rs instead of
  ring (also used for the browser download's SHA-256). The Linux release binary
  grows from 4,044,376 to 6,196,112 bytes (glibc build, `cargo build --release`).
  Building from source needs a C compiler; static musl builds need `musl-gcc`.
- MCP layer moved to the shared `mcp-den` crate; no change for clients.
- **`grant_site` asks you through the client.** A client that declared
  elicitation (2025-11-25 and earlier) gets an `elicitation/create` form from
  prowl; a 2026-07-28 client gets an `input_required` answer and retries with
  its `inputResponses`. Only an accepted "allow" grants; decline, cancel and
  errors do not. `grant_site` takes an optional `reason` to show. Clients
  without elicitation behave as before.
- **Network steps in `act_page`:** `mock`, `block`, `offline`, `throttle` and
  `reset_network`, for the current tab. Mocked requests never reach the
  server; the page consent check still runs first.
- **Settling no longer waits for requests that stay open** (streams, long
  polls: those that answered or have run over 1.5 s) or for attribute-only DOM
  changes. Request payloads are kept to 2,000 characters. An `act_page` call
  that starts with `goto` skips reading the page it is leaving.
- **The consent guard fails closed.** If the browser cannot turn on the check
  for a new tab or frame, that tab is closed instead of loading unchecked.
  Targets other than workers are guarded like frames.
- **`upload` reads only from one folder:** `PROWL_UPLOAD_DIR` (new, default the
  working directory), links resolved. Absolute paths and `../` outside it are
  refused, and so is a drive root or the home folder as that folder.
- **Typed addresses:** `[::1]:3000` and `127.1:3000` open over http.
- **`PROWL_ALLOW`** applies the rule `grant_site` has: an entry such as `com`
  is ignored, and prowl says so on start.
- **Cancelling a call** (`notifications/cancelled`) stops it and sends no
  answer, as the protocol asks.
- **Profile lock** is an operating-system lock now: a reused pid or a
  container where every process is pid 1 no longer confuses it.
- **Chrome's sandbox stays on** unless it cannot start (then prowl says so in
  each answer) or prowl runs as root.
- A crashed page's tab is closed and the next step opens a new one; one odd
  browser event no longer stops prowl from tracking tabs.
- **Page text is marked as data** before console, dialog and blocked-URL lines,
  and in `read_logs` lists.
- Releases carry GitHub build attestations (`gh attestation verify`). A weekly
  workflow opens an issue when Chrome for Testing Stable moves;
  `scripts/pin-chrome.sh` computes the new checksums.
- The README lists the local forms prowl accepts and the traffic it does not
  check (prefetch, WebSockets, beacons, preconnect).
- **MCP 2026-07-28.** Clients of the new stateless revision work: they skip
  the handshake, name their version in each request's `_meta`, and can ask
  `server/discover` what the server supports. Clients of 2025-11-25 and
  earlier keep the `initialize` handshake as before. The server no longer
  claims `tools.listChanged`, which it never sent.
- **Chrome for Testing 159.0.8154.112** (was 159.0.8154.59), the current
  stable patch. It downloads once on first use; the old
  `~/.prowl/chrome-159.0.8154.59` folder can be deleted.

## 2.0.0 — 2026-12-11

prowl 2.0.0 is a Rust rewrite with the same six tools, parameters, settings
and answers.

- **One program, no Node.js.** Installed with `install.sh` / `install.ps1`,
  as a Claude Desktop bundle (`prowl.mcpb`), from the GitHub release, or with
  `cargo install prowl-mcp`. About 5 MB of memory besides the browser (1.x:
  150 MB). The npm package `@redfoxxo/prowl` stays at 1.x.
- **Chrome for Testing 159.0.8154.59** instead of Playwright's Chromium,
  downloaded on first use (or `prowl install`) into `~/.prowl`, checked
  against a SHA-256 written in prowl. One build serves the hidden and the
  shown window. The Playwright browsers in `~/.cache/ms-playwright` are no
  longer used.
- **The guard is one mechanism:** every new tab and iframe starts paused, and
  its document requests are intercepted before it runs, so first loads,
  redirect hops and popups are checked the same way. New tabs no longer load
  twice.
- New setting `PROWL_HOME` (default `~/.prowl`): the folder for the browser
  and the default profile and downloads folders.
- Wording that changed: a failed `exec_script` says `The script failed:
  Error: …` without `page.evaluate:`; `wait` for text that never appears says
  `"…" did not appear within N ms`; a step whose element stays hidden,
  moving or covered says which (`Timeout 5000ms exceeded: e12 is covered by
  <div class="overlay">`); `select` without a matching option fails at once
  with `no option "…"`; console arguments that are BigInts and elements read
  as `5n` and `body` instead of `undefined` and `JSHandle@node`.
- The browser's own favicon request is no longer listed as a failed request.

## 1.0.0 (2026-11-05)

- Tools: `read_page`, `read_logs`, `read_screenshot`, `act_page`,
  `grant_site`, `exec_script`.
- Local sites open freely; any other site only after `grant_site`, for the
  session. Pages and iframes are checked in the browser before any request is
  sent: links, redirects, popups and new tabs can't get around it. A new
  tab's first load is held until its redirect check is on. A tab that only
  shows a blocked page is closed.
- Pages as compact text with refs that stay stable while an element lives;
  passwords never shown.
- `act_page` answers with the page's changes, new console errors, failed
  requests and downloads; after a navigation, the new page. A disabled
  control fails at once instead of after a timeout.
- `act_page` `show` and `hide` open and close the browser window, keeping
  tabs and logins, so the user can sign in themselves.
- Downloads are saved to `PROWL_DOWNLOADS_DIR` and reported.
- `read_logs` shows one request with its payload and response body.
- Confirm and prompt dialogs are dismissed unless a step accepts them.
- One prowl process per profile; a second runs in a fresh in-memory profile.
- Chromium is downloaded on first use; `prowl install` does it ahead of time.
- `PROWL_ALLOW`, `PROWL_HEADED`, `PROWL_PROFILE_DIR`, `PROWL_DOWNLOADS_DIR`.
