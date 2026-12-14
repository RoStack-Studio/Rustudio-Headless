#!/usr/bin/env bash
# The Studio build this fork is pinned to (headless/studio-version) against
# the one Roblox ships now. Exit 0: same; 10: Roblox has a newer build.
#   scripts/studio-version.sh          report
#   scripts/studio-version.sh --pin    pin the current build (then test it)
set -euo pipefail
cd "$(dirname "$0")/.."
pinned=$(head -1 headless/studio-version)
answer=$(curl -fsS https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64)
current=$(sed -n 's/.*"clientVersionUpload":"\(version-[0-9a-f]*\)".*/\1/p' <<<"$answer")
label=$(sed -n 's/.*"version":"\([0-9.]*\)".*/\1/p' <<<"$answer")
[ -n "$current" ] || { echo "couldn't read Roblox's version answer: $answer" >&2; exit 2; }
echo "pinned:  $pinned"
echo "roblox:  $current ($label)"
if [ "$pinned" = "$current" ]; then echo "up to date"; exit 0; fi
if [ "${1:-}" = "--pin" ]; then
  echo "$current" > headless/studio-version
  echo "pinned $current: build the image and run the place checks before releasing it"
  exit 0
fi
echo "Roblox has a newer Studio build"
exit 10
