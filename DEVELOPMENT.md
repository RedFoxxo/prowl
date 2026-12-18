# Developing prowl

`CLAUDE.md` holds the architecture and the rules every change keeps. Read it
before changing behaviour.

## Commands

prowl is a Rust crate (stable Rust, 1.89 or newer).

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                # starts real headless Chrome for Testing
cargo build --release     # target/release/prowl
```

TLS and SHA-256 come from aws-lc-rs, which compiles C: install a C compiler (and
cmake on some systems). Static musl builds set `CC_<target>=musl-gcc`
(`musl-tools`); clang with glibc headers fails to link. The Dockerfile adds
`build-base cmake perl` for Alpine.

Run them before every commit. The tests use the pinned Chrome for Testing in
`PROWL_HOME` (default `~/.prowl`) and download it there first when it is
missing (209 MB, once); `prowl install` does the same ahead of time. CI
(`.github/workflows/ci.yml`) runs the same on every push to `main` and
`stable` and on pull requests, with `cargo test` on Linux, macOS and Windows;
it caches the browser per system, keyed on `src/fetch.rs`.

To try a build, point your MCP client at `target/release/prowl` instead of the
installed `prowl`. Both use the same downloaded browser and, unless
`PROWL_PROFILE_DIR` says otherwise, the same profile: a second session gets a
fresh in-memory profile and says so.

## Golden tools.json

`tests/golden/tools.json` is the released `tools/list`: names, descriptions,
schemas and annotations are a contract with clients' approval rules and with
every model prompt, so a change there is deliberate. `mcpb/build.sh` copies
the names and descriptions into the bundle's manifest, and `mcpb/smoke.sh`
compares a built bundle's `tools/list` with it.

## Moving to a new Chrome for Testing

The version, the SHA-256 of each system's zip and the executable's path inside
it are in `src/fetch.rs`.

1. Pick the version: the `Stable` channel of
   <https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json>
   lists it with the zip URLs (`downloads.chrome`, one per platform). Only
   move forward: a profile a newer Chrome has opened cannot be opened by an
   older one, so going back breaks every user's saved logins.
2. Compute the five checksums. `scripts/pin-chrome.sh` does steps 1 to 3 (it
   moves `src/fetch.rs` to the Stable version; `--check` downloads the five
   zips of the pinned version and compares them, which a weekly workflow
   (`.github/workflows/upstream.yml`) also does). By hand:

   ```sh
   v=159.0.8154.112
   for p in linux64 linux-arm64 mac-arm64 mac-x64 win64; do
     echo "$p $(curl -fsSL "https://storage.googleapis.com/chrome-for-testing-public/$v/$p/chrome-$p.zip" | sha256sum | cut -d' ' -f1)"
   done
   ```

3. Change `CHROME` and the checksums in `src/fetch.rs`. Check that the zips
   still hold the executables at the paths written there, and update the
   download size in the progress line if it moved.
4. `cargo test` (it downloads the new version into `PROWL_HOME`). CI's cache
   key follows `src/fetch.rs`, so it downloads the new version once per system.
5. Update the version in `README.md` and the changelog. Old
   `~/.prowl/chrome-*` folders stay on users' machines; say in the changelog
   that they can be deleted.

## Measuring tools/list

The tool list costs context on every request. Measure it after changing a
description or a schema:

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"size","version":"0"}}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  | target/release/prowl 2>/dev/null | tail -1 | jq -c '.result.tools' | wc -c
```

## Branches

| Branch | Purpose |
|---|---|
| `main` | Development. All work happens here. |
| `stable` | The default branch: the released state. Only the release workflow moves it. |

## Releasing

1. Bump `version` in `Cargo.toml` (the only place it lives: `prowl --version`
   and `serverInfo.version` read it) and run `cargo build` so `Cargo.lock`
   follows. Turn `## Unreleased` in `CHANGELOG.md` into
   `## X.Y.Z — YYYY-MM-DD` (the workflow looks for `^## X.Y.Z — `).
2. Commit on `main`, tag `vX.Y.Z`, push both.
3. The `release` workflow checks that the tag matches `Cargo.toml` and the
   changelog, runs the CI checks on the tag, builds the five binaries and
   `prowl.mcpb` (`mcpb/build.sh`), starts the bundle on Linux and macOS
   (`mcpb/smoke.sh`), publishes a GitHub Release with the files, `SHA256SUMS`
   and the changelog section, moves `stable` to the release, then publishes
   `server.json` to the MCP Registry with the new version, bundle URL and
   checksum.
