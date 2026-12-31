//! One scratch row for the large sRGB still-image path. Keep the same Triangle
//! sampling as image 0.25.10's imageops/sample.rs: first vertical in f32,
//! then horizontal, then round once. No decoder, color or orientation changes.

use image::{DynamicImage, GenericImageView as _, RgbaImage, metadata::{Cicp, Orientation}};

// Stock vertical_sample stores 16 bytes for every source column in every
// output row. Small resizes keep the library path.
pub(super) const BIG_SCRATCH: u64 = 16 * 1024 * 1024;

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
        append_bgra::<N, SWAP_RED_BLUE>(&row, &horizontal, tw, &mut output);
    }
    output.into_flattened()
}

#[inline]
fn append_bgra<const N: usize, const SWAP_RED_BLUE: bool>(
    row: &[[f32; N]],
    horizontal: &Axis,
    tw: usize,
    output: &mut Vec<[u8; 4]>,
) {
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

fn add_row<'a, S: Copy, const N: usize>(
    row: impl Iterator<Item = &'a mut [f32; N]>,
    raw: &[[S; N]],
    weight: f32,
)
where
    f32: From<S>,
{
    for (acc, &src) in row.zip(raw) {
        for i in 0..N {
            acc[i] += f32::from(src[i]) * weight;
        }
    }
}

// Adjacent Triangle output windows often share a source row. Convert each
// native sample once, while preserving the contribution order of each row.
#[inline]
fn add_two_rows<S: Copy, const N: usize>(
    a: &mut [[f32; N]],
    b: &mut [[f32; N]],
    raw: &[[S; N]],
    weights: [f32; 2],
) where
    f32: From<S>,
{
    for ((a, b), &src) in a.iter_mut().zip(b).zip(raw) {
        for i in 0..N {
            let v = f32::from(src[i]);
            a[i] += v * weights[0];
            b[i] += v * weights[1];
        }
    }
}

#[inline]
fn add_three_rows<S: Copy, const N: usize>(
    a: &mut [[f32; N]],
    b: &mut [[f32; N]],
    c: &mut [[f32; N]],
    raw: &[[S; N]],
    weights: [f32; 3],
) where
    f32: From<S>,
{
    for (((a, b), c), &src) in a.iter_mut().zip(b).zip(c).zip(raw) {
        for i in 0..N {
            let v = f32::from(src[i]);
            a[i] += v * weights[0];
            b[i] += v * weights[1];
            c[i] += v * weights[2];
        }
    }
}

// Keep reduced native samples for grayscale and 16-bit PNGs. Their final
// CICP-aware conversion remains in the existing display path.
pub(super) fn try_downfit_native(image: &DynamicImage, edge: u32) -> Option<DynamicImage> {
    let (sw, sh) = image.dimensions();
    if sw == 0 || sh == 0 || image.color_space() != Cicp::SRGB {
        return None;
    }
    let (tw, th) = super::fit(sw, sh, edge);
    if (tw, th) == (sw, sh) || u64::from(sw) * u64::from(th) * 16 < BIG_SCRATCH {
        return None;
    }
    let from = (sw as usize, sh as usize);
    let to = (tw as usize, th as usize);
    macro_rules! native {
        ($input:expr, $variant:ident, $sample:ty, $channels:expr) => {{
            let bytes = banded_native::<$sample, $channels>(
                $input.as_raw(),
                from,
                to,
                |v| v.clamp(0., <$sample>::MAX as f32).round() as $sample,
            );
            image::ImageBuffer::from_raw(tw, th, bytes).map(DynamicImage::$variant)
        }};
    }
    match image {
        DynamicImage::ImageLuma8(source) => native!(source, ImageLuma8, u8, 1),
        DynamicImage::ImageLumaA8(source) => native!(source, ImageLumaA8, u8, 2),
        DynamicImage::ImageLuma16(source) => native!(source, ImageLuma16, u16, 1),
        DynamicImage::ImageLumaA16(source) => native!(source, ImageLumaA16, u16, 2),
        DynamicImage::ImageRgb16(source) => native!(source, ImageRgb16, u16, 3),
        DynamicImage::ImageRgba16(source) => native!(source, ImageRgba16, u16, 4),
        _ => None,
    }
}

