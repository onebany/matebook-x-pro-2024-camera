#!/bin/sh
# Bootstrap only. All install stages and rollback are implemented in Rust.
set -eu
cd "$(dirname "$0")"
if [ "${1:-}" = rollback ] && [ -x target/release/gc2607-install ]; then
    exec sudo -- "$PWD/target/release/gc2607-install" "$@"
fi
if [ "$(id -u)" = 0 ]; then
    if [ -z "${SUDO_USER:-}" ] || [ "$SUDO_USER" = root ]; then
        echo 'Run ./install.sh as your desktop user; it will request sudo.' >&2
        exit 1
    fi
    # Compatibility with the original sudo ./install.sh invocation.
    build() { sudo -H -u "$SUDO_USER" -- "$@"; }
else
    build() { "$@"; }
fi
# Don't replace a working rustup installation when only GStreamer is missing.
if ! build cargo -V >/dev/null 2>&1 || ! build rustc -V >/dev/null 2>&1; then
    sudo apt-get install -y --no-install-recommends cargo rustc
fi
rust_version=$(build rustc -V | cut -d' ' -f2)
if ! dpkg --compare-versions "$rust_version" ge 1.94; then
    echo "Rust 1.94+ required (found $rust_version). Install it via https://rustup.rs/ and retry as your desktop user with the same arguments." >&2
    exit 1
fi
if ! command -v cc >/dev/null || ! gst-inspect-1.0 videotestsrc >/dev/null 2>&1 || ! pkg-config --exists 'gstreamer-app-1.0 >= 1.22' gstreamer-video-1.0; then
    sudo apt-get install -y --no-install-recommends build-essential pkg-config gstreamer1.0-tools gstreamer1.0-plugins-base libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
fi
build cargo build --release --locked --target-dir target
if [ "${1:-}" != rollback ]; then
    build timeout 12 target/release/gc2607-virtual-camera --selftest
fi
exec sudo -- "$PWD/target/release/gc2607-install" "$@"
