#!/usr/bin/env bash
#
# Huawei MateBook X Pro 2024 — GalaxyCore GC2607 camera (Intel IPU6, Meteor Lake)
# on Ubuntu 26.04, exposed as an on-demand virtual webcam "GC2607 Virtual Camera".
#
#   sudo ./install.sh            # everything (first run builds Intel CamHAL: 10-20 min)
#   sudo ./install.sh service    # only the virtual-camera service + system configs
#
# Stages: packages sources dkms firmware hal service   (any subset, in this order)
#
# Sources are pinned upstream commits, cloned into $SRC. Nothing depends on this
# repository's checkout after installation.
set -euo pipefail

[[ $EUID -eq 0 ]] || { echo "run as root: sudo $0" >&2; exit 1; }

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC="${SRC:-/usr/local/src/matebook-camera}"
PREFIX="${PREFIX:-/opt/gc2607-ipu6}"
JOBS="${JOBS:-$(nproc)}"

GC2607_REPO=https://github.com/AlexDaichendt/gc2607-camera-linux.git
GC2607_REF=5febb7200c3b2b8414839b1645e0bb8210cf1999
BINS_REPO=https://github.com/intel/ipu6-camera-bins.git
BINS_REF=30e87664829782811a765b0ca9eea3a878a7ff29
ICAMERASRC_REPO=https://github.com/intel/icamerasrc.git
ICAMERASRC_REF=7517af78f49a18dde6de86042055aa14ebe6d184

BRINGUP="$SRC/gc2607-camera-linux"
HAL="$BRINGUP/third_party/ipu6-camera-hal"
BINS="$SRC/ipu6-camera-bins"
ICAMERASRC="$SRC/icamerasrc"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }

fetch() { # url ref dir
    if [[ -d "$3/.git" ]]; then
        git -C "$3" fetch -q origin
    else
        git clone -q "$1" "$3"
    fi
    git -C "$3" checkout -q "$2"
}

apply_once() { # dir patch
    git -C "$1" apply --reverse --check "$2" 2>/dev/null && return 0
    git -C "$1" apply "$2"
}

dkms_reinstall() { # name version srcdir
    local n=$1 v=$2 src=$3 dst="/usr/src/$1-$2"
    dkms remove "$n/$v" --all >/dev/null 2>&1 || true
    rm -rf "$dst"                                # also clears a stale symlink
    rsync -a --exclude .git "$src/" "$dst/"      # copy, never symlink: DKMS must
    dkms add "$n/$v" >/dev/null                  # rebuild on kernel upgrades
    dkms install "$n/$v"
}

# ------------------------------------------------------------------ packages
stage_packages() {
    log "Packages"
    apt-get install -y --no-install-recommends \
        git rsync acl build-essential dkms "linux-headers-$(uname -r)" \
        cmake ninja-build pkg-config automake autoconf libtool \
        v4l-utils v4l2loopback-dkms \
        libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
        gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-tools gstreamer1.0-pipewire \
        libexpat1-dev libdrm-dev libva-dev libssl-dev \
        python3-gi gir1.2-gstreamer-1.0 gir1.2-glib-2.0 >/dev/null
}

