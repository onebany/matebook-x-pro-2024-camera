use crate::config::Config;
use anyhow::{Context, Result, bail};
use gst::prelude::*;
use std::time::Duration;

pub const INPUT: &str = "video/x-raw,format=NV12,width=1920,height=1080,framerate=30/1";

pub struct Stream {
    pub pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    bus: gst::Bus,
}

impl Stream {
    pub fn camera(cfg: &Config) -> Result<Self> {
        // Only numbers and validated enum nicks reach the GStreamer parser.
        let source = format!(
            "icamerasrc device-name=gc2607-uf buffer-count={} antibanding-mode={} ev={} color-range={}",
            cfg.buffers,
            cfg.anti_banding,
            cfg.ev,
            if cfg.full_range { "full" } else { "reduced" }
        );
        Self::source(cfg, &source)
    }
    pub fn source(cfg: &Config, source: &str) -> Result<Self> {
        let scale = if cfg.height == 720 {
            " ! videoscale ! video/x-raw,width=1280,height=720"
        } else {
            ""
        };
        Self::new(&format!("{source} ! {INPUT}{scale}"))
    }
    pub fn new(description: &str) -> Result<Self> {
        // Independent of the number of buffers in the driver's pool, never
        // build a backlog of finished frames waiting for the converter.
        let pipeline = gst::parse::launch(&format!("{description} ! appsink name=frames max-buffers=1 drop=true sync=false enable-last-sample=false wait-on-eos=false"))?
            .downcast::<gst::Pipeline>().ok().context("not a pipeline")?;
        let sink = pipeline
            .by_name("frames")
            .and_then(|s| s.downcast().ok())
            .context("missing appsink")?;
        let bus = pipeline.bus().context("missing pipeline bus")?;
        Ok(Self {
            pipeline,
            sink,
            bus,
        })
    }
    pub fn play(&self) -> Result<()> {
        if self.pipeline.set_state(gst::State::Playing).is_err() {
            self.check_bus()?;
            bail!("camera did not enter PLAYING");
        }
        Ok(())
    }
    pub fn stop(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Null)
            .context("camera failed to stop")?;
        Ok(())
    }
    fn check_bus(&self) -> Result<()> {
        // Drain *all* message types to keep a long-running session bounded.
        while let Some(msg) = self.bus.pop() {
            if let gst::MessageView::Error(err) = msg.view() {
                bail!(
                    "{}: {} ({:?})",
                    err.src().map(|s| s.name()).unwrap_or_default(),
                    err.error(),
                    err.debug()
                );
            }
        }
        Ok(())
    }
    pub fn discard_queued(&self) {
        // max-buffers=1: never carry a queued grace-period frame across clients.
        let _ = self.sink.try_pull_sample(gst::ClockTime::ZERO);
    }
    pub fn pull(&self, timeout: Duration) -> Result<Option<gst::Sample>> {
        let sample = self
            .sink
            .try_pull_sample(gst::ClockTime::try_from(timeout)?);
        self.check_bus()?;
        if sample.is_none() && self.sink.is_eos() {
            bail!("unexpected end of stream");
        }
        Ok(sample)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backlog_is_limited_to_the_latest_frame() {
        gst::init().unwrap();
        let stream =
            Stream::new("videotestsrc num-buffers=12 ! video/x-raw,width=32,height=32").unwrap();
        stream.play().unwrap();
        // wait-on-eos=false lets the finite source finish before the first pull.
        let eos = stream
            .bus
            .timed_pop_filtered(gst::ClockTime::from_seconds(3), &[gst::MessageType::Eos]);
        assert!(eos.is_some(), "source blocked on a full queue");
        let sample = stream.pull(Duration::ZERO).unwrap().unwrap();
        assert_eq!(sample.buffer().unwrap().offset(), 11);
        assert!(stream.sink.is_eos());
    }

    #[test]
    fn eos_is_a_failure_not_a_frozen_picture() {
        gst::init().unwrap();
        let p = Stream::new("videotestsrc num-buffers=1 ! video/x-raw,width=32,height=32").unwrap();
        p.play().unwrap();
        assert!(p.pull(Duration::from_secs(2)).unwrap().is_some());
        let err = p.pull(Duration::from_secs(2)).unwrap_err();
        assert!(err.to_string().contains("end of stream"));
    }
}
