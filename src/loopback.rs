//! One nonblocking writer. v4l2loopback raises CLIENT_USAGE on capture
//! STREAMON/STREAMOFF (including read() and process exit), not QUERYCAP.
use crate::config::Config;
use anyhow::{Context, Result, bail, ensure};
use edgefirst_v4l2::{
    device::{Device, Fraction},
    events,
    queue::BufType,
    uapi::*,
};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::signal::Signal,
    sys::signalfd::{SfdFlags, SigSet, SignalFd},
    unistd::write,
};
use std::{os::fd::AsFd, path::Path, process::Command, time::Duration};

const PRIVATE_START: u32 = 0x0800_0000;
// v4l2loopback.c: V4L2_EVENT_PRI_CLIENT_USAGE and its Ubuntu alias.
const USAGE: u32 = PRIVATE_START + 0x08e0_0001;

pub enum Wake {
    Tick,
    Client(bool),
    Quit,
}

pub fn signals() -> Result<SignalFd> {
    let mut mask = SigSet::empty();
    mask.add(Signal::SIGTERM);
    mask.add(Signal::SIGINT);
    mask.thread_block()?; // before gst_init: worker threads inherit the mask
    Ok(SignalFd::with_flags(
        &mask,
        SfdFlags::SFD_CLOEXEC | SfdFlags::SFD_NONBLOCK,
    )?)
}

pub trait Output {
    fn wait(&self, timeout: Duration) -> Result<Wake>;
    fn send(&self, frame: &[u8]) -> Result<()>;
}

pub struct Loopback {
    device: Device,
    signal: SignalFd,
    usage: u32,
    size: usize,
}

impl Loopback {
    pub fn open(cfg: &Config, signal: SignalFd) -> Result<Self> {
        let device = Device::open(&cfg.device).context("opening loopback")?;
        let caps = device.capabilities();
        ensure!(
            caps.driver == "v4l2 loopback" && caps.output_buf_type() == Some(BufType::VideoOutput),
            "{} is not a free v4l2loopback output (close clients and check keep_format)",
            cfg.device
        );
        let mut format = v4l2_format {
            type_: V4L2_BUF_TYPE_VIDEO_OUTPUT,
            ..Default::default()
        };
        // SAFETY: single-planar OUTPUT selects the pix member of the UAPI union.
        let pix = unsafe { format.pix() };
        pix.width = cfg.width as u32;
        pix.height = cfg.height as u32;
        pix.pixelformat = V4L2_PIX_FMT_YUYV;
        pix.field = V4L2_FIELD_NONE;
        pix.colorspace = V4L2_COLORSPACE_REC709;
        device.set_format(&mut format)?;
        ensure!(
            format.type_ == V4L2_BUF_TYPE_VIDEO_OUTPUT,
            "not single-planar output"
        );
        // SAFETY: same member, checked after VIDIOC_S_FMT.
        let actual = unsafe { format.pix() };
        ensure!(
            actual.pixelformat == V4L2_PIX_FMT_YUYV
                && actual.width as usize == cfg.width
                && actual.height as usize == cfg.height
                && actual.bytesperline as usize == cfg.width * 2
                && actual.sizeimage as usize == cfg.frame_size(),
            "driver refused requested YUYV format: {actual:?}"
        );
        let interval = device.set_frame_interval(BufType::VideoOutput, Fraction::new(1, 30))?;
        ensure!(
            interval.numerator > 0
                && 30 * u64::from(interval.numerator) == u64::from(interval.denominator),
            "driver refused 30 fps: {interval:?}"
        );
        let subscribe = |id| events::subscribe(&device, id, 0, V4L2_EVENT_SUB_FL_SEND_INITIAL);
        let usage = if subscribe(USAGE).is_ok() {
            USAGE
        } else {
            subscribe(PRIVATE_START).context("v4l2loopback must support CLIENT_USAGE events")?;
            PRIVATE_START
        };
        Ok(Self {
            device,
            signal,
            usage,
            size: cfg.frame_size(),
        })
    }

    pub fn announce(&self) -> Result<()> {
        // write() has already claimed streaming output, so exclusive_caps now
        // advertises capture. Make WirePlumber re-probe after service restarts.
        let name = Path::new(self.device.path())
            .file_name()
            .context("device name")?
            .to_string_lossy();
        let status = Command::new("udevadm")
            .args([
                "trigger",
                "--action=change",
                "--subsystem-match=video4linux",
                &format!("--sysname-match={name}"),
            ])
            .status()?;
        ensure!(status.success(), "udev trigger failed: {status}");
        Ok(())
    }
}

impl Output for Loopback {
    fn wait(&self, timeout: Duration) -> Result<Wake> {
        let mut fds = [
            PollFd::new(self.device.as_fd(), PollFlags::POLLPRI),
            PollFd::new(self.signal.as_fd(), PollFlags::POLLIN),
        ];
        let timeout = PollTimeout::try_from(timeout).unwrap_or(PollTimeout::MAX);
        match poll(&mut fds, timeout) {
            Ok(0) | Err(Errno::EINTR) => return Ok(Wake::Tick),
            Err(err) => return Err(err.into()),
            _ => {}
        }
        if !fds[1].revents().unwrap_or_else(PollFlags::empty).is_empty() {
            return Ok(Wake::Quit);
        }
        if !fds[0]
            .revents()
            .unwrap_or_else(PollFlags::empty)
            .contains(PollFlags::POLLPRI)
        {
            bail!("loopback disconnected");
        }
        // One transition per call: never collapse a queued OFF followed by ON.
        if let Some(event) = events::dequeue(&self.device)?
            && event.kind() == self.usage
        {
            let count = u32::from_ne_bytes(event.raw().u[..4].try_into().unwrap());
            return Ok(Wake::Client(count != 0));
        }
        Ok(Wake::Tick)
    }
    fn send(&self, frame: &[u8]) -> Result<()> {
        // A second write would be a new frame, not a continuation of the first.
        ensure!(frame.len() == self.size, "wrong YUYV frame size");
        loop {
            match write(&self.device, frame) {
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e.into()),
                Ok(n) => {
                    ensure!(n == self.size, "short loopback frame ({n} bytes)");
                    return Ok(());
                }
            }
        }
    }
}
