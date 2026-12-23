use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Quality {
    Compact,
    #[default]
    Standard,
    Fine,
}

impl Quality {
    pub(super) const ALL: [Self; 3] = [Self::Compact, Self::Standard, Self::Fine];

    pub(super) fn number(self) -> u8 {
        match self {
            Self::Compact => 60,
            Self::Standard => 85,
            Self::Fine => 95,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Compact => "軽量 (60)",
            Self::Standard => "標準 (85)",
            Self::Fine => "高画質 (95)",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Matte {
    #[default]
    LegacyBlack,
    White,
    Green,
}

impl Matte {
    pub(super) const ALL: [Self; 3] = [Self::LegacyBlack, Self::White, Self::Green];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::LegacyBlack => "黒 (従来互換)",
            Self::White => "白",
            Self::Green => "緑",
        }
    }

    pub(super) fn composite(self, [r, g, b, a]: [u8; 4]) -> [u8; 3] {
        let source = [r, g, b];
        let alpha = u16::from(a);
        if self == Self::LegacyBlack {
            return source.map(|c| ((u16::from(c) * alpha + 127) / 255) as u8);
        }
        // Inputs are interpreted as straight-alpha sRGB. If the actual GPU
        // target is premultiplied, receiver/render parity needs separate testing.
        let background = if self == Self::White {
            [1, 1, 1]
        } else {
            [0, 1, 0]
        };
        let tables = matte_tables();
        std::array::from_fn(|i| {
            tables[background[i]][usize::from(a) * 256 + usize::from(source[i])]
        })
    }
}

fn matte_tables() -> &'static [Vec<u8>; 2] {
    static TABLES: OnceLock<[Vec<u8>; 2]> = OnceLock::new();
    TABLES.get_or_init(|| {
        let decode = |c: f64| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let encode = |c: f64| {
            if c <= 0.0031308 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            }
        };
        std::array::from_fn(|background| {
            (0..65_536)
                .map(|index| {
                    let a = (index / 256) as f64 / 255.0;
                    let x = decode((index % 256) as f64 / 255.0);
                    (255.0 * encode(a * x + (1.0 - a) * (background as f64))).round() as u8
                })
                .collect()
        })
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Options {
    pub(super) quality: Quality,
    pub(super) matte: Matte,
}

pub(super) fn jpeg(
    output: &mut Vec<u8>,
    bytes: &[u8],
    width: u32,
    height: u32,
    quality: Quality,
) -> image::ImageResult<()> {
    output.clear();
    JpegEncoder::new_with_quality(output, quality.number()).encode(
        bytes,
        width,
        height,
        ExtendedColorType::Rgb8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v0573_fixed_synthetic_images_are_larger_but_closer_at_high_quality() {
        let (width, height) = (64, 64);
        let fixture = (0..width * height)
            .flat_map(|i| {
                // Fine luminance detail makes the quality/error comparison deterministic.
                let value = ((i * 73 + (i / width) * 27) % 256) as u8;
                [value; 3]
            })
            .collect::<Vec<_>>();
        let sample = |quality| {
            let mut encoded = Vec::new();
            jpeg(&mut encoded, &fixture, width, height, quality).unwrap();
            let decoded = image::load_from_memory_with_format(&encoded, image::ImageFormat::Jpeg)
                .unwrap()
                .into_rgb8();
            let error = decoded
                .as_raw()
                .iter()
                .zip(&fixture)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum::<u64>();
            (encoded.len(), error)
        };
        let low = sample(Quality::Compact);
        let high = sample(Quality::Fine);
        assert_eq!(Quality::default().number(), 85);
        println!("synthetic size_bytes / absolute_error_sum: compact={low:?} fine={high:?}");
        assert!(
            high.0 > low.0 && high.1 < low.1,
            "size and sum absolute error: {low:?} vs {high:?}"
        );
    }

    #[test]
    fn v0574_half_alpha_red_matches_selected_matte_channel_by_channel() {
        let red = [255, 0, 0, 128];
        assert_eq!(Matte::LegacyBlack.composite(red), [128, 0, 0]);
        assert_eq!(Matte::White.composite(red), [255, 187, 187]);
        assert_eq!(Matte::Green.composite(red), [188, 187, 0]);
        assert_eq!(Matte::White.composite([7, 1, 52, 0]), [255; 3]);
        assert_eq!(Matte::Green.composite([7, 1, 52, 255]), [7, 1, 52]);
    }
}

#[cfg(test)]
#[test]
fn v0575_twenty_one_pixel_edge_samples_match_independent_linear_reference() {
    // Reference quantizes by inverting the sRGB decode curve using bisection.
    // It never calls the production encoder or reads its LUT.
    fn decode(c: f64) -> f64 {
        if c < 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(12.0 / 5.0)
        }
    }
    fn reference(source: u8, alpha: u8, background: bool) -> u8 {
        let coverage = f64::from(alpha) / 255.0;
        let target = decode(f64::from(source) / 255.0) * coverage
            + if background { 1.0 - coverage } else { 0.0 };
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..32 {
            let mid = (lo + hi) / 2.0;
            if decode(mid) < target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        ((lo + hi) * 127.5).round() as u8
    }

    let mut before_max = 0;
    let mut after_max = 0;
    for (matte, mask) in [
        (Matte::White, [true; 3]),
        (Matte::Green, [false, true, false]),
    ] {
        // A one-pixel vertical edge, with exactly 20 subpixel coverage samples.
        let (w, h) = (24, 20);
        let mut rgb = Vec::new();
        let foreground = [195, 47, 112];
        for y in 0..h {
            for x in 0..w {
                let alpha = match x {
                    0..11 => 255,
                    11 => 1 + y as u8 * 13,
                    _ => 0,
                };
                let pixel = matte.composite([foreground[0], foreground[1], foreground[2], alpha]);
                if x == 11 {
                    for c in 0..3 {
                        before_max = before_max.max(pixel[c].abs_diff(reference(
                            foreground[c],
                            alpha,
                            mask[c],
                        )));
                    }
                }
                rgb.extend(pixel);
            }
        }
        let mut bytes = Vec::new();
        jpeg(&mut bytes, &rgb, w, h, Quality::Fine).unwrap();
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgb8();
        assert_eq!(decoded.dimensions(), (w, h));
        for y in 0..h {
            let expected = &rgb[((y * w + 11) * 3) as usize..][..3];
            for (&actual, &expected) in decoded.get_pixel(11, y).0.iter().zip(expected) {
                after_max = after_max.max(actual.abs_diff(expected));
            }
        }
    }
    println!(
        "20 edge samples per matte: pre-JPEG max channel delta={before_max}; JPEG round-trip delta={after_max}"
    );
    assert!(before_max <= 1);
    // JPEG is lossy: the acceptance bound above applies before encoding.
}