4. `cargo publish` puts the crate `prowl-mcp` on crates.io (needs the
   crates.io sign-in; not automated).
5. Glama: put the release commit (`git rev-parse 'vX.Y.Z^{commit}'`) in
   **Pinned commit SHA** on the Glama admin page, save, then build and release
   (see below).

`mcpb/manifest.json` is the bundle's manifest; the build adds the version and
the tool list. The bundle holds every build: the Windows binary, both macOS
builds and both Linux builds. On macOS and Linux it starts
`/bin/sh server/launch.sh`, never a binary directly (mcpb issue #294: files
extracted without the execute bit, quarantine flag on macOS); `launch.sh`
picks the build by `uname -s` and `uname -m`. `mcpb/smoke.sh <prowl.mcpb>`
unpacks the bundle with every file 0600 (and the quarantine flag on macOS),
starts it through `launch.sh` and expects `tools/list` to equal
`tests/golden/tools.json`; it downloads no browser.

Asset names (`prowl-linux-x64`, `prowl-linux-arm64`, `prowl-macos-x64`,
`prowl-macos-arm64`, `prowl-windows-x64.exe`, plus `prowl.mcpb` and
`SHA256SUMS`) are a contract with `install.sh`, `install.ps1` and installers
built on them: never rename them. Linux builds are static (musl); the browser
they start is Chrome for Testing's own glibc build.

Version and name places: `Cargo.toml` (version, crate `prowl-mcp`), the
changelog heading and the tag. `server.json` and `mcpb/manifest.json` carry
`0.0.0` placeholders the workflow fills in; `MCP_PUBLISHER_VERSION` in
`release.yml` and the mcpb version in `mcpb/build.sh` are bumped by hand.

## Install scripts

`install.sh` (Linux, macOS) and `install.ps1` (Windows PowerShell 5.1+)
download a release file, check it against `SHA256SUMS`, install it, and run
`prowl install` so the browser is there before the first tool call (a failed
download only prints a note: prowl tries again on first use). Users run them
from `main`:

```sh
curl -fsSL https://raw.githubusercontent.com/RedFoxxo/prowl/main/install.sh | sh
irm https://raw.githubusercontent.com/RedFoxxo/prowl/main/install.ps1 | iex
```

Default folders: `~/.local/bin`, or `%LOCALAPPDATA%\Programs\prowl` on
Windows. `PROWL_VERSION`, `PROWL_INSTALL_DIR` and `PROWL_NO_MODIFY_PATH` are a
contract with installers built on the scripts. CI runs both against the latest
release on Linux, macOS and Windows, twice each.

## Glama

Glama lists prowl from `stable` and only reads `tools/list`, which starts no
browser. It does not build the repository's `Dockerfile` (that one is for
`docker build` users); its image comes from the form at
<https://glama.ai/mcp/servers/RedFoxxo/prowl/admin/dockerfile>:

| Field | Value |
|---|---|
| Pinned commit SHA | `git rev-parse 'vX.Y.Z^{commit}'` |
| Placeholder parameters | `{}` |
| CMD arguments | `["mcp-proxy", "--", "prowl"]` |

Build steps:

```json
[
  "apt-get update && apt-get install -y --no-install-recommends build-essential ca-certificates curl && rm -rf /var/lib/apt/lists/*",
  "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --profile minimal",
  ". \"$HOME/.cargo/env\" && cargo build --release --locked",
  "install -m 0755 target/release/prowl /usr/local/bin/prowl"
]
```

Environment variables JSON schema:

```json
{
  "type": "object",
  "properties": {
    "PROWL_ALLOW": { "type": "string", "description": "Sites always allowed besides local ones, comma separated, e.g. a staging server" },
    "PROWL_HEADED": { "type": "string", "description": "1 starts with the browser window shown" },
    "PROWL_PROFILE_DIR": { "type": "string", "description": "Browser profile kept between sessions: logins, cookies (default <PROWL_HOME>/profile)" },
    "PROWL_DOWNLOADS_DIR": { "type": "string", "description": "Where downloads are saved (default <PROWL_HOME>/downloads)" },
    "PROWL_UPLOAD_DIR": { "type": "string", "description": "The only folder act_page upload may read files from (default: the working directory)" },
    "PROWL_HOME": { "type": "string", "description": "Folder for the browser prowl downloads and its default profile and downloads folders (default ~/.prowl)" }
  }
}
```
