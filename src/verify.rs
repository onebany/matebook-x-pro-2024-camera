mod timing;

use crate::{
    config::Config,
    frame,
    loopback::{Output, Wake},
    service,
    stream::Stream,
};
use anyhow::{Context, Result, bail, ensure};
use gst_video::{VideoFormat, VideoFrameRef, VideoInfo, prelude::*};
use serde_json::Value;
use std::{
    cell::Cell,
    collections::HashSet,
    fs,
    hash::{DefaultHasher, Hasher},
    os::unix::fs::FileTypeExt,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

// Exercise the real start/stop loop with synthetic frames. Never open a video
// device, query the HAL or require an interactive desktop for this check.
struct TestOutput {
    started: Instant,
    frames: Cell<usize>,
    open: Cell<bool>,
    clears: Cell<usize>,
}
impl Output for TestOutput {
    fn wait(&self, timeout: Duration) -> Result<Wake> {
        ensure!(
            self.started.elapsed() < Duration::from_secs(5),
            "synthetic test timeout"
        );
        let count = self.frames.get();
        if !self.open.get() {
            ensure!(timeout > Duration::ZERO, "stream still active after stop");
            ensure!(
                self.clears.get() >= count / 3 * 4,
                "camera not cleared on close"
            );
            if count >= 6 {
                return Ok(Wake::Quit);
            }
            self.open.set(true);
            Ok(Wake::Client(true))
        } else if count == 3 || count == 6 {
            // After the next open a first black frame precedes new samples.
            if self.clears.get() == (count / 3 - 1) * 4 {
                self.open.set(false);
                return Ok(Wake::Client(false));
            }
            Ok(Wake::Tick)
        } else {
            Ok(Wake::Tick)
        }
    }
    fn send(&self, frame: &[u8]) -> Result<()> {
        if frame[0] == 16 {
            if !self.open.get() {
                self.clears.set(self.clears.get() + 1);
            }
        } else {
            ensure!(
                self.open.get()
                    && (216..=235).contains(&frame[0])
                    && frame[..4] == [frame[0], 128, frame[0], 128],
                "wrong test frame"
            );
            self.frames.set(self.frames.get() + 1);
        }
        Ok(())
    }
}

pub fn selftest(mut cfg: Config) -> Result<()> {
    println!("Synthetic self-test (videotestsrc, webcam stays off)");
    cfg.idle = Duration::ZERO;
    let stream = Stream::source(&cfg, "videotestsrc is-live=true pattern=white")?;
    let output = TestOutput {
        started: Instant::now(),
        frames: Cell::new(0),
        open: Cell::new(false),
        clears: Cell::new(0),
    };
    service::run(&cfg, &stream, &output, &frame::black(cfg.frame_size()))?;
    ensure!(output.frames.get() == 6 && output.clears.get() >= 8);
    println!(
        "selftest ok: two synthetic capture sessions, {}p",
        cfg.height
    );
    Ok(())
}

fn command(name: &str, args: &[&str]) -> Result<String> {
    let data = Command::new(name)
        .args(args)
        .output()
        .with_context(|| name.to_owned())?;
    ensure!(
        data.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&data.stderr)
    );
    Ok(String::from_utf8(data.stdout)?)
}

fn node(loopback: &str) -> Result<u64> {
    let entries: Vec<Value> = serde_json::from_str(&command("pw-dump", &[])?)?;
    let camera = entries
        .iter()
        .find(|e| {
            let props = &e["info"]["props"];
            e["type"] == "PipeWire:Interface:Node"
                && props["media.class"] == "Video/Source"
                && (props["node.description"] == "GC2607 Virtual Camera"
                    || props["node.nick"] == "GC2607 Virtual Camera")
        })
        .context("no GC2607 Video/Source; check WirePlumber")?;
    if let Some(sizes) = stale_sizes(&camera["info"]["params"]["EnumFormat"], loopback) {
        eprintln!(
            "WARN  PipeWire lists {sizes}, loopback reports {}. Check negotiated size in --live.",
            loopback.trim()
        );
    }
    camera["id"].as_u64().context("missing PipeWire node id")
}

fn stale_sizes(formats: &Value, loopback: &str) -> Option<String> {
    let (expected, _) = loopback.strip_prefix("YUYV:")?.split_once('@')?;
    let mut sizes = Vec::new();
    for mode in formats.as_array()?.iter().filter(|m| m["format"] == "YUY2") {
        let size = &mode["size"];
        // Only compare discrete sizes. Don't guess the contents of a range.
        let name = format!("{}x{}", size["width"].as_u64()?, size["height"].as_u64()?);
        if name == expected {
            return None;
        }
        if !sizes.contains(&name) {
            sizes.push(name);
        }
    }
    (!sizes.is_empty()).then(|| sizes.join(", "))
}