// Native samples share exactly the same horizontal pass in both the
// full-buffer and streamed paths, with quantization performed once at output.
macro_rules! append_native {
    ($n:ident, $row:ident, $horizontal:ident, $tw:ident, $quantize:expr, $output:ident) => {
        for x in 0..$tw {
            let (first, taps) = $horizontal.weights(x);
            let mut acc = [0.0_f32; $n];
            for (&src, &weight) in $row[first..first + taps.len()].iter().zip(taps) {
                for i in 0..$n {
                    acc[i] += src[i] * weight;
                }
            }
            $output.push(($quantize)(acc));
        }
    };
}

fn banded_native<S: Copy, const N: usize>(
    pixels: &[S],
    (sw, sh): (usize, usize),
    (tw, th): (usize, usize),
    quantize: impl Fn(f32) -> S,
) -> Vec<S>
where
    f32: From<S>,
{
    let horizontal = Axis::new(sw, tw);
    let vertical = Axis::new(sh, th);
    let mut output = Vec::<[S; N]>::with_capacity(tw * th);
    let mut row = vec![[0.0_f32; N]; sw];
    for y in 0..th {
        row.fill([0.; N]);
        let (first, taps) = vertical.weights(y);
        for (iy, &weight) in taps.iter().enumerate() {
            let start = (first + iy) * sw * N;
            let raw = pixels[start..start + sw * N].as_chunks::<N>().0;
            add_row(row.iter_mut(), raw, weight);
        }
        append_native!(N, row, horizontal, tw, |acc: [f32; N]| acc.map(&quantize), output);
    }
    output.into_flattened()
}


