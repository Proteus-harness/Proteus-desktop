//! Thumbnail preparation follows Zed's native image pipeline:
//! crates/language_model/src/request.rs. Apply orientation before resizing;
//! unlike model attachments, previews never retain encoded/full-size sources.
use std::borrow::Cow;
use std::io::{self, BufRead, Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;

use anyhow::{Result, bail};
use gpui_kit::RenderImage;
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, Frame, GenericImageView, ImageDecoder, ImageFormat,
    ImageReader, Limits,
};

mod row_resize;

const MAX_SOURCE_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_SOURCE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_FRAMES: usize = 256;
const MAX_ANIMATION_PIXELS: u64 = 4 * 1024 * 1024;

pub(in crate::ui) struct Preview {
    pub image: Arc<RenderImage>,
    pub pixels: u64,
}

/// Read just the header on the attachment worker. A malformed header must
/// not change the existing validation and send policy for draft images.
pub(in crate::ui) fn aspect(bytes: &[u8]) -> Option<f32> {
    let format = image::guess_format(bytes).ok()?;
    if format == ImageFormat::Jpeg && bytes.len() >= 256 * 1024 {
        return jpeg_aspect(bytes);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let (width, height) = oriented_size(width, height, decoder.orientation().ok()?);
    Some(width as f32 / height as f32)
}

// image 0.25.10's JPEG wrapper owns a copy of all encoded bytes and
// reparses its headers for orientation. A borrowed header parse needs neither.
// Use its exact zune options and dimension-admission policy; this metadata
// hint must not become a new pixel validation or send rule.
fn jpeg_aspect(bytes: &[u8]) -> Option<f32> {
    use zune_core::{bytestream::ZCursor, options::DecoderOptions};
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let (width, height) = decoder.dimensions()?;
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let limits = limits();
    limits.check_support(&image::LimitSupport::default()).ok()?;
    limits.check_dimensions(width, height).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let orientation = decoder.exif()
        .and_then(|exif| Orientation::from_exif_chunk(exif))
        .unwrap_or(Orientation::NoTransforms);
    let (width, height) = oriented_size(width, height, orientation);
    Some(width as f32 / height as f32)
}

fn oriented_size(width: u32, height: u32, orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

pub(in crate::ui) const PREVIEW_WIDTH: f32 = 288.;

pub(in crate::ui) fn edge(scale: f32) -> u32 {
    if !scale.is_finite() || scale <= 0. {
        return PREVIEW_WIDTH as u32;
    }
    (PREVIEW_WIDTH * scale).ceil().clamp(1., 384.) as u32
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(MAX_SOURCE_BYTES);
    limits
}

fn check_dimensions(width: u32, height: u32, bytes: u64) -> Result<()> {
    if width == 0
        || height == 0
        || width > 32768
        || height > 32768
        || u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS
        || bytes > MAX_SOURCE_BYTES
    {
        bail!("изображение превышает лимит декодирования (32 Мп / 128 МиБ)");
    }
    Ok(())
}

// The image crate materializes a second full-size buffer for quarter turns.
// Read the oriented pixels directly, so that the scaled image uses the
// same coordinates and filter order as orienting before resize.
struct QuarterTurn<'a, I> {
    source: &'a I,
    reverse_x: bool,
    reverse_y: bool,
}

impl<I: GenericImageView> GenericImageView for QuarterTurn<'_, I> {
    type Pixel = I::Pixel;

    fn dimensions(&self) -> (u32, u32) {
        (self.source.height(), self.source.width())
    }

    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let sx = if self.reverse_x {
            self.source.width() - 1 - y
        } else {
            y
        };
        let sy = if self.reverse_y {
            self.source.height() - 1 - x
        } else {
            x
        };
        self.source.get_pixel(sx, sy)
    }
}

fn quarter_turn(orientation: Orientation) -> Option<(bool, bool)> {
    match orientation {
        Orientation::Rotate90 => Some((false, true)),
        Orientation::Rotate270 => Some((true, false)),
        Orientation::Rotate90FlipH => Some((false, false)),
        Orientation::Rotate270FlipH => Some((true, true)),
        _ => None,
    }
}

