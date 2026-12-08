use super::{grid_data_image, inspect_image_source};
use remacs_runtime::frontend::GridImageSource;
use std::sync::Arc;

#[test]
fn portable_bitmap_data_is_decoded_by_the_gui_image_path() {
    let bytes: Arc<[u8]> = Arc::from(&b"P1\n2 2\n0 1\n1 0\n"[..]);
    assert!(grid_data_image("pbm".to_owned(), bytes, None, None).is_some());
}

#[test]
fn svg_file_renders_relative_png_inside_its_directory() {
    let root = std::env::temp_dir().join(format!(
        "remacs-svg-relative-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
    ));
    let images = root.join("images");
    std::fs::create_dir_all(&images).unwrap();
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x03\x00\x00\x00\x02\x08\x06\x00\x00\x00\x9d\x74\x66\x1a\x00\x00\x00\x11IDAT\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x86\x19\x90\x39\x00\x9b\x7e\x0b\xf5\x72\xb0\xb9\x3c\x00\x00\x00\x00IEND\xae\x42\x60\x82";
    std::fs::write(root.join("outside.png"), png).unwrap();
    std::fs::write(images.join("inside.png"), png).unwrap();
    std::fs::write(images.join("画像 空白.png"), png).unwrap();

    let app = gpui::TestAppContext::single();
    let local_uri = format!("file://{}/inside.png", images.display());
    let outside_uri = format!("file://{}/outside.png", root.display());
    let masks = app.update(|cx| {
        ["inside.png", "%E7%94%BB%E5%83%8F%20%E7%A9%BA%E7%99%BD.png",
         "../outside.png", "%2e%2e%2foutside.png", &local_uri, &outside_uri,
         "file://remote.example/inside.png"].map(|reference| {
            let path = images.join("fixture.svg");
            std::fs::write(
                &path,
                format!(r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="3" height="2"><image width="3" height="2" xlink:href="{reference}"/></svg>"#),
            )
            .unwrap();
            let source = GridImageSource::FileWithSvgOptions {
                path: path.to_string_lossy().into_owned(),
                base_uri: None,
                css: None,
            };
            inspect_image_source(&source, None, None, cx).unwrap().has_mask
        })
    });
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(masks, [false, false, true, true, false, true, true]);
}

#[test]
fn invalid_image_data_has_no_decoded_metadata() {
    let source = GridImageSource::Data {
        format: "png".to_owned(),
        bytes: Arc::from(&b"not an image"[..]),
    };
    let app = gpui::TestAppContext::single();
    assert!(app.update(|cx| inspect_image_source(&source, None, None, cx)).is_none());
}

#[test]
fn svg_with_zero_logical_pixels_has_no_decoded_metadata() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        for (width, height) in [(0.8, 3.0), (4.0, 0.8), (0.99, 0.99)] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"/>"#
            );
            let source = GridImageSource::Data {
                format: "svg".to_owned(),
                bytes: Arc::from(svg.into_bytes()),
            };
            assert!(inspect_image_source(&source, None, None, cx).is_none());
        }
    });
}

#[test]
fn image_metadata_honors_bitmap_size_limits() {
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let fixtures: [(&str, &[u8], (u64, u64), (usize, usize)); 2] = [
            ("pbm", b"P1\n2 2\n0 1\n1 0\n", (2, 2), (2, 2)),
            (
                "svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="16"/>"#,
                (48, 32),
                (24, 16),
            ),
        ];
        for (format, bytes, (width, height), logical_size) in fixtures {
            let source = GridImageSource::Data {
                format: format.to_owned(),
                bytes: Arc::from(bytes),
            };
            // Still images use the first bitmap even if an index is supplied.
            let metadata =
                inspect_image_source(&source, Some(99), Some((width, height)), cx).unwrap();
            assert_eq!((metadata.width, metadata.height), logical_size);
            assert!(inspect_image_source(&source, None, Some((width - 1, height)), cx).is_none());
            assert!(inspect_image_source(&source, None, Some((width, height - 1)), cx).is_none());
        }
    });
}

#[test]
fn svg_redisplay_checks_the_current_limit_even_after_caching() {
    use gpui::{Context, Image, ImageFormat, ImageSizeLimit, InteractiveElement, Render, Window, img};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SvgView {
        image: Arc<Image>,
        limit: u64,
        loaded: Arc<AtomicBool>,
    }

    impl Render for SvgView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let loaded = Arc::clone(&self.loaded);
            img(Arc::clone(&self.image))
                .max_image_size(ImageSizeLimit::Pixels(self.limit))
                .on_render_image_loaded(move |_| loaded.store(true, Ordering::Relaxed))
                .id("svg-size-limit")
        }
    }

    let mut app = gpui::TestAppContext::single();
    let loaded = Arc::new(AtomicBool::new(false));
    let window = app.add_window(|_, _| SvgView {
        image: Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="16"/>"#.to_vec(),
        )),
        limit: 47,
        loaded: Arc::clone(&loaded),
    });

    let any_window: gpui::AnyWindowHandle = window.into();
    for (limit, expected) in [(47, false), (48, true), (47, false), (48, true)] {
        loaded.store(false, Ordering::Relaxed);
        window
            .update(&mut app, |view, _, cx| {
                view.limit = limit;
                cx.notify();
            })
            .unwrap();
        // Resolve the header and decoded-image assets on separate draw passes.
        for _ in 0..3 {
            any_window
                .update(&mut app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
            app.run_until_parked();
        }
        assert_eq!(loaded.load(Ordering::Relaxed), expected, "limit {limit}");
    }
}


