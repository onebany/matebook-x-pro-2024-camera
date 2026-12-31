//! Full-resolution NV12 → YUYV. No intermediate rotated image or frame history.
use crate::config::{Config, Profile};
use anyhow::{Result, ensure};
use gst_video::{VideoFormat, VideoFrameRef, VideoInfo, prelude::*};

pub struct Converter {
    info: VideoInfo,
    tone: [u8; 256],
    chroma: [u8; 1024],
    filtered: Option<Vec<u8>>,
    output: Vec<u8>,
}

impl Converter {
    pub fn new(cfg: &Config) -> Result<Self> {
        let info =
            VideoInfo::builder(VideoFormat::Nv12, cfg.width as u32, cfg.height as u32).build()?;
        let (tone, chroma) = tables(cfg.profile, cfg.full_range);
        Ok(Self {
            info,
            tone,
            chroma,
            filtered: (cfg.profile == Profile::LowLight).then(|| vec![0; cfg.width]),
            output: vec![0; cfg.frame_size()],
        })
    }

    pub fn convert(&mut self, buffer: &gst::BufferRef) -> Result<&[u8]> {
        // Honour the HAL's GstVideoMeta: UV need not start at width * height.
        let frame = VideoFrameRef::from_buffer_ref_readable(buffer, &self.info)?;
        let (w, h) = (self.info.width() as usize, self.info.height() as usize);
        ensure!(
            frame.format() == VideoFormat::Nv12
                && frame.width() == self.info.width()
                && frame.height() == self.info.height(),
            "unexpected NV12 layout"
        );
        let sy = usize::try_from(frame.plane_stride()[0])?;
        let suv = usize::try_from(frame.plane_stride()[1])?;
        ensure!(sy >= w && suv >= w, "short NV12 stride");
        let y = frame.plane_data(0)?;
        let uv = frame.plane_data(1)?;
        ensure!(
            y.len() >= sy * h && uv.len() >= suv * (h / 2),
            "short NV12 plane"
        );
        for (r, line) in self.output.chunks_exact_mut(w * 2).rev().enumerate() {
            let center = r / 2;
            let neighbor = if r % 2 == 0 {
                center.saturating_sub(1)
            } else {
                (center + 1).min(h / 2 - 1)
            };
            let mut luma = &y[r * sy..][..w];
            if let Some(tmp) = &mut self.filtered
                && r > 0
                && r + 1 < h
            {
                denoise(&y[(r - 1) * sy..][..w], luma, &y[(r + 1) * sy..][..w], tmp);
                luma = tmp;
            }
            row(
                luma,
                &uv[center * suv..][..w],
                &uv[neighbor * suv..][..w],
                line,
                &self.tone,
                &self.chroma,
            );
        }
        Ok(&self.output)
    }
}

// Low-light only: damp small fluctuations in flat regions. The strongest
// neighbour vetoes smoothing across edges. No history, motion trails or latency
// from waiting for a subsequent frame.
fn denoise(up: &[u8], src: &[u8], down: &[u8], dst: &mut [u8]) {
    let n = src.len();
    assert!(n >= 2 && up.len() == n && down.len() == n && dst.len() == n);
    dst[0] = src[0];
    dst[n - 1] = src[n - 1];
    // No short-circuit on individual neighbours: LLVM can vectorize the row.
    for x in 1..n - 1 {
        let y = src[x];
        let neighbors = [src[x - 1], src[x + 1], up[x], down[x]];
        let edge = neighbors
            .map(|p| p.abs_diff(y))
            .into_iter()
            .fold(0, u8::max);
        let sum = neighbors.map(u16::from).iter().sum::<u16>();
        let smooth = ((4 * u16::from(y) + sum + 4) / 8) as u8;
        dst[x] = if edge <= 12 { smooth } else { y };
    }
}

