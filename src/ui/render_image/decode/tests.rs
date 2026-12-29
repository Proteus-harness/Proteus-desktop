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