fn oriented_thumbnail(
    mut image: DynamicImage,
    orientation: Orientation,
    edge: u32,
) -> image::RgbaImage {
    if matches!(orientation, Orientation::FlipHorizontal | Orientation::Rotate180)
        && let DynamicImage::ImageRgb8(source) = &image
        && reuse_rgb_dimensions(source.width(), source.height(), edge)
        && source.color_space() == image::metadata::Cicp::SRGB
    {
        return reflected_rgb_bgra(source, orientation == Orientation::Rotate180);
    }
    if let Some((reverse_x, reverse_y)) = quarter_turn(orientation) {
        if let DynamicImage::ImageRgba8(source) = &mut image
            && source.width() == source.height()
            && source.width() >= 1024
            && source.width() <= edge
            && source.color_space() == image::metadata::Cicp::SRGB
            // A fresh decoder owns a tightly packed raster. Keep the original
            // crop/trailing-sample behavior for other buffers.
            && source.as_raw().len() == source.width() as usize * source.height() as usize * 4
            && source.as_raw().capacity() == source.as_raw().len()
        {
            square_turn_bgra(source, reverse_x, reverse_y);
            return image.into_rgba8();
        }
        match &image {
            DynamicImage::ImageRgb8(source) => {
                let view = QuarterTurn {
                    source,
                    reverse_x,
                    reverse_y,
                };
                // Only a large same-size rotation overlaps three large
                // rasters. Keep the thumbnail/resampling path unchanged.
                let release_source = edge >= 1024
                    && view.width().max(view.height()) <= edge
                    && u64::from(view.width()) * u64::from(view.height()) >= 1024 * 1024;
                if release_source && source.color_space() == image::metadata::Cicp::SRGB {
                    return quarter_turn_rgb_bgra(&view);
                }
                let rgb = resize_to_fit(&view, edge);
                if release_source {
                    drop(image);
                }
                return dynamic_bgra(DynamicImage::ImageRgb8(rgb));
            }
            DynamicImage::ImageRgba8(source) => {
                let view = QuarterTurn {
                    source,
                    reverse_x,
                    reverse_y,
                };
                return bgra(resize_to_fit(&view, edge));
            }
            _ => {}
        }
    }
    image.apply_orientation(orientation);
    thumbnail(image, edge)
}

// A same-size square quarter turn needs neither a filter nor a second
// raster. Transpose tiles in place and exchange the red/blue channels while
// touching each pixel, then rotate the transposed rows/columns as required.
#[inline(never)]
fn square_turn_bgra(source: &mut image::RgbaImage, reverse_x: bool, reverse_y: bool) {
    let n = source.width() as usize;
    let (pixels, _) = source.as_chunks_mut::<4>();
    const TILE: usize = 32;
    for top in (0..n).step_by(TILE) {
        for left in (top..n).step_by(TILE) {
            let bottom = (top + TILE).min(n);
            let right = (left + TILE).min(n);
            for y in top..bottom {
                for x in left.max(y + 1)..right {
                    let a = y * n + x;
                    let b = x * n + y;
                    let [r, g, blue, alpha] = pixels[a];
                    let [r2, g2, blue2, alpha2] = pixels[b];
                    pixels[a] = [blue2, g2, r2, alpha2];
                    pixels[b] = [blue, g, r, alpha];
                }
            }
        }
    }
    for i in 0..n {
        pixels[i * n + i].swap(0, 2);
    }
    match (reverse_x, reverse_y) {
        (true, true) => pixels.reverse(),
        (false, true) => {
            for row in pixels.chunks_exact_mut(n) {
                row.reverse();
            }
        }
        (true, false) => {
            for y in 0..n / 2 {
                let opposite = n - 1 - y;
                let (head, tail) = pixels.split_at_mut(opposite * n);
                head[y * n..(y + 1) * n].swap_with_slice(&mut tail[..n]);
            }
        }
        (false, false) => {}
    }
}

