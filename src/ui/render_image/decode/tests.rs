use super::*;
use image::{Delay, Rgba, RgbaImage};

fn png(image: RgbaImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

fn gif(count: usize, width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        encoder
            .encode_frames((0..count).map(|index| {
                Frame::from_parts(
                    RgbaImage::from_pixel(
                        width,
                        height,
                        Rgba([
                            if index % 2 == 0 { 255 } else { 0 },
                            0,
                            if index % 2 == 0 { 0 } else { 255 },
                            255,
                        ]),
                    ),
                    0,
                    0,
                    Delay::from_numer_denom_ms((index as u32 + 1) * 10, 1),
                )
            }))
            .unwrap();
    }
    bytes
}

#[::core::prelude::v1::test]
fn row_resize_matches_large_srgb_buffers_and_keeps_other_paths() {
    let (w, h, edge) = (1537, 959, 1151);
    let rgba = RgbaImage::from_fn(w, h, |x, y| {
        Rgba([
            ((x * 13 + y * 11) % 251) as u8,
            ((x * 19 + y) % 239) as u8,
            ((x + y * 31) % 241) as u8,
            ((x * 17 + y * 7) % 251) as u8,
        ])
    });
    let rgb = DynamicImage::ImageRgba8(rgba.clone()).into_rgb8();
    for img in [DynamicImage::ImageRgb8(rgb), DynamicImage::ImageRgba8(rgba)] {
        let fast = row_resize::try_downfit(&img, edge, Orientation::NoTransforms).expect("wide scratch is on the new path");
        let reference = thumbnail(img.clone(), edge);
        assert_eq!(fast.dimensions(), reference.dimensions());
        assert_eq!(fast.color_space(), reference.color_space());
        assert!(fast.as_raw() == reference.as_raw(), "pixels differ");
        let mut outside = img;
        outside.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        assert!(row_resize::try_downfit(&outside, edge, Orientation::NoTransforms).is_none());
    }
    let small = DynamicImage::ImageRgb8(image::RgbImage::new(800, 600));
    assert!(row_resize::try_downfit(&small, 384, Orientation::NoTransforms).is_none());
    assert!(row_resize::try_downfit(&small, 4096, Orientation::NoTransforms).is_none());
    let grayscale = DynamicImage::ImageLuma8(image::GrayImage::new(w, h));
    assert!(row_resize::try_downfit(&grayscale, edge, Orientation::NoTransforms).is_none());
}

#[::core::prelude::v1::test]
fn single_row_resampling_matches_all_large_orientations() {
    let src = RgbaImage::from_fn(2051, 1111, |x, y| {
        Rgba([
            ((x * 13 + y * 11) % 251) as u8,
            ((x + y * 19) % 239) as u8,
            ((x * 9 + y * 31) % 241) as u8,
            ((x * 17 + y * 7) % 251) as u8,
        ])
    });
    let rgb = DynamicImage::ImageRgba8(src.clone()).into_rgb8();
    for img in [DynamicImage::ImageRgb8(rgb), DynamicImage::ImageRgba8(src)] {
        for orientation in [
            Orientation::Rotate90,
            Orientation::Rotate270,
            Orientation::Rotate90FlipH,
            Orientation::Rotate270FlipH,
            Orientation::FlipHorizontal,
            Orientation::FlipVertical,
            Orientation::Rotate180,
        ] {
            let fast = row_resize::try_downfit(&img, 1301, orientation).expect("large oriented scratch");
            let reference = oriented_thumbnail(img.clone(), orientation, 1301);
            assert_eq!(fast.dimensions(), reference.dimensions());
            assert_eq!(fast.color_space(), reference.color_space());
            assert!(fast.as_raw() == reference.as_raw(), "pixel mismatch for {orientation:?}");
        }
        assert!(row_resize::try_downfit(&img, 4096, Orientation::Rotate90).is_none());
        assert!(row_resize::try_downfit(&img, 384, Orientation::FlipHorizontal).is_none());
    }
}

#[::core::prelude::v1::test]
fn scale_has_a_hard_device_pixel_cap() {
    assert_eq!(edge(1.), 288);
    assert_eq!(edge(2.), 384);
    assert_eq!(edge(1.25), 360);
    assert_eq!(edge(100.), 384);
    assert_eq!(edge(f32::NAN), 288);
}

#[::core::prelude::v1::test]
fn fitting_preserves_both_edges_and_center_of_wide_and_tall_images() {
    let image = RgbaImage::from_fn(1000, 100, |x, _| match x {
        0..400 => Rgba([255, 0, 0, 255]),
        400..600 => Rgba([0, 255, 0, 255]),
        _ => Rgba([0, 0, 255, 255]),
    });
    for (input, w, h) in [
        (image.clone(), 96, 10),
        (image::imageops::rotate90(&image), 10, 96),
    ] {
        let bytes = png(input);
        let preview = prepare(bytes.clone(), 96).unwrap();
        let size = preview.image.size(0);
        assert_eq!((size.width.0, size.height.0), (w, h));
        assert_eq!(preview.pixels, 960);
        let pixels = preview.image.as_bytes(0).unwrap();
        let center = ((h / 2 * w + w / 2) * 4) as usize;
        assert_eq!(&pixels[..4], &[0, 0, 255, 255]);
        assert_eq!(&pixels[center..center + 4], &[0, 255, 0, 255]);
        assert_eq!(&pixels[pixels.len() - 4..], &[255, 0, 0, 255]);
        assert_eq!(large(bytes).unwrap().pixels, 100_000);
    }
    assert_eq!(fit(1, 32768, 96), (1, 96));
    assert_eq!(fit(8192, 4096, 4096), (4096, 2048));
}

#[test]
fn shrinking_an_animation_keeps_the_original_aspect_on_all_frames() {
    let preview = prepare(gif(40, 400, 120), 384).unwrap();
    for i in 0..40 {
        let size = preview.image.size(i);
        assert_eq!((size.width.0, size.height.0), (192, 58));
    }
}