pub fn status(live: bool) -> Result<()> {
    ensure!(
        !nix::unistd::Uid::effective().is_root(),
        "run verify as the desktop user, not with sudo"
    );
    let mut failed = false;
    let mut check = |ok: bool, label: &str| {
        println!("{}  {label}", if ok { "OK  " } else { "FAIL" });
        failed |= !ok;
    };
    let kernel = command("uname", &["-r"])?;
    check(
        command("lspci", &["-nnk", "-s", "00:05.0"])?.contains("in use: intel-ipu6"),
        "intel-ipu6 bound",
    );
    check(Path::new("/dev/ipu-psys0").exists(), "/dev/ipu-psys0");
    check(
        Path::new("/sys/bus/i2c/drivers/gc2607/i2c-GCTI2607:00").is_dir(),
        "gc2607 sensor bound",
    );
    for name in ["gc2607", "ipu-bridge-gc2607", "ipu6-drivers"] {
        let dkms = command("dkms", &["status", "-m", name])?;
        check(
            dkms.lines()
                .any(|s| s.contains(kernel.trim()) && s.contains(": installed")),
            &format!("DKMS {name} for {}", kernel.trim()),
        );
    }
    check(
        command("systemctl", &["is-active", "gc2607-virtual-camera"]).is_ok(),
        "systemd service active",
    );
    let format = fs::read_to_string("/sys/class/video4linux/video60/format").unwrap_or_default();
    check(
        fs::metadata("/dev/video60").is_ok_and(|m| m.file_type().is_char_device())
            && fs::read_to_string("/sys/class/video4linux/video60/state")
                .is_ok_and(|s| s.trim() == "capture"),
        &format!("/dev/video60 {}", format.trim()),
    );
    let mut raw = 0;
    let mut readable = 0;
    for d in fs::read_dir("/sys/class/video4linux")? {
        let d = d?;
        if !d.file_name().as_encoded_bytes().starts_with(b"video") {
            continue;
        }
        if fs::read_to_string(d.path().join("name"))?.starts_with("Intel IPU6") {
            raw += 1;
            if nix::unistd::access(
                &Path::new("/dev").join(d.file_name()),
                nix::unistd::AccessFlags::R_OK,
            )
            .is_ok()
            {
                readable += 1;
            }
        }
    }
    check(
        raw > 0 && readable == 0,
        &format!("{readable} of {raw} IPU6 nodes readable by desktop user (expected 0)"),
    );
    if !live {
        check(
            retry_node(|| node(&format), Duration::from_secs(2)).is_ok(),
            "PipeWire GC2607 Video/Source",
        );
    }
    ensure!(!failed, "camera checks failed");
    if live {
        println!("Opening camera via PipeWire (LED on); no frames will be saved");
        // A completed but slow or frozen test is not a transient node error.
        // Do not turn the webcam on a second time for such a result.
        retry_node(|| node(&format).and_then(capture), Duration::from_secs(2))?.validate()?;
    }
    Ok(())
}

fn retry_node<T>(mut attempt: impl FnMut() -> Result<T>, wait: Duration) -> Result<T> {
    attempt().or_else(|err| {
        eprintln!("{err:#}; retrying after PipeWire re-enumeration");
        std::thread::sleep(wait);
        attempt()
    })
}

struct Measurement {
    fps: f64,
    distinct: usize,
}
impl Measurement {
    fn validate(&self) -> Result<()> {
        ensure!(self.distinct > 10, "frozen picture");
        ensure!(
            self.fps >= 27.,
            "below 27 fps (90% of the 30 fps target); check capture stats in the service journal"
        );
        ensure!(
            self.distinct >= 45,
            "too many repeated pictures (expected at least 45/50 distinct)"
        );
        Ok(())
    }
}

// Sample a sparse luma grid; never persist the pictures, even on a timeout.
fn capture(id: u64) -> Result<Measurement> {
    let pipe = Stream::new(&format!("pipewiresrc path={id} ! video/x-raw,format=YUY2"))?;
    measure(&pipe, timing::Timing::open)
}