// Same-size rotation has no filtering. Write oriented BGRA in one pass.
fn quarter_turn_rgb_bgra(view: &QuarterTurn<'_, image::RgbImage>) -> image::RgbaImage {
    let (width, height) = view.dimensions();
    let count = width as usize * height as usize;
    let mut pixels = vec![[0; 4]; count];
    // Each block reuses nearby source cache lines before advancing through the transpose.
    const TILE: u32 = 32;
    for top in (0..height).step_by(TILE as usize) {
        for left in (0..width).step_by(TILE as usize) {
            let right = (left + TILE).min(width);
            for y in top..(top + TILE).min(height) {
                let row = y as usize * width as usize;
                for (x, dst) in (left..right).zip(&mut pixels[row + left as usize..row + right as usize]) {
                    let image::Rgb([r, g, b]) = view.get_pixel(x, y);
                    *dst = [b, g, r, 255];
                }
            }
        }
    }
    image::RgbaImage::from_raw(width, height, pixels.into_flattened())
        .expect("one BGRA pixel per oriented RGB pixel")
}

// A same-size reflection has no filtering. Read each source pixel in its
// display order and write BGRA directly, without first mutating the RGB image.
#[inline(never)]
fn reflected_rgb_bgra(source: &image::RgbImage, reverse_rows: bool) -> image::RgbaImage {
    let (width, height) = source.dimensions();
    let count = width as usize * height as usize;
    let (pixels, _) = source.as_raw()[..count * 3].as_chunks::<3>();
    let color = |&[r, g, b]: &[u8; 3]| [b, g, r, 255];
    let output: Vec<[u8; 4]> = if reverse_rows {
        pixels.iter().rev().map(color).collect()
    } else {
        let mut output = Vec::with_capacity(count);
        for row in pixels.chunks_exact(width as usize) {
            output.extend(row.iter().rev().map(color));
        }
        output
    };
    image::RgbaImage::from_raw(width, height, output.into_flattened())
        .expect("one BGRA pixel per oriented RGB pixel")
}

// The long edge bounds both dimensions. Round the other one only once, even
// for animated frames that must be rescaled again as the budget shrinks.
fn fit(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    let bound = edge.min(longest);
    let scale = |n: u32| ((n * bound + longest / 2) / longest).max(1);
    (scale(width), scale(height))
}

fn resize_to_fit<P: image::Pixel<Subpixel = u8> + 'static>(
    image: &impl GenericImageView<Pixel = P>,
    edge: u32,
) -> image::ImageBuffer<P, Vec<u8>> {
    let (w, h) = fit(image.width(), image.height(), edge);
    image::imageops::resize(image, w, h, image::imageops::FilterType::Triangle)
}

fn thumbnail(image: DynamicImage, edge: u32) -> image::RgbaImage {
    let (w, h) = fit(image.width(), image.height(), edge);
    let image = if (w, h) == image.dimensions() {
        image
    } else {
        image.resize_exact(w, h, image::imageops::FilterType::Triangle)
    };
    dynamic_bgra(image)
}

fn dynamic_bgra(image: DynamicImage) -> image::RgbaImage {
    match image {
        DynamicImage::ImageRgb8(rgb) if rgb.color_space() == image::metadata::Cicp::SRGB => {
            let (width, height) = rgb.dimensions();
            let count = width as usize * height as usize;
            // The backing allocation may contain samples outside the image.
            // Collect complete BGRA pixels without first zeroing the output.
            let (src, _) = rgb.as_raw()[..count * 3].as_chunks::<3>();
            let pixels: Vec<[u8; 4]> = src.iter().map(|&[r, g, b]| [b, g, r, 255]).collect();
            image::RgbaImage::from_raw(width, height, pixels.into_flattened())
                .expect("one BGRA pixel per source pixel")
        }
        other => bgra(other.into_rgba8()),
    }
}

fn reuse_rgb_dimensions(width: u32, height: u32, edge: u32) -> bool {
    width.max(height) <= edge
        && u64::from(width) * u64::from(height) >= (8 * 1024 * 1024u64).div_ceil(3)
}

// The identity RGB viewer already owns all RGB samples. Grow that
// allocation and expand from the end so no unread sample is overwritten.
fn expand_owned_rgb_bgra(rgb: image::RgbImage) -> image::RgbaImage {
    let (width, height) = rgb.dimensions();
    let mut bytes = rgb.into_raw();
    let pixels = width as usize * height as usize;
    let len = pixels * 4;
    bytes.truncate(pixels * 3);
    bytes.reserve_exact(len - bytes.len());
    bytes.resize(len, 0);
    for i in (0..pixels).rev() {
        let src = i * 3;
        let dst = i * 4;
        let [r, g, b] = [bytes[src], bytes[src + 1], bytes[src + 2]];
        bytes[dst..dst + 4].copy_from_slice(&[b, g, r, 255]);
    }
    image::RgbaImage::from_raw(width, height, bytes)
        .expect("one BGRA pixel per source coordinate")
}