// GC2607's default tuning says full range. Most YUYV readers expect video
// levels. A gentle midtone lift preserves both endpoints and grey balance.
fn tables(profile: Profile, full: bool) -> ([u8; 256], [u8; 1024]) {
    let lift = match profile {
        Profile::Neutral => 0.,
        Profile::Natural => 0.10,
        Profile::LowLight => 0.32,
    };
    let tone = std::array::from_fn(|i| {
        let y = if full {
            i as f64 / 255.
        } else {
            ((i as f64 - 16.) / 219.).clamp(0., 1.)
        };
        (16. + 219. * (y + lift * y * (1. - y))).round() as u8
    });
    // The index is 3 * center + neighbor: vertical 4:2:0 → 4:2:2
    // interpolation and range conversion in a single rounding step.
    let chroma = std::array::from_fn(|i| {
        let value = i as f64 / 4.;
        let scaled = if full {
            128. + (value - 128.) * 224. / 255.
        } else {
            value
        };
        scaled.round().clamp(16., 240.) as u8
    });
    (tone, chroma)
}

#[inline]
fn row(y: &[u8], uv: &[u8], near: &[u8], dst: &mut [u8], tone: &[u8; 256], chroma: &[u8; 1024]) {
    let c = |a: u8, b: u8| chroma[3 * a as usize + b as usize];
    let input = y
        .as_chunks::<2>()
        .0
        .iter()
        .zip(uv.as_chunks::<2>().0)
        .zip(near.as_chunks::<2>().0);
    for (((&[a, b], &[u, v]), &[nu, nv]), out) in
        input.zip(dst.as_chunks_mut::<4>().0.iter_mut().rev())
    {
        *out = [tone[b as usize], c(u, nu), tone[a as usize], c(v, nv)];
    }
}

pub fn black(size: usize) -> Vec<u8> {
    [16u8, 128].repeat(size / 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn low_light_reduces_noise_without_blending_edges() {
        let reference = [48, 48, 48, 48, 48, 180, 180];
        let mut dst = [0; 7];
        denoise(
            &reference,
            &[48, 48, 56, 48, 48, 180, 180],
            &reference,
            &mut dst,
        );
        assert_eq!(dst, [48, 49, 52, 49, 48, 180, 180]);
    }
    #[test]
    fn rotation_keeps_uv_order_and_interpolates() {
        let (tone, chroma) = tables(Profile::Neutral, false);
        let mut out = [0; 8];
        row(
            &[20, 40, 60, 80],
            &[80, 160, 100, 120],
            &[40, 200, 120, 140],
            &mut out,
            &tone,
            &chroma,
        );
        assert_eq!(out, [80, 105, 60, 125, 40, 70, 20, 170]);
    }
    #[test]
    fn curves_keep_endpoints_and_neutrals() {
        for p in [Profile::Neutral, Profile::Natural, Profile::LowLight] {
            let (tone, chroma) = tables(p, true);
            assert!(tone.is_sorted() && chroma.is_sorted());
            assert_eq!((tone[0], tone[255], chroma[512]), (16, 235, 128));
        }
        assert!(tables(Profile::LowLight, true).0[96] > tables(Profile::Natural, true).0[96]);
    }
    #[test]
    fn padded_planes_and_vertical_flip() {
        gst::init().unwrap();
        let mut cfg = Config::load().unwrap();
        cfg.width = 4;
        cfg.height = 2;
        cfg.full_range = false;
        cfg.profile = Profile::Neutral;
        let mut buf = gst::Buffer::from_mut_slice(vec![
            20u8, 21, 22, 23, 0, 0, 0, 0, 30, 31, 32, 33, 0, 0, 0, 0, 0, 0, 0, 0, 80, 90, 100, 110,
            0, 0, 0, 0,
        ]);
        gst_video::VideoMeta::add_full(
            buf.get_mut().unwrap(),
            gst_video::VideoFrameFlags::empty(),
            VideoFormat::Nv12,
            4,
            2,
            &[0, 20],
            &[8, 8],
        )
        .unwrap();
        let mut conv = Converter::new(&cfg).unwrap();
        assert_eq!(
            conv.convert(&buf).unwrap(),
            [
                33, 100, 32, 110, 31, 80, 30, 90, 23, 100, 22, 110, 21, 80, 20, 90
            ]
        );
        assert!(conv.convert(&gst::Buffer::with_size(3).unwrap()).is_err());
    }
}
