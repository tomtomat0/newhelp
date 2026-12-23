#!/usr/bin/env bash
# Builds NewHelp for Linux into dist/: NewHelp-linux-amd64 (the program for the
# PC that gets help), supporter-linux-amd64 and relay-linux-amd64, each one
# static file that runs on any x86-64 Linux. Run it on Linux or in WSL:
#   scripts/build-linux.sh
#   NEWHELP_RELAY=wss://relay.example.com scripts/build-linux.sh   # optional, baked in
#   scripts/build-linux.sh --version 1.4.0
# It needs Rust and a C compiler for musl (Debian, Ubuntu: apt install musl-tools).
# Without NEWHELP_RELAY, NewHelp-linux-amd64 works in the local network only (or
# with --relay URL).
# --version (or NEWHELP_VERSION) is the program version major.minor.patch
# built into every program; without either it is 0.0.0.
# A build with a version has the public release key in release.pub built in:
# the programs update themselves to releases signed with that key.
# NEWHELP_RELEASE_PUB is used instead, if set. A build without a version (for
# development) never updates.
# --release (needs --version other than 0.0.0, the public key and
# NEWHELP_RELEASE_KEY, the path of release.key) also signs the update manifest:
# dist/release/manifest-linux.json and dist/release/helper-linux-amd64, to be
# put in the relay's updates folder. GitHub releases are made by
# .github/workflows/release.yml.
set -euo pipefail

target=x86_64-unknown-linux-musl
out=dist
max_update=$((32 << 20)) # MAX_SIZE in crates/update/src/manifest.rs

fail() {
    echo "build-linux.sh: $*" >&2
    exit 1
}

version=${NEWHELP_VERSION:-}
release=
while [ $# -gt 0 ]; do
    case $1 in
        --version)
            [ $# -ge 2 ] || fail '--version needs a version, such as 1.4.0.'
            version=$2
            shift
            ;;
        --version=*) version=${1#*=} ;;
        --release) release=1 ;;
        *) fail "unknown option '$1' (want --version V, --release)." ;;
    esac
    shift
done
version=${version:-0.0.0}
# As nh_core::version::parse accepts: three numbers 0-99999, nothing else.
[[ $version =~ ^[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}$ ]] ||
    fail "invalid version '$version': want major.minor.patch, three numbers 0-99999, such as 1.4.0."

key=${NEWHELP_RELEASE_KEY:-}
[ -z "$key" ] || key=$(realpath -m -- "$key")
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

# The release public key: base64 of 32 bytes, nothing else.
pub=${NEWHELP_RELEASE_PUB:-}
if [ -z "$pub" ] && [ "$version" != 0.0.0 ] && [ -f release.pub ]; then
    pub=$(tr -d '[:space:]' < release.pub)
fi
[[ -z $pub || $pub =~ ^[A-Za-z0-9+/]{43}=$ ]] ||
    fail 'NEWHELP_RELEASE_PUB (or release.pub) is not a release public key (base64 of 32 bytes).'
if [ -n "$release" ]; then
    [ "$version" != 0.0.0 ] || fail '--release needs --version (or NEWHELP_VERSION) other than 0.0.0.'
    [ -n "$pub" ] || fail '--release needs release.pub or NEWHELP_RELEASE_PUB (the public release key).'
    [ -n "$key" ] || fail '--release needs NEWHELP_RELEASE_KEY (the path of release.key).'
    [ -f "$key" ] || fail "NEWHELP_RELEASE_KEY: $key not found."
fi

command -v cargo > /dev/null || PATH=$HOME/.cargo/bin:$PATH
command -v cargo > /dev/null || fail 'cargo not found: install Rust from https://rustup.rs.'
command -v readelf > /dev/null || fail 'readelf not found: install binutils.'
command -v musl-gcc > /dev/null || command -v x86_64-linux-musl-gcc > /dev/null ||
    fail 'there is no C compiler for musl: install musl-tools.'
[ -n "${NEWHELP_RELAY:-}" ] ||
    echo 'NEWHELP_RELAY is not set: the helper works in the local network, and over the internet only with --relay URL.'
if command -v rustup > /dev/null; then rustup target add "$target"; fi

# What an earlier build left is not taken for this one's if it fails.
rm -rf "$out/release" "$out/NewHelp-linux-amd64" "$out/supporter-linux-amd64" "$out/relay-linux-amd64"
packages=(-p helper -p supporter -p nh-relay)
[ -z "$release" ] || packages+=(-p nhsign)
# The crates read these two and NEWHELP_RELAY when they are compiled.
NEWHELP_VERSION=$version NEWHELP_RELEASE_PUB=$pub \
    cargo build --release --locked --target "$target" --target-dir "${CARGO_TARGET_DIR:-target}" "${packages[@]}"
built=${CARGO_TARGET_DIR:-target}/$target/release

# One file that needs nothing of the PC it runs on, not even a loader.
check_static() {
    local header parts
    header=$(LC_ALL=C readelf -hW "$1")
    parts=$(LC_ALL=C readelf -ldW "$1")
    [[ $header =~ Class:\ +ELF64 && $header =~ Machine:\ +Advanced\ Micro\ Devices\ X86-64 ]] ||
        fail "$1 is not a program for x86-64."
    [[ ! $parts =~ INTERP|\(NEEDED\) ]] || fail "$1 is not static: it needs libraries of the PC."
}

for name in helper:NewHelp supporter:supporter relay:relay; do
    program=$built/${name%:*}
    check_static "$program"
    # The relay does not update itself.
    if [ "$name" != relay:relay ] && [ "$(stat -c %s "$program")" -gt "$max_update" ]; then
        fail "$program is larger than an update may be ($max_update bytes): installed programs would refuse it."
    fi
done
[ "$("$built/supporter" version)" = "$version" ] || fail "the version $version did not get into the programs."
mkdir -p "$out"
install -m 0755 "$built/helper" "$out/NewHelp-linux-amd64"
install -m 0755 "$built/supporter" "$out/supporter-linux-amd64"
install -m 0755 "$built/relay" "$out/relay-linux-amd64"

if [ -n "$release" ]; then
    dir=$out/release
    # A failure leaves nothing here that could be published.
    trap 'rm -rf "$dir"' EXIT
    mkdir "$dir"
    install -m 0755 "$out/NewHelp-linux-amd64" "$dir/helper-linux-amd64"
    "$built/nhsign" sign --key "$key" --product helper-linux --exe "$dir/helper-linux-amd64" \
        --version "$version" --out "$dir/manifest-linux.json"
    # Also proves the key matches the public key built into the programs.
    "$built/nhsign" verify --pub "$pub" --product helper-linux --manifest "$dir/manifest-linux.json" \
        --exe "$dir/helper-linux-amd64"
    trap - EXIT
    echo "Release files for the relay's updates folder: $dir (helper-linux-amd64, manifest-linux.json)."
fi

echo "Built version $version."
(cd "$out" && du -h --apparent-size -- *-linux-amd64)
