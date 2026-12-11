#!/bin/sh
# Builds prowl.mcpb, the MCP Bundle Claude Desktop installs with one click and
# the MCP Registry lists, from a release's five binaries.
#
#   mcpb/build.sh <version> <folder with the release files> <output .mcpb>
#
# One bundle serves every system: the Windows binary, and both macOS and both
# Linux builds; launch.sh starts the right one on macOS and Linux.
set -eu

version=$1
assets=$2
out=$3
root=$(cd "$(dirname "$0")/.." && pwd)

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/server"
cp "$assets/prowl-windows-x64.exe" "$stage/server/prowl.exe"
for build in prowl-macos-arm64 prowl-macos-x64 prowl-linux-x64 prowl-linux-arm64; do
  cp "$assets/$build" "$stage/server/"
  chmod 755 "$stage/server/$build"
done
cp "$root/mcpb/launch.sh" "$stage/server/"
chmod 755 "$stage/server/launch.sh"
cp "$root/LICENSE" "$stage/"

# The version, and the tools as the server lists them (tests/golden/ pins that list).
jq --arg v "$version" --slurpfile golden "$root/tests/golden/tools.json" \
  '.version = $v | .tools = [$golden[0][] | { name, description }]' \
  "$root/mcpb/manifest.json" > "$stage/manifest.json"

mcpb="npx -y @anthropic-ai/mcpb@2.1.2"
$mcpb validate "$stage/manifest.json"
$mcpb pack "$stage" "$out"