pub(super) fn stream_png(bytes: &[u8], edge: u32) -> anyhow::Result<Option<RgbaImage>> {
    use std::io::Cursor;
    // Only a cheap eligibility hint. The decoder still verifies the complete
    // header, all dimensions, transforms and data before returning a picture.
    let Some(ihdr) = bytes.get(12..29) else {
        return Ok(None);
    };
    if &ihdr[..4] != b"IHDR" || ihdr[16] != 0 {
        return Ok(None);
    }
    // EXPAND gives packed grayscale at least one byte per sample and
    // indexed pixels at least three. Check actual dimensions and expanded
    // sample type again after the pinned PNG decoder parses all metadata.
    let hint_bytes = match (ihdr[12], ihdr[13]) {
        (1 | 2 | 4 | 8, 0) => 1,
        (8, 4) | (16, 0) => 2,
        (1 | 2 | 4 | 8, 3) | (8, 2 | 6) => 3,
        (16, 4) => 4,
        (16, 2 | 6) => 6,
        _ => return Ok(None),
    };
    let viewer = edge > 384;
    let sw_hint = u32::from_be_bytes(ihdr[4..8].try_into().unwrap());
    let sh_hint = u32::from_be_bytes(ihdr[8..12].try_into().unwrap());
    if super::check_dimensions(sw_hint, sh_hint, 0).is_err()
        || (!viewer && sw_hint.max(sh_hint) <= edge)
        || u64::from(sw_hint) * u64::from(sh_hint) * hint_bytes < BIG_SCRATCH
    {
        return Ok(None);
    }
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: super::MAX_SOURCE_BYTES as usize,
        },
    );
    decoder.set_ignore_text_chunk(false);
    let header = decoder.read_header_info().map_err(png_error)?;
    let (sw, sh) = header.size();
    if header.interlaced || super::check_dimensions(sw, sh, 0).is_err() {
        return Ok(None);
    }
    let (tw, th) = super::fit(sw, sh, edge);
    if (!viewer && (tw, th) == (sw, sh)) || u64::from(sw) * u64::from(sh) * hint_bytes < BIG_SCRATCH
    {
        return Ok(None);
    }
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(png_error)?;
    let info = reader.info();
    if info.animation_control.is_some()
        || info.exif_metadata.is_some()
        || info.icc_profile.is_some()
    {
        return Ok(None);
    }
    use png::{BitDepth, ColorType};
    let (color, depth) = reader.output_color_type();
    let channels = match color {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        _ => return Ok(None),
    };
    let sample_bytes = match depth {
        BitDepth::Eight => 1,
        BitDepth::Sixteen => 2,
        _ => return Ok(None),
    };
    super::check_dimensions(sw, sh, u64::from(sw) * u64::from(sh) * channels * sample_bytes)?;
    let from = (sw as usize, sh as usize);
    let to = (tw as usize, th as usize);
    macro_rules! native8 {
        ($variant:ident, $n:expr) => {{
            let samples = stream_native::<u8, $n>(&mut reader, from, to, |v| {
                v.clamp(0., 255.).round() as u8
            })?;
            samples
                .and_then(|samples| image::ImageBuffer::from_raw(tw, th, samples))
                .map(DynamicImage::$variant)
                .map(super::dynamic_bgra)
        }};
    }
    macro_rules! native16 {
        ($variant:ident, $n:expr) => {{
            let mut source = Png16Rows {
                reader: &mut reader,
                samples: vec![0; sw as usize * $n],
            };
            let samples = stream_native::<u16, $n>(&mut source, from, to, |v| {
                v.clamp(0., 65535.).round() as u16
            })?;
            samples
                .and_then(|samples| image::ImageBuffer::from_raw(tw, th, samples))
                .map(DynamicImage::$variant)
                .map(super::dynamic_bgra)
        }};
    }
    let direct_viewer = viewer
        && ((tw, th) == (sw, sh)
            || !matches!((color, depth), (ColorType::Rgb | ColorType::Rgba, BitDepth::Eight)));
    let image = if direct_viewer {
        let direct = |samples: Option<Vec<u8>>| {
            samples.and_then(|pixels| RgbaImage::from_raw(tw, th, pixels))
        };
        macro_rules! viewer8 {
            ($n:expr) => {{
                direct(stream_viewer::<u8, $n>(
                    &mut reader, from, to,
                    |v| v.clamp(0., 255.).round() as u8,
                    |v| v,
                )?)
            }};
        }
        macro_rules! viewer16 {
            ($n:expr) => {{
                let mut source = Png16Rows {
                    reader: &mut reader,
                    samples: vec![0; sw as usize * $n],
                };
                direct(stream_viewer::<u16, $n>(
                    &mut source, from, to,
                    |v| v.clamp(0., 65535.).round() as u16,
                    display_u16,
                )?)
            }};
        }
        match (color, depth) {
            (ColorType::Grayscale, BitDepth::Eight) => viewer8!(1),
            (ColorType::GrayscaleAlpha, BitDepth::Eight) => viewer8!(2),
            (ColorType::Rgb, BitDepth::Eight) => viewer8!(3),
            (ColorType::Rgba, BitDepth::Eight) => viewer8!(4),
            (ColorType::Grayscale, BitDepth::Sixteen) => viewer16!(1),
            (ColorType::GrayscaleAlpha, BitDepth::Sixteen) => viewer16!(2),
            (ColorType::Rgb, BitDepth::Sixteen) => viewer16!(3),
            (ColorType::Rgba, BitDepth::Sixteen) => viewer16!(4),
            _ => return Ok(None),
        }
    } else {
        match (color, depth) {
            (ColorType::Rgb, BitDepth::Eight) => stream_rows::<3>(&mut reader, from, to)?
                .and_then(|pixels| RgbaImage::from_raw(tw, th, pixels)),
            (ColorType::Rgba, BitDepth::Eight) => stream_rows::<4>(&mut reader, from, to)?
                .and_then(|pixels| RgbaImage::from_raw(tw, th, pixels)),
            (ColorType::Grayscale, BitDepth::Eight) => native8!(ImageLuma8, 1),
            (ColorType::GrayscaleAlpha, BitDepth::Eight) => native8!(ImageLumaA8, 2),
            (ColorType::Grayscale, BitDepth::Sixteen) => native16!(ImageLuma16, 1),
            (ColorType::GrayscaleAlpha, BitDepth::Sixteen) => native16!(ImageLumaA16, 2),
            (ColorType::Rgb, BitDepth::Sixteen) => native16!(ImageRgb16, 3),
            (ColorType::Rgba, BitDepth::Sixteen) => native16!(ImageRgba16, 4),
            _ => return Ok(None),
        }
    };
    // Final read verifies IDAT tail just as Reader::next_frame.
    if image.is_none() || reader.next_row().map_err(png_error)?.is_some() {
        return Ok(None);
    }
    Ok(image)
}

