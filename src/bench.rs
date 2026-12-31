//! Compare only the transform path, using the same raw frame in both cases.
//! No capture hardware, Python, real-time pacing or output device is involved.
use crate::{
    config::Config,
    frame::Converter,
    stream::{INPUT, Stream},
};
use anyhow::{Context, Result, ensure};
use gst::prelude::*;
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

fn measure(input: &gst::Buffer, cfg: &Config, old: bool) -> Result<()> {
    let transforms = if old {
        " ! videoflip method=rotate-180 ! videoconvert ! videoscale ! video/x-raw,format=YUY2,width=1280,height=720,framerate=30/1"
    } else if cfg.height == 720 {
        " ! videoscale ! video/x-raw,width=1280,height=720"
    } else {
        ""
    };
    let pipe = Stream::new(&format!(
        "appsrc name=src format=time ! {INPUT}{transforms}"
    ))?;
    let src = pipe
        .pipeline
        .by_name("src")
        .unwrap()
        .downcast::<gst_app::AppSrc>()
        .unwrap();
    let mut conv = Converter::new(cfg)?;
    let mut samples = Vec::new();
    pipe.play()?;
    for i in 0..220 {
        let start = Instant::now();
        src.push_buffer(input.clone())?;
        let sample = pipe
            .pull(Duration::from_secs(2))?
            .context("benchmark timeout")?;
        let buffer = sample.buffer().context("empty frame")?;
        if old {
            ensure!(buffer.size() == 1280 * 720 * 2);
            black_box(buffer);
        } else {
            black_box(conv.convert(buffer)?);
        }
        if i >= 20 {
            samples.push(start.elapsed());
        }
    }
    samples.sort();
    let name = if old {
        "old transforms 720p".into()
    } else {
        format!("Rust {}p", cfg.height)
    };
    println!(
        "{name}: median {:.3} ms, p95 {:.3} ms",
        samples[99].as_secs_f64() * 1e3,
        samples[189].as_secs_f64() * 1e3
    );
    Ok(())
}

pub fn run(cfg: &Config) -> Result<()> {
    let generator = Stream::new(&format!(
        "videotestsrc num-buffers=1 pattern=smpte ! {INPUT}"
    ))?;
    generator.play()?;
    let sample = generator
        .pull(Duration::from_secs(2))?
        .context("no test pattern")?;
    let input = sample
        .buffer_owned()
        .context("test pattern has no buffer")?;
    println!("200 frames per path, 1080p NV12 SMPTE, appsrc → appsink + transform only");
    measure(&input, cfg, true)?;
    measure(&input, cfg, false)
}
