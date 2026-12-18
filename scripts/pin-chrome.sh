#!/bin/sh
# Moves prowl to a Chrome for Testing version, or checks the version it names.
#
#   scripts/pin-chrome.sh [VERSION]   rewrite CHROME and the five SHA-256 in src/fetch.rs
#                                     (default: the Stable channel's version)
#   scripts/pin-chrome.sh --check     download the five zips of the pinned version and
#                                     compare each with the SHA-256 in src/fetch.rs
#   scripts/pin-chrome.sh --latest    print the Stable channel's version
#
# Needs curl and jq. About 1 GB is downloaded, except for --latest.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
fetch_rs=$root/src/fetch.rs
platforms="linux64 linux-arm64 mac-arm64 mac-x64 win64"
storage=https://storage.googleapis.com/chrome-for-testing-public

latest() {
  curl -fsSL https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions.json |
    jq -r '.channels.Stable.version'
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1
}

zip_sha256() { # version platform
  curl -fsSL "$storage/$1/$2/chrome-$2.zip" | sha256
}

pinned_version() {
  sed -n 's/^pub const CHROME: &str = "\(.*\)";/\1/p' "$fetch_rs"
}

pinned_sha256() { # platform: the line after the platform's name
  awk -v p="\"$1\"," '$1 == p { getline; gsub(/[ ",]/, ""); print; exit }' "$fetch_rs"
}

case "${1:-}" in
  --latest)
    latest
    ;;
  --check)
    version=$(pinned_version)
    failed=0
    for p in $platforms; do
      want=$(pinned_sha256 "$p")
      got=$(zip_sha256 "$version" "$p")
      if [ "$want" = "$got" ]; then
        echo "ok      $p $got"
      else
        echo "WRONG   $p: fetch.rs has $want, the zip of $version is $got"
        failed=1
      fi
    done
    exit "$failed"
    ;;
  *)
    version=${1:-$(latest)}
    current=$(pinned_version)
    if [ "$version" = "$current" ]; then
      echo "already on $version"
      exit 0
    fi
    # A profile a newer Chrome opened cannot be opened by an older one.
    newest=$(printf '%s\n%s\n' "$current" "$version" | sort -t. -k1,1n -k2,2n -k3,3n -k4,4n | tail -1)
    if [ "$newest" != "$version" ]; then
      echo "refusing to go back from $current to $version" >&2
      exit 1
    fi
    sums=$(mktemp)
    for p in $platforms; do
      echo "$p $(zip_sha256 "$version" "$p")" | tee -a "$sums"
    done
    awk -v version="$version" -v sums="$sums" '
      BEGIN { while ((getline line < sums) > 0) { split(line, f, " "); sum[f[1]] = f[2] } }
      /^pub const CHROME: &str = / { print "pub const CHROME: &str = \"" version "\";"; next }
      { print }
      { name = $1; gsub(/[",]/, "", name) }
      $1 ~ /^"[a-z0-9-]+",$/ && (name in sum) {
        getline
        sub(/"[0-9a-f]+"/, "\"" sum[name] "\"")
        print
      }
    ' "$fetch_rs" >"$fetch_rs.new"
    mv "$fetch_rs.new" "$fetch_rs"
    rm -f "$sums"
    echo "src/fetch.rs now names $version; update README.md and CHANGELOG.md, then run cargo test"
    ;;
esac