// Match the pinned image crate's PNG error mapping so a corrupt large
// image is not decoded a second time or reported differently.
fn png_error(err: png::DecodingError) -> image::ImageError {
    use image::{
        ImageError, ImageFormat,
        error::{DecodingError, LimitError, LimitErrorKind, ParameterError, ParameterErrorKind},
    };
    match err {
        png::DecodingError::IoError(err) => ImageError::IoError(err),
        err @ png::DecodingError::Format(_) => {
            ImageError::Decoding(DecodingError::new(ImageFormat::Png.into(), err))
        }
        err @ png::DecodingError::Parameter(_) => ImageError::Parameter(ParameterError::from_kind(
            ParameterErrorKind::Generic(err.to_string()),
        )),
        png::DecodingError::LimitsExceeded => {
            ImageError::Limits(LimitError::from_kind(LimitErrorKind::InsufficientMemory))
        }
    }
}

// Keep the source decoder's own row buffer. The generic accumulator is
// monomorphized for each decoder; PNG retains exactly its existing next_row.
trait RowSource<S> {
    fn next(&mut self) -> anyhow::Result<Option<&[S]>>;
}
impl RowSource<u8> for png::Reader<std::io::Cursor<&[u8]>> {
    fn next(&mut self) -> anyhow::Result<Option<&[u8]>> {
        Ok(self.next_row().map_err(png_error)?.map(|row| row.data()))
    }
}

struct Png16Rows<'decoder, 'input> {
    reader: &'decoder mut png::Reader<std::io::Cursor<&'input [u8]>>,
    samples: Vec<u16>,
}
impl RowSource<u16> for Png16Rows<'_, '_> {
    fn next(&mut self) -> anyhow::Result<Option<&[u16]>> {
        let Some(row) = self.reader.next_row().map_err(png_error)? else {
            return Ok(None);
        };
        let (bytes, tail) = row.data().as_chunks::<2>();
        if bytes.len() != self.samples.len() || !tail.is_empty() {
            return Ok(None);
        }
        for (sample, &raw) in self.samples.iter_mut().zip(bytes) {
            *sample = u16::from_be_bytes(raw);
        }
        Ok(Some(&self.samples))
    }
}

#[inline]
fn stream_rows<const N: usize>(
    reader: &mut impl RowSource<u8>,
    from: (usize, usize),
    to: (usize, usize),
) -> anyhow::Result<Option<Vec<u8>>> {
    stream_sampled::<u8, u8, N, 4>(reader, from, to, append_bgra::<N, true>)
}

#[inline]
fn stream_native<S: Copy, const N: usize>(
    reader: &mut impl RowSource<S>,
    from: (usize, usize),
    to: (usize, usize),
    quantize: impl Fn(f32) -> S,
) -> anyhow::Result<Option<Vec<S>>>
where
    f32: From<S>,
{
    stream_sampled::<S, S, N, N>(reader, from, to, |row, horizontal, tw, output| {
        append_native!(N, row, horizontal, tw, |acc: [f32; N]| acc.map(&quantize), output);
    })
}


#[inline(always)]
fn display_u16(sample: u16) -> u8 {
    ((u32::from(sample) + 128) / 257) as u8
}

#[inline]
fn native_bgra<S: Copy, const N: usize>(pixel: [S; N], cast: &impl Fn(S) -> u8) -> [u8; 4] {
    if N <= 2 {
        let gray = cast(pixel[0]);
        [gray, gray, gray, if N == 2 { cast(pixel[1]) } else { 255 }]
    } else {
        [
            cast(pixel[2]), cast(pixel[1]), cast(pixel[0]),
            if N == 4 { cast(pixel[3]) } else { 255 },
        ]
    }
}

