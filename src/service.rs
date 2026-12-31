use crate::{
    config::Config,
    frame::{self, Converter},
    loopback::{Loopback, Output, Wake},
    stream::Stream,
};
use anyhow::{Context, Result, ensure};
use sd_notify::NotifyState;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};

const FRAME: Duration = Duration::from_millis(34);
const RETRY: Duration = Duration::from_secs(2);
const HEARTBEAT: Duration = Duration::from_secs(5);

struct Demand {
    busy: bool,
    stop_at: Instant,
    retry_at: Instant,
}
impl Demand {
    fn new(now: Instant) -> Self {
        Self {
            busy: false,
            stop_at: now,
            retry_at: now,
        }
    }
    fn event(&mut self, busy: bool, now: Instant, idle: Duration) {
        if self.busy && !busy {
            self.stop_at = now + idle;
        }
        self.busy = busy;
    }
    fn wanted(&self, active: bool, now: Instant) -> bool {
        if self.busy {
            now >= self.retry_at
        } else {
            active && now < self.stop_at
        }
    }
    fn timeout(&self, active: bool) -> Duration {
        // pull() is the wait while live; clients get black during back-off.
        if active {
            Duration::ZERO
        } else if self.busy {
            FRAME
        } else {
            HEARTBEAT
        }
    }
}

struct Session {
    started: Instant,
    last: Option<Instant>,
    frames: u64,
}
impl Session {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last: None,
            frames: 0,
        }
    }
    fn frame<'a>(&mut self, stream: &Stream, conv: &'a mut Converter) -> Result<Option<&'a [u8]>> {
        if let Some(sample) = stream.pull(FRAME)? {
            let bytes = conv.convert(sample.buffer().context("empty NV12 sample")?)?;
            if self.last.is_none() {
                eprintln!(
                    "first camera frame in {} ms",
                    self.started.elapsed().as_millis()
                );
            }
            self.last = Some(Instant::now());
            self.frames += 1;
            Ok(Some(bytes))
        } else {
            let stalled = match self.last {
                Some(last) => last.elapsed() >= Duration::from_secs(2),
                None => self.started.elapsed() >= Duration::from_secs(8),
            };
            ensure!(!stalled, "camera stalled");
            Ok(None)
        }
    }
}

pub fn serve(cfg: &Config, device: Loopback) -> Result<()> {
    let stream = Stream::camera(cfg)
        .context("icamerasrc / gc2607-uf (check IPU6 firmware, DKMS and CamHAL)")?;
    let black = frame::black(cfg.frame_size());
    device.send(&black)?;
    device.announce()?;
    eprintln!(
        "{} ready: {}x{} YUYV 30 fps, {:?}, sensor off",
        cfg.device, cfg.width, cfg.height, cfg.profile
    );
    sd_notify::notify(false, &[NotifyState::Ready])?;
    run(cfg, &stream, &device, &black)
}

pub fn run(cfg: &Config, stream: &Stream, out: &impl Output, black: &[u8]) -> Result<()> {
    let mut conv = Converter::new(cfg)?;
    let mut demand = Demand::new(Instant::now());
    let mut active: Option<Session> = None;
    let mut heartbeat = Instant::now();
    let mut pending = None;
    let clear = || -> Result<()> {
        // Overwrite the whole configured loopback ring (max_buffers=4), not
        // just the newest slot. Do not publish live frames during idle grace.
        for _ in 0..4 {
            out.send(black)?;
        }
        Ok(())
    };
    loop {
        if heartbeat.elapsed() >= HEARTBEAT {
            sd_notify::notify(false, &[NotifyState::Watchdog])?;
            heartbeat = Instant::now();
        }
        let event = match pending.take() {
            Some(event) => event,
            None => out.wait(demand.timeout(active.is_some()))?,
        };
        match event {
            Wake::Quit => {
                clear()?;
                return stream.stop();
            }
            Wake::Client(busy) => {
                if demand.busy {
                    // v4l2loopback can replace an unread OFF with ON in its
                    // one-slot event queue. Treat consecutive ONs as a reopen.
                    clear()?;
                    if busy && cfg.idle.is_zero() && active.take().is_some() {
                        stream.stop()?;
                    }
                }
                if busy && active.is_some() {
                    stream.discard_queued();
                }
                demand.event(busy, Instant::now(), cfg.idle);
            }
            Wake::Tick => {}
        }
        if !demand.wanted(active.is_some(), Instant::now()) {
            if let Some(session) = active.take() {
                stream.stop()?;
                eprintln!("sensor off ({} frames)", session.frames);
            }
            if demand.busy {
                out.send(black)?;
            }
            continue;
        }
        let next = if let Some(session) = active.as_mut() {
            session.frame(stream, &mut conv)
        } else {
            eprintln!("capture requested; starting sensor");
            active = Some(Session::new());
            out.send(black)?;
            match stream.play() {
                Ok(()) => continue,
                Err(e) => Err(e),
            }
        };
        match next {
            // A reader can go away while pull() or conversion is running.
            // In that case discard this frame before handling the transition.
            Ok(Some(frame)) if demand.busy => match out.wait(Duration::ZERO)? {
                Wake::Tick => out.send(frame)?,
                event => pending = Some(event),
            },
            Ok(None) if demand.busy && active.as_ref().is_some_and(|s| s.last.is_none()) => {
                out.send(black)?
            }
            Ok(_) => {}
            Err(err) => {
                eprintln!(
                    "camera: {err:#}; retry in {}s if still requested",
                    RETRY.as_secs()
                );
                clear()?;
                stream.stop()?;
                active = None;
                demand.retry_at = Instant::now() + RETRY;
                log_raw_holders();
            }
        }
    }
}