#[::core::prelude::v1::test]
fn source_dimensions_and_decoded_bytes_rejected_before_decode() {
    assert!(check_dimensions(32769, 1, 1).is_err());
    assert!(check_dimensions(8000, 8000, 1).is_err());
    assert!(check_dimensions(100, 100, MAX_SOURCE_BYTES + 1).is_err());
    assert!(check_dimensions(4096, 4096, 4096 * 4096 * 4).is_ok());
    // Alter only the advertised GIF canvas: no image pixel decoder should run.
    let mut bytes = gif(1, 1, 1);
    bytes[6..8].copy_from_slice(&32768_u16.to_le_bytes());
    bytes[8..10].copy_from_slice(&32768_u16.to_le_bytes());
    let error = prepare(bytes, 96).err().unwrap().to_string();
    assert!(error.contains("лимит декодирования"), "{error}");
}

#[::core::prelude::v1::test]
fn gif_preserves_all_frames_and_delays_and_bounds_aggregate_pixels() {
    let preview = prepare(gif(40, 400, 400), 384).unwrap();
    assert_eq!(preview.image.frame_count(), 40);
    assert_eq!(preview.image.delay(0).numer_denom_ms(), (10, 1));
    assert_eq!(preview.image.delay(39).numer_denom_ms(), (400, 1));
    assert!(preview.pixels <= MAX_ANIMATION_PIXELS);
    assert!(preview.image.size(0).width.0 < 384);
    assert_eq!(&preview.image.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
    assert_eq!(&preview.image.as_bytes(1).unwrap()[..4], &[255, 0, 0, 255]);
}

#[::core::prelude::v1::test]
fn overlong_gif_is_explicit_error_instead_of_frozen_or_truncated_preview() {
    let error = prepare(gif(MAX_FRAMES + 1, 1, 1), 1)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("256 кадров"), "{error}");
}

#[::core::prelude::v1::test]
fn jpeg_exif_orientation_is_applied_before_fitting() {
    let source = RgbaImage::from_fn(64, 32, |x, y| {
        Rgba([
            if x < 32 { 240 } else { 20 },
            if y < 16 { 240 } else { 20 },
            0,
            255,
        ])
    });
    let mut jpeg = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(source)
        .write_to(&mut jpeg, ImageFormat::Jpeg)
        .unwrap();
    let original = jpeg.into_inner();
    let exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let mut tagged = original[..2].to_vec();
    tagged.extend_from_slice(&[0xff, 0xe1]);
    tagged.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    tagged.extend_from_slice(exif);
    tagged.extend_from_slice(&original[2..]);
    let preview = prepare(tagged, 32).unwrap();
    let mut expected = image::load_from_memory(&original).unwrap();
    expected.apply_orientation(image::metadata::Orientation::Rotate90);
    assert_eq!(
        preview.image.as_bytes(0).unwrap(),
        thumbnail(expected, 32).as_raw()
    );
}

#[::core::prelude::v1::test]
fn wide_gif_reuses_row_scratch_without_changing_frame_sizes_or_delays() {
    let preview = large(gif(5, 4096, 2048)).unwrap();
    assert_eq!(preview.image.frame_count(), 5);
    for i in 0..5 {
        let dimensions = preview.image.size(i);
        assert_eq!((dimensions.width.0, dimensions.height.0), (512, 256));
        assert_eq!(preview.image.delay(i).numer_denom_ms(), ((i as u32 + 1) * 10, 1));
        let pixel = if i % 2 == 0 { [0, 0, 255, 255] } else { [255, 0, 0, 255] };
        assert_eq!(&preview.image.as_bytes(i).unwrap()[..4], &pixel);
    }
}

#[::core::prelude::v1::test]
fn high_dpi_animation_has_geometric_resize_headroom() {
    let mut edge = 384;
    let mut passes = 0;
    for count in 1..=MAX_FRAMES as u64 {
        let next = animation_edge(edge, count);
        if next != edge {
            passes += 1;
        }
        edge = next;
        assert!(u64::from(edge) * u64::from(edge) * count <= MAX_ANIMATION_PIXELS);
    }
    assert_eq!(passes, 2);
    let preview = prepare(gif(MAX_FRAMES, 1, 1), 384).unwrap();
    assert_eq!(preview.image.frame_count(), MAX_FRAMES);
    assert_eq!(preview.image.delay(255).numer_denom_ms(), (2560, 1));
    assert!(preview.pixels <= MAX_ANIMATION_PIXELS);
    assert_eq!(preview.image.size(0), preview.image.size(255));
}

#[::core::prelude::v1::test]
fn small_rasters_and_animations_are_never_upscaled() {
    let still = prepare(
        png(RgbaImage::from_pixel(12, 8, Rgba([255, 0, 0, 255]))),
        384,
    )
    .unwrap();
    assert_eq!(still.image.size(0).width.0, 12);
    assert_eq!(still.pixels, 96);
    let animation = prepare(gif(3, 12, 8), 384).unwrap();
    assert_eq!(animation.image.frame_count(), 3);
    assert_eq!(animation.image.size(0).width.0, 12);
    assert_eq!(animation.image.size(2).width.0, 12);
    assert_eq!(animation.pixels, 3 * 96);
}

#[::core::prelude::v1::test]
fn closed_viewer_does_not_pull_another_decoded_animation_frame() {
    use std::cell::{Cell, RefCell};
    struct Counted<'a> {
        gif: image::codecs::gif::GifDecoder<Cursor<&'a [u8]>>,
        pulls: &'a Cell<usize>,
        owner: &'a RefCell<Option<Arc<()>>>,
    }
    impl ImageDecoder for Counted<'_> {
        fn dimensions(&self) -> (u32, u32) {
            self.gif.dimensions()
        }
        fn color_type(&self) -> image::ColorType {
            self.gif.color_type()
        }
        fn set_limits(&mut self, limits: Limits) -> image::ImageResult<()> {
            self.gif.set_limits(limits)
        }
        fn orientation(&mut self) -> image::ImageResult<Orientation> {
            self.gif.orientation()
        }
        fn read_image(self, bytes: &mut [u8]) -> image::ImageResult<()> {
            self.gif.read_image(bytes)
        }
        fn read_image_boxed(self: Box<Self>, bytes: &mut [u8]) -> image::ImageResult<()> {
            (*self).read_image(bytes)
        }
    }
    impl<'a> AnimationDecoder<'a> for Counted<'a> {
        fn into_frames(self) -> image::Frames<'a> {
            let pulls = self.pulls;
            let owner = self.owner;
            image::Frames::new(Box::new(self.gif.into_frames().inspect(move |_| {
                pulls.set(pulls.get() + 1);
                owner.borrow_mut().take();
            })))
        }
    }
    let bytes = gif(12, 64, 48);
    let owner = Arc::new(());
    let alive = Arc::downgrade(&owner);
    let owner = RefCell::new(Some(owner));
    let pulls = Cell::new(0);
    let result = animation(
        Counted {
            gif: image::codecs::gif::GifDecoder::new(Cursor::new(bytes.as_slice())).unwrap(),
            pulls: &pulls,
            owner: &owner,
        },
        4096,
        "GIF",
        Some(&|| alive.strong_count() != 0),
    );
    assert_eq!(result.err().unwrap().to_string(), "image viewer was closed");
    assert_eq!(pulls.get(), 1);
    assert_eq!(alive.strong_count(), 0);
}

