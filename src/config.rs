use anyhow::{Context, Result, bail, ensure};
use std::{env, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Profile {
    Natural,
    LowLight,
    Neutral,
}

#[derive(Debug)]
pub struct Config {
    pub device: String,
    pub idle: Duration,
    pub width: usize,
    pub height: usize,
    pub profile: Profile,
    pub full_range: bool,
    pub anti_banding: String,
    pub ev: i32,
    pub buffers: u32,
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::read(|key| env::var(format!("GC2607_VCAM_{key}")).ok())
    }

    fn read(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let value = |key, default: &str| get(key).unwrap_or_else(|| default.into());
        let (width, height) = match value("RESOLUTION", "1080p").as_str() {
            "1080p" => (1920, 1080),
            "720p" => (1280, 720),
            _ => bail!("RESOLUTION must be 1080p or 720p"),
        };
        let profile = match value("PROFILE", "natural").as_str() {
            "natural" => Profile::Natural,
            "low-light" => Profile::LowLight,
            "neutral" => Profile::Neutral,
            _ => bail!("PROFILE must be natural, low-light or neutral"),
        };
        let full_range = match value("INPUT_RANGE", "full").as_str() {
            "full" => true,
            "limited" => false,
            _ => bail!("INPUT_RANGE must be full or limited"),
        };
        let idle: f64 = value("IDLE_SEC", "1").parse().context("IDLE_SEC")?;
        ensure!((0.0..=30.0).contains(&idle), "IDLE_SEC must be in 0..30");
        let anti_banding = value("ANTIBANDING", "auto");
        ensure!(
            matches!(anti_banding.as_str(), "auto" | "50" | "60" | "off"),
            "ANTIBANDING must be auto, 50, 60 or off"
        );
        let ev = value("EV", "0").parse().context("EV")?;
        ensure!((-3..=3).contains(&ev), "EV must be in -3..3");
        // icamerasrc returns a buffer to CamHAL on final release. Leave room
        // for its per-frame requests (gc2607-uf: maxRequestsInflight=6);
        // this pool is NOT the queue of completed frames at appsink.
        let buffers = value("BUFFERS", "6").parse().context("BUFFERS")?;
        ensure!((3..=6).contains(&buffers), "BUFFERS must be in 3..6");
        Ok(Self {
            device: value("DEVICE", "/dev/video60"),
            idle: Duration::from_secs_f64(idle),
            width,
            height,
            profile,
            full_range,
            anti_banding,
            ev,
            buffers,
        })
    }

    pub fn frame_size(&self) -> usize {
        self.width * self.height * 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_is_bounded() {
        let config = |name, value: &str| Config::read(|k| (name == k).then(|| value.into()));
        let default = Config::read(|_| None).unwrap();
        assert_eq!(default.frame_size(), 1920 * 1080 * 2);
        assert_eq!(default.buffers, 6);
        assert_eq!(config("BUFFERS", "4").unwrap().buffers, 4);
        assert_eq!(
            config("RESOLUTION", "720p").unwrap().frame_size(),
            1280 * 720 * 2
        );
        for (key, value) in [
            ("EV", "-4"),
            ("IDLE_SEC", "NaN"),
            ("IDLE_SEC", "-1"),
            ("BUFFERS", "128"),
            ("ANTIBANDING", "50 ! fakesink"),
            ("RESOLUTION", "4k"),
            ("PROFILE", "unknown"),
        ] {
            assert!(config(key, value).is_err(), "{key}");
        }
    }
}
