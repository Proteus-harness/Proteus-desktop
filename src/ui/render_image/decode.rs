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
    let mut reader = ImageReader::with_format(Cursor::new(bytes), image::guess_format(bytes).ok()?);
    reader.limits(limits());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let (width, height) = oriented_size(width, height, decoder.orientation().ok()?);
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
    if let Some((reverse_x, reverse_y)) = quarter_turn(orientation) {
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

fn bgra(mut rgba: image::RgbaImage) -> image::RgbaImage {
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2); // GPUI's RenderImage consumes BGRA, not RGBA.
    }
    rgba
}

pub(in crate::ui) fn prepare<'a>(bytes: impl Into<Cow<'a, [u8]>>, edge: u32) -> Result<Preview> {
    decode(bytes.into(), edge.clamp(1, 384))
}

pub(super) fn large(bytes: Vec<u8>) -> Result<Preview> {
    // Keep a single foreground texture under 64 MiB even on a HiDPI screen.
    decode(Cow::Owned(bytes), 4096)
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

fn decode(bytes: Cow<'_, [u8]>, edge: u32) -> Result<Preview> {
    let format = image::guess_format(&bytes)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        bail!("неизвестный формат изображения");
    }
    let frames = match format {
        ImageFormat::Gif => animation(
            image::codecs::gif::GifDecoder::new(Cursor::new(&bytes))?,
            edge,
            "GIF",
        )?,
        ImageFormat::WebP => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes))?;
            if decoder.has_animation() {
                decoder.set_background_color(image::Rgba([0, 0, 0, 0]))?;
                animation(decoder, edge, "WebP")?
            } else {
                still(decoder, edge, format)?
            }
        }
        ImageFormat::Jpeg if matches!(bytes, Cow::Owned(_)) && bytes.len() >= 64 * 1024 => {
            // Keep the same reader/decoder limits and orientation path.
            let mut reader =
                ImageReader::with_format(OwnedJpeg(Cursor::new(bytes.into_owned())), format);
            reader.limits(limits());
            still(reader.into_decoder()?, edge, format)?
        }
        _ => {
            // Drafts lend the bytes they need for send/view. Owned inputs can
            // be released as soon as decoding finishes, before resizing.
            let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
            reader.limits(limits());
            still(reader.into_decoder()?, edge, format)?
        }
    };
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

fn still(mut decoder: impl ImageDecoder, edge: u32, format: ImageFormat) -> Result<Vec<Frame>> {
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, decoder.total_bytes())?;
    decoder.set_limits(limits())?;
    let orientation = decoder.orientation()?;
    let image = DynamicImage::from_decoder(decoder)?;
    if matches!(format, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
        && let Some(preview) = row_resize::try_downfit(&image, edge, orientation)
    {
        return Ok(vec![Frame::new(preview)]);
    }
    Ok(vec![Frame::new(oriented_thumbnail(
        image,
        orientation,
        edge,
    ))])
}

fn animation<'a>(
    mut decoder: impl ImageDecoder + AnimationDecoder<'a>,
    edge: u32,
    format: &str,
) -> Result<Vec<Frame>> {
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, decoder.total_bytes())?;
    decoder.set_limits(limits())?;
    let orientation = decoder.orientation()?;
    let mut frames: Vec<Frame> = Vec::new();
    let (width, height) = oriented_size(width, height, orientation);
    let mut actual_edge = edge.min(width.max(height));
    // Iterate, never collect full-size frames. The decoder's disposal canvas
    // remains bounded by source dimensions; each returned full frame is moved
    // into resizing and freed before the following frame is requested.
    for frame in decoder.into_frames() {
        if frames.len() == MAX_FRAMES {
            bail!("{format} превышает лимит 256 кадров; анимация не усечена");
        }
        let frame = frame?;
        let count = frames.len() as u64 + 1;
        let next_edge = animation_edge(actual_edge, count);
        if next_edge < actual_edge {
            actual_edge = next_edge;
            let (w, h) = fit(width, height, actual_edge);
            for previous in &mut frames {
                let delay = previous.delay();
                // Already BGRA: resize channel-agnostically without swapping.
                let old = std::mem::replace(previous, Frame::new(image::RgbaImage::new(0, 0)));
                let buffer = old.into_buffer();
                let resized = (format == "GIF")
                    .then(|| row_resize::try_reshrink_bgra(&buffer, w, h))
                    .flatten()
                    .unwrap_or_else(|| {
                        image::imageops::resize(&buffer, w, h, image::imageops::FilterType::Triangle)
                    });
                *previous = Frame::from_parts(resized, 0, 0, delay);
            }
        }
        let delay = frame.delay();
        let image = DynamicImage::ImageRgba8(frame.into_buffer());
        let image = (format == "GIF" && orientation == Orientation::NoTransforms)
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
