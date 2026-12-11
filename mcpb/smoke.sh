#!/bin/sh
# Starts prowl from a bundle the way Claude Desktop does on macOS and Linux,
# under its worst known conditions: every file extracted as 0600 (no execute
# bit) and, on macOS, with the download's quarantine flag. Passes when the
# server answers tools/list with the released tools, names and descriptions
# as in tests/golden/tools.json. prowl starts the browser (and downloads it)
# only on the first tool call, so this downloads nothing.
#
#   mcpb/smoke.sh <prowl.mcpb>
set -eu

bundle=$1
root=$(cd "$(dirname "$0")/.." && pwd)
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
unzip -q "$bundle" -d "$dir"
find "$dir" -type f -exec chmod 600 {} +
if [ "$(uname -s)" = Darwin ]; then
  find "$dir" -type f -exec xattr -w com.apple.quarantine "0081;$(date +%s);Claude;" {} \;
fi

expected=$(jq -c '[.[] | { name, description }]' "$root/tests/golden/tools.json")
answer=$(
  {
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}'
    printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
    sleep 2
  } | PROWL_HOME="$dir/home" /bin/sh "$dir/server/launch.sh"
)
tools=$(printf '%s\n' "$answer" | jq -sc '[.[] | select(.id == 2)][0].result.tools // [] | [.[] | { name, description }]')
if [ "$tools" != "$expected" ]; then
  echo "mcpb/smoke.sh: tools/list differs from tests/golden/tools.json; got: $answer" >&2
  exit 1
fi
echo "bundle ok: $(printf '%s\n' "$tools" | jq length) tools on $(uname -s) $(uname -m)"