#[test]
fn animated_webp_metadata_reports_frame_count_and_delay() {
    // A 3x2 lossless WebP with frame durations of 120 ms and 250 ms.
    let bytes: &[u8] = b"\
        \x52\x49\x46\x46\x84\x00\x00\x00\x57\x45\x42\x50\x56\x50\x38\x58\
        \x0a\x00\x00\x00\x02\x00\x00\x00\x02\x00\x00\x01\x00\x00\x41\x4e\
        \x49\x4d\x06\x00\x00\x00\xff\xff\xff\xff\x00\x00\x41\x4e\x4d\x46\
        \x28\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x00\x01\x00\x00\
        \x78\x00\x00\x02\x56\x50\x38\x4c\x0f\x00\x00\x00\x2f\x02\x40\x00\
        \x00\x07\x10\xfd\x8f\xfe\x07\x22\xa2\xff\x01\x00\x41\x4e\x4d\x46\
        \x28\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x00\x01\x00\x00\
        \xfa\x00\x00\x00\x56\x50\x38\x4c\x0f\x00\x00\x00\x2f\x02\x40\x00\
        \x00\x07\x10\xd1\xff\xfe\x07\x22\xa2\xff\x01\x00\
        ";
    let source = GridImageSource::Data {
        format: "webp".to_owned(),
        bytes: Arc::from(bytes),
    };
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        for (index, delay) in [(0, 0.12), (1, 0.25), (2, 0.25)] {
            let info = inspect_image_source(&source, Some(index), None, cx).unwrap();
            assert_eq!((info.width, info.height), (3, 2));
            assert_eq!(info.frame_count, 2);
            assert_eq!(info.frame_delay, Some(delay));
        }
    });
}

#[test]
fn embedded_svg_bitmap_uses_straight_alpha_bgra() {
    let image = gpui::Image::from_bytes(
        gpui::ImageFormat::Svg,
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="1"><rect width="1" height="1" fill="#ff0000" opacity="0.5"/><rect x="1" width="1" height="1" fill="#0000ff"/></svg>"##.to_vec(),
    );
    let app = gpui::TestAppContext::single();
    app.update(|cx| {
        let rendered = image.to_image_data(cx.svg_renderer()).unwrap();
        let pixels = rendered.as_bytes(0).unwrap();
        let [blue, green, red, alpha] = pixels[..4].try_into().unwrap();
        assert_eq!((blue, green, alpha), (0, 0, 128));
        assert!(red >= 254); // Allow one byte of rounding error in unpremultiplication.
        assert_eq!(&pixels[8..12], &[255, 0, 0, 255]);
    });
}


#[test]
fn gif_frame_selection_rejects_indices_beyond_the_native_boundary() {
    use gpui::{Image, ImageFrameIndex, ImageFormat, ImageSource, IntoElement, StyledImage};
    use gpui::{div, img, point, px, size};
    use std::{cell::Cell, rc::Rc};

    // Two frames with different delays, to distinguish first and last.
    let bytes: &[u8] = b"\
        \x47\x49\x46\x38\x39\x61\x06\x00\x04\x00\xf0\x00\x00\xff\x00\x00\
        \x00\x00\xff\x21\xff\x0b\x4e\x45\x54\x53\x43\x41\x50\x45\x32\x2e\
        \x30\x03\x01\x00\x00\x00\x21\xf9\x04\x00\x0c\x00\x00\x00\x2c\x00\
        \x00\x00\x00\x06\x00\x04\x00\x00\x02\x05\x84\x0f\x81\xcb\x50\x00\
        \x21\xf9\x04\x01\x19\x00\x00\x00\x2c\x00\x00\x00\x00\x06\x00\x04\
        \x00\x80\x00\x00\x00\x00\x00\xff\x02\x05\x84\x0f\x81\xcb\x50\x00\
        \x3b\
        ";
    let source = GridImageSource::Data {
        format: "gif".to_owned(),
        bytes: Arc::from(bytes),
    };
    let mut app = gpui::TestAppContext::single();
    let decoded = app.update(|cx| {
        let first = inspect_image_source(&source, Some(0), None, cx).unwrap();
        assert_eq!(first.frame_count, 2);
        assert_eq!(
            inspect_image_source(&source, Some(2), None, cx).map(|info| info.frame_delay),
            cfg!(target_os = "macos").then_some(first.frame_delay),
        );
        Image::from_bytes(ImageFormat::Gif, bytes.to_vec())
            .to_image_data(cx.svg_renderer())
            .unwrap()
    });
    let window = app.add_empty_window();
    for (index, uses_fallback) in [(1, false), (2, !cfg!(target_os = "macos")), (3, true)] {
        let fallback = Rc::new(Cell::new(false));
        let observed = Rc::clone(&fallback);
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            img(ImageSource::Render(Arc::clone(&decoded)))
                .select_frame(ImageFrameIndex::Gif(index))
                .with_fallback(move || {
                    observed.set(true);
                    div().into_any_element()
                })
        });
        assert_eq!(fallback.get(), uses_fallback, "index {index}");
    }
}
