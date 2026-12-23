#!/usr/bin/env bash
# Takes the README screenshots in demo mode (invented servers only).
# Each run captures only HostForge's own window (PrintWindow on its HWND) and closes it.
# Usage: scripts/screenshots.sh [path-to-HostForge.exe]
set -euo pipefail
cd "$(dirname "$0")/.."
exe="${1:-${CARGO_TARGET_DIR:-target}/release/HostForge.exe}"
out=docs/screenshots
mkdir -p "$out"
shot() { # name view [--light]
  "$exe" --demo --screenshot "$out/$1.png" --view "$2" ${3:-}
  echo "$out/$1.png"
}
shot hosts hosts
shot terminal history
shot find find
shot split split
shot sftp sftp
shot hostkey hostkey
shot editor editor
shot keychain keychain
shot forwarding forwarding
shot settings settings
shot files files
shot files-conflict files-conflict
shot files-sync files-sync
shot files-beside files-beside
shot files-light files --light
shot hosts-light hosts --light
shot terminal-light history --light
shot keychain-light keychain --light
