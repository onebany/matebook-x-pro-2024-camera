#!/usr/bin/env bash
# shellcheck disable=SC2015  # "test && ok || fail": ok() always succeeds, so this is a plain if/else
# Health check for the GC2607 virtual camera. Run as the desktop user.
#   ./verify.sh          status only
#   ./verify.sh --live   also grab 150 frames through PipeWire (sensor turns on)
set -u   # no pipefail: grep -q closing a pipe must not fail a check

ok()   { printf '  \033[32mOK\033[0m   %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; rc=1; }
rc=0

echo "kernel / IPU6"
lspci -nnk -s 00:05.0 2>/dev/null | grep -q 'in use: intel-ipu6' && ok "intel-ipu6 bound" || fail "intel-ipu6 not bound (firmware in initramfs? dmesg | grep ipu6)"
[[ -e /dev/ipu-psys0 ]] && ok "/dev/ipu-psys0" || fail "/dev/ipu-psys0 missing (ipu6-drivers DKMS)"
[[ -d /sys/bus/i2c/drivers/gc2607/i2c-GCTI2607:00 ]] && ok "gc2607 sensor bound" || fail "gc2607 sensor not bound (dkms status)"
for m in gc2607 ipu-bridge-gc2607 ipu6-drivers; do
    dkms status -m "$m" 2>/dev/null | grep -q "$(uname -r).*installed" && ok "dkms $m for $(uname -r)" || fail "dkms $m not installed for $(uname -r)"
done

echo "service"
systemctl is-active -q gc2607-virtual-camera && ok "gc2607-virtual-camera active, restarts: $(systemctl show -p NRestarts --value gc2607-virtual-camera)" \
    || fail "service not active (journalctl -u gc2607-virtual-camera -b)"
[[ -c /dev/video60 ]] && ok "/dev/video60 $(stat -c '%U:%G %a' /dev/video60)" || fail "/dev/video60 missing"
raw_open=0
for n in /sys/class/video4linux/video*; do
    [[ "$(cat "$n/name" 2>/dev/null)" == "Intel IPU6"* && -r "/dev/${n##*/}" ]] && raw_open=$((raw_open + 1))
done
(( raw_open == 0 )) && ok "raw IPU6 nodes not accessible to $USER" \
    || fail "$raw_open raw IPU6 nodes accessible to $USER: apps can grab them and block CamHAL (72-gc2607 udev rule; reboot)"

echo "PipeWire"
if wpctl status 2>/dev/null | grep -q 'GC2607 Virtual Camera'; then
    ok "GC2607 Virtual Camera visible in wpctl status"
else
    fail "no GC2607 node in PipeWire (systemctl --user restart wireplumber)"
fi

find_node() {
    pw-dump 2>/dev/null | python3 -c '
import json,sys
for o in json.load(sys.stdin):
    p = o.get("info", {}).get("props", {}) if o["type"].endswith("Node") else {}
    if "GC2607" in p.get("node.description", "") + p.get("node.nick", ""):
        print(o["id"]); break'
}

if [[ "${1:-}" == "--live" ]]; then
    echo "live capture (150 frames via pipewiresrc; LED should light)"
    out="$(mktemp -d)"
    captured=0
    # Two attempts: right after a service (re)start the PipeWire node is
    # re-created (udev change event) and the first id can be stale.
    for _ in 1 2; do
        node="$(find_node)"
        if [[ -n "$node" ]] && timeout 30 gst-launch-1.0 -q pipewiresrc path="$node" num-buffers=150 \
                ! video/x-raw ! multifilesink location="$out/f%03d.raw" 2>/dev/null; then
            captured=1; break
        fi
        sleep 3
    done
    if (( captured )); then
        distinct="$(md5sum "$out"/f1*.raw | awk '{print $1}' | sort -u | wc -l)"
        (( distinct > 10 )) && ok "live frames: $distinct distinct of last 50" || fail "frames identical: sensor never started"
    else
        fail "pipewiresrc capture failed"
    fi
    rm -rf "$out"
fi

exit $rc
