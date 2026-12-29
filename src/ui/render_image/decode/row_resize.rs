//! One scratch row for the large sRGB still-image path. Keep the same Triangle
//! sampling as image 0.25.10's imageops/sample.rs: first vertical in f32,
//! then horizontal, then round once. No decoder, color or orientation changes.

use image::{DynamicImage, GenericImageView as _, RgbaImage, metadata::{Cicp, Orientation}};

// Stock vertical_sample stores 16 bytes for every source column in every
// output row. Small resizes keep the library path.
const BIG_SCRATCH: u64 = 16 * 1024 * 1024;

pub(super) fn try_downfit(image: &DynamicImage, edge: u32, orientation: Orientation) -> Option<RgbaImage> {
    let turn = super::quarter_turn(orientation);
    let flip = match orientation {
        Orientation::FlipHorizontal => (true, false),
        Orientation::Rotate180 => (true, true),
        Orientation::FlipVertical => (false, true),
        _ => (false, false),
    };
    let (width, height) = image.dimensions();
    let (sw, sh) = if turn.is_some() { (height, width) } else { (width, height) };
    let (tw, th) = super::fit(sw, sh, edge);
    if (tw, th) == (sw, sh)
        || u64::from(sw) * u64::from(th) * 16 < BIG_SCRATCH
        || image.color_space() != Cicp::SRGB
    {
        return None;
    }
    let from = (sw as usize, sh as usize);
    let to = (tw as usize, th as usize);
    let bytes = match image {
        DynamicImage::ImageRgb8(rgb) if flip != (false, false) => {
            banded::<3, true, true>(rgb.as_raw(), from, to, None, flip)
        }
        DynamicImage::ImageRgba8(rgba) if flip != (false, false) => {
            banded::<4, true, true>(rgba.as_raw(), from, to, None, flip)
        }
        DynamicImage::ImageRgb8(rgb) => banded::<3, false, true>(rgb.as_raw(), from, to, turn, flip),
        DynamicImage::ImageRgba8(rgba) => banded::<4, false, true>(rgba.as_raw(), from, to, turn, flip),
        _ => return None,
    };
    Some(RgbaImage::from_raw(tw, th, bytes).expect("one BGRA pixel per output coordinate"))
}

// Previously composed frames already store BGRA. Reuse the same Triangle
// sampling, but keep the channels as-is and use the caller's exact output
// dimensions: rounding them from the previous frame can change the aspect.
pub(super) fn try_reshrink_bgra(image: &RgbaImage, w: u32, h: u32) -> Option<RgbaImage> {
    let (sw, sh) = image.dimensions();
    if w == 0
        || h == 0
        || w > sw
        || h > sh
        || (w, h) == (sw, sh)
        || u64::from(sw) * u64::from(h) * 16 < BIG_SCRATCH
        || image.color_space() != Cicp::SRGB
    {
        return None;
    }
    let bytes = banded::<4, false, false>(
        image.as_raw(),
        (sw as usize, sh as usize),
        (w as usize, h as usize),
        None,
        (false, false),
    );
    RgbaImage::from_raw(w, h, bytes)
}

struct Axis {
    spans: Vec<(usize, std::ops::Range<usize>)>,
    taps: Vec<f32>,
}

impl Axis {
    // Match image 0.25.10 imageops/sample.rs's Triangle centers, edge handling,
    // normalization, and contribution order. Use global source/target coordinates.
    fn new(src: usize, dst: usize) -> Self {
        let ratio = src as f32 / dst as f32;
        let radius = if ratio < 1.0 { 1.0 } else { ratio };
        let mut spans = Vec::with_capacity(dst);
        let mut taps = Vec::new();
        for out in 0..dst {
            let center = (out as f32 + 0.5) * ratio;
            let first = ((center - radius).floor() as i64).clamp(0, src as i64 - 1) as usize;
            let end = ((center + radius).ceil() as i64).clamp(first as i64 + 1, src as i64) as usize;
            let center = center - 0.5;
            let start = taps.len();
            let mut sum = 0.0;
            for source in first..end {
                let distance = ((source as f32 - center) / radius).abs();
                let tap = if distance < 1.0 { 1.0 - distance } else { 0.0 };
                taps.push(tap);
                sum += tap;
            }
            for tap in &mut taps[start..] {
                *tap /= sum;
            }
            spans.push((first, start..taps.len()));
        }
        Self { spans, taps }
    }

