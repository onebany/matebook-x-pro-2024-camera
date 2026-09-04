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

echo "PipeWire"
if wpctl status 2>/dev/null | grep -q 'GC2607 Virtual Camera'; then
    ok "GC2607 Virtual Camera visible in wpctl status"
else
    fail "no GC2607 node in PipeWire (systemctl --user restart wireplumber)"
fi

if [[ "${1:-}" == "--live" ]]; then
    echo "live capture (150 frames via pipewiresrc; LED should light)"
    node="$(pw-dump 2>/dev/null | python3 -c '
import json,sys
for o in json.load(sys.stdin):
    p = o.get("info", {}).get("props", {}) if o["type"].endswith("Node") else {}
    if "GC2607" in p.get("node.description", "") + p.get("node.nick", ""):
        print(o["id"]); break')"
    out="$(mktemp -d)"
    if [[ -n "$node" ]] && timeout 30 gst-launch-1.0 -q pipewiresrc path="$node" num-buffers=150 \
            ! video/x-raw ! multifilesink location="$out/f%03d.raw" 2>/dev/null; then
        distinct="$(md5sum "$out"/f1*.raw | awk '{print $1}' | sort -u | wc -l)"
        (( distinct > 10 )) && ok "live frames: $distinct distinct of last 50" || fail "frames identical: sensor never started"
    else
        fail "pipewiresrc capture failed"
    fi
    rm -rf "$out"
fi

exit $rc
