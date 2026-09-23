#!/usr/bin/env python3
"""GC2607 on-demand virtual camera (Huawei MateBook X Pro 2024, Intel IPU6).

  writer : appsrc -> v4l2sink DEVICE     always attached, PipeWire sees a Video/Source
  splash : videotestsrc black            sensor + LED off
  camera : icamerasrc (Intel CamHAL)     sensor + LED on

Exactly one feeder is PLAYING and pushes its frames into the writer. The camera
feeder runs only while some *other* process holds DEVICE open. Opens/closes of
the device node arrive via inotify, so nothing polls while idle; a slow periodic
rescan is the safety net.

Env: GC2607_VCAM_DEVICE (/dev/video60), GC2607_VCAM_IDLE_SEC (3).
HAL/GStreamer paths (GST_PLUGIN_PATH, LD_LIBRARY_PATH, GST_REGISTRY) come from
the systemd unit.  `--selftest` checks the mode logic without hardware.
"""

import contextlib
import ctypes
import os
import signal
import subprocess
import sys
import time

DEVICE = os.environ.get("GC2607_VCAM_DEVICE", "/dev/video60")
IDLE_SEC = float(os.environ.get("GC2607_VCAM_IDLE_SEC", "3"))
RETRY_SEC = 2.0  # back-off after a camera pipeline error
DEBOUNCE_MS = 300  # coalesce open/close bursts (WirePlumber probes open+close in ms)
RESCAN_SEC = 30  # periodic safety-net scan

CAPS = "video/x-raw,format=YUY2,width=1280,height=720,framerate=30/1"
SPLASH_SRC = "videotestsrc is-live=true pattern=black"
CAMERA_SRC = (
    "icamerasrc device-name=gc2607-uf ! "
    "video/x-raw,format=NV12,width=1920,height=1080,framerate=30/1 ! "
    "videoflip method=rotate-180 ! videoconvert ! videoscale"
)

IN_OPEN, IN_CLOSE_WRITE, IN_CLOSE_NOWRITE = 0x20, 0x08, 0x10


def log(msg):
    print(msg, flush=True)


def other_holders(*devices):
    """PIDs other than ours that have any of `devices` open (scan of /proc/*/fd)."""
    rdevs = set()
    for device in devices or (DEVICE,):
        with contextlib.suppress(OSError):
            rdevs.add(os.stat(device).st_rdev)
    if not rdevs:
        return set()
    me, pids = os.getpid(), set()
    for pid in os.listdir("/proc"):
        if not pid.isdigit() or int(pid) == me:
            continue
        try:
            fds = os.listdir(f"/proc/{pid}/fd")
        except OSError:
            continue
        for fd in fds:
            try:
                if os.stat(f"/proc/{pid}/fd/{fd}").st_rdev in rdevs:
                    pids.add(int(pid))
                    break
            except OSError:
                continue
    return pids


def ipu6_nodes():
    """Raw IPU6 capture nodes; CamHAL fails with EBUSY if anyone else holds one."""
    base = "/sys/class/video4linux"
    nodes = []
    for name in os.listdir(base):
        with contextlib.suppress(OSError), open(f"{base}/{name}/name") as f:
            if f.read().startswith("Intel IPU6"):
                nodes.append(f"/dev/{name}")
    return nodes


def describe(pids):
    """'comm[pid]' list for log messages."""
    out = []
    for pid in sorted(pids):
        try:
            with open(f"/proc/{pid}/comm") as f:
                out.append(f"{f.read().strip()}[{pid}]")
        except OSError:
            out.append(f"?[{pid}]")
    return ", ".join(out)


def decide(mode, busy, now, idle_since, retry_at):
    """Pure mode logic -> (next_mode | None, idle_since, wake_in_sec | None)."""
    if busy:
        if mode == "camera":
            return None, None, None
        if now >= retry_at:
            return "camera", None, None
        return None, None, retry_at - now
    if mode != "camera":
        return None, None, None
    if idle_since is None:
        return None, now, IDLE_SEC
    if now - idle_since >= IDLE_SEC:
        return "splash", None, None
    return None, idle_since, idle_since + IDLE_SEC - now


def selftest():
    assert decide("splash", True, 10, None, 0) == ("camera", None, None)
    assert decide("splash", True, 10, None, 11) == (None, None, 1)  # backing off
    assert decide("camera", True, 10, 5, 0) == (None, None, None)
    assert decide("camera", False, 10, None, 0) == (None, 10, IDLE_SEC)
    assert decide("camera", False, 11, 10, 0) == (None, 10, IDLE_SEC - 1)
    assert decide("camera", False, 10 + IDLE_SEC, 10, 0) == ("splash", None, None)
    assert decide("splash", False, 10, None, 0) == (None, None, None)
    print("selftest ok")