#[::core::prelude::v1::test]
fn live_viewer_animation_matches_normal_frame_pixels_and_delay() {
    let owner = Arc::new(());
    let alive = Arc::downgrade(&owner);
    for bytes in [
        gif(12, 64, 48),
        include_bytes!("testdata/animated-40.webp").to_vec(),
    ] {
        let source = Arc::new(bytes);
        let expected = large((*source).clone()).unwrap();
        for actual in [
            large_while_owned((*source).clone(), &alive).unwrap(),
            large_shared_while_owned(source.clone(), &alive).unwrap(),
        ] {
            assert_eq!(actual.pixels, expected.pixels);
            assert_eq!(actual.image.frame_count(), expected.image.frame_count());
            for index in 0..actual.image.frame_count() {
                assert_eq!(actual.image.as_bytes(index), expected.image.as_bytes(index));
                assert_eq!(actual.image.delay(index), expected.image.delay(index));
                assert_eq!(actual.image.size(index), expected.image.size(index));
            }
        }
        assert_eq!(Arc::strong_count(&source), 1);
    }
    for invalid in [
        vec![0; 8],
        include_bytes!("testdata/overlong-257.webp").to_vec(),
    ] {
        let source = Arc::new(invalid);
        let expected = large((*source).clone()).err().unwrap().to_string();
        assert_eq!(
            large_while_owned((*source).clone(), &alive)
                .err()
                .unwrap()
                .to_string(),
            expected
        );
        assert_eq!(
            large_shared_while_owned(source.clone(), &alive)
                .err()
                .unwrap()
                .to_string(),
            expected
        );
        assert_eq!(Arc::strong_count(&source), 1);
    }
    drop(owner);
    let source = Arc::new(vec![0; 8]);
    assert_eq!(
        large_shared_while_owned(source.clone(), &alive)
            .err()
            .unwrap()
            .to_string(),
        "image viewer was closed"
    );
    assert_eq!(Arc::strong_count(&source), 1);
}

#[::core::prelude::v1::test]
fn animated_webp_preserves_frames_delays_colors_and_shared_pixel_budget() {
    let bytes = include_bytes!("testdata/animated-40.webp");
    let preview = prepare(bytes.to_vec(), 384).unwrap();
    assert_eq!(preview.image.frame_count(), 40);
    assert_eq!(preview.image.delay(0).numer_denom_ms(), (10, 1));
    assert_eq!(preview.image.delay(39).numer_denom_ms(), (400, 1));
    assert!(preview.pixels <= MAX_ANIMATION_PIXELS);
    assert!(preview.image.size(0).width.0 < 384);
    assert_eq!(preview.image.size(0), preview.image.size(39));
    assert_eq!(&preview.image.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);
    // Chained triangle downsampling can round a constant channel down by one.
    let blue = &preview.image.as_bytes(1).unwrap()[..4];
    assert!(
        blue[0] >= 254 && blue[1] == 0 && blue[2] == 0 && blue[3] == 255,
        "{blue:?}"
    );
}

#[::core::prelude::v1::test]
fn overlong_webp_is_an_explicit_error_without_silent_freezing() {
    let error = prepare(include_bytes!("testdata/overlong-257.webp").to_vec(), 96)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("WebP превышает лимит 256 кадров"), "{error}");
}

#[test]
fn borrowed_quarter_turns_match_full_orientation_pixel_for_pixel() {
    for (w, h) in [(1, 15), (37, 16), (17, 32), (101, 101), (255, 134)] {
        let rgba = RgbaImage::from_fn(w, h, |x, y| {
            Rgba([
                (x * 13) as u8,
                (y * 77) as u8,
                (x + 3 * y) as u8,
                (x * y) as u8,
            ])
        });
        let rgb = DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(rgba.clone()).into_rgb8());
        for image in [rgb, DynamicImage::ImageRgba8(rgba)] {
            for orientation in [
                Orientation::Rotate90,
                Orientation::Rotate270,
                Orientation::Rotate90FlipH,
                Orientation::Rotate270FlipH,
            ] {
                let mut full = image.clone();
                full.apply_orientation(orientation);
                for edge in [1, 13, 96, 384] {
                    let actual = oriented_thumbnail(image.clone(), orientation, edge);
                    let (width, height) = fit(full.width(), full.height(), edge);
                    let fitted = if (width, height) == full.dimensions() {
                        full.clone()
                    } else {
                        full.resize_exact(width, height, image::imageops::FilterType::Triangle)
                    };
                    let expected = bgra(fitted.into_rgba8());
                    assert_eq!(actual.color_space(), expected.color_space());
                    assert_eq!(
                        actual.as_raw(),
                        expected.as_raw(),
                        "{w}x{h}, {orientation:?}, edge={edge}"
                    );
                }
            }
        }
    }
}

