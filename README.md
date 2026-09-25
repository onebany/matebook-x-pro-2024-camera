# Huawei MateBook X Pro 2024 — camera (GC2607 / Intel IPU6) on Ubuntu

The laptop's GalaxyCore GC2607 sits behind Intel IPU6 (Meteor Lake). Raw V4L2
gives uncalibrated Bayer; Intel CamHAL + `icamerasrc` produce a usable image.
This repo builds that stack and exposes it as an on-demand virtual webcam
**"GC2607 Virtual Camera"** (`/dev/video60`): the sensor and its LED are on
only while an application actually reads the camera.

Install (one command; 10-20 min, builds CamHAL):

```bash
sudo apt install -y git && git clone https://github.com/onebany/matebook-x-pro-2024-camera && sudo ./matebook-x-pro-2024-camera/install.sh
```

Check: `./matebook-x-pro-2024-camera/verify.sh --live`

All three MateBook X Pro 2024 repos ([camera](https://github.com/onebany/matebook-x-pro-2024-camera),
[fingerprint](https://github.com/onebany/matebook-x-pro-2024-fingerprint),
[audio-power](https://github.com/onebany/matebook-x-pro-2024-audio-power)) at once, then reboot:

```bash
sudo apt install -y git && for r in camera fingerprint audio-power; do git clone https://github.com/onebany/matebook-x-pro-2024-$r && sudo ./matebook-x-pro-2024-$r/install.sh || break; done
```

Built on (pinned commits, cloned into `/usr/local/src/matebook-camera`):

- [AlexDaichendt/gc2607-camera-linux](https://github.com/AlexDaichendt/gc2607-camera-linux) — sensor driver, ipu-bridge patch, HAL patches + tuning
- [intel/ipu6-camera-bins](https://github.com/intel/ipu6-camera-bins), [intel/icamerasrc](https://github.com/intel/icamerasrc) (`icamerasrc_slim_api`)

## How it works

```
appsrc ──► v4l2sink /dev/video60          (always attached → PipeWire node exists)
  ▲
  ├── splash: videotestsrc black           idle, sensor off
  └── camera: icamerasrc → flip → scale    while another process holds /dev/video60
```

`gc2607-virtual-camera.py` (systemd, root):

- watches `/dev/video60` with **inotify**; on open/close it scans `/proc/*/fd`
  for other holders and switches feeders. No polling while idle.
- on a camera pipeline **error** it drops back to splash and retries after 2 s
  (previously an error left a black frozen picture until the app reopened),
  and logs which process holds a raw IPU6 node if that is the cause.
- after the first frame it fires `udevadm trigger --action=change` on the
  loopback so WirePlumber re-probes the node (fixes "no camera" after boot
  when WirePlumber enumerated before the producer attached). No WirePlumber
  restarts anymore.
- stops the sensor 3 s after the last reader leaves (`GC2607_VCAM_IDLE_SEC`).

System bits in `system/`: modprobe options, udev (raw IPU6 nodes root-only,
loopback 0666), WirePlumber rule (hide raw nodes, prioritise the virtual
camera), tmpfiles for CamHAL's cache, dracut drop-in that puts the IPU6
firmware into the initramfs (without it `intel-ipu6` probes before `/lib/firmware`
is mounted and stays dead for the session).

The udev rule also drops the `uaccess` tag from the raw IPU6 nodes. Without
that, logind grants the desktop user an ACL on all 48 of them regardless of
`MODE`; a browser in a video call (Chromium does its own V4L2 enumeration)
then opens `/dev/video0`, claims its buffer queue, and CamHAL fails with
`VIDIOC_REQBUFS ... Device or resource busy` — a black picture in the call.

Known upstream gap: CamHAL writes `V4L2_CID_DIGITAL_GAIN` on every frame and
the gc2607 driver does not implement it, so CamHAL logs
`SetControl ... Invalid argument` 30 times a second. Capture is unaffected; the
unit filters that one line (`LogFilterPatterns=`).

DKMS sources are **copied** into `/usr/src` (`gc2607`, `ipu-bridge-gc2607`,
`ipu6-drivers`) so they rebuild on kernel upgrades.

## Troubleshooting

- `journalctl -u gc2607-virtual-camera -b` — pipeline errors and mode switches.
- `VIDIOC_REQBUFS ... Device or resource busy`: another process holds a raw
  IPU6 node; the log line after it names the process. `verify.sh` fails if
  the raw nodes are reachable by the desktop user.
- Testing with a short capture always shows black: the sensor starts ~1.5 s
  after the first reader appears. Grab 150 frames (`verify.sh --live`).
- `v4l2src device=/dev/video60` fails with "busy" while PipeWire holds the node;
  test through `pipewiresrc`.
- Flatpak apps need `--device=all` (or the camera portal) to see `/dev/video60`.

## Requirements

Ubuntu 26.04 (kernel 7.0, dracut initramfs, PipeWire 1.6 / WirePlumber 0.5).
Secure Boot off, or DKMS modules signed with an enrolled MOK.

## License

GPL-2.0-or-later. `system/` configs are adapted from
[gc2607-camera-linux](https://github.com/AlexDaichendt/gc2607-camera-linux)
(no license file upstream; credited here). The sensor driver, HAL patches and
tuning assets are that project's work and are fetched at install time, not
redistributed.