// Expensive /proc walk only on a HAL failure, never in the start/stop path.
fn log_raw_holders() {
    let devices: Vec<_> = fs::read_dir("/sys/class/video4linux")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|d| {
            d.file_name().as_encoded_bytes().starts_with(b"video")
                && fs::read_to_string(d.path().join("name"))
                    .is_ok_and(|n| n.starts_with("Intel IPU6"))
        })
        .filter_map(|d| {
            fs::metadata(std::path::Path::new("/dev").join(d.file_name()))
                .ok()
                .map(|m| m.rdev())
        })
        .collect();
    if devices.is_empty() {
        return;
    }
    let Ok(entries) = fs::read_dir("/proc") else {
        return;
    };
    for p in entries.flatten() {
        let Ok(pid) = p.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        if let Ok(fds) = fs::read_dir(p.path().join("fd"))
            && fds
                .flatten()
                .any(|fd| fs::metadata(fd.path()).is_ok_and(|m| devices.contains(&m.rdev())))
        {
            let comm = fs::read_to_string(p.path().join("comm")).unwrap_or_default();
            eprintln!("raw IPU6 node held by {:?}[{pid}]", comm.trim());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn client_disappears_during_pull() {
        use std::cell::Cell;
        struct EarlyClose {
            steps: Cell<usize>,
            clears: Cell<usize>,
        }
        impl Output for EarlyClose {
            fn wait(&self, timeout: Duration) -> Result<Wake> {
                let step = self.steps.get();
                self.steps.set(step + 1);
                Ok(match step {
                    0 => Wake::Client(true),
                    1 => Wake::Tick,
                    2 => Wake::Client(false),
                    _ => {
                        assert!(!timeout.is_zero());
                        assert!(self.clears.get() >= 4);
                        Wake::Quit
                    }
                })
            }
            fn send(&self, bytes: &[u8]) -> Result<()> {
                assert_eq!(bytes[0], 16, "published a captured frame across disconnect");
                self.clears.set(self.clears.get() + 1);
                Ok(())
            }
        }
        gst::init().unwrap();
        let mut cfg = Config::load().unwrap();
        cfg.idle = Duration::ZERO;
        let stream = Stream::source(&cfg, "videotestsrc is-live=true pattern=white").unwrap();
        let output = EarlyClose {
            steps: Cell::new(0),
            clears: Cell::new(0),
        };
        run(&cfg, &stream, &output, &frame::black(cfg.frame_size())).unwrap();
    }

    #[test]
    fn demand_deadlines_and_failure() {
        let now = Instant::now();
        let mut d = Demand::new(now);
        assert!(!d.wanted(false, now));
        d.event(true, now, FRAME);
        assert!(d.wanted(false, now));
        d.event(false, now, FRAME);
        assert!(d.wanted(true, now));
        assert!(!d.wanted(true, now + FRAME));
        assert!(!d.wanted(false, now)); // no opening purely for idle grace
        d.event(true, now, FRAME);
        assert!(d.wanted(true, now + FRAME));
        d.retry_at = now + RETRY;
        assert!(!d.wanted(false, now));
        assert!(d.wanted(false, now + RETRY));
        d.event(false, now, FRAME);
        assert!(!d.wanted(false, now + RETRY));
    }
}