#[::core::prelude::v1::test]
fn rgb_display_conversion_preserves_channel_bytes_dimensions_and_color_space() {
    use image::metadata::Cicp;

    for profile in [Cicp::SRGB, Cicp::SRGB_LINEAR] {
        // A backing Vec can contain more samples than these two pixels.
        let mut rgb =
            image::RgbImage::from_raw(2, 1, vec![1, 2, 3, 254, 253, 252, 9, 8, 7]).unwrap();
        rgb.set_color_space(profile).unwrap();
        let input = DynamicImage::ImageRgb8(rgb);
        let expected = bgra(input.clone().into_rgba8());
        let actual = dynamic_bgra(input);
        assert_eq!(actual.dimensions(), (2, 1));
        assert_eq!(actual.color_space(), expected.color_space());
        assert_eq!(actual.as_raw(), expected.as_raw());
        if profile == Cicp::SRGB {
            assert_eq!(
                actual.as_raw().as_slice(),
                &[3, 2, 1, 255, 252, 253, 254, 255]
            );
        }
    }
}

#[::core::prelude::v1::test]
fn rgb_display_conversion_has_no_row_or_backing_padding() {
    for (w, h) in [(0, 3), (9, 0), (1, 1), (7, 3), (65, 17), (289, 11)] {
        let count = (w * h) as usize;
        for padding in 0..=8 {
            let data = (0..count * 3 + padding).map(|i| (i % 251) as u8).collect();
            let input = DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, data).unwrap());
            let expected = bgra(input.clone().into_rgba8());
            let actual = dynamic_bgra(input);
            assert_eq!(actual.dimensions(), (w, h));
            assert_eq!(actual.color_space(), expected.color_space());
            assert_eq!(actual.as_raw().len(), count * 4);
            assert_eq!(actual.as_raw(), expected.as_raw());
        }
    }
}

#[::core::prelude::v1::test]
fn local_thumbnail_metadata_does_not_decode_pixels_or_require_a_valid_header() {
    assert_eq!(aspect(&gif(2, 8, 32)), Some(0.25));
    assert_eq!(aspect(b"\x89PNG\r\n\x1a\n"), None);
    assert_eq!(oriented_size(40, 90, Orientation::Rotate90), (90, 40));
}

#[test]
fn owned_jpeg_input_moves_the_exact_allocation_and_cannot_rewind_afterward() {
    let source = vec![1u8; 100_000];
    let original = source.as_ptr();
    let mut reader = OwnedJpeg(Cursor::new(source));
    let mut decoded_input = Vec::new();
    assert_eq!(reader.read_to_end(&mut decoded_input).unwrap(), 100_000);
    assert_eq!(decoded_input.as_ptr(), original);
    assert_eq!(reader.stream_position().unwrap(), 100_000);
    assert!(reader.fill_buf().unwrap().is_empty());
    assert_eq!(
        reader.seek(SeekFrom::Start(0)).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
}

#[test]
fn partial_reads_and_nonempty_destinations_keep_normal_cursor_behavior() {
    let mut reader = OwnedJpeg(Cursor::new(vec![1, 2, 3, 4]));
    assert_eq!(reader.seek(SeekFrom::Start(1)).unwrap(), 1);
    let mut output = vec![0];
    assert_eq!(reader.read_to_end(&mut output).unwrap(), 3);
    assert_eq!(output, [0, 2, 3, 4]);
    assert_eq!(reader.seek(SeekFrom::Start(0)).unwrap(), 0);
    assert_eq!(reader.fill_buf().unwrap(), [1, 2, 3, 4]);
}

#[test]
fn owned_jpeg_input_does_not_hold_spare_capacity_into_decode() {
    let mut source = Vec::with_capacity(400_000);
    source.extend(std::iter::repeat_n(7u8, 90_000));
    let spare = source.capacity();
    let mut input = OwnedJpeg(Cursor::new(source));
    let mut output = Vec::new();
    assert_eq!(input.read_to_end(&mut output).unwrap(), 90_000);
    assert!(output.capacity() < spare);
    assert!(output.iter().all(|&byte| byte == 7));
}

#[::core::prelude::v1::test]
fn shrinking_a_previous_gif_frame_keeps_display_channels_and_exact_dimensions() {
    let mut pixels = RgbaImage::from_fn(2051, 1139, |x, y| {
        Rgba([(x ^ y) as u8, y.wrapping_sub(x) as u8, x as u8, (x + 3 * y) as u8])
    });
    let (w, h) = (1023, 550);
    assert_ne!(fit(pixels.width(), pixels.height(), w), (w, h));
    let expected =
        image::imageops::resize(&pixels, w, h, image::imageops::FilterType::Triangle);
    let actual = row_resize::try_reshrink_bgra(&pixels, w, h).unwrap();
    assert_eq!(actual.dimensions(), (w, h));
    assert_eq!(actual.color_space(), expected.color_space());
    assert_eq!(actual.as_raw(), expected.as_raw());
    assert!(row_resize::try_reshrink_bgra(&pixels, 100, 40).is_none());

    pixels.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
    assert!(row_resize::try_reshrink_bgra(&pixels, w, h).is_none());
}

#[::core::prelude::v1::test]
fn native_depth_resize_keeps_samples_color_and_display_bytes() {
    use image::{ImageBuffer, Luma, LumaA, Rgb};
    let (w, h, edge) = (1537, 959, 1151);
    let (tw, th) = fit(w, h, edge);
    let value = |x: u32, y: u32, c: u32| {
        ((x * 131 + y * 47 + c * 977) ^ (x * 19 + y * 5 + c * 71)) as u16
    };
    let check = |img: DynamicImage| {
        let fast = row_resize::try_downfit_native(&img, edge).unwrap();
        let reference = img.resize_exact(tw, th, image::imageops::FilterType::Triangle);
        assert_eq!(fast.color(), reference.color());
        assert_eq!(fast.dimensions(), reference.dimensions());
        assert_eq!(fast.color_space(), reference.color_space());
        assert!(fast.as_bytes() == reference.as_bytes());
        let fast = dynamic_bgra(fast);
        let reference = dynamic_bgra(reference);
        assert_eq!(fast.color_space(), reference.color_space());
        assert!(fast.as_raw() == reference.as_raw());
        let mut wrong_color = img;
        wrong_color
            .set_color_space(image::metadata::Cicp::DISPLAY_P3)
            .unwrap();
        assert!(row_resize::try_downfit_native(&wrong_color, edge).is_none());
    };
    check(DynamicImage::ImageLuma8(ImageBuffer::from_fn(w, h, |x, y| {
        Luma([value(x, y, 0) as u8])
    })));
    check(DynamicImage::ImageLumaA8(ImageBuffer::from_fn(w, h, |x, y| {
        LumaA([value(x, y, 0) as u8, value(x, y, 1) as u8])
    })));
    check(DynamicImage::ImageLuma16(ImageBuffer::from_fn(w, h, |x, y| {
        Luma([value(x, y, 0)])
    })));
    check(DynamicImage::ImageLumaA16(ImageBuffer::from_fn(w, h, |x, y| {
        LumaA([value(x, y, 0), value(x, y, 1)])
    })));
    check(DynamicImage::ImageRgb16(ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([value(x, y, 0), value(x, y, 1), value(x, y, 2)])
    })));
    check(DynamicImage::ImageRgba16(ImageBuffer::from_fn(w, h, |x, y| {
        Rgba([
            value(x, y, 0),
            value(x, y, 1),
            value(x, y, 2),
            value(x, y, 3),
        ])
    })));
    let small = DynamicImage::ImageLuma8(image::GrayImage::new(800, 600));
    assert!(row_resize::try_downfit_native(&small, 384).is_none());
    assert!(row_resize::try_downfit_native(&small, 4096).is_none());
    let empty = DynamicImage::ImageLuma8(image::GrayImage::new(0, 1));
    assert!(row_resize::try_downfit_native(&empty, 384).is_none());
}


