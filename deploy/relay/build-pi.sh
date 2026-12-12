#!/usr/bin/env bash
# Builds agent-relay for a 64-bit Raspberry Pi: one static binary (musl), no glibc/Python/Node needed on
# the Pi, size-optimized (release-min). Run in WSL/Linux; only needs: rustup target add aarch64-unknown-linux-musl
#   ./deploy/relay/build-pi.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/agent-relay-target}"   # Linux filesystem: much faster than /mnt
# Rust's bundled lld and musl CRT link it fully static: no aarch64 cross gcc required.
LLD="$(find "$(rustc --print sysroot)" -name rust-lld -path '*bin*' | head -1)"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$LLD"
export RUSTFLAGS="-C linker-flavor=ld.lld -C link-self-contained=yes"
cargo build --profile release-min --locked -p agent-relay --target aarch64-unknown-linux-musl
mkdir -p deploy/relay/out
cp "$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release-min/agent-relay" deploy/relay/out/agent-relay
# everything the Pi needs, side by side (start agent-relay from that folder so it finds relay.yml)
cp deploy/relay/relay.yml deploy/relay/out/
echo "deploy/relay/out/: agent-relay ($(du -h deploy/relay/out/agent-relay | cut -f1), static aarch64), relay.yml"
