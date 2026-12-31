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

fn node() -> Result<u64> {
    let entries: Vec<Value> = serde_json::from_str(&command("pw-dump", &[])?)?;
    entries
        .iter()
        .find(|e| {
            let props = &e["info"]["props"];
            e["type"] == "PipeWire:Interface:Node"
                && props["media.class"] == "Video/Source"
                && (props["node.description"] == "GC2607 Virtual Camera"
                    || props["node.nick"] == "GC2607 Virtual Camera")
        })
        .and_then(|e| e["id"].as_u64())
        .context("no GC2607 Video/Source; check WirePlumber")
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
            retry_node(node, Duration::from_secs(2)).is_ok(),
            "PipeWire GC2607 Video/Source",
        );
    }
    ensure!(!failed, "camera checks failed");
    if live {
        println!("Opening camera via PipeWire (LED on); no frames will be saved");
        retry_node(|| node().and_then(capture), Duration::from_secs(2))?;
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

// Sample a sparse luma grid; never persist the pictures, even on a timeout.
fn capture(id: u64) -> Result<()> {
    let pipe = Stream::new(&format!("pipewiresrc path={id} ! video/x-raw,format=YUY2"))?;
    let start = Instant::now();
    pipe.play()?;
    let mut first = None;
    let mut seen = HashSet::new();
    let mut count = 0;
    let mut levels = [0u64; 256];
    while start.elapsed() < Duration::from_secs(15) {
        let Some(sample) = pipe.pull(Duration::from_millis(250))? else {
            continue;
        };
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
        let first = *first.get_or_insert_with(Instant::now);
        count += 1;
        if count > 40 {
            seen.insert(hash.finish());
            for (sum, n) in levels.iter_mut().zip(histogram) {
                *sum += n;
            }
        }
        if count == 90 {
            let fps = 89. / first.elapsed().as_secs_f64();
            let total = levels.iter().sum::<u64>() as f64;
            let pct = |part: &[u64]| 100. * part.iter().sum::<u64>() as f64 / total;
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
            ensure!(seen.len() > 10, "frozen picture");
            return Ok(());
        }
    }
    bail!("live capture timeout: black or stalled stream ({count} frames)")
}

#[cfg(test)]
mod tests {
    use super::*;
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
