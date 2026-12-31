//! Optional observations during --live. These are read-only subdevices, not
//! raw capture nodes. Never start a stream or change a sensor control here.
use edgefirst_v4l2::{
    controls::{self, ControlValue},
    events,
    uapi::{V4L2_CID_EXPOSURE, V4L2_EVENT_FRAME_SYNC},
};
use std::{
    fs::{self, File},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};

// linux/v4l2-controls.h (not yet named by edgefirst-v4l2).
const VBLANK: u32 = 0x009e_0901;
const HBLANK: u32 = 0x009e_0902;
const ANALOGUE_GAIN: u32 = 0x009e_0903;
const PIXEL_RATE: u32 = 0x009f_0902;

fn subdevice(matches: impl Fn(&str) -> bool) -> Option<File> {
    fs::read_dir("/sys/class/video4linux")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let node = entry.file_name();
            if !node.as_encoded_bytes().starts_with(b"v4l-subdev") {
                return None;
            }
            let name = fs::read_to_string(entry.path().join("name")).ok()?;
            if !matches(name.trim()) {
                return None;
            }
            File::options()
                .read(true)
                .custom_flags(nix::libc::O_NONBLOCK)
                .open(Path::new("/dev").join(node))
                .ok()
        })
}

struct Sensor {
    vblank: u32,
    fps: f64,
    exposure_ms: f64,
    gain_code: u32,
}
impl Sensor {
    fn read(fd: &File) -> Option<Self> {
        let get = |id| {
            let info = controls::query(fd, id).ok()?;
            match controls::get(fd, &info).ok()? {
                ControlValue::Integer(n) => u32::try_from(n).ok(),
                ControlValue::Integer64(n) => u32::try_from(n).ok(),
                _ => None,
            }
        };
        Self::timing(
            get(PIXEL_RATE)?,
            get(HBLANK)?,
            get(VBLANK)?,
            get(V4L2_CID_EXPOSURE)?,
            get(ANALOGUE_GAIN)?,
        )
    }

    fn timing(
        pixel_rate: u32,
        hblank: u32,
        vblank: u32,
        exposure: u32,
        gain_code: u32,
    ) -> Option<Self> {
        if pixel_rate == 0 {
            return None;
        }
        // The GC2607 has one physical mode, even for scaled 720p output.
        let line_time = (1920. + f64::from(hblank)) / f64::from(pixel_rate);
        Some(Self {
            vblank,
            fps: 1. / (line_time * (1080. + f64::from(vblank))),
            exposure_ms: 1000. * line_time * f64::from(exposure),
            gain_code,
        })
    }
}

#[derive(Default)]
struct SyncRate {
    first: Option<(u32, Duration)>,
    fps: Option<f64>,
}
impl SyncRate {
    fn observe(&mut self, sequence: u32, timestamp: Duration) {
        // One subscription on this fd: the event sequence counts frame starts,
        // including events overwritten in the kernel queue between two pulls.
        let (start, time) = *self.first.get_or_insert((sequence, timestamp));
        let elapsed = timestamp.saturating_sub(time);
        if elapsed >= Duration::from_secs(1) {
            self.fps = Some(f64::from(sequence.wrapping_sub(start)) / elapsed.as_secs_f64());
        }
    }
}

#[derive(Default)]
pub(super) struct Timing {
    receiver: Option<File>,
    sensor: Option<File>,
    sync: SyncRate,
    settings: Vec<Sensor>,
}
impl Timing {
    pub fn open() -> Self {
        // gc2607-uf-0 in the pinned MateBook profile. The kernel delivers
        // events separately to each fd, so this cannot consume CamHAL's SOFs.
        let receiver = subdevice(|s| matches!(s, "Intel IPU6 CSI2 0" | "Intel IPU6 CSI-2 0"))
            .filter(|fd| events::subscribe(fd, V4L2_EVENT_FRAME_SYNC, 0, 0).is_ok());
        Self {
            receiver,
            sensor: subdevice(|s| s.starts_with("gc2607 ")),
            sync: SyncRate::default(),
            settings: Vec::new(),
        }
    }

    pub fn sample(&mut self, frame: usize) {
        if let Some(fd) = &self.receiver
            && let Ok(events) = events::drain(fd, 16)
        {
            for event in events {
                self.sync.observe(event.sequence(), event.timestamp());
            }
        }
        if (frame == 1 || frame.is_multiple_of(10))
            && let Some(s) = self.sensor.as_ref().and_then(Sensor::read)
        {
            self.settings.push(s);
        }
    }

    pub fn report(&self) {
        if let Some(fps) = self.sync.fps {
            println!("IPU6 CSI-2 frame-start events: {fps:.1} fps");
        } else {
            println!("IPU6 CSI-2 frame-start events: unavailable");
        }
        if let (Some(fast), Some(slow), Some(last)) = (
            self.settings.iter().min_by_key(|s| s.vblank),
            self.settings.iter().max_by_key(|s| s.vblank),
            self.settings.last(),
        ) {
            println!(
                "GC2607 settings: VBLANK {}..{}, programmed {:.1}..{:.1} fps; last exposure {:.1} ms, gain code {}/64",
                fast.vblank, slow.vblank, slow.fps, fast.fps, last.exposure_ms, last.gain_code
            );
        } else {
            println!("GC2607 settings: unavailable");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_sensor_timing_not_loopback_caps() {
        let s = Sensor::timing(65_368_695, 39, 36, 1003, 382).unwrap();
        assert!((s.fps - 29.9).abs() < 0.001);
        assert!((s.exposure_ms - 30.06).abs() < 0.01);
        let s = Sensor::timing(65_368_695, 39, 1152, 1003, 382).unwrap();
        assert!((s.fps - 14.95).abs() < 0.001);
        assert!(Sensor::timing(0, 39, 36, 1003, 382).is_none());
    }

    #[test]
    fn frame_sync_uses_kernel_time_and_counts_skipped_events() {
        let mut sync = SyncRate::default();
        sync.observe(u32::MAX - 29, Duration::from_secs(42));
        assert_eq!(sync.fps, None);
        sync.observe(0, Duration::from_secs(43));
        assert_eq!(sync.fps, Some(30.));
    }
}