#[::core::prelude::v1::test]
fn streamed_png_keeps_all_pixels_and_finishes_the_idat_frame() {
    let (w, h) = (3073, 2049);
    let rgba = RgbaImage::from_fn(w, h, |x, y| {
        Rgba([
            (x % 7) as u8,
            (y % 13) as u8,
            ((x + y) % 11) as u8,
            ((x * 3 + y * 7) % 251) as u8,
        ])
    });
    let rgb = DynamicImage::ImageRgba8(rgba.clone()).into_rgb8();
    for image in [DynamicImage::ImageRgb8(rgb), DynamicImage::ImageRgba8(rgba)] {
        let mut encoded = Cursor::new(Vec::new());
        image.write_to(&mut encoded, ImageFormat::Png).unwrap();
        let encoded = encoded.into_inner();
        for edge in [384, 3072] {
            let expected = thumbnail(image.clone(), edge);
            let actual = row_resize::stream_png(&encoded, edge)
                .unwrap()
                .expect("large noninterlaced downfit");
            assert_eq!(actual.dimensions(), expected.dimensions());
            assert_eq!(actual.color_space(), expected.color_space());
            assert!(actual.as_raw() == expected.as_raw());
        }
        let expected = dynamic_bgra(image);
        let actual = row_resize::stream_png(&encoded, 4096)
            .unwrap()
            .expect("large RGB/RGBA identity viewer");
        assert_eq!(actual.dimensions(), expected.dimensions());
        assert_eq!(actual.color_space(), expected.color_space());
        assert!(actual.as_raw() == expected.as_raw());
        // Flip the CRC of the last IDAT chunk, after all its payload rows.
        let mut corrupt = encoded;
        let mut start = 8;
        let mut last_idat = None;
        while start + 12 <= corrupt.len() {
            let len = u32::from_be_bytes(corrupt[start..start + 4].try_into().unwrap()) as usize;
            if &corrupt[start + 4..start + 8] == b"IDAT" {
                last_idat = Some(start + 8 + len);
            }
            start += 12 + len;
        }
        corrupt[last_idat.unwrap()] ^= 1;
        let error = row_resize::stream_png(&corrupt, 384).unwrap_err();
        let mut reader = ImageReader::with_format(Cursor::new(corrupt), ImageFormat::Png);
        reader.limits(limits());
        let reference = reader
            .into_decoder()
            .map_err(anyhow::Error::from)
            .and_then(|decoder| still(decoder, 384, ImageFormat::Png))
            .err()
            .expect("corrupt final IDAT must be rejected");
        assert_eq!(error.to_string(), reference.to_string());
    }
}


#[::core::prelude::v1::test]
fn streamed_opaque_gif_keeps_frame_pixels_disposal_and_delays() {
    use std::borrow::Cow;
    let (w, h) = (2501u16, 2000u16);
    let mut bytes = Vec::new();
    {
        let mut encoder = ::gif::Encoder::new(&mut bytes, w, h, &[]).unwrap();
        for (i, disposal) in [
            ::gif::DisposalMethod::Keep,
            ::gif::DisposalMethod::Background,
            ::gif::DisposalMethod::Previous,
        ]
        .into_iter()
        .enumerate()
        {
            let mut pixels = vec![i as u8; usize::from(w) * usize::from(h)];
            for (x, pixel) in pixels.iter_mut().enumerate() {
                *pixel = ((x / 13 + i) % 4) as u8;
            }
            let frame = ::gif::Frame {
                width: w,
                height: h,
                delay: 3 + i as u16,
                dispose: disposal,
                palette: Some(vec![1, 2, 3, 100, 50, 60, 99, 12, 10, 30, 210, 200]),
                buffer: Cow::Owned(pixels),
                ..Default::default()
            };
            encoder.write_frame(&frame).unwrap();
        }
    }
    for edge in [384, 4096] {
        let actual = row_resize::stream_gif(&bytes, edge, None)
            .unwrap()
            .expect("full opaque frames can stream");
        let expected = animation(
            image::codecs::gif::GifDecoder::new(Cursor::new(&bytes)).unwrap(),
            edge,
            "GIF",
            None,
        )
        .unwrap();
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.iter().zip(&expected) {
            assert_eq!(actual.delay(), expected.delay());
            assert_eq!(actual.buffer().dimensions(), expected.buffer().dimensions());
            assert_eq!(actual.buffer().color_space(), expected.buffer().color_space());
            assert!(actual.buffer().as_raw() == expected.buffer().as_raw());
        }
    }
    // The streaming path checks once before its metadata probe, once per
    // metadata record including EOF, and before every raster frame. On
    // closure after frame one, frame two must not be admitted.
    let owner = Arc::new(());
    let alive = Arc::downgrade(&owner);
    let owner = std::cell::RefCell::new(Some(owner));
    let checks = std::cell::Cell::new(0);
    let result = row_resize::stream_gif(&bytes, 384, Some(&|| {
        checks.set(checks.get() + 1);
        if checks.get() == 7 {
            owner.borrow_mut().take();
        }
        alive.strong_count() != 0
    }));
    assert_eq!(result.err().unwrap().to_string(), "image viewer was closed");
    assert_eq!(checks.get(), 7);
}