    fn weights(&self, out: usize) -> (usize, &[f32]) {
        let (first, range) = &self.spans[out];
        (*first, &self.taps[range.clone()])
    }
}

#[inline(never)]
fn banded<const N: usize, const FLIPPED: bool, const SWAP_RED_BLUE: bool>(
    pixels: &[u8],
    (sw, sh): (usize, usize),
    (tw, th): (usize, usize),
    turn: Option<(bool, bool)>,
    flip: (bool, bool),
) -> Vec<u8> {
    let horizontal = Axis::new(sw, tw);
    let vertical = Axis::new(sh, th);
    let mut output = Vec::<[u8; 4]>::with_capacity(tw * th);
    let mut row = vec![[0.0_f32; N]; sw];
    for y in 0..th {
        let (first, taps) = vertical.weights(y);
        if let Some((reverse_x, reverse_y)) = turn {
            // In the quarter-turned view, a vertical tap window maps to a
            // contiguous source row. Visit it in the original logical order.
            for (x, acc) in row.iter_mut().enumerate() {
                let sy = if reverse_y { sw - 1 - x } else { x };
                let sx = if reverse_x { sh - first - taps.len() } else { first };
                let start = (sy * sh + sx) * N;
                let source = pixels[start..start + taps.len() * N].as_chunks::<N>().0;
                *acc = if reverse_x {
                    sum_taps(source.iter().rev(), taps)
                } else {
                    sum_taps(source.iter(), taps)
                };
            }
        } else {
            row.fill([0.0; N]);
            for (iy, &weight) in taps.iter().enumerate() {
                let sy = first + iy;
                let sy = if FLIPPED && flip.1 { sh - 1 - sy } else { sy };
                let start = sy * sw * N;
                let raw = pixels[start..start + sw * N].as_chunks::<N>().0;
                if FLIPPED && flip.0 {
                    add_row(row.iter_mut().rev(), raw, weight);
                } else {
                    for (acc, &src) in row.iter_mut().zip(raw) {
                        for i in 0..N {
                            acc[i] += f32::from(src[i]) * weight;
                        }
                    }
                }
            }
        }
        for x in 0..tw {
            let (first, taps) = horizontal.weights(x);
            let mut acc = [0.0_f32; N];
            for (&src, &weight) in row[first..first + taps.len()].iter().zip(taps) {
                for i in 0..N {
                    acc[i] += src[i] * weight;
                }
            }
            let at = |i: usize| acc[i].clamp(0., 255.).round() as u8;
            let alpha = if N == 4 { at(3) } else { 255 };
            output.push(if SWAP_RED_BLUE {
                [at(2), at(1), at(0), alpha]
            } else {
                [at(0), at(1), at(2), alpha]
            });
        }
    }
    output.into_flattened()
}

fn sum_taps<'a, const N: usize>(
    source: impl Iterator<Item = &'a [u8; N]>,
    taps: &[f32],
) -> [f32; N] {
    let mut acc = [0.0_f32; N];
    for (&pixel, &weight) in source.zip(taps) {
        for i in 0..N {
            acc[i] += f32::from(pixel[i]) * weight;
        }
    }
    acc
}

fn add_row<'a, const N: usize>(
    row: impl Iterator<Item = &'a mut [f32; N]>,
    raw: &[[u8; N]],
    weight: f32,
) {
    for (acc, &src) in row.zip(raw) {
        for i in 0..N {
            acc[i] += f32::from(src[i]) * weight;
        }
    }
}
