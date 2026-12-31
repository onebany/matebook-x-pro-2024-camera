# GC2607 camera guide

See the [quick start](../README.md) for installation and updates.
Run the commands below from the repository directory as your desktop user.

On-demand **GC2607 Virtual Camera** (`/dev/video60`) for PipeWire, browsers and
V4L2 clients. The Rust service targets **1920×1080 YUYV at 30 fps** by default. The mode
reported by V4L2 is not a measurement of delivered frames.
The desktop never needs access to the raw IPU6 capture nodes. No Python runtime,
frame files, network service or permanent camera stream.

## What the installer changes

Full installation requires dracut, PipeWire, WirePlumber and a v4l2loopback
module with client events (0.15.3 on Ubuntu 26.10). On Ubuntu 26.04 the
distribution ships Rust 1.93. Install [Rust 1.94 or newer](https://rustup.rs/)
first and check `rustc --version` in the terminal used for installation.

Without arguments `./install.sh` installs packages, fetches pinned sources, builds DKMS
and the HAL, installs the firmware and configures the service. This is a system
change, not a routine software update. If IPU6 or GC2607 is not detected on a
first install, the installer enables the service for the next boot instead of
starting it immediately. **Reboot and run `./verify.sh`** to check the hardware.
Updates and rollbacks still require a running writer before reporting success.

Stages can also be requested separately: `packages sources dkms firmware hal
service`. The upstream stack installs in `/usr/local/src/matebook-camera` and
`/opt/gc2607-ipu6`. `service` also updates system configuration; unlike
`upgrade`, full installation and these other stages are not covered by the
executable/unit rollback. Keep any local systemd overrides under review.

- [AlexDaichendt/gc2607-camera-linux](https://github.com/AlexDaichendt/gc2607-camera-linux):
  driver, ipu-bridge, IPU6 patches and tuning assets.
- [Intel camera bins](https://github.com/intel/ipu6-camera-bins) and
  [icamerasrc](https://github.com/intel/icamerasrc). Pins in
  `src/bin/installer/stack.rs`.

The rules in `system/` hide raw nodes, remove their `uaccess` tag before
logind grants ACLs, prioritize the virtual source, configure loopback and the
CamHAL cache, and include the IPU6 firmware in the initramfs. As before,
`/dev/video60` is mode 0666: any local process with access can request the
camera. The WirePlumber profile also disables its libcamera monitor.

## Update an existing working installation

Close apps using the webcam. From this checkout as the desktop user:

```sh
./install.sh upgrade
./verify.sh
```

`upgrade` installs missing build tools if needed. It builds as your user, runs a synthetic test, then requests sudo.
It replaces **only the executable and systemd unit**; no firmware, modules,
WirePlumber or HAL rebuild. The service announces readiness after configuring
and writing the first black frame to the loopback. If the update or restart
fails, the installer tries to restore the previous executable and unit and
checks that the loopback is serving capture again. If the installer was
interrupted, rerun the same command: it checks for an unfinished switch
before starting another. The first backup stays in `/var/lib/gc2607-virtual-camera/original/`. To restore it:

```sh
./install.sh rollback
```

Readiness doesn't exercise the physical sensor. To test it explicitly:

```sh
./verify.sh --live
```

This turns on the LED and measures time to the first non-black frame, actual
frame rate, median/p95 frame gaps, distinct frames and luma percentiles and
clipping. It reads through PipeWire, keeping samples and statistics only in
memory. It retries once on a connection or capture error. A completed run
below **27 fps** (90% of target) or with fewer than **45/50** distinct luma
grids fails the check without opening the camera again. This test result does
not trigger an automatic rollback. To compare versions,
run the same command before and after `upgrade`, with the same lighting, all
other camera clients closed and the LED off before each run. The timing includes
PipeWire startup, not the display's glass-to-glass latency. Actual quality and
startup depend on the sensor, exposure, Intel tuning and the client; there is
no claim of parity with the Windows processing stack.

### Locating a slow stage

- During `--live` the checker optionally listens for frame-start events on the
  IPU6 CSI-2 receiver and samples GC2607 controls. These are independent,
  read-only subdevice handles, not raw image access. Unavailable diagnostics
  do not fail a capture. The **programmed** rate is pixel rate divided by
  (1920 + HBLANK) × (1080 + VBLANK), not an observed FPS. The gain code is
  in 1/64 units; the sensor rounds down to a supported gain step.
- On disconnect, for runs of at least one second, the service logs the Intel
  plugin rate (from its dequeue counter), successful live loopback writes and
  mean time from sample pull to completed write. Black frames, startup and
  idle grace are excluded. To see the latest records after closing clients:

  ```sh
  journalctl -b -u gc2607-virtual-camera -g 'capture stats:' -n 3 --no-pager
  ```

- Compare those rates with the actual PipeWire result. For example, ~30
  receiver events/s but ~15 plugin frames/s points upstream of conversion.

### Black preview or “Could not play camera stream” in GNOME Snapshot

After a resolution change, PipeWire can still advertise the previous size.
Snapshot requests that exact size and fails before the LED comes on, even
when a client with no fixed resolution works. Both verification modes
check the advertised size before opening a stream. `--live` also requests
that size explicitly. If `./verify.sh` reports a mismatch, close all camera
apps first. Outside a call (audio may pause briefly), run **as the desktop
user**, without sudo:

```sh
systemctl --user restart wireplumber
./verify.sh
```

Reopen Snapshot once the check passes. Neither a camera stack reinstall
nor a reboot is needed to refresh WirePlumber's device list.

## Picture settings

Optional, in `/etc/default/gc2607-virtual-camera` (one assignment per line):

```ini
GC2607_VCAM_PROFILE=natural
GC2607_VCAM_RESOLUTION=1080p
GC2607_VCAM_ANTIBANDING=auto
GC2607_VCAM_EV=0
GC2607_VCAM_INPUT_RANGE=full
GC2607_VCAM_BUFFERS=6
GC2607_VCAM_IDLE_SEC=1
```

Close clients and run `sudo systemctl restart gc2607-virtual-camera` after
editing. A bad value fails startup rather than silently changing capture.

- `natural`: slight midtone lift. `neutral`: no tone lift. `low-light`: a
  stronger lift plus edge-aware spatial luma denoising; no temporal blending
  or motion trails. All three retain automatic exposure and white balance.
- `1080p` avoids downscaling; `720p` is a compatibility option for slow or
  resolution-limited apps. Conferencing services can still reduce resolution.
- Under flickering lamps choose `50` or `60` according to the local mains
  frequency, or `auto` / `off`. `EV` is an **integer step** from −3 to 3;
  GC2607 metadata specifies 1/3 EV per step. Try `1` for a backlit face.
- `INPUT_RANGE=full` matches the pinned `gc2607-uf.xml`. `limited` requests
  reduced range instead, and skips compressing it twice. Output is video
  range, declared Rec. 709. Check clipping under your lighting before tuning.
- `BUFFERS` selects 3–6 HAL buffers. The default `6` matches the Intel
  plugin and the profile’s in-flight limit. Version 0.2.0 used `4`. A small
  pool can starve camera requests while GStreamer holds a buffer. This is
  separate from the one-frame appsink queue and the loopback ring.
- `IDLE_SEC` (0–30) keeps the sensor warm briefly across reconnects. The
  loopback is cleared immediately on stream-off. During grace the service
  drains samples without converting or publishing them. Set `0` to stop now.

## How it works

```
icamerasrc (Intel ISP, NV12 1080p30) → appsink (latest only)
  → Rust: 180° rotation + tone/range + chroma interpolation + YUYV packing
  → write(/dev/video60) → PipeWire / V4L2
```

A single writer stays attached with `exclusive_caps=1`. A black frame keeps
the node discoverable; `udevadm trigger` asks WirePlumber to probe it again.
No 30 fps black generator while idle. The service subscribes to v4l2loopback's
`V4L2_EVENT_PRI_CLIENT_USAGE` (including the Ubuntu alias). Actual streaming,
not a capability probe, starts the sensor. This removes the former 300 ms
debounce and `/proc` scan on open. On stop the service clears the ring and
stops the sensor after the grace period. On error, EOS or stall it returns to
black, checks for competing raw IPU6 holders and retries after 2 s if needed.
A systemd watchdog covers stuck HAL calls.

Rust reads the GStreamer planes using their actual offsets and strides. One
reused output buffer replaces the old flip, color conversion, unconditional
720p resize, Python callback and `appsrc` writer queue. The optional 720p
path scales NV12 first. Firmware, the kernel drivers and Intel's CamHAL,
`icamerasrc` and GStreamer are external dependencies, not Rust replacements.

## Build, test and benchmark without activating the webcam

Rust 1.94+ and GStreamer 1.22+ with the app/video development packages and
base plugins. `install.sh` and `verify.sh` are launchers for the Rust programs.

```sh
cargo test --locked --release
cargo run --locked --release -- --selftest
cargo run --locked --release -- --bench
GC2607_VCAM_PROFILE=low-light cargo run --locked --release -- --bench
```

`--bench` feeds the same NV12 1080p SMPTE frame through the old GStreamer
transforms and the new path, without real-time pacing. It reports median and
p95 for 200 iterations after 20 warmups, including the appsrc/appsink handoff
on both sides. **Not** a measurement of sensor startup, the Python process,
loopback writes, or end-to-end latency. Run on an otherwise idle CPU.

## Troubleshooting

- `journalctl -u gc2607-virtual-camera -b` shows starts, first frame time,
  stops and failures. `SetControl ... Invalid argument` from unsupported
  digital gain on the pinned driver is filtered by the unit.
- A missing `device-name` property may indicate IPU6 firmware was not available
  during boot. Check `dkms status`, `/dev/ipu-psys0` and the kernel journal.
- `VIDIOC_REQBUFS ... Device or resource busy`: check for a raw IPU6 holder.
  `./verify.sh` checks that the desktop cannot open the raw capture nodes.
- If output is busy, close other readers and writers, including `v4l2-relayd`.
  `keep_format` is a V4L2 control, **not** a module option in 0.15.3; it must
  be off for the writer to claim a different resolution. Test via PipeWire,
  not a competing direct V4L2 reader. Use the camera portal for sandboxed apps.

## License

GPL-2.0-or-later for this project's code. System configs adapted from
[gc2607-camera-linux](https://github.com/AlexDaichendt/gc2607-camera-linux).
The external driver, firmware, HAL patches and tuning assets are fetched at
install time, not redistributed in this repository.
