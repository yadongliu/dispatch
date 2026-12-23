#!/bin/sh
# Builds the macOS Keychain helper beside a dispatch binary: tools/build-keychain.sh <directory>
# Keychain items trust the exact helper that created them, so an existing helper is never replaced.
set -eu
[ $# -eq 1 ] && [ -d "$1" ] || { echo "Usage: $0 <directory of the dispatch binary>" >&2; exit 2; }
[ "$(uname)" = Darwin ] || { echo "The Keychain helper requires macOS. Environment references remain available." >&2; exit 1; }
output="$1/dispatch-keychain"
if [ -e "$output" ]; then
  echo "$output exists. Replacing it cuts off the items it saved. Remove it yourself to rebuild." >&2
  exit 1
fi
source="$(cd "$(dirname "$0")/.." && pwd)/native/keychain.swift"
cache="$(mktemp -d)"
trap 'rm -rf "$cache"' EXIT
/usr/bin/xcrun swiftc -module-cache-path "$cache" -O "$source" -o "$output"
