#!/usr/bin/env bash
# Runs the tests on Linux with everything they can use, and fails if the tests
# of the windows were skipped. Run it from anywhere in the repo:
#   scripts/test-linux.sh                 # all of them
#   scripts/test-linux.sh -p nh-winui     # options for cargo test
# They need (Debian, Ubuntu): apt install xvfb dbus-daemon fonts-dejavu-core desktop-file-utils
# They open their windows on a screen of their own, not on yours.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
for c in Xvfb dbus-daemon desktop-file-validate; do
    command -v "$c" > /dev/null || {
        echo "test-linux.sh: $c not found: apt install xvfb dbus-daemon fonts-dejavu-core desktop-file-utils" >&2
        exit 1
    }
done
[ $# -gt 0 ] || set -- --workspace
log=$(mktemp)
trap 'rm -f "$log"' EXIT
# A test that can't run here says so in its output and passes.
cargo test --locked --no-fail-fast "$@" -- --show-output 2>&1 | tee "$log"
if grep -E '^skipped: .*(Xvfb|dbus-daemon|desktop-file-validate)' "$log"; then
    echo 'test-linux.sh: tests that need the above were skipped.' >&2
    exit 1
fi