#[::core::prelude::v1::test]
fn fused_large_rgb_turn_matches_the_two_pass_bgra_path() {
    let (width, height) = (1351, 777); // Non-square and just above the large-image threshold.
    let mut raw: Vec<u8> = (0..width * height * 3).map(|i| ((i * 13 + i / 77) % 251) as u8).collect();
    raw.extend([41, 42, 43]); // Samples past the declared image are not pixels.
    let pixels = image::RgbImage::from_raw(width, height, raw).unwrap();
    for (orientation, reverse_x, reverse_y) in [
        (Orientation::Rotate90FlipH, false, false),
        (Orientation::Rotate90, false, true),
        (Orientation::Rotate270FlipH, true, true),
        (Orientation::Rotate270, true, false),
    ] {
        for color in [image::metadata::Cicp::SRGB, image::metadata::Cicp::DISPLAY_P3] {
            let mut source = pixels.clone();
            source.set_color_space(color).unwrap();
            let view = QuarterTurn { source: &source, reverse_x, reverse_y };
            let expected = dynamic_bgra(DynamicImage::ImageRgb8(resize_to_fit(&view, 4096)));
            let actual = oriented_thumbnail(DynamicImage::ImageRgb8(source), orientation, 4096);
            assert_eq!(actual.dimensions(), expected.dimensions());
            assert_eq!(actual.color_space(), expected.color_space());
            assert!(actual.as_raw() == expected.as_raw(), "pixel mismatch for {orientation:?}, {color:?}");
        }
    }
}

#[::core::prelude::v1::test]
fn square_rgba_turn_reuses_exact_owned_raster_and_matches_previous_path() {
    use image::metadata::Cicp;

    for n in [1024, 1025] {
        let reference = RgbaImage::from_fn(n, n, |x, y| {
            Rgba([(x * 13) as u8, (y * 77) as u8, (x + y * 3) as u8, (x * y) as u8])
        });
        for (orientation, reverse_x, reverse_y) in [
            (Orientation::Rotate90FlipH, false, false),
            (Orientation::Rotate90, false, true),
            (Orientation::Rotate270FlipH, true, true),
            (Orientation::Rotate270, true, false),
        ] {
            let source = reference.clone();
            let view = QuarterTurn { source: &source, reverse_x, reverse_y };
            let expected = bgra(resize_to_fit(&view, 4096));
            let allocation = source.as_raw().as_ptr();
            let actual = oriented_thumbnail(DynamicImage::ImageRgba8(source), orientation, 4096);
            assert_eq!(actual.as_raw().as_ptr(), allocation);
            assert_eq!(actual.dimensions(), expected.dimensions());
            assert_eq!(actual.color_space(), expected.color_space());
            assert_eq!(actual.as_raw(), expected.as_raw());

            // A non-sRGB quarter-turn keeps the original metadata behavior.
            let mut outside = reference.clone();
            outside.set_color_space(Cicp::DISPLAY_P3).unwrap();
            let view = QuarterTurn { source: &outside, reverse_x, reverse_y };
            let expected = bgra(resize_to_fit(&view, 4096));
            let actual = oriented_thumbnail(DynamicImage::ImageRgba8(outside), orientation, 4096);
            assert_eq!(actual.color_space(), expected.color_space());
            assert_eq!(actual.as_raw(), expected.as_raw());
        }
    }
    let n = 1024;
    let mut raw = vec![0; n as usize * n as usize * 4];
    raw.extend([1, 2, 3, 4]);
    let padded = RgbaImage::from_raw(n, n, raw).unwrap();
    let actual = oriented_thumbnail(DynamicImage::ImageRgba8(padded), Orientation::Rotate90, 4096);
    assert_eq!(actual.as_raw().len(), n as usize * n as usize * 4);
    assert!(actual.as_raw().iter().all(|&byte| byte == 0));
}

#[::core::prelude::v1::test]
fn encoded_square_rgba_quarter_turns_keep_pixels_in_viewer() {
    use image::ImageEncoder;
    let n = 1025;
    let input = RgbaImage::from_fn(n, n, |x, y| {
        Rgba([(x * 13) as u8, (y * 77) as u8, (x + y * 3) as u8, (x * y) as u8])
    });
    for (tag, orientation) in [
        (5, Orientation::Rotate90FlipH),
        (6, Orientation::Rotate90),
        (7, Orientation::Rotate270FlipH),
        (8, Orientation::Rotate270),
    ] {
        let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
        exif[18] = tag;
        let mut encoded = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut encoded);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.write_image(input.as_raw(), n, n, image::ExtendedColorType::Rgba8).unwrap();
        let mut reference = DynamicImage::ImageRgba8(input.clone());
        reference.apply_orientation(orientation);
        let expected = bgra(reference.into_rgba8());
        let preview = large(encoded).unwrap();
        assert_eq!(preview.image.as_bytes(0).unwrap(), expected.as_raw());
    }
}