fn bgra(mut rgba: image::RgbaImage) -> image::RgbaImage {
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2); // GPUI's RenderImage consumes BGRA, not RGBA.
    }
    rgba
}

pub(in crate::ui) fn prepare<'a>(bytes: impl Into<Cow<'a, [u8]>>, edge: u32) -> Result<Preview> {
    decode(Encoded::from(bytes.into()), edge.clamp(1, 384), None)
}

#[cfg(test)]
pub(super) fn large(bytes: Vec<u8>) -> Result<Preview> {
    decode(Encoded::Owned(bytes), 4096, None)
}

pub(super) fn large_while_owned(bytes: Vec<u8>, owner: &std::sync::Weak<()>) -> Result<Preview> {
    // Keep a single foreground texture under 64 MiB even on a HiDPI screen.
    // A dead dialog's worker still holds its reservation until it returns.
    decode(
        Encoded::Owned(bytes),
        4096,
        Some(&|| owner.strong_count() != 0),
    )
}

pub(super) fn large_shared_while_owned(
    bytes: Arc<Vec<u8>>,
    owner: &std::sync::Weak<()>,
) -> Result<Preview> {
    decode(
        Encoded::Shared(bytes),
        4096,
        Some(&|| owner.strong_count() != 0),
    )
}

// The decoder owns this input token. Shared drafts lend the same bytes and
// release their Arc at the same decoder boundary as a formerly owned Vec.
enum Encoded<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
    Shared(Arc<Vec<u8>>),
}

impl<'a> From<Cow<'a, [u8]>> for Encoded<'a> {
    fn from(bytes: Cow<'a, [u8]>) -> Self {
        match bytes {
            Cow::Borrowed(bytes) => Self::Borrowed(bytes),
            Cow::Owned(bytes) => Self::Owned(bytes),
        }
    }
}

impl AsRef<[u8]> for Encoded<'_> {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Borrowed(bytes) => bytes,
            Self::Owned(bytes) => bytes,
            Self::Shared(bytes) => bytes.as_slice(),
        }
    }
}

impl std::ops::Deref for Encoded<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_ref()
    }
}

impl Encoded<'_> {
    fn into_owned(self) -> Vec<u8> {
        match self {
            Self::Borrowed(bytes) => bytes.to_vec(),
            Self::Owned(bytes) => bytes,
            // The owned JPEG handoff is preserved. Transfer the allocation if
            // there is no other owner, otherwise the decoder needs one copy.
            Self::Shared(bytes) => Arc::unwrap_or_clone(bytes),
        }
    }
}

type OwnerCheck<'a> = Option<&'a dyn Fn() -> bool>;

fn check_owner(owner: OwnerCheck<'_>) -> Result<()> {
    if owner.is_some_and(|live| !live()) {
        bail!("image viewer was closed");
    }
    Ok(())
}

/// The pinned JPEG decoder reads the entire input into a new empty Vec
/// before parsing its headers. This owned, single-use reader can give it
/// that allocation instead. It may seek until ownership has been handed off.
struct OwnedJpeg(Cursor<Vec<u8>>);

impl Read for OwnedJpeg {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.0.read(bytes)
    }

    fn read_to_end(&mut self, output: &mut Vec<u8>) -> io::Result<usize> {
        if self.0.position() == 0 && output.capacity() == 0 {
            *output = std::mem::take(self.0.get_mut());
            // Body readers may leave geometric spare capacity. Do not
            // carry it into the pixel decode.
            output.shrink_to_fit();
            self.0.set_position(output.len() as u64);
            Ok(output.len())
        } else {
            self.0.read_to_end(output)
        }
    }
}

impl BufRead for OwnedJpeg {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.0.fill_buf()
    }

    fn consume(&mut self, count: usize) {
        self.0.consume(count);
    }
}

impl Seek for OwnedJpeg {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if self.0.get_ref().is_empty() && self.0.position() != 0 {
            // There is no rewind after the decoder has taken the input.
            if matches!(position, SeekFrom::Current(0)) {
                return Ok(self.0.position());
            }
            return Err(io::ErrorKind::Unsupported.into());
        }
        self.0.seek(position)
    }
}