# ------------------------------------------------------------------- sources
stage_sources() {
    log "Sources -> $SRC"
    mkdir -p "$SRC"
    fetch "$GC2607_REPO" "$GC2607_REF" "$BRINGUP"
    git -C "$BRINGUP" submodule update --init --recursive -q
    fetch "$BINS_REPO" "$BINS_REF" "$BINS"
    fetch "$ICAMERASRC_REPO" "$ICAMERASRC_REF" "$ICAMERASRC"

    log "HAL patches + GC2607 tuning assets"
    for p in "$BRINGUP"/patches/hal/*.patch; do
        apply_once "$HAL" "$p"
    done
    "$BRINGUP/scripts/install-hal-assets.sh" "$HAL" >/dev/null
}

# ---------------------------------------------------------------------- dkms
stage_dkms() {
    log "DKMS: gc2607 sensor, ipu-bridge (GCTI2607 HID), ipu6-drivers (psys)"
    local v
    v="$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' "$BRINGUP/gc2607-kernel/dkms.conf")"
    dkms_reinstall gc2607 "$v" "$BRINGUP/gc2607-kernel"
    v="$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' "$BRINGUP/ipu-bridge-gc2607/dkms.conf")"
    dkms_reinstall ipu-bridge-gc2607 "$v" "$BRINGUP/ipu-bridge-gc2607"
    v="$(sed -n 's/^PACKAGE_VERSION=\(.*\)/\1/p' "$BRINGUP/third_party/ipu6-drivers/dkms.conf" | tr -d '"')"
    dkms_reinstall ipu6-drivers "$v" "$BRINGUP/third_party/ipu6-drivers"
    depmod -a
    install -m644 "$HERE/system/70-ipu6-psys.rules" /etc/udev/rules.d/
}

# ------------------------------------------------------------------ firmware
stage_firmware() {
    log "IPU6 firmware + proprietary libs (intel/ipu6-camera-bins)"
    install -d /lib/firmware/intel/ipu
    install -m644 "$BINS"/lib/firmware/intel/ipu/*.bin /lib/firmware/intel/ipu/
    install -m644 "$HERE/system/90-ipu6-firmware.conf" /etc/dracut.conf.d/
    # HAL links against these by soname; install as the upstream README does.
    (cd "$BINS/lib" && for lib in lib*.so.*; do ln -sf "$lib" "${lib%.*}"; done)
    cp -P "$BINS"/lib/lib* /usr/lib/
    cp -r "$BINS"/include/* /usr/include/
    cp -r "$BINS"/lib/pkgconfig/* /usr/lib/pkgconfig/
    ldconfig
    log "initramfs (firmware must be available before the root fs is mounted)"
    update-initramfs -u >/dev/null
}

# ----------------------------------------------------------------------- hal
stage_hal() {
    log "Intel CamHAL -> $PREFIX  (this takes a while)"
    cmake -S "$HAL" -B "$HAL/build-gc2607" -G Ninja \
        -DCMAKE_BUILD_TYPE=Release -DIPU_VER=ipu6epmtl -DUSE_PG_LITE_PIPE=ON \
        -DBUILD_CAMHAL_PLUGIN=ON -DBUILD_CAMHAL_ADAPTOR=ON \
        -DCMAKE_INSTALL_PREFIX="$PREFIX" -DCMAKE_POLICY_VERSION_MINIMUM=3.5 >/dev/null
    cmake --build "$HAL/build-gc2607" -j"$JOBS" >/dev/null
    cmake --install "$HAL/build-gc2607" >/dev/null

    log "icamerasrc (GStreamer source) -> $PREFIX"
    (
        cd "$ICAMERASRC"
        export CHROME_SLIM_CAMHAL=ON
        export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
        [[ -x configure ]] || ./autogen.sh >/dev/null
        ./configure --prefix="$PREFIX" --enable-gstdrmformat=yes >/dev/null
        make -j"$JOBS" >/dev/null
        make install >/dev/null
    )
}

# ------------------------------------------------------------------- service
stage_service() {
    log "Virtual camera service + system config"
    install -m644 "$HERE/system/gc2607-v4l2loopback.conf"       /etc/modprobe.d/
    install -m644 "$HERE/system/72-gc2607-virtual-camera.rules" /etc/udev/rules.d/
    install -m644 "$HERE/system/gc2607-camera.conf"             /etc/tmpfiles.d/
    install -Dm644 "$HERE/system/50-gc2607-virtual-camera.conf" \
        /etc/wireplumber/wireplumber.conf.d/50-gc2607-virtual-camera.conf
    install -m755 "$HERE/gc2607-virtual-camera.py" /usr/local/bin/gc2607-virtual-camera
    install -m644 "$HERE/system/gc2607-virtual-camera.service" /etc/systemd/system/

    # Leftovers from earlier versions and the previous hand-rolled setup.
    rm -f /etc/udev/rules.d/70-gc2607-virtual-camera.rules
    rm -rf /etc/systemd/system/gc2607-virtual-camera.service.d
    rm -f /usr/local/bin/gc2607-reload-wireplumber.sh /usr/local/bin/gc2607-free-raw-camera.sh \
          /usr/share/wireplumber/wireplumber.conf.d/50-gc2607-virtual-camera.conf
    if [[ -n "${SUDO_USER:-}" ]]; then
        rm -f "$(getent passwd "$SUDO_USER" | cut -d: -f6)/.config/wireplumber/wireplumber.conf.d/50-gc2607-virtual-camera.conf"
    fi

    systemd-tmpfiles --create /etc/tmpfiles.d/gc2607-camera.conf
    udevadm control --reload
    udevadm trigger --settle --subsystem-match=video4linux --subsystem-match=misc
    # Dropping the uaccess tag stops new ACLs; revoke the ones already granted.
    for n in /sys/class/video4linux/video*; do
        [[ "$(cat "$n/name")" == "Intel IPU6"* ]] && setfacl -b "/dev/${n##*/}"
    done
    systemctl daemon-reload
    systemctl enable -q gc2607-virtual-camera
    systemctl restart gc2607-virtual-camera
}

main() {
    local stages=("$@")
    [[ ${#stages[@]} -eq 0 ]] && stages=(packages sources dkms firmware hal service)
    for s in "${stages[@]}"; do
        case "$s" in
            packages|sources|dkms|firmware|hal|service) "stage_$s" ;;
            *) echo "unknown stage '$s' (packages sources dkms firmware hal service)" >&2; exit 1 ;;
        esac
    done
    cat <<EOF

Done. Check:   $HERE/verify.sh
In apps pick:  "GC2607 Virtual Camera"   (LED lights only while an app uses it)
If DKMS/firmware were (re)installed on a fresh system, reboot once.
EOF
}

main "$@"
