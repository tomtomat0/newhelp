#!/bin/sh
# Builds the relay for a Linux server into bin/relay-linux-amd64: one static
# file that runs on any x86-64 Linux. Run it from the repo root on Linux (or in
# WSL); it needs a musl C compiler (Debian, Ubuntu: apt install musl-tools).
# NEWHELP_VERSION is the version built in (default 0.0.0).
set -eu
target=x86_64-unknown-linux-musl
rustup target add "$target"
cargo build --release --locked --target "$target" -p nh-relay
mkdir -p bin
cp "target/$target/release/relay" bin/relay-linux-amd64
echo "Built bin/relay-linux-amd64."