fn decode(bytes: Encoded<'_>, edge: u32, owner: OwnerCheck<'_>) -> Result<Preview> {
    decode_with_animation_owner(bytes, edge, owner, owner)
}

/// A thumbnail can have an exact waiter for a completed orphaned result.
/// Cancel only between animated frame operations, never discard a completed
/// raster just because the initiating row retired before publication.
pub(in crate::ui) fn prepare_demanded(
    bytes: Vec<u8>,
    edge: u32,
    demanded: &dyn Fn() -> bool,
) -> Result<Preview> {
    decode_with_animation_owner(
        Encoded::Owned(bytes), edge.clamp(1, 384), None, Some(demanded),
    )
}

fn decode_with_animation_owner(
    bytes: Encoded<'_>,
    edge: u32,
    owner: OwnerCheck<'_>,
    animation_owner: OwnerCheck<'_>,
) -> Result<Preview> {
    check_owner(owner)?;
    let format = image::guess_format(&bytes)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        bail!("неизвестный формат изображения");
    }
    let frames = match format {
        ImageFormat::Png => {
            if let Some(preview) = row_resize::stream_png(&bytes, edge)? {
                vec![Frame::new(preview)]
            } else {
                let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
                reader.limits(limits());
                still(reader.into_decoder()?, edge, format)?
            }
        }
        ImageFormat::Gif => {
            if let Some(frames) = row_resize::stream_gif(&bytes, edge, animation_owner)? {
                frames
            } else {
                animation(
                    image::codecs::gif::GifDecoder::new(Cursor::new(&bytes))?,
                    edge,
                    "GIF",
                    animation_owner,
                )?
            }
        }
        ImageFormat::WebP => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes))?;
            if decoder.has_animation() {
                decoder.set_background_color(image::Rgba([0, 0, 0, 0]))?;
                animation(decoder, edge, "WebP", animation_owner)?
            } else {
                let (width, height) = decoder.dimensions();
                if reuse_rgb_dimensions(width, height, edge)
                    && u64::from(width) * u64::from(height) >= (16 * 1024 * 1024u64).div_ceil(3)
                {
                    still_impl::<true>(decoder, edge, format)?
                } else {
                    still(decoder, edge, format)?
                }
            }
        }
        ImageFormat::Jpeg
            if matches!(bytes, Encoded::Owned(_) | Encoded::Shared(_))
                && bytes.len() >= 64 * 1024 =>
        {
            // Keep the same reader/decoder limits and orientation path.
            let mut reader =
                ImageReader::with_format(OwnedJpeg(Cursor::new(bytes.into_owned())), format);
            reader.limits(limits());
            let decoder = reader.into_decoder()?;
            let (width, height) = decoder.dimensions();
            if reuse_rgb_dimensions(width, height, edge) {
                still_impl::<true>(decoder, edge, format)?
            } else {
                still(decoder, edge, format)?
            }
        }
        _ => {
            // Drafts lend the bytes they need for send/view. Owned inputs can
            // be released as soon as decoding finishes, before resizing.
            let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
            reader.limits(limits());
            still(reader.into_decoder()?, edge, format)?
        }
    };
    check_owner(owner)?;
    let pixels = frames
        .iter()
        .map(|frame| u64::from(frame.buffer().width()) * u64::from(frame.buffer().height()))
        .sum();
    Ok(Preview {
        image: Arc::new(RenderImage::new(frames)),
        pixels,
    })
}

fn animation_edge(current: u32, count: u64) -> u32 {
    if u64::from(current) * u64::from(current) * count <= MAX_ANIMATION_PIXELS {
        return current;
    }
    let allowed = ((MAX_ANIMATION_PIXELS / count) as f64).sqrt().floor() as u32;
    // Geometric headroom avoids a quadratic sequence of one-pixel resizes.
    (current / 2).max(1).min(allowed)
}

fn still(decoder: impl ImageDecoder, edge: u32, format: ImageFormat) -> Result<Vec<Frame>> {
    still_impl::<false>(decoder, edge, format)
}

