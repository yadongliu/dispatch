#!/bin/sh
# Tests the helper with a temporary keychain. Touches no installed helper and no existing keychain.
set -eu
[ "$(uname)" = Darwin ] || { echo "Keychain integration requires macOS." >&2; exit 1; }
native="$(cd "$(dirname "$0")/.." && pwd)/native"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
build() { /usr/bin/xcrun swiftc -module-cache-path "$work/cache" "$@"; }
build -D DISPATCH_TEST_KEYCHAIN "$native/keychain.swift" -o "$work/test-helper"
build -O "$native/keychain.swift" -o "$work/release-helper"
build "$native/keychain-test.swift" -o "$work/test"
"$work/test" "$work/test-helper" "$work/release-helper"
