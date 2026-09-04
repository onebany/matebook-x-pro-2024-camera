# Huawei MateBook X Pro 2024 — camera (GC2607 / Intel IPU6) on Ubuntu

The laptop's GalaxyCore GC2607 sits behind Intel IPU6 (Meteor Lake). Raw V4L2
gives uncalibrated Bayer; Intel CamHAL + `icamerasrc` produce a usable image.
This repo builds that stack and exposes it as an on-demand virtual webcam
**"GC2607 Virtual Camera"** (`/dev/video60`): the sensor and its LED are on
only while an application actually reads the camera.

```bash
git clone <repo-url> matebook-x-pro-2024-camera
cd matebook-x-pro-2024-camera
sudo ./install.sh        # 10-20 min, builds CamHAL
./verify.sh --live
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
  (previously an error left a black frozen picture until the app reopened).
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

DKMS sources are **copied** into `/usr/src` (`gc2607`, `ipu-bridge-gc2607`,
`ipu6-drivers`) so they rebuild on kernel upgrades.

## Troubleshooting

- `journalctl -u gc2607-virtual-camera -b` — pipeline errors and mode switches.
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