fn still_impl<const REUSE_RGB: bool>(
    mut decoder: impl ImageDecoder,
    edge: u32,
    format: ImageFormat,
) -> Result<Vec<Frame>> {
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, decoder.total_bytes())?;
    decoder.set_limits(limits())?;
    let orientation = decoder.orientation()?;
    let image = DynamicImage::from_decoder(decoder)?;
    let image = if REUSE_RGB {
        match image {
            DynamicImage::ImageRgb8(rgb)
                if matches!(format, ImageFormat::Jpeg | ImageFormat::WebP)
                    && orientation == Orientation::NoTransforms
                    && reuse_rgb_dimensions(width, height, edge)
                    && rgb.color_space() == image::metadata::Cicp::SRGB =>
            {
                return Ok(vec![Frame::new(expand_owned_rgb_bgra(rgb))]);
            }
            other => other,
        }
    } else {
        image
    };
    if matches!(format, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
        && let Some(preview) = row_resize::try_downfit(&image, edge, orientation)
    {
        return Ok(vec![Frame::new(preview)]);
    }
    if format == ImageFormat::Png
        && orientation == Orientation::NoTransforms
        && let Some(preview) = row_resize::try_downfit_native(&image, edge)
    {
        drop(image);
        return Ok(vec![Frame::new(dynamic_bgra(preview))]);
    }
    Ok(vec![Frame::new(oriented_thumbnail(
        image,
        orientation,
        edge,
    ))])
}

fn resize_previous_frames(frames: &mut [Frame], w: u32, h: u32, row_resize: bool) {
    for previous in frames {
        let delay = previous.delay();
        // Already BGRA: resize channel-agnostically without swapping.
        let old = std::mem::replace(previous, Frame::new(image::RgbaImage::new(0, 0)));
        let buffer = old.into_buffer();
        let resized = row_resize
            .then(|| row_resize::try_reshrink_bgra(&buffer, w, h))
            .flatten()
            .unwrap_or_else(|| {
                image::imageops::resize(&buffer, w, h, image::imageops::FilterType::Triangle)
            });
        *previous = Frame::from_parts(resized, 0, 0, delay);
    }
}

fn animation<'a>(
    mut decoder: impl ImageDecoder + AnimationDecoder<'a>,
    edge: u32,
    format: &str,
    owner: OwnerCheck<'_>,
) -> Result<Vec<Frame>> {
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, decoder.total_bytes())?;
    decoder.set_limits(limits())?;
    let orientation = decoder.orientation()?;
    let mut frames: Vec<Frame> = Vec::new();
    let (width, height) = oriented_size(width, height, orientation);
    let mut actual_edge = edge.min(width.max(height));
    // Large WebP canvases above 4096 retain the established decoder/resize
    // path: their CPU results are mixed even when scratch memory falls.
    let row_resize = format == "GIF"
        || (format == "WebP"
            && width.max(height) <= 4096
            && u64::from(width) * u64::from(height) * 16 >= row_resize::BIG_SCRATCH);
    // Iterate, never collect full-size frames. The decoder's disposal canvas
    // remains bounded by source dimensions; each returned full frame is moved
    // into resizing and freed before the following frame is requested.
    let mut source = decoder.into_frames();
    loop {
        // No stale viewer should pull another full-size frame just to throw
        // its pixels away. Check before the iterator performs decoding.
        check_owner(owner)?;
        let Some(frame) = source.next() else {
            break;
        };
        if frames.len() == MAX_FRAMES {
            bail!("{format} превышает лимит 256 кадров; анимация не усечена");
        }
        let frame = frame?;
        check_owner(owner)?;
        let count = frames.len() as u64 + 1;
        let next_edge = animation_edge(actual_edge, count);
        if next_edge < actual_edge {
            actual_edge = next_edge;
            let (w, h) = fit(width, height, actual_edge);
            resize_previous_frames(&mut frames, w, h, row_resize);
            check_owner(owner)?;
        }
        let delay = frame.delay();
        let image = DynamicImage::ImageRgba8(frame.into_buffer());
        let image = (row_resize && orientation == Orientation::NoTransforms)
            .then(|| row_resize::try_downfit(&image, actual_edge, orientation))
            .flatten()
            .unwrap_or_else(|| oriented_thumbnail(image, orientation, actual_edge));
        frames.push(Frame::from_parts(image, 0, 0, delay));
    }
    if frames.is_empty() {
        bail!("{format} не содержит кадров");
    }
    Ok(frames)
}

#[cfg(test)]
mod tests;