def watch_device(device, callback):
    """Run `callback()` DEBOUNCE_MS after `device` is opened or closed (inotify)."""
    from gi.repository import GLib

    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    mask = IN_OPEN | IN_CLOSE_WRITE | IN_CLOSE_NOWRITE
    if fd < 0 or libc.inotify_add_watch(fd, device.encode(), mask) < 0:
        raise OSError(ctypes.get_errno(), f"inotify watch on {device}")
    pending = [False]

    def fire():
        pending[0] = False
        callback()
        return False

    def on_event(*_):
        with contextlib.suppress(BlockingIOError):
            os.read(fd, 4096)
        if not pending[0]:
            pending[0] = True
            GLib.timeout_add(DEBOUNCE_MS, fire)
        return True

    GLib.io_add_watch(fd, GLib.IO_IN, on_event)


class VCam:
    def __init__(self):
        from gi.repository import GLib, Gst

        self.GLib, self.Gst = GLib, Gst

        self.writer = Gst.parse_launch(
            f"appsrc name=src is-live=true format=time do-timestamp=true ! "
            f'capsfilter caps="{CAPS}" ! v4l2sink device={DEVICE} sync=false'
        )
        self.src = self.writer.get_by_name("src")
        self.splash = self._feeder(SPLASH_SRC)
        self.camera = self._feeder(CAMERA_SRC)
        self.camera.get_bus().add_signal_watch()
        self.camera.get_bus().connect("message::error", self._on_camera_error)

        self.mode = "splash"
        self.idle_since = None
        self.retry_at = 0.0
        self.announced = False

        self.writer.set_state(Gst.State.PLAYING)
        self.splash.set_state(Gst.State.PLAYING)

    def _feeder(self, src):
        p = self.Gst.parse_launch(
            f'{src} ! capsfilter caps="{CAPS}" ! '
            "appsink name=sink emit-signals=true max-buffers=2 drop=true"
        )
        p.get_by_name("sink").connect("new-sample", self._on_sample)
        return p

    def _on_sample(self, sink):
        sample = sink.emit("pull-sample")
        if sample is not None:
            self.src.emit("push-buffer", sample.get_buffer().copy())
            if not self.announced:
                self.announced = True
                self.GLib.timeout_add(500, self._announce)
        return self.Gst.FlowReturn.OK

    def _announce(self):
        # First frame is through: the loopback now advertises capture caps
        # (exclusive_caps=1). Poke udev so a WirePlumber that enumerated the node
        # before that re-probes it and creates the Video/Source node.
        subprocess.run(
            [
                "udevadm",
                "trigger",
                "--action=change",
                "--subsystem-match=video4linux",
                "--sysname-match=" + os.path.basename(DEVICE),
            ],
            check=False,
        )
        log(f"{DEVICE} ready; sensor stays off until an app opens it")
        return False

    def _switch(self, mode):
        Gst = self.Gst
        old, new = (self.splash, self.camera) if mode == "camera" else (self.camera, self.splash)
        old.set_state(Gst.State.NULL)
        new.set_state(Gst.State.PLAYING)
        self.mode = mode
        log(
            "app opened the camera: starting sensor (LED on)"
            if mode == "camera"
            else "no readers: stopping sensor (LED off)"
        )

    def _on_camera_error(self, _bus, msg):
        err, _dbg = msg.parse_error()
        log(f"camera pipeline error: {err.message}; retry in {RETRY_SEC:.0f}s")
        self.camera.set_state(self.Gst.State.NULL)
        holders = other_holders(*ipu6_nodes())
        if holders:
            log(f"raw IPU6 node is held by {describe(holders)}; CamHAL cannot start while it is")
        self.splash.set_state(self.Gst.State.PLAYING)
        self.mode = "splash"
        self.retry_at = time.monotonic() + RETRY_SEC
        self._later(RETRY_SEC)

    def _later(self, sec):
        self.GLib.timeout_add(int(sec * 1000) + 50, lambda: (self.check(), False)[1])

    def check(self):
        now = time.monotonic()
        busy = bool(other_holders())
        next_mode, self.idle_since, wake = decide(
            self.mode, busy, now, self.idle_since, self.retry_at
        )
        if next_mode:
            self._switch(next_mode)
        if wake is not None:
            self._later(wake)
        return True

    def stop(self):
        for p in (self.camera, self.splash, self.writer):
            p.set_state(self.Gst.State.NULL)


def main():
    if "--selftest" in sys.argv:
        selftest()
        return 0

    import gi

    gi.require_version("Gst", "1.0")
    from gi.repository import GLib, Gst

    Gst.init(None)

    vcam = VCam()
    watch_device(DEVICE, vcam.check)
    GLib.timeout_add_seconds(RESCAN_SEC, vcam.check)

    loop = GLib.MainLoop()

    def quit_(*_):
        vcam.stop()
        loop.quit()
        return False

    try:  # PyGObject >= 3.50 moved this
        gi.require_version("GLibUnix", "2.0")
        from gi.repository import GLibUnix

        signal_add = GLibUnix.signal_add
    except (ValueError, ImportError):
        signal_add = GLib.unix_signal_add
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal_add(GLib.PRIORITY_HIGH, sig, quit_)

    log(f"GC2607 virtual camera on {DEVICE} (idle timeout {IDLE_SEC:g}s)")
    loop.run()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
