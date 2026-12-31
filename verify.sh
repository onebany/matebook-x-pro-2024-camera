#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --quiet --release --locked --target-dir target --bin gc2607-virtual-camera
exec timeout -k 5 45 target/release/gc2607-virtual-camera --verify "$@"