fn measure(pipe: &Stream, observe: impl Fn() -> timing::Timing) -> Result<Measurement> {
    let start = Instant::now();
    pipe.play()?;
    let mut first = None;
    let mut previous = None;
    let mut gaps = Vec::with_capacity(89);
    let mut timing = None;
    let mut seen = HashSet::new();
    let mut count = 0;
    let mut levels = [0u64; 256];
    while start.elapsed() < Duration::from_secs(15) {
        let Some(sample) = pipe.pull(Duration::from_millis(250))? else {
            continue;
        };
        let arrival = Instant::now();
        let info = VideoInfo::from_caps(sample.caps().context("missing caps")?)?;
        ensure!(info.format() == VideoFormat::Yuy2, "expected YUYV");
        let frame = VideoFrameRef::from_buffer_ref_readable(
            sample.buffer().context("empty sample")?,
            &info,
        )?;
        let stride = usize::try_from(frame.plane_stride()[0])?;
        let width = info.width() as usize * 2;
        ensure!(stride >= width && width > 0);
        let mut hash = DefaultHasher::new();
        let mut non_black = 0;
        let mut histogram = [0u64; 256];
        for line in frame.plane_data(0)?.chunks_exact(stride).step_by(8) {
            for &y in line[..width].iter().step_by(16) {
                hash.write_u8(y);
                histogram[y as usize] += 1;
                if y > 20 {
                    non_black += 1;
                }
            }
        }
        if first.is_none() && non_black < 16 {
            continue;
        }
        drop(frame);
        drop(sample);
        let first = *first.get_or_insert(arrival);
        if let Some(last) = previous.replace(arrival) {
            gaps.push(arrival - last);
        }
        count += 1;
        let timing = timing.get_or_insert_with(&observe);
        timing.sample(count);
        if count > 40 {
            seen.insert(hash.finish());
            for (sum, n) in levels.iter_mut().zip(histogram) {
                *sum += n;
            }
        }
        if count == 90 {
            let fps = gaps.len() as f64 / (arrival - first).as_secs_f64();
            gaps.sort_unstable();
            let total = levels.iter().sum::<u64>();
            let pct = |part: &[u64]| 100. * part.iter().sum::<u64>() as f64 / total as f64;
            let luma = |p: u64| {
                let mut sum = 0;
                levels
                    .iter()
                    .position(|&n| {
                        sum += n;
                        sum * 100 >= p * total
                    })
                    .unwrap_or(255)
            };
            let gap_ms = |p: usize| gaps[(p * gaps.len()).div_ceil(100) - 1].as_secs_f64() * 1000.;
            println!(
                "{}x{}: first non-black {} ms, {:.1} fps, {}/50 distinct; Y≤16 {:.1}%, Y≥235 {:.1}%",
                info.width(),
                info.height(),
                (first - start).as_millis(),
                fps,
                seen.len(),
                pct(&levels[..17]),
                pct(&levels[235..])
            );
            println!(
                "PipeWire frame gaps: median {:.1} ms, p95 {:.1} ms; Y p10/50/90: {}/{}/{}",
                gap_ms(50),
                gap_ms(95),
                luma(10),
                luma(50),
                luma(90)
            );
            timing.report();
            return Ok(Measurement {
                fps,
                distinct: seen.len(),
            });
        }
    }
    bail!("live capture timeout: black or stalled stream ({count} frames)")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measurement_reads_a_moving_test_pattern_without_hardware() {
        gst::init().unwrap();
        let pipe = Stream::new("videotestsrc is-live=true pattern=snow ! video/x-raw,format=YUY2,width=160,height=120,framerate=90/1").unwrap();
        let result = measure(&pipe, timing::Timing::default).unwrap();
        assert_eq!(result.distinct, 50);
        assert!(result.fps.is_finite());
    }

    #[test]
    fn stale_pipewire_sizes_are_advisory() {
        let mode = |w, h| serde_json::json!({"format": "YUY2", "size":{"width": w, "height": h}});
        let small = mode(1280, 720);
        let mut formats = Value::Array(vec![small.clone(), small]);
        let expected = "YUYV:1920x1080@30\n";
        assert_eq!(stale_sizes(&formats, expected).as_deref(), Some("1280x720"));
        formats.as_array_mut().unwrap().push(mode(1920, 1080));
        assert_eq!(stale_sizes(&formats, expected), None);
        assert_eq!(stale_sizes(&Value::Null, expected), None);
    }
    #[test]
    fn live_target_rejects_slow_and_repeated_frames() {
        let check = |fps, distinct| Measurement { fps, distinct }.validate();
        assert!(check(14.8, 50).is_err());
        assert!(check(30., 25).is_err());
        assert!(check(29.9, 50).is_ok());
    }
    #[test]
    fn pipewire_retry_includes_lookup() {
        let mut attempts = 0;
        let id = retry_node(
            || {
                attempts += 1;
                if attempts == 1 {
                    bail!("missing node");
                }
                Ok(42)
            },
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!((id, attempts), (42, 2));
    }
    #[test]
    fn synthetic_capture_sessions() {
        gst::init().unwrap();
        selftest(Config::load().unwrap()).unwrap();
    }
}
