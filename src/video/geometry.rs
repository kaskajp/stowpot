use crate::media::{Failure, Stream};
use schemars::JsonSchema;
use serde::Serialize;

const MAX_SOURCE_DIMENSION: u32 = 16_384;
const MAX_SOURCE_PIXELS: u64 = 64_000_000;

#[derive(Clone, Copy, Eq, JsonSchema, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_video_tier", rename_all = "snake_case")]
pub(super) enum Tier {
    Source,
    P720,
    P1080,
    P2160,
}

pub(super) struct Size {
    pub(super) width: u32,
    pub(super) height: u32,
}

pub(super) struct Plan {
    pub(super) tier: Tier,
    pub(super) size: Size,
    pub(super) kbps: u32,
}

impl Plan {
    pub(super) fn for_stream(stream: &Stream) -> Result<Vec<Self>, Failure> {
        let width = stream
            .width
            .filter(|&value| value >= 2)
            .ok_or(Failure::InvalidMedia)?;
        let height = stream
            .height
            .filter(|&value| value >= 2)
            .ok_or(Failure::InvalidMedia)?;
        if width > MAX_SOURCE_DIMENSION
            || height > MAX_SOURCE_DIMENSION
            || u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS
        {
            return Err(Failure::InputLimit);
        }
        let sar = sample_ratio(stream.sample_aspect_ratio.as_deref())?;
        let rotation = stream
            .side_data_list
            .iter()
            .find_map(|data| data.rotation)
            .unwrap_or(0);
        let (source, aspect) = match rotation.rem_euclid(360) {
            0 | 180 => (
                Size { width, height },
                f64::from(width) * sar / f64::from(height),
            ),
            90 | 270 => (
                Size {
                    width: height,
                    height: width,
                },
                f64::from(height) / (f64::from(width) * sar),
            ),
            _ => return Err(Failure::InvalidMedia),
        };
        let mut plans = Vec::new();
        for (tier, long, short, kbps) in [
            (Tier::P720, 1280, 720, 2800),
            (Tier::P1080, 1920, 1080, 5000),
            (Tier::P2160, 3840, 2160, 16000),
        ] {
            if source.width.min(source.height) < short {
                continue;
            }
            let (width, height) = if aspect >= 1.0 {
                (long, short)
            } else {
                (short, long)
            };
            plans.push(Self {
                tier,
                size: fit(&source, Size { width, height }, aspect)?,
                kbps,
            });
        }
        if plans.is_empty() {
            let (width, height) = if aspect >= 1.0 {
                (1280, 720)
            } else {
                (720, 1280)
            };
            plans.push(Self {
                tier: Tier::Source,
                size: fit(&source, Size { width, height }, aspect)?,
                kbps: 1800,
            });
        }
        Ok(plans)
    }
}

fn sample_ratio(sar: Option<&str>) -> Result<f64, Failure> {
    let Some(value) = sar.filter(|value| !matches!(*value, "N/A" | "0:1")) else {
        return Ok(1.0);
    };
    let (width, height) = value.split_once(':').ok_or(Failure::InvalidMedia)?;
    let width: u32 = width.parse().map_err(|_| Failure::InvalidMedia)?;
    let height: u32 = height.parse().map_err(|_| Failure::InvalidMedia)?;
    if width == 0 || height == 0 {
        return Err(Failure::InvalidMedia);
    }
    Ok(f64::from(width) / f64::from(height))
}

fn fit(source: &Size, bound: Size, aspect: f64) -> Result<Size, Failure> {
    let max_width = f64::from(source.width.min(bound.width));
    let max_height = f64::from(source.height.min(bound.height));
    let width = (max_width.min(max_height * aspect).round() as u32) & !1;
    let height = (max_height.min(max_width / aspect).round() as u32) & !1;
    if width < 2 || height < 2 {
        return Err(Failure::InvalidMedia);
    }
    Ok(Size { width, height })
}