#[::core::prelude::v1::test]
fn streamed_native_png_keeps_precision_in_thumbnail_and_viewer() {
    use ::png::{BitDepth, ColorType};
    for (color, depth, channels, hint_channels) in [
        (ColorType::Grayscale, BitDepth::Eight, 1usize, 1usize),
        (ColorType::GrayscaleAlpha, BitDepth::Eight, 2, 2),
        (ColorType::Grayscale, BitDepth::Sixteen, 1, 1),
        (ColorType::GrayscaleAlpha, BitDepth::Sixteen, 2, 2),
        (ColorType::Rgb, BitDepth::Sixteen, 3, 3),
        (ColorType::Rgba, BitDepth::Sixteen, 4, 3),
    ] {
        // Exercise both exact-size and almost-exact-size viewer outputs.
        let w = if matches!(color, ColorType::Grayscale | ColorType::Rgba) {
            4096u32
        } else {
            4097u32
        };
        let sample_bytes = if depth == BitDepth::Sixteen { 2 } else { 1 };
        let h = (16 * 1024 * 1024usize)
            .div_ceil(w as usize * hint_channels * sample_bytes) as u32;
        let mut samples = Vec::with_capacity(w as usize * h as usize * channels * sample_bytes);
        for y in 0..h {
            for x in 0..w {
                for c in 0..channels as u32 {
                    let value = ((x % 13) * 313 + (y % 17) * 1777 + c * 15437) as u16;
                    if sample_bytes == 2 {
                        samples.extend_from_slice(&value.to_be_bytes());
                    } else {
                        samples.push(value as u8);
                    }
                }
            }
        }
        let mut encoded = Vec::new();
        {
            let mut encoder = ::png::Encoder::new(&mut encoded, w, h);
            encoder.set_color(color);
            encoder.set_depth(depth);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&samples)
                .unwrap();
        }
        drop(samples);
        let fast = row_resize::stream_png(&encoded, 384)
            .unwrap()
            .expect("large native thumbnail must stream");
        let mut reader = ImageReader::with_format(Cursor::new(&encoded), ImageFormat::Png);
        reader.limits(limits());
        let stock = still(reader.into_decoder().unwrap(), 384, ImageFormat::Png).unwrap();
        let stock = stock[0].buffer();
        assert_eq!(fast.dimensions(), stock.dimensions());
        assert_eq!(fast.color_space(), stock.color_space());
        assert!(fast.as_raw() == stock.as_raw(), "{color:?} {depth:?}");
        let fast_view = row_resize::stream_png(&encoded, 4096)
            .unwrap()
            .expect("large native viewer must stream");
        let mut reader = ImageReader::with_format(Cursor::new(&encoded), ImageFormat::Png);
        reader.limits(limits());
        let stock_view = still(reader.into_decoder().unwrap(), 4096, ImageFormat::Png).unwrap();
        let stock_view = stock_view[0].buffer();
        assert_eq!(fast_view.dimensions(), stock_view.dimensions());
        assert_eq!(fast_view.color_space(), stock_view.color_space());
        assert!(fast_view.as_raw() == stock_view.as_raw(), "{color:?} {depth:?} viewer");
    }
}

#[::core::prelude::v1::test]
fn packed_png_expands_palette_transparency_and_grayscale_before_resampling() {
    use ::png::{BitDepth, ColorType};
    for (color, depth, w, h) in [
        (ColorType::Indexed, BitDepth::Four, 4096u32, 1500u32),
        (ColorType::Grayscale, BitDepth::Two, 4096u32, 4096u32),
    ] {
        let bits = depth as u8;
        let max = (1 << bits) - 1;
        let stride = (w as usize * usize::from(bits)).div_ceil(8);
        let mut samples = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let sample = ((x / 11 + y / 7) as u8) & max;
                let bit = x * usize::from(bits);
                samples[y * stride + bit / 8] |= sample << (8 - usize::from(bits) - bit % 8);
            }
        }
        let mut encoded = Vec::new();
        {
            let mut encoder = ::png::Encoder::new(&mut encoded, w, h);
            encoder.set_color(color);
            encoder.set_depth(depth);
            if color == ColorType::Indexed {
                let palette: Vec<u8> = (0..=max)
                    .flat_map(|v| [v.wrapping_mul(17), v.wrapping_mul(31), v.wrapping_mul(43)])
                    .collect();
                encoder.set_palette(palette);
                let mut alpha = vec![255; usize::from(max) + 1];
                alpha[0] = 0;
                alpha[1] = 127;
                encoder.set_trns(alpha);
            } else {
                encoder.set_trns(vec![0, 1]);
            }
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&samples)
                .unwrap();
        }
        drop(samples);
        for edge in [384, 4096] {
            let actual = row_resize::stream_png(&encoded, edge)
                .unwrap()
                .expect("packed large PNG must stream");
            let mut reader = ImageReader::with_format(Cursor::new(&encoded), ImageFormat::Png);
            reader.limits(limits());
            let expected = still(reader.into_decoder().unwrap(), edge, ImageFormat::Png).unwrap();
            let expected = expected[0].buffer();
            assert_eq!(actual.dimensions(), expected.dimensions());
            assert_eq!(actual.color_space(), expected.color_space());
            assert!(actual.as_raw() == expected.as_raw());
        }
    }
}

#[test]
fn large_webp_animation_reuses_rows_without_changing_frames() {
    fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 != 0 {
            out.push(0);
        }
    }
    let (w, h) = (2048u32, 1536u32);
    let mut data = b"WEBP".to_vec();
    let mut extended = vec![0x12, 0, 0, 0]; // Alpha and animation.
    extended.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    extended.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    chunk(&mut data, b"VP8X", &extended);
    chunk(&mut data, b"ANIM", &[0; 6]);
    for index in 0..2u32 {
        let rgba = RgbaImage::from_fn(w, h, |x, y| {
            Rgba([(x % 17) as u8, (y % 23) as u8, (index * 127) as u8, 191])
        });
        let mut encoded = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut encoded)
            .encode(rgba.as_raw(), w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
        let mut frame = vec![0; 6];
        frame.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        frame.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        frame.extend_from_slice(&((index + 1) * 10).to_le_bytes()[..3]);
        frame.push(2); // Replace, not blend.
        frame.extend_from_slice(&encoded[12..]); // VP8L chunk.
        chunk(&mut data, b"ANMF", &frame);
    }
    let mut encoded = b"RIFF".to_vec();
    encoded.extend_from_slice(&(data.len() as u32).to_le_bytes());
    encoded.extend_from_slice(&data);
    let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(&encoded)).unwrap();
    decoder.set_background_color(Rgba([0, 0, 0, 0])).unwrap();
    let source = decoder.into_frames().collect_frames().unwrap();
    let preview = large(encoded).unwrap();
    assert_eq!(preview.image.frame_count(), 2);
    let (tw, th) = fit(w, h, 1024);
    for (index, frame) in source.into_iter().enumerate() {
        let delay = frame.delay();
        let source = DynamicImage::ImageRgba8(frame.into_buffer());
        assert!(row_resize::try_downfit(&source, 1024, Orientation::NoTransforms).is_some());
        let expected = if index == 0 {
            image::imageops::resize(
                &dynamic_bgra(source), tw, th, image::imageops::FilterType::Triangle,
            )
        } else {
            thumbnail(source, 1024)
        };
        let size = preview.image.size(index);
        assert_eq!((size.width.0 as u32, size.height.0 as u32), expected.dimensions());
        assert_eq!(preview.image.delay(index), delay);
        assert!(preview.image.as_bytes(index).unwrap() == expected.as_raw());
    }
}

