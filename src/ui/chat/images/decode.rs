//! Thumbnail preparation follows Zed's native image pipeline:
//! crates/language_model/src/request.rs. Apply orientation before resizing;
//! unlike model attachments, previews never retain encoded/full-size sources.
use std::io::Cursor;
use std::sync::Arc;

use anyhow::{Result, bail};
use gpui_kit::RenderImage;
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, Frame, GenericImageView, ImageDecoder, ImageFormat,
    ImageReader, Limits,
};

pub(super) const MAX_SOURCE_PIXELS: u64 = 32 * 1024 * 1024;
pub(super) const MAX_SOURCE_BYTES: u64 = 128 * 1024 * 1024;
pub(super) const MAX_FRAMES: usize = 256;
pub(super) const MAX_ANIMATION_PIXELS: u64 = 4 * 1024 * 1024;

pub(super) struct Preview {
    pub image: Arc<RenderImage>,
    pub pixels: u64,
}

pub(super) fn edge(scale: f32) -> u32 {
    if !scale.is_finite() || scale <= 0. {
        return 96;
    }
    (96. * scale).ceil().clamp(1., 384.) as u32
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
// Read the oriented pixels directly, so even an odd center crop uses the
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

fn oriented_thumbnail(
    mut image: DynamicImage,
    orientation: Orientation,
    edge: u32,
) -> image::RgbaImage {
    let side = image.width().min(image.height());
    let flips = match orientation {
        Orientation::Rotate90 => Some((false, true)),
        Orientation::Rotate270 => Some((true, false)),
        Orientation::Rotate90FlipH => Some((false, false)),
        Orientation::Rotate270FlipH => Some((true, true)),
        _ => None,
    };
    if let Some((reverse_x, reverse_y)) = flips {
        let edge = edge.min(side);
        match &image {
            DynamicImage::ImageRgb8(source) => {
                let view = QuarterTurn {
                    source,
                    reverse_x,
                    reverse_y,
                };
                let rgb = resize_center(&view, side, edge);
                return bgra(DynamicImage::ImageRgb8(rgb).into_rgba8());
            }
            DynamicImage::ImageRgba8(source) => {
                let view = QuarterTurn {
                    source,
                    reverse_x,
                    reverse_y,
                };
                return bgra(resize_center(&view, side, edge));
            }
            _ => {}
        }
    }
    image.apply_orientation(orientation);
    thumbnail(image, edge)
}

fn resize_center<P: image::Pixel<Subpixel = u8> + 'static>(
    image: &impl GenericImageView<Pixel = P>,
    side: u32,
    edge: u32,
) -> image::ImageBuffer<P, Vec<u8>> {
    let view = image::imageops::crop_imm(
        image,
        (image.width() - side) / 2,
        (image.height() - side) / 2,
        side,
        side,
    );
    image::imageops::resize(&*view, edge, edge, image::imageops::FilterType::Triangle)
}

fn thumbnail(mut image: DynamicImage, edge: u32) -> image::RgbaImage {
    // Cover matches the existing square UI frame; cropping prevents extremely
    // wide sources from retaining large offscreen strips in the GPU atlas.
    let (width, height) = (image.width(), image.height());
    let side = width.min(height);
    let edge = edge.min(side);
    // A view retains the decoded source through resize. For large 8-bit
    // RGB(A) downsamplings, the float scratch (16 * side * edge bytes)
    // and bounded output still cost less than the avoided square crop.
    let borrow_crop = width != height && side >= 16 && side >= 8 * edge;
    let rgba = match &image {
        DynamicImage::ImageRgba8(source) if borrow_crop => resize_center(source, side, edge),
        DynamicImage::ImageRgb8(source) if borrow_crop => {
            DynamicImage::ImageRgb8(resize_center(source, side, edge)).into_rgba8()
        }
        _ => {
            // Crop BEFORE resizing, notably for very thin sources.
            if width != height {
                image = image.crop((width - side) / 2, (height - side) / 2, side, side);
            }
            image
                .resize_exact(edge, edge, image::imageops::FilterType::Triangle)
                .into_rgba8()
        }
    };
    bgra(rgba)
}

fn bgra(mut rgba: image::RgbaImage) -> image::RgbaImage {
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2); // GPUI's RenderImage consumes BGRA, not RGBA.
    }
    rgba
}

pub(super) fn prepare(bytes: Vec<u8>, edge: u32) -> Result<Preview> {
    let edge = edge.clamp(1, 384);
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
                still(decoder, edge)?
            }
        }
        _ => {
            let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
            reader.limits(limits());
            still(reader.into_decoder()?, edge)?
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
    // Geometric headroom bounds reprocessing to two passes at edge <=384 and
    // <=256 frames. Shrinking by a pixel on every next frame would be O(n^2).
    (current / 2).max(1).min(allowed)
}

fn still(mut decoder: impl ImageDecoder, edge: u32) -> Result<Vec<Frame>> {
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, decoder.total_bytes())?;
    decoder.set_limits(limits())?;
    let orientation = decoder.orientation()?;
    let image = DynamicImage::from_decoder(decoder)?;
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
    let mut actual_edge = edge.min(width.min(height));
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
            for previous in &mut frames {
                let delay = previous.delay();
                // Already BGRA: resize channel-agnostically without swapping.
                let old = std::mem::replace(previous, Frame::new(image::RgbaImage::new(0, 0)));
                let resized = image::imageops::resize(
                    &old.into_buffer(),
                    actual_edge,
                    actual_edge,
                    image::imageops::FilterType::Triangle,
                );
                *previous = Frame::from_parts(resized, 0, 0, delay);
            }
        }
        let delay = frame.delay();
        let image = DynamicImage::ImageRgba8(frame.into_buffer());
        let image = oriented_thumbnail(image, orientation, actual_edge);
        frames.push(Frame::from_parts(image, 0, 0, delay));
    }
    if frames.is_empty() {
        bail!("{format} не содержит кадров");
    }
    Ok(frames)
}

#[cfg(test)]
mod tests;