fn stream_viewer<S: Copy, const N: usize>(
    reader: &mut impl RowSource<S>,
    from: (usize, usize),
    to: (usize, usize),
    quantize: impl Fn(f32) -> S,
    cast: impl Fn(S) -> u8,
) -> anyhow::Result<Option<Vec<u8>>>
where
    f32: From<S>,
{
    if from == to {
        // Native-sized viewer: no resampling at all.
        let (sw, sh) = from;
        let mut output = Vec::<[u8; 4]>::with_capacity(sw * sh);
        for _ in 0..sh {
            let Some(source) = reader.next()? else {
                return Ok(None);
            };
            let (pixels, tail) = source.as_chunks::<N>();
            if pixels.len() != sw || !tail.is_empty() {
                return Ok(None);
            }
            output.extend(pixels.iter().map(|&pixel| native_bgra(pixel, &cast)));
        }
        return Ok(Some(output.into_flattened()));
    }
    // Round to native precision first. Only then apply the exact same
    // numeric display cast and channel order, without the full native target.
    stream_sampled::<S, u8, N, 4>(reader, from, to, |row, horizontal, tw, output| {
        append_native!(
            N, row, horizontal, tw,
            |acc: [f32; N]| native_bgra(acc.map(&quantize), &cast),
            output
        );
    })
}

// Plan without mutating rows. If a window exceeds the three-slot ring or
// completes out of order, defer to the existing sequential accumulator.
#[inline]
fn rgb_windows(
    vertical: &Axis,
    first: usize,
    y: usize,
    th: usize,
) -> Option<(usize, [f32; 3], usize)> {
    let mut out = first;
    let mut weights = [0.; 3];
    let mut completed = first;
    while out < th {
        let (start, taps) = vertical.weights(out);
        if start > y {
            break;
        }
        if out - first >= weights.len() || y - start >= taps.len() {
            return None;
        }
        weights[out - first] = taps[y - start];
        if y - start + 1 == taps.len() {
            if out != completed {
                return None;
            }
            completed += 1;
        }
        out += 1;
    }
    Some((out, weights, completed))
}

#[inline(never)]
fn stream_sampled<S: Copy, D: Copy, const N: usize, const O: usize>(
    reader: &mut impl RowSource<S>,
    (sw, sh): (usize, usize),
    (tw, th): (usize, usize),
    append: impl Fn(&[[f32; N]], &Axis, usize, &mut Vec<[D; O]>),
) -> anyhow::Result<Option<Vec<D>>>
where
    f32: From<S>,
{
    let horizontal = Axis::new(sw, tw);
    let vertical = Axis::new(sh, th);
    // A downfit Triangle has at most three overlapping output windows.
    let mut rows = [(); 3].map(|()| vec![[0.0_f32; N]; sw]);
    let mut output = Vec::<[D; O]>::with_capacity(tw * th);
    let mut first = 0;
    for y in 0..sh {
        let Some(source) = reader.next()? else {
            return Ok(None);
        };
        let (raw, tail) = source.as_chunks::<N>();
        if raw.len() != sw || !tail.is_empty() {
            return Ok(None);
        }
        // RGB8 has a three-byte pixel stride, making two or three separate
        // passes over the same decoded row expensive. Reuse each conversion
        // for all overlapping windows. Keep the other channel layouts and
        // any upfit on their existing accumulator.
        if N == 3
            && std::mem::size_of::<S>() == 1
            && sh >= th
            && let Some((out, weights, completed)) = rgb_windows(&vertical, first, y, th)
        {
            match out - first {
                0 => {}
                1 => add_row(rows[first % 3].iter_mut(), raw, weights[0]),
                2 => {
                    let [a, b] = rows.get_disjoint_mut([first % 3, (first + 1) % 3]).unwrap();
                    add_two_rows(a, b, raw, [weights[0], weights[1]]);
                }
                3 => {
                    let [a, b, c] = rows
                        .get_disjoint_mut([first % 3, (first + 1) % 3, (first + 2) % 3])
                        .unwrap();
                    add_three_rows(a, b, c, raw, weights);
                }
                _ => unreachable!(),
            }
            for out in first..completed {
                let row = &mut rows[out % 3];
                append(row, &horizontal, tw, &mut output);
                row.fill([0.; N]);
            }
            first = completed;
        } else {
            let mut out = first;
            while out < th {
                let (start, taps) = vertical.weights(out);
                if start > y {
                    break;
                }
                if out - first >= rows.len() || y - start >= taps.len() {
                    return Ok(None);
                }
                let row = &mut rows[out % 3];
                add_row(row.iter_mut(), raw, taps[y - start]);
                if y - start + 1 == taps.len() {
                    // Output rows are completed in their original order.
                    if out != first {
                        return Ok(None);
                    }
                    append(row, &horizontal, tw, &mut output);
                    row.fill([0.; N]);
                    first += 1;
                }
                out += 1;
            }
        }
    }
    if first != th {
        return Ok(None);
    }
    Ok(Some(output.into_flattened()))
}