#[test]
fn identity_jpeg_reuses_rgb_allocation_without_changing_display_samples() {
    use image::Rgb;
    let (w, h) = (2049, 1537);
    let rgb = image::RgbImage::from_fn(w, h, |x, y| {
        Rgb([(x * 13) as u8, (y * 29) as u8, ((x + y) * 11) as u8])
    });
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 82)
        .encode(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    assert!(encoded.len() >= 64 * 1024);
    let decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(&encoded)).unwrap();
    let expected = dynamic_bgra(DynamicImage::from_decoder(decoder).unwrap());
    let preview = large(encoded).unwrap();
    assert_eq!(preview.pixels, u64::from(w) * u64::from(h));
    let size = preview.image.size(0);
    assert_eq!((size.width.0 as u32, size.height.0 as u32), (w, h));
    assert!(preview.image.as_bytes(0).unwrap() == expected.as_raw());

    // ImageBuffer allows a backing allocation longer than the dimensions.
    // Padding is not part of the output and must not be expanded.
    let padded = image::RgbImage::from_raw(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]).unwrap();
    let expected = dynamic_bgra(DynamicImage::ImageRgb8(padded.clone()));
    let actual = expand_owned_rgb_bgra(padded);
    assert_eq!(actual.color_space(), expected.color_space());
    assert_eq!(actual.as_raw(), expected.as_raw());
}

#[test]
fn borrowed_jpeg_aspect_matches_stock_header_orientation_and_limits() {
    let stock = |bytes: &[u8]| -> Option<f32> {
        let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Jpeg);
        reader.limits(limits());
        let mut decoder = reader.into_decoder().ok()?;
        let (width, height) = decoder.dimensions();
        if width == 0 || height == 0 {
            return None;
        }
        let (width, height) = oriented_size(width, height, decoder.orientation().ok()?);
        Some(width as f32 / height as f32)
    };
    let mut original = Vec::new();
    let rgb = image::RgbImage::from_fn(801, 601, |x, y| {
        image::Rgb([(x * 13) as u8, (y * 29) as u8, ((x + y) * 11) as u8])
    });
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut original, 82)
        .encode(rgb.as_raw(), 801, 601, image::ExtendedColorType::Rgb8)
        .unwrap();

    // JPEG trailing data is not part of its header. Pad the fixtures so this
    // test exercises the large-input path, even for a short/corrupt header.
    let check = |mut bytes: Vec<u8>| {
        bytes.resize(bytes.len().max(256 * 1024), 0);
        assert_eq!(aspect(&bytes), stock(&bytes));
        assert_eq!(jpeg_aspect(&bytes), stock(&bytes));
    };
    assert_eq!(jpeg_aspect(&original), stock(&original));
    check(original.clone());
    for orientation in 0..=9u8 {
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        exif[24] = orientation;
        let mut tagged = original[..2].to_vec();
        tagged.extend_from_slice(&[0xff, 0xe1]);
        tagged.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        tagged.extend_from_slice(&exif);
        tagged.extend_from_slice(&original[2..]);
        check(tagged);
    }
    for end in [2, 3, 8, 32, 128, original.len() / 2] {
        check(original[..end].to_vec());
    }
    let sof = original.windows(2).position(|marker| marker == [0xff, 0xc0]).unwrap();
    for width in [0, 32_768u16, 32_769, u16::MAX] {
        let mut changed = original.clone();
        changed[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());
        check(changed);
    }
}

#[test]
fn identity_static_webp_reuses_rgb_allocation_without_changing_display_samples() {
    use image::ImageEncoder;

    let (width, height) = (3072, 2048);
    let rgb = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
    });
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
        .unwrap();
    drop(rgb);
    let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes)).unwrap();
    assert!(!decoder.has_animation());
    assert_eq!(decoder.color_type(), image::ColorType::Rgb8);
    assert!(reuse_rgb_dimensions(width, height, 4096));
    let expected = still_impl::<false>(decoder, 4096, ImageFormat::WebP).unwrap();
    let actual = large(bytes).unwrap();
    assert_eq!(actual.pixels, u64::from(width) * u64::from(height));
    assert_eq!(actual.image.as_bytes(0).unwrap(), expected[0].buffer().as_raw());
}

#[test]
fn reflected_identity_rgb_jpeg_viewer_matches_unfused_orientation() {
    let (w, h) = (2049, 1537);
    let source = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x * 13) as u8, (y * 29) as u8, ((x + y) * 11) as u8])
    });
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 82)
        .encode(source.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    drop(source);
    for (tag, orientation) in [
        (2, Orientation::FlipHorizontal),
        (3, Orientation::Rotate180),
        (4, Orientation::FlipVertical),
    ] {
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        exif[24] = tag;
        let mut tagged = encoded[..2].to_vec();
        tagged.extend_from_slice(&[0xff, 0xe1]);
        tagged.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        tagged.extend_from_slice(&exif);
        tagged.extend_from_slice(&encoded[2..]);
        let mut baseline = image::load_from_memory(&encoded).unwrap();
        baseline.apply_orientation(orientation);
        let expected = dynamic_bgra(baseline);
        let actual = large(tagged).unwrap();
        assert_eq!(actual.pixels, u64::from(w) * u64::from(h));
        let size = actual.image.size(0);
        assert_eq!((size.width.0 as u32, size.height.0 as u32), (w, h));
        assert_eq!(actual.image.as_bytes(0).unwrap(), expected.as_raw());
    }
}
