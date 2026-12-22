# prowl 🦊

[![CI](https://github.com/RedFoxxo/prowl/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/RedFoxxo/prowl/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/RedFoxxo/prowl)](https://github.com/RedFoxxo/prowl/releases/latest)
[![MCP Registry](https://img.shields.io/badge/MCP_Registry-io.github.RedFoxxo%2Fprowl-blue)](https://registry.modelcontextprotocol.io/v0/servers?search=io.github.RedFoxxo/prowl)
[![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20macOS-lightgrey)](#-install)
[![License: MIT](https://img.shields.io/github/license/RedFoxxo/prowl)](LICENSE)

A token-lean browser [MCP](https://modelcontextprotocol.io) server. Your AI
assistant tests your local apps freely, and opens any other site only after
you allow it. Pages are read as compact text; pictures are available, but only
on demand and size-capped.

prowl drives its own copy of
[Chrome for Testing](https://googlechromelabs.github.io/chrome-for-testing/)
over the Chrome DevTools Protocol, through a pipe (no debugging port is
opened). It is one small program: no Node.js, no Playwright.

Releases are listed in [CHANGELOG.md](CHANGELOG.md).

## ✨ Why prowl

- 🏠 **Local apps open freely:** `localhost`, `*.localhost`, all of
  `127.0.0.0/8` (`127.0.0.1`), `0.0.0.0` and `::1`, on any port. Other ways of
  writing a local address, such as `[::ffff:127.0.0.1]` or `[::]`, are treated
  as another site.
- 🛂 **Every other site needs your yes.** The assistant must call
  `grant_site`, which your client asks you to approve. The site and its
  subdomains then stay allowed until the session ends. The check runs inside
  the browser before any request is sent, for pages, iframes, links,
  redirects, popups and new tabs alike. A client that supports MCP
  elicitation is also asked by prowl itself (see
  [Asking you](#asking-you-through-the-client)), whatever its approval rules say.
- 🤏 **Small answers.** After an action you get what changed on the page (or
  the new page after a navigation), plus new console errors, failed requests
  and downloads, instead of the whole page again. A GitHub repository page is
  about 10K characters, against 25K for Playwright MCP's snapshot.
- 🔑 **You sign in yourself.** `act_page` `show` opens the browser window so
  you can type your own password; `hide` puts it back in the background.
- 🪶 **One small program.** About 5 MB of memory besides the browser (the
  Node.js prowl 1.x took 150 MB).

## 🚀 Quick start

1. 📦 **Install prowl:** Linux and macOS
   `curl -fsSL https://raw.githubusercontent.com/RedFoxxo/prowl/main/install.sh | sh`,
   Windows (PowerShell)
   `irm https://raw.githubusercontent.com/RedFoxxo/prowl/main/install.ps1 | iex`.
2. 🔌 **Connect your client** and **set the approval rules**: see
   [Connect your client](#-connect-your-client). `grant_site` must ask you.
3. Ask your assistant "open localhost:4200 and check the login form".

## 📦 Install

| Way | For |
|---|---|
| [Install script](#install-script) | Linux, macOS, Windows: the usual way |
| [Claude Desktop bundle](#claude-desktop) | Claude Desktop, nothing else to install |
| [By hand](#by-hand) | Downloading the file yourself |
| [From source](#from-source-or-docker) | Rust users, or a Docker image |

### Install script

```sh
# Linux and macOS
curl -fsSL https://raw.githubusercontent.com/RedFoxxo/prowl/main/install.sh | sh
```

```powershell
# Windows, in PowerShell
irm https://raw.githubusercontent.com/RedFoxxo/prowl/main/install.ps1 | iex
```

The script downloads the file for your system from the
[latest release](https://github.com/RedFoxxo/prowl/releases/latest), checks it
against the release's `SHA256SUMS`, and installs `prowl` in `~/.local/bin`
(Windows: `%LOCALAPPDATA%\Programs\prowl`). If that folder isn't on your
`PATH`, it adds it: log out and back in (Windows: open a new terminal), then
check with `prowl --version`.

It then runs `prowl install`, which downloads
[the browser](#-the-browser-prowl-downloads).

🔄 **Update:** run the same line again.

⚙️ **Options**, set for the script:

| Variable | Effect |
|---|---|
| `PROWL_VERSION` | Install a given release, e.g. `PROWL_VERSION=2.1.0` |
| `PROWL_INSTALL_DIR` | Install into another folder |
| `PROWL_NO_MODIFY_PATH=1` | Leave your `PATH` alone |

### Claude Desktop

Download `prowl.mcpb` from the
[latest release](https://github.com/RedFoxxo/prowl/releases/latest) and open
it, or drag it into **Settings → Extensions**. Claude Desktop runs prowl from
the bundle; the browser downloads on the first page.

### By hand

Download the file for your system from the
[latest release](https://github.com/RedFoxxo/prowl/releases/latest) into a
folder on your `PATH` and rename it to `prowl` (`prowl.exe` on Windows):

| System | File |
|---|---|
| 🐧 Linux x64 | `prowl-linux-x64` |
| 🐧 Linux arm64 | `prowl-linux-arm64` |
| 🍎 macOS Apple silicon | `prowl-macos-arm64` |
| 🍎 macOS Intel | `prowl-macos-x64` |
| 🪟 Windows x64 | `prowl-windows-x64.exe` |

On Linux and macOS, make it executable: `chmod +x prowl`. Then run
`prowl install` once, or let the first page download the browser.

Every release file carries a GitHub build attestation, which proves it was
built by this repository's release workflow. Check one with the GitHub CLI:

```sh
gh attestation verify prowl-linux-x64 --repo RedFoxxo/prowl
```

`SHA256SUMS` in the release lists the checksums too.

### From source or Docker

- 🦀 With Rust: `cargo install prowl-mcp --locked` (the crate is `prowl-mcp`;
  the program is `prowl`), or
  `cargo install --git https://github.com/RedFoxxo/prowl --tag v2.1.0 --locked`.
- 🐳 Docker: `docker build -t prowl .` in a clone. The image lists the tools,
  which is what MCP directories need; it is an Alpine image, where Chrome for
  Testing does not run, so install prowl on the machine that browses.

### 📥 The browser prowl downloads

prowl names one version of Chrome for Testing and downloads it from Google's
Chrome for Testing storage the first time it opens a page (or when you run
`prowl install`). The zip is checked against a SHA-256 written in prowl
before it is unpacked.

| Browser | Download | Kept in |
|---|---|---|
| Chrome for Testing 159.0.8154.112 | about 210 MB | `~/.prowl/chrome-159.0.8154.112` (or `PROWL_HOME`) |

A new prowl release may name a newer version; the old folder can then be
deleted. On Linux, Chrome needs the usual desktop libraries (NSS, GTK and the
like), which desktop distributions have.

## ⚙️ Settings

| Variable | Default | Purpose |
|---|---|---|
| `PROWL_ALLOW` | none | Sites always allowed besides local ones, comma separated, e.g. a staging server |
| `PROWL_HEADED` | off | `1` starts with the browser window shown |
| `PROWL_PROFILE_DIR` | `~/.prowl/profile` | Browser profile kept between sessions (logins, cookies) |
| `PROWL_DOWNLOADS_DIR` | `~/.prowl/downloads` | Where downloads are saved; a name already there gets ` (1)` |
| `PROWL_UPLOAD_DIR` | the working directory | The only folder `act_page` `upload` may read files from (links are resolved first). `/` and your home folder are refused as that folder: set it when your client starts prowl there |
| `PROWL_HOME` | `~/.prowl` | prowl's folder: the browser, and the default profile and downloads folders |

The profile is prowl's own, never your personal browser. If another prowl
session is already using it, the new one runs in a fresh in-memory profile and
says so. Without a screen (for example over SSH), `show` says so and the
browser keeps running hidden.

## 🔌 Connect your client

### Claude Code

```sh
claude mcp add --scope user prowl -- prowl
```

Then the approval rules in `~/.claude/settings.json`. **`grant_site` must ask
you**, otherwise the assistant can allow sites by itself:

```json
{
  "permissions": {
    "allow": ["mcp__prowl__read_*", "mcp__prowl__act_*"],
    "ask": ["mcp__prowl__grant_*"],
    "deny": ["mcp__prowl__exec_*"]
  }
}
```

### omp

In `tools.approval`: allow `mcp__prowl_read_page`, `mcp__prowl_read_logs`,
`mcp__prowl_read_screenshot` and `mcp__prowl_act_page`; set
`mcp__prowl_grant_site: prompt` and `mcp__prowl_exec_script: deny`.

### Other MCP clients

Any client that starts local (stdio) servers works:

```json
{
  "mcpServers": {
    "prowl": { "command": "prowl" }
  }
}
```

Allow the `read_` and `act_` tools, ask before `grant_site`, deny
`exec_script`.

## 🧰 Tools

| Tool | What it does |
|---|---|
| `read_page` | The page as text: headings, lists, table rows, controls as `[e12 button "Save" disabled]` with state and value. Hidden elements left out |
| `read_logs` | Console errors, page errors and failed requests since the page loaded; every request; one request with payload and response body |
| `read_screenshot` | A picture of the viewport or one element, longest side 1024px by default, with its token cost |
| `act_page` | Steps in order: goto, click, fill, type, press, select, check, hover, upload, scroll, wait, back, reload, tabs, dialogs, show/hide the window, network mocks, blocks, offline and throttling |
| `grant_site` | Allow a site that is not local, for this session |
| `exec_script` | Run JavaScript in the page |

Tool names start with their tier (`read_`, `act_`, `grant_`, `exec_`), so
client approval rules can allow reading and acting, ask before `grant_site`
and block `exec_script`. The six tools cost about 6,000 characters of tool
list on every request.

### Asking you through the client

When your client declares the MCP `elicitation` capability (in `initialize`
for 2025-11-25 and earlier; in each request's `_meta` client capabilities for
2026-07-28), `grant_site` shows you a form before anything is allowed: the
host, the reason the assistant gave (`reason`, optional) and the choice
*Allow for this session* or *Deny*. Only an accepted "allow" opens the site;
decline, cancel, an error or a closed client allow nothing, and the assistant
is told so. Older clients keep the behaviour above: your approval rules on
`grant_site` are the only consent. Keep them on anyway.

### Testing a page's network

`act_page` steps change the network of the current tab only, until
`reset_network` or until the tab closes:

```json
{"do":"mock","url":"/api/orders","status":500,"body":"{\"error\":\"down\"}"}
{"do":"block","url":"analytics*.js"}
{"do":"offline"}
{"do":"throttle","ms":800,"kbps":200}
{"do":"reset_network"}
```

`url` is text the request URL contains; `*` stands for any characters. The
newest matching rule wins. A mocked request is answered inside the browser and
never reaches the server; mocks add permissive CORS headers unless you set
`access-control-allow-origin`. A mock never opens a site that is not allowed:
the page check runs first, for mocked pages too. A mock answers pages, `fetch` and
XHR calls, preflights, beacons, event streams, images, fonts and media; scripts,
style sheets and workers are never mocked, and a mocked page runs no scripts
(prowl adds a `Content-Security-Policy` to it). Rules are lost when prowl
restarts the browser to show or hide the window.

## ⚠️ Limits

- Content inside iframes isn't read or acted on; the frame is listed. Iframes
  from sites you haven't allowed aren't loaded at all.
- Images, scripts, styles and API calls a page makes to other servers are not
  checked, otherwise most sites break. Only pages and iframes are. That also
  leaves WebSockets, workers, `sendBeacon`, `<a ping>`, `<link rel=prefetch>`
  and `preconnect` or `dns-prefetch` hints (which reveal the host name to
  DNS), so a page you opened can still contact other servers; prerendering a
  page of a site that is not allowed is blocked. Downloads, forms, `<object>`,
  `<embed>` and `<meta refresh>` navigations are checked.
- Some sites (for example npmjs.com behind Cloudflare) show a bot check to a
  hidden browser. Use `show`, pass the check in the window, then go on.
- A page that itself runs what it fetches (htmx, Turbo, jQuery's `.load()`,
  `eval`) also runs scripts in mocked data. That needs such a page on a site
  that is already open to prowl.
- `exec_script` runs with the page's own network access, so it can reach any
  site. That's why the suggested rules deny it.
- Page text is untrusted: a site can contain text written to steer an
  assistant. prowl marks page content as data, and the consent rule keeps it
  from opening new sites, but it doesn't stop an assistant from acting on an
  allowed site. Keep approval prompts on for anything that matters.
- Chrome keeps its sandbox on. Where it cannot start (as root, in many
  containers, on systems that restrict user namespaces such as Ubuntu 24.04),
  prowl starts it again without the sandbox and says so in each answer.
- `PROWL_ALLOW` entries that are not one site (for example `com`) are ignored,
  and prowl says so when it starts. A grant of `github.io` or `co.uk` covers
  every site below it: grant the site you mean.
- If a page's process crashes, its tab is closed and the next step opens a new
  one.

## License

MIT. `src/keys.rs` is ported from Playwright (Apache-2.0); its notice is in
the file.