pub(super) fn stream_gif(
    bytes: &[u8],
    edge: u32,
    owner: super::OwnerCheck<'_>,
) -> anyhow::Result<Option<Vec<image::Frame>>> {
    super::check_owner(owner)?;
    use std::io::Cursor;
    let Some(header) = bytes.get(6..10) else {
        return Ok(None);
    };
    let width = u32::from(u16::from_le_bytes(header[..2].try_into().unwrap()));
    let height = u32::from(u16::from_le_bytes(header[2..].try_into().unwrap()));
    if u64::from(width) * u64::from(height) * 4 < BIG_SCRATCH
        || super::check_dimensions(width, height, u64::from(width) * u64::from(height) * 4)
            .is_err()
    {
        return Ok(None);
    }
    // Preserve both allocations that image's GifFrameIterator reserves.
    let mut limits = super::limits();
    if limits.reserve_buffer(width, height, image::ColorType::Rgba8).is_err()
        || limits.reserve_buffer(width, height, image::ColorType::Rgba8).is_err()
    {
        return Ok(None);
    }
    let first_edge = super::animation_edge(edge.min(width.max(height)), 1);
    if super::fit(width, height, first_edge) == (width, height) {
        return Ok(None);
    }
    let admitted = |frame: &gif::Frame<'_>| {
        frame.left == 0
            && frame.top == 0
            && u32::from(frame.width) == width
            && u32::from(frame.height) == height
            && !frame.interlaced
            && frame.transparent.is_none()
    };
    // Official gif metadata-only mode: no extra decompression. Unsupported
    // compositing routes fall back before decoding any full-size pixels.
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options.skip_frame_decoding(true);
    let Ok(mut probe) = options.clone().read_info(Cursor::new(bytes)) else {
        return Ok(None);
    };
    let mut count = 0;
    loop {
        super::check_owner(owner)?;
        match probe.next_frame_info() {
            Ok(Some(frame)) if admitted(frame) && count < super::MAX_FRAMES => count += 1,
            Ok(None) if count > 0 => break,
            _ => return Ok(None),
        }
    }
    drop(probe);

    options.skip_frame_decoding(false);
    let mut reader = options.read_info(Cursor::new(bytes)).map_err(gif_error)?;
    if (u32::from(reader.width()), u32::from(reader.height())) != (width, height) {
        return Ok(None);
    }
    let mut frames: Vec<image::Frame> = Vec::new();
    let mut actual_edge = edge.min(width.max(height));
    for count in 1..=count {
        super::check_owner(owner)?;
        let Some(frame) = reader.next_frame_info().map_err(gif_error)? else {
            return Ok(None);
        };
        if !admitted(frame) {
            return Ok(None);
        }
        let delay = image::Delay::from_numer_denom_ms(u32::from(frame.delay) * 10, 1);
        let complete_palette = reader.palette().map_err(gif_error)?.len() == 256 * 3;
        let next_edge = super::animation_edge(actual_edge, count as u64);
        if next_edge < actual_edge {
            actual_edge = next_edge;
            let (w, h) = super::fit(width, height, actual_edge);
            super::resize_previous_frames(&mut frames, w, h, true);
            super::check_owner(owner)?;
        }
        let (w, h) = super::fit(width, height, actual_edge);
        let mut source = GifRows {
            reader: &mut reader,
            row: vec![0; width as usize * 4],
            complete_palette,
        };
        let pixels = stream_rows::<4>(
            &mut source,
            (width as usize, height as usize),
            (w as usize, h as usize),
        )?;
        let Some(pixels) = pixels else {
            return Ok(None);
        };
        let Some(image) = RgbaImage::from_raw(w, h, pixels) else {
            return Ok(None);
        };
        frames.push(image::Frame::from_parts(image, 0, 0, delay));
    }
    super::check_owner(owner)?;
    if reader.next_frame_info().map_err(gif_error)?.is_some() {
        return Ok(None);
    }
    Ok(Some(frames))
}

struct GifRows<'decoder, 'input> {
    reader: &'decoder mut gif::Decoder<std::io::Cursor<&'input [u8]>>,
    row: Vec<u8>,
    complete_palette: bool,
}
impl RowSource<u8> for GifRows<'_, '_> {
    fn next(&mut self) -> anyhow::Result<Option<&[u8]>> {
        // Decoder leaves an invalid palette index unwritten, just as for
        // the stock zero-initialized frame. Fall back if any pixel would
        // have needed the previous compositing canvas.
        if !self.complete_palette {
            self.row.fill(0);
        }
        let full = self.reader.fill_buffer(&mut self.row).map_err(gif_error)?;
        Ok((full
            && (self.complete_palette || self.row.as_chunks::<4>().0.iter().all(|p| p[3] == 255)))
            .then_some(self.row.as_slice()))
    }
}

fn gif_error(err: gif::DecodingError) -> image::ImageError {
    match err {
        gif::DecodingError::Io(err) => image::ImageError::IoError(err),
        other => image::ImageError::Decoding(image::error::DecodingError::new(
            image::ImageFormat::Gif.into(),
            other,
        )),
    }
}

#[cfg(test)]
mod viewer_cast_test {
    use super::*;

    #[test]
    fn rgb_stream_accumulates_overlapping_windows_exactly() {
        struct Rows<'a> {
            rows: std::slice::Chunks<'a, u8>,
        }
        impl RowSource<u8> for Rows<'_> {
            fn next(&mut self) -> anyhow::Result<Option<&[u8]>> {
                Ok(self.rows.next())
            }
        }
        for (sw, sh, tw, th) in [
            (5, 7, 3, 3), (31, 89, 17, 7), (64, 29, 63, 28),
            (37, 31, 37, 31), (8, 8, 1, 1),
        ] {
            let pixels: Vec<u8> = (0..sw * sh * 3)
                .map(|i| ((i * 37 + i / 7) % 256) as u8)
                .collect();
            let expected = banded::<3, false, true>(
                &pixels, (sw, sh), (tw, th), None, (false, false),
            );
            let mut source = Rows { rows: pixels.chunks(sw * 3) };
            assert_eq!(
                stream_rows::<3>(&mut source, (sw, sh), (tw, th)).unwrap(),
                Some(expected),
            );
            let mut short = Rows { rows: pixels[..pixels.len() - 1].chunks(sw * 3) };
            assert_eq!(
                stream_rows::<3>(&mut short, (sw, sh), (tw, th)).unwrap(),
                None,
            );
        }
    }

    #[test]
    fn all_native_values_match_display_conversion() {
        let values: Vec<u16> = (0..=u16::MAX).collect();
        let values8: Vec<u8> = (0..=u8::MAX).collect();
        macro_rules! check {
            ($values:expr, $sample:ty, $n:expr, $variant:ident, $width:expr, $height:expr, $cast:expr) => {{
                let raw: Vec<$sample> = $values.iter().copied().flat_map(|v| {
                    [v, !v, v.rotate_left(3), v.rotate_right(5)].into_iter().take($n)
                }).collect();
                let expected = super::super::dynamic_bgra(DynamicImage::$variant(
                    image::ImageBuffer::from_raw($width, $height, raw.clone()).unwrap(),
                ));
                let actual: Vec<[u8; 4]> = raw.as_chunks::<$n>().0.iter()
                    .map(|&pixel| native_bgra(pixel, &$cast))
                    .collect();
                assert!(actual.into_flattened() == *expected.as_raw(), stringify!($variant));
            }};
        }
        check!(values8,u8,1,ImageLuma8,256,1,|v| v);
        check!(values8,u8,2,ImageLumaA8,256,1,|v| v);
        check!(values,u16,1,ImageLuma16,256,256,display_u16);
        check!(values,u16,2,ImageLumaA16,256,256,display_u16);
        check!(values,u16,3,ImageRgb16,256,256,display_u16);
        check!(values,u16,4,ImageRgba16,256,256,display_u16);
    }
}
