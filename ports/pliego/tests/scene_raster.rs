/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::io::Cursor;

use pliego::raster::{
    RasterError, RasterFontResource, RasterFontVariation, render_first_page_png,
    render_first_page_png_with_images, render_pages_png_with_images,
};
use pliego::{
    Color, DocumentScene, FillRule, Glyph, IMAGE_LIMITS, ImageLimit, Operation, OperationMeta,
    Page, Rect, Size,
};
use vello_cpu::Pixmap;

const DEJAVU_SANS: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../components/fonts/tests/support/dejavu-fonts-ttf-2.37/ttf/DejaVuSans.ttf"
));
const FONT_ID: &str = "sha256:dejavu-sans-fixture";
const BOLD_FONT_ID: &str = "sha256:dejavu-sans-synthetic-bold-fixture";

fn text_scene() -> DocumentScene {
    DocumentScene::new(Page {
        size: Size {
            width: 64.0,
            height: 64.0,
        },
        operations: vec![
            Operation::Text {
                text: "notdef".into(),
                font: FONT_ID.into(),
                font_size: 32.0,
                color: Color::default(),
                glyphs: vec![Glyph {
                    id: 0,
                    x: 8.0,
                    y: 40.0,
                    advance: 20.0,
                    text_range: Some(pliego::Utf8Range { start: 0, end: 6 }),
                }],
                meta: OperationMeta::default(),
            },
            Operation::Link {
                bounds: Rect {
                    x: 8.0,
                    y: 8.0,
                    width: 32.0,
                    height: 32.0,
                },
                target: "https://example.com".into(),
                meta: OperationMeta::default(),
            },
        ],
    })
}

fn fixture_font(font: &str) -> Option<RasterFontResource<'static>> {
    (font == FONT_ID).then_some(RasterFontResource {
        bytes: DEJAVU_SANS,
        face_index: 0,
        variations: &[],
        synthetic_bold: false,
    })
}

fn image_scene() -> DocumentScene {
    DocumentScene::new(Page {
        size: Size {
            width: 8.0,
            height: 8.0,
        },
        operations: vec![Operation::Image {
            bounds: Rect {
                x: 3.0,
                y: 4.0,
                width: 2.0,
                height: 1.0,
            },
            resource: "sha256:image-fixture".into(),
            meta: OperationMeta::default(),
        }],
    })
}

fn image_png() -> Vec<u8> {
    let mut pixmap = Pixmap::new(2, 1);
    pixmap
        .data_as_u8_slice_mut()
        .copy_from_slice(&[255, 0, 0, 255, 0, 0, 255, 255]);
    pixmap.into_png().unwrap()
}

fn png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
    let mut png = image_png();
    png[16..20].copy_from_slice(&width.to_be_bytes());
    png[20..24].copy_from_slice(&height.to_be_bytes());
    png
}

fn png_ihdr_dimensions(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[12..16], b"IHDR");
    (
        u32::from_be_bytes(png[16..20].try_into().unwrap()),
        u32::from_be_bytes(png[20..24].try_into().unwrap()),
    )
}

fn render_image(image: &[u8]) -> Result<Vec<u8>, RasterError> {
    render_first_page_png_with_images(
        &image_scene(),
        |_| None,
        |resource| (resource == "sha256:image-fixture").then_some(image),
    )
}

#[test]
fn rasterizes_positioned_glyphs_without_dom_layout_or_shaping() {
    let scene = text_scene();
    let first = render_first_page_png(&scene, fixture_font).unwrap();
    let second = render_first_page_png(&scene, fixture_font).unwrap();

    assert_eq!(first, second);
    let pixmap = Pixmap::from_png(Cursor::new(first)).unwrap();
    assert_eq!((pixmap.width(), pixmap.height()), (64, 64));
    assert_eq!(&pixmap.data_as_u8_slice()[..4], [255, 255, 255, 255]);
    assert!(
        pixmap
            .data_as_u8_slice()
            .chunks_exact(4)
            .any(|pixel| pixel[3] == 255 && pixel[..3] != [255, 255, 255]),
        "the positioned glyph should paint opaque black over the white page"
    );
}

#[test]
fn synthetic_bold_increases_positioned_glyph_ink() {
    let mut scene = text_scene();
    let Operation::Text { text, glyphs, .. } = &mut scene.pages[0].operations[0] else {
        unreachable!();
    };
    *text = "H".into();
    glyphs[0].id = 43;
    glyphs[0].text_range = Some(pliego::Utf8Range { start: 0, end: 1 });
    let render = |synthetic_bold| {
        render_first_page_png(&scene, |font| {
            (font == FONT_ID).then_some(RasterFontResource {
                bytes: DEJAVU_SANS,
                face_index: 0,
                variations: &[],
                synthetic_bold,
            })
        })
        .unwrap()
    };
    let ink = |png| {
        Pixmap::from_png(Cursor::new(png))
            .unwrap()
            .data_as_u8_slice()
            .chunks_exact(4)
            .map(|pixel| u64::from(255 - pixel[0]))
            .sum::<u64>()
    };

    let regular = ink(render(false));
    let bold = ink(render(true));
    assert!(
        bold > regular + regular / 20,
        "{regular} regular ink, {bold} bold ink"
    );
}

#[test]
fn translucent_synthetic_bold_applies_opacity_once_to_fill_and_stroke() {
    let render = |alpha: f64| {
        let mut scene = text_scene();
        let Operation::Text {
            text,
            font,
            color,
            glyphs,
            ..
        } = &mut scene.pages[0].operations[0]
        else {
            unreachable!();
        };
        *text = "H".into();
        *font = BOLD_FONT_ID.into();
        color.a = alpha;
        glyphs[0].id = 43;
        glyphs[0].text_range = Some(pliego::Utf8Range { start: 0, end: 1 });
        render_first_page_png(&scene, |font| {
            (font == BOLD_FONT_ID).then_some(RasterFontResource {
                bytes: DEJAVU_SANS,
                face_index: 0,
                variations: &[],
                synthetic_bold: true,
            })
        })
        .unwrap()
    };
    let opaque = Pixmap::from_png(Cursor::new(render(1.0))).unwrap();
    let translucent = Pixmap::from_png(Cursor::new(render(0.5))).unwrap();
    let mut tested_channels = 0;
    for (opaque_pixel, translucent_pixel) in opaque
        .data_as_u8_slice()
        .chunks_exact(4)
        .zip(translucent.data_as_u8_slice().chunks_exact(4))
    {
        assert_eq!(translucent_pixel[3], 255);
        for channel in 0..3 {
            if opaque_pixel[channel] < 250 {
                tested_channels += 1;
                let expected = (f64::from(opaque_pixel[channel]) + 255.0) / 2.0;
                assert!(
                    (f64::from(translucent_pixel[channel]) - expected).abs() <= 1.0,
                    "opaque={}, translucent={}, expected={expected}",
                    opaque_pixel[channel],
                    translucent_pixel[channel]
                );
            }
        }
    }
    assert!(tested_channels > 100, "glyph rendered too little ink");
}

#[test]
fn rasterizes_text_with_its_resolved_scene_color() {
    let mut scene = text_scene();
    let Operation::Text { color, .. } = &mut scene.pages[0].operations[0] else {
        unreachable!();
    };
    *color = Color {
        r: 0.9,
        g: 0.05,
        b: 0.1,
        a: 1.0,
    };

    let png = render_first_page_png(&scene, fixture_font).unwrap();
    let pixmap = Pixmap::from_png(Cursor::new(png)).unwrap();
    assert!(
        pixmap
            .data_as_u8_slice()
            .chunks_exact(4)
            .any(|pixel| { pixel[3] == 255 && pixel[0] > 160 && pixel[1] < 100 && pixel[2] < 120 }),
        "the positioned glyph should retain its red scene paint"
    );
}

#[test]
fn rasterizes_exact_png_resource_at_scene_bounds() {
    let scene = image_scene();
    let source = image_png();
    let render = || {
        render_first_page_png_with_images(
            &scene,
            |_| None,
            |resource| (resource == "sha256:image-fixture").then_some(source.as_slice()),
        )
        .unwrap()
    };
    let first = render();
    let second = render();

    assert_eq!(first, second);
    let pixmap = Pixmap::from_png(Cursor::new(first)).unwrap();
    let data = pixmap.data_as_u8_slice();
    let pixel = |x: usize, y: usize| {
        let start = (y * usize::from(pixmap.width()) + x) * 4;
        &data[start..start + 4]
    };
    assert_eq!(pixel(3, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(4, 4), [0, 0, 255, 255]);
    assert_eq!(pixel(2, 4), [255, 255, 255, 255]);
}

// Encode straight RGBA bytes directly: a Pixmap round trip would erase hidden
// RGB at alpha zero before the decoder under test ever sees the resource.
fn rgba8_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    use std::io::Write;
    assert_eq!(rgba.len(), width as usize * height as usize * 4);
    let mut result = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], body: &[u8]| {
        result.extend_from_slice(&(body.len() as u32).to_be_bytes());
        result.extend_from_slice(kind);
        result.extend_from_slice(body);
        let mut crc = !0_u32;
        for byte in kind.iter().chain(body) {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (0_u32.wrapping_sub(crc & 1)));
            }
        }
        result.extend_from_slice(&(!crc).to_be_bytes());
    };
    let mut header = width.to_be_bytes().to_vec();
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &header);
    let mut compressed =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    for row in rgba.chunks_exact(width as usize * 4) {
        compressed.write_all(&[0]).unwrap();
        compressed.write_all(row).unwrap();
    }
    chunk(b"IDAT", &compressed.finish().unwrap());
    chunk(b"IEND", &[]);
    result
}

const MIXED_RGBA8: [u8; 24] = [
    255, 0, 0, 255, 0, 255, 0, 128, 255, 0, 255, 0, 0, 0, 255, 64, 249, 137, 31, 192, 19, 41, 233,
    255,
];

fn image_test_background(size: &Size, rgb: [u8; 3]) -> Operation {
    Operation::Path {
        bounds: Rect {
            x: 0.0,
            y: 0.0,
            width: size.width,
            height: size.height,
        },
        data: format!(
            "M 0 0 L {} 0 L {} {} L 0 {} Z",
            size.width, size.width, size.height, size.height
        ),
        fill: Some(Color {
            r: f64::from(rgb[0]) / 255.0,
            g: f64::from(rgb[1]) / 255.0,
            b: f64::from(rgb[2]) / 255.0,
            a: 1.0,
        }),
        fill_rule: FillRule::NonZero,
        stroke: None,
        meta: OperationMeta::default(),
    }
}

fn assert_mixed_rgba8_pixels(size: Size, bounds: Rect, background: [u8; 3]) {
    let source = rgba8_png(3, 2, &MIXED_RGBA8);
    let scene = DocumentScene::new(Page {
        operations: vec![
            image_test_background(&size, background),
            Operation::Image {
                bounds: bounds.clone(),
                resource: "mixed-rgba8".into(),
                meta: OperationMeta::default(),
            },
        ],
        size: size.clone(),
    });
    let png = render_first_page_png_with_images(&scene, |_| None, |_| Some(&source)).unwrap();
    let image = Pixmap::from_png(Cursor::new(png)).unwrap();
    let overlap =
        |low: f64, high: f64, pixel: f64| (high.min(pixel + 1.0) - low.max(pixel)).max(0.0);
    for y in 0..image.height() {
        for x in 0..image.width() {
            let px = f64::from(x);
            let py = f64::from(y);
            let paper = overlap(0.0, size.width, px) * overlap(0.0, size.height, py);
            let coverage = overlap(
                bounds.x.max(0.0),
                (bounds.x + bounds.width).min(size.width),
                px,
            ) * overlap(
                bounds.y.max(0.0),
                (bounds.y + bounds.height).min(size.height),
                py,
            );
            // Sampling uses the ORIGINAL destination transform even when clipped.
            let sx = (((px + 0.5 - bounds.x) * 3.0 / bounds.width).floor() as i32).clamp(0, 2);
            let sy = (((py + 0.5 - bounds.y) * 2.0 / bounds.height).floor() as i32).clamp(0, 1);
            let sample = &MIXED_RGBA8[(sy * 3 + sx) as usize * 4..][..4];
            let alpha = f64::from(sample[3]) / 255.0;
            let actual = &image.data_as_u8_slice()
                [(usize::from(y) * usize::from(image.width()) + usize::from(x)) * 4..][..4];
            for channel in 0..3 {
                let base = 255.0 * (1.0 - paper) + f64::from(background[channel]) * paper;
                // Decoder retains RGBA8 premultiplication at byte precision; the
                // geometric coverage/compositing model itself is independent.
                let premultiplied =
                    (u16::from(sample[channel]) * u16::from(sample[3]) / 255) as f64;
                let expected = premultiplied * coverage + base * (1.0 - alpha * coverage);
                assert!(
                    (f64::from(actual[channel]) - expected).abs() <= 1.0,
                    "pixel ({x},{y}) channel {channel}: {} != {expected}; sample {sx},{sy}",
                    actual[channel]
                );
            }
            assert_eq!(actual[3], 255);
        }
    }
}

#[test]
fn png_rgba8_preserves_alpha_orientation_and_integer_scales() {
    for background in [[255, 255, 255], [31, 41, 55]] {
        for (width, height) in [(3.0, 2.0), (6.0, 4.0), (6.0, 6.0)] {
            assert_mixed_rgba8_pixels(
                Size {
                    width: 10.0,
                    height: 10.0,
                },
                Rect {
                    x: 1.0,
                    y: 1.0,
                    width,
                    height,
                },
                background,
            );
        }
    }
}

#[test]
fn png_rgba8_fractional_placement_and_page_clip_preserve_original_transform() {
    assert_mixed_rgba8_pixels(
        Size {
            width: 3.5,
            height: 3.5,
        },
        Rect {
            x: 0.25,
            y: 0.25,
            width: 6.0,
            height: 4.0,
        },
        [255, 255, 255],
    );
    assert_mixed_rgba8_pixels(
        Size {
            width: 7.5,
            height: 5.25,
        },
        Rect {
            x: 1.25,
            y: 0.5,
            width: 6.0,
            height: 6.0,
        },
        [255, 255, 255],
    );
}

#[test]
fn png_rgba8_paint_order_keeps_hidden_transparent_rgb_invisible() {
    let source = rgba8_png(3, 2, &MIXED_RGBA8);
    let size = Size {
        width: 3.0,
        height: 2.0,
    };
    let image = Operation::Image {
        bounds: Rect {
            x: 0.0,
            y: 0.0,
            width: 3.0,
            height: 2.0,
        },
        resource: "mixed-rgba8".into(),
        meta: OperationMeta::default(),
    };
    let background = image_test_background(&size, [31, 41, 55]);
    let render = |operations| {
        let scene = DocumentScene::new(Page {
            size: size.clone(),
            operations,
        });
        Pixmap::from_png(Cursor::new(
            render_first_page_png_with_images(&scene, |_| None, |_| Some(&source)).unwrap(),
        ))
        .unwrap()
    };
    let hidden = render(vec![image.clone(), background.clone()]);
    for rgba in hidden.data_as_u8_slice().chunks_exact(4) {
        assert_eq!(rgba, [31, 41, 55, 255]);
    }
    let visible = render(vec![background, image]);
    assert_eq!(&visible.data_as_u8_slice()[..4], [255, 0, 0, 255]);
    assert_eq!(&visible.data_as_u8_slice()[8..12], [31, 41, 55, 255]);
    assert_ne!(visible.data_as_u8_slice(), hidden.data_as_u8_slice());
}

#[test]
fn rasterizes_all_pages_without_dom_or_layout_and_shares_resource_caches() {
    let first_image = Operation::Image {
        bounds: Rect {
            x: 1.0,
            y: 1.0,
            width: 2.0,
            height: 1.0,
        },
        resource: "sha256:image-fixture".into(),
        meta: OperationMeta::default(),
    };
    let second_image = Operation::Image {
        bounds: Rect {
            x: 20.0,
            y: 44.0,
            width: 2.0,
            height: 1.0,
        },
        resource: "sha256:image-fixture".into(),
        meta: OperationMeta::default(),
    };
    let mut scene = text_scene();
    scene.pages[0].operations.push(first_image);
    scene.pages.push(Page {
        size: Size {
            width: 32.0,
            height: 48.0,
        },
        operations: vec![
            Operation::Text {
                text: "second".into(),
                font: FONT_ID.into(),
                font_size: 16.0,
                color: Color::default(),
                glyphs: vec![Glyph {
                    id: 0,
                    x: 4.0,
                    y: 20.0,
                    advance: 10.0,
                    text_range: Some(pliego::Utf8Range { start: 0, end: 6 }),
                }],
                meta: OperationMeta::default(),
            },
            second_image,
        ],
    });

    let source = image_png();
    let mut font_resolves = 0;
    let mut image_resolves = 0;
    let pages = render_pages_png_with_images(
        &scene,
        |font| {
            font_resolves += 1;
            fixture_font(font)
        },
        |resource| {
            image_resolves += 1;
            (resource == "sha256:image-fixture").then_some(source.as_slice())
        },
    )
    .unwrap();

    assert_eq!(pages.len(), 2);
    assert_eq!(png_ihdr_dimensions(&pages[0]), (64, 64));
    assert_eq!(png_ihdr_dimensions(&pages[1]), (32, 48));
    assert_ne!(pages[0], pages[1], "page-local content must not be reused");
    assert_eq!(font_resolves, 1);
    assert_eq!(image_resolves, 1);

    let first = Pixmap::from_png(Cursor::new(&pages[0])).unwrap();
    let second = Pixmap::from_png(Cursor::new(&pages[1])).unwrap();
    let rgba = |pixmap: &Pixmap, x: usize, y: usize| {
        let start = (y * usize::from(pixmap.width()) + x) * 4;
        <[u8; 4]>::try_from(&pixmap.data_as_u8_slice()[start..start + 4]).unwrap()
    };
    assert_eq!(rgba(&first, 1, 1), [255, 0, 0, 255]);
    assert_eq!(rgba(&second, 20, 44), [255, 0, 0, 255]);

    let mut compatibility_scene = scene.clone();
    let Operation::Image { resource, .. } = &mut compatibility_scene.pages[1].operations[1] else {
        panic!("second page must end with its image fixture")
    };
    *resource = "sha256:second-page-must-not-resolve".into();
    let compatibility =
        render_first_page_png_with_images(&compatibility_scene, fixture_font, |resource| {
            (resource == "sha256:image-fixture").then_some(source.as_slice())
        })
        .unwrap();
    assert_eq!(compatibility, pages[0]);
}

#[test]
fn bounds_image_decoding_and_recovers_after_each_typed_rejection() {
    let healthy = image_png();
    let encoded = vec![0; usize::try_from(IMAGE_LIMITS.encoded_bytes + 1).unwrap()];
    assert_eq!(
        render_image(&encoded),
        Err(RasterError::ImageLimitExceeded {
            resource: "sha256:image-fixture".into(),
            limit: ImageLimit::EncodedBytes,
            configured: IMAGE_LIMITS.encoded_bytes,
            observed: IMAGE_LIMITS.encoded_bytes + 1,
        })
    );
    assert!(render_image(&healthy).is_ok());
    drop(encoded);

    let dimension = png_with_dimensions(IMAGE_LIMITS.declared_dimension as u32 + 1, 1);
    assert_eq!(
        render_image(&dimension),
        Err(RasterError::ImageLimitExceeded {
            resource: "sha256:image-fixture".into(),
            limit: ImageLimit::DeclaredWidth,
            configured: IMAGE_LIMITS.declared_dimension,
            observed: IMAGE_LIMITS.declared_dimension + 1,
        })
    );
    assert!(render_image(&healthy).is_ok());

    let height = png_with_dimensions(1, IMAGE_LIMITS.declared_dimension as u32 + 1);
    assert_eq!(
        render_image(&height),
        Err(RasterError::ImageLimitExceeded {
            resource: "sha256:image-fixture".into(),
            limit: ImageLimit::DeclaredHeight,
            configured: IMAGE_LIMITS.declared_dimension,
            observed: IMAGE_LIMITS.declared_dimension + 1,
        })
    );
    assert!(render_image(&healthy).is_ok());

    let pixels = png_with_dimensions(7_122, 14_041);
    assert_eq!(
        render_image(&pixels),
        Err(RasterError::ImageLimitExceeded {
            resource: "sha256:image-fixture".into(),
            limit: ImageLimit::DecodedPixels,
            configured: IMAGE_LIMITS.decoded_pixels,
            observed: 100_000_002,
        })
    );
    assert!(render_image(&healthy).is_ok());

    let decompressed = png_with_dimensions(8_321, 8_065);
    assert_eq!(
        render_image(&decompressed),
        Err(RasterError::ImageLimitExceeded {
            resource: "sha256:image-fixture".into(),
            limit: ImageLimit::DecompressedBytes,
            configured: IMAGE_LIMITS.decompressed_bytes,
            observed: IMAGE_LIMITS.decompressed_bytes + 4,
        })
    );
    assert!(render_image(&healthy).is_ok());
}

#[test]
fn rejects_missing_and_non_png_image_resources() {
    let scene = image_scene();
    assert_eq!(
        render_first_page_png_with_images(&scene, |_| None, |_| None),
        Err(RasterError::MissingImage("sha256:image-fixture".into()))
    );
    assert_eq!(
        render_first_page_png_with_images(&scene, |_| None, |_| Some(b"not a PNG")),
        Err(RasterError::InvalidImage {
            index: 0,
            resource: "sha256:image-fixture".into(),
            message: "CPU preview supports PNG and JPEG resources only".into(),
        })
    );
    assert!(render_image(&image_png()).is_ok());
}

#[test]
fn rejects_operations_and_font_instances_without_a_truthful_mapping() {
    let mut path_scene = text_scene();
    path_scene.pages[0].operations.insert(
        0,
        Operation::Path {
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            data: "not an SVG path".into(),
            fill: Some(Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            }),
            fill_rule: FillRule::NonZero,
            stroke: None,
            meta: OperationMeta::default(),
        },
    );
    assert!(matches!(
        render_first_page_png(&path_scene, fixture_font),
        Err(RasterError::InvalidPath { index: 0, .. })
    ));

    let mut image_scene = text_scene();
    image_scene.pages[0].operations.insert(
        0,
        Operation::Image {
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            resource: "sha256:image-fixture".into(),
            meta: OperationMeta::default(),
        },
    );
    assert_eq!(
        render_first_page_png(&image_scene, fixture_font),
        Err(RasterError::UnsupportedOperation {
            index: 0,
            kind: "image",
        })
    );

    let variations = [RasterFontVariation {
        tag: u32::from_be_bytes(*b"wght"),
        value: 700.0,
    }];
    assert_eq!(
        render_first_page_png(&text_scene(), |font| {
            (font == FONT_ID).then_some(RasterFontResource {
                bytes: DEJAVU_SANS,
                face_index: 0,
                variations: &variations,
                synthetic_bold: false,
            })
        }),
        Err(RasterError::UnsupportedFontVariations(FONT_ID.into()))
    );
}

// The WPT fixture is sRGB with red/green colorants exchanged. Expected
// channel exchanges below are independent of the CMS implementation under test.
const SWAPPED_ICC: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/wpt/tests/css/css-color/support/swapped.icc"
));

fn png_with_icc(pixels: &[u8], profile: &[u8]) -> Vec<u8> {
    attach_icc(rgba8_png(pixels.len() as u32 / 4, 1, pixels), profile)
}

fn attach_icc(mut png: Vec<u8>, profile: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(profile).unwrap();
    let mut body = b"profile\0\0".to_vec();
    body.extend(z.finish().unwrap());
    let mut chunk = (body.len() as u32).to_be_bytes().to_vec();
    chunk.extend(b"iCCP");
    chunk.extend(&body);
    let mut crc = !0_u32;
    for byte in &chunk[4..] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0_u32.wrapping_sub(crc & 1)));
        }
    }
    chunk.extend((!crc).to_be_bytes());
    png.splice(33..33, chunk);
    png
}

fn icc_scene(width: usize) -> DocumentScene {
    DocumentScene::new(Page {
        size: Size {
            width: width as f64,
            height: 1.0,
        },
        operations: vec![Operation::Image {
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: width as f64,
                height: 1.0,
            },
            resource: "icc".into(),
            meta: OperationMeta::default(),
        }],
    })
}

#[test]
fn png_icc_swapped_colorants_convert_before_alpha_and_tag_output_srgb() {
    let pixels = [153, 0, 0, 255, 32, 128, 224, 128, 255, 0, 0, 0];
    let source = png_with_icc(&pixels, SWAPPED_ICC);
    let scene = icc_scene(3);
    let result = render_first_page_png_with_images(&scene, |_| None, |_| Some(&source)).unwrap();
    let decoder = png::Decoder::new(Cursor::new(&result));
    assert_eq!(
        decoder.read_info().unwrap().info().srgb,
        Some(png::SrgbRenderingIntent::RelativeColorimetric)
    );
    let raster = Pixmap::from_png(Cursor::new(result)).unwrap();
    let expected: [[u8; 4]; 3] = [[0, 153, 0, 255], [191, 143, 239, 255], [255, 255, 255, 255]];
    for (actual, expected) in raster.data_as_u8_slice().chunks_exact(4).zip(expected) {
        for (a, e) in actual.iter().zip(expected) {
            assert!(
                (i16::from(*a) - i16::from(e)).abs() <= 1,
                "{actual:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn png_icc_identity_preserves_unprofiled_pixels_and_shared_resource_cache() {
    let pixels = [153, 0, 0, 255, 32, 128, 224, 128, 255, 0, 0, 0];
    let plain = rgba8_png(3, 1, &pixels);
    let profile = moxcms::ColorProfile::new_srgb().encode().unwrap();
    let tagged = png_with_icc(&pixels, &profile);
    let mut scene = icc_scene(3);
    scene.pages.push(scene.pages[0].clone());
    let mut calls = 0;
    let managed = render_pages_png_with_images(
        &scene,
        |_| None,
        |_| {
            calls += 1;
            Some(&tagged)
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
    let plain = render_first_page_png_with_images(&scene, |_| None, |_| Some(&plain)).unwrap();
    assert_eq!(managed[0], managed[1]);
    assert_eq!(
        Pixmap::from_png(Cursor::new(&managed[0]))
            .unwrap()
            .data_as_u8_slice(),
        Pixmap::from_png(Cursor::new(plain))
            .unwrap()
            .data_as_u8_slice()
    );
}

#[test]
fn png_icc_invalid_truncated_over_budget_and_duplicate_profiles_fail_closed() {
    let pixels = [255, 0, 0, 255];
    let mut scene = icc_scene(1);
    scene.pages.push(scene.pages[0].clone());
    for profile in [b"not ICC".to_vec(), SWAPPED_ICC[..100].to_vec()] {
        let source = png_with_icc(&pixels, &profile);
        assert!(matches!(
            render_pages_png_with_images(&scene, |_| None, |_| Some(&source)),
            Err(RasterError::InvalidImage { .. })
        ));
    }
    // Padding is legal: prove this is a valid profile under a larger parser
    // budget, so malformed-profile rejection cannot accidentally satisfy this.
    let mut oversized = SWAPPED_ICC.to_vec();
    oversized.resize(4 * 1024 * 1024 + 4, 0);
    let profile_size = oversized.len() as u32;
    oversized[..4].copy_from_slice(&profile_size.to_be_bytes());
    assert!(
        moxcms::ColorProfile::new_from_slice_with_options(
            &oversized,
            moxcms::ParsingOptions {
                max_profile_size: 8 * 1024 * 1024,
                ..moxcms::ParsingOptions::default()
            }
        )
        .is_ok()
    );
    let oversized = png_with_icc(&pixels, &oversized);
    assert!(
        matches!(render_pages_png_with_images(&scene, |_| None, |_| Some(&oversized)),
        Err(RasterError::InvalidImage { message, .. })
            if message == "PNG ICC profile exceeds 4 MiB admission limit")
    );
    let mut duplicate = png_with_icc(&pixels, SWAPPED_ICC);
    let length = u32::from_be_bytes(duplicate[33..37].try_into().unwrap()) as usize + 12;
    let chunk = duplicate[33..33 + length].to_vec();
    duplicate.splice(33..33, chunk);
    assert!(matches!(
        render_pages_png_with_images(&scene, |_| None, |_| Some(&duplicate)),
        Err(RasterError::InvalidImage { .. })
    ));
    let mut truncated = png_with_icc(&pixels, SWAPPED_ICC);
    truncated.truncate(40);
    assert!(matches!(
        render_pages_png_with_images(&scene, |_| None, |_| Some(&truncated)),
        Err(RasterError::InvalidImage { .. })
    ));
    let healthy = rgba8_png(1, 1, &pixels);
    assert!(render_pages_png_with_images(&scene, |_| None, |_| Some(&healthy)).is_ok());
}

fn encoded_one_pixel_png(color: png::ColorType, depth: png::BitDepth, pixel: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(color);
    encoder.set_depth(depth);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(pixel).unwrap();
    writer.finish().unwrap();
    bytes
}

#[test]
fn png_icc_rgb8_converts_and_supplies_opaque_alpha() {
    let source = attach_icc(
        encoded_one_pixel_png(png::ColorType::Rgb, png::BitDepth::Eight, &[32, 128, 224]),
        SWAPPED_ICC,
    );
    let result =
        render_first_page_png_with_images(&icc_scene(1), |_| None, |_| Some(&source)).unwrap();
    let result = Pixmap::from_png(Cursor::new(result)).unwrap();
    for (actual, expected) in result.data_as_u8_slice().iter().zip([128_u8, 32, 224, 255]) {
        assert!((i16::from(*actual) - i16::from(expected)).abs() <= 1);
    }
    assert_eq!(result.data_as_u8_slice()[3], 255);
}

#[test]
fn png_icc_rejects_source_precision_and_color_types_without_supported_conversion() {
    for (color, depth, pixel) in [
        (
            png::ColorType::Rgb,
            png::BitDepth::Sixteen,
            vec![0, 32, 0, 128, 0, 224],
        ),
        (png::ColorType::Grayscale, png::BitDepth::Eight, vec![128]),
    ] {
        let source = attach_icc(encoded_one_pixel_png(color, depth, &pixel), SWAPPED_ICC);
        assert!(
            matches!(render_first_page_png_with_images(&icc_scene(1), |_| None,
            |_| Some(&source)), Err(RasterError::InvalidImage { message, .. })
            if message == "ICC PNG preview requires RGB/RGBA8 source pixels")
        );
    }
}

const JPEG_RGB: &[u8] = include_bytes!("fixtures/jpeg/rgb-444.jpg");
const JPEG_GRAY: &[u8] = include_bytes!("fixtures/jpeg/gray.jpg");
const JPEG_RGB_EXPECTED: [[u8; 3]; 4] =
    [[153, 0, 0], [32, 128, 224], [10, 200, 60], [240, 200, 20]];

fn jpeg_scene(width: f64, height: f64) -> DocumentScene {
    let mut scene = icc_scene(1);
    scene.pages[0].size = Size { width, height };
    let Operation::Image { bounds, .. } = &mut scene.pages[0].operations[0] else {
        unreachable!()
    };
    *bounds = Rect {
        x: 0.,
        y: 0.,
        width,
        height,
    };
    scene
}

fn jpeg_render(bytes: &[u8], width: f64, height: f64) -> Pixmap {
    Pixmap::from_png(Cursor::new(
        render_first_page_png_with_images(&jpeg_scene(width, height), |_| None, |_| Some(bytes))
            .unwrap(),
    ))
    .unwrap()
}

fn jpeg_segment(jpeg: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() + 2 <= u16::MAX as usize);
    let mut output = jpeg[..2].to_vec();
    output.extend([0xff, marker]);
    output.extend(((payload.len() + 2) as u16).to_be_bytes());
    output.extend(payload);
    output.extend(&jpeg[2..]);
    output
}

fn jpeg_icc(jpeg: &[u8], profile: &[u8]) -> Vec<u8> {
    let mut body = b"ICC_PROFILE\0\x01\x01".to_vec();
    body.extend(profile);
    jpeg_segment(jpeg, 0xe2, &body)
}

fn jpeg_exif(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend(orientation.to_le_bytes());
    exif.extend([0; 6]);
    jpeg_segment(jpeg, 0xe1, &exif)
}

fn assert_jpeg_quadrants(image: &Pixmap, colors: [[u8; 3]; 4], order: [usize; 4], tolerance: i16) {
    for (i, (x, y)) in [
        (image.width() / 4, image.height() / 4),
        (image.width() * 3 / 4, image.height() / 4),
        (image.width() / 4, image.height() * 3 / 4),
        (image.width() * 3 / 4, image.height() * 3 / 4),
    ]
    .into_iter()
    .enumerate()
    {
        let offset = (y as usize * image.width() as usize + x as usize) * 4;
        let actual = &image.data_as_u8_slice()[offset..offset + 4];
        for c in 0..3 {
            assert!(
                (i16::from(actual[c]) - i16::from(colors[order[i]][c])).abs() <= tolerance,
                "quadrant{i}: {actual:?} != {:?}",
                colors[order[i]]
            );
        }
        assert_eq!(actual[3], 255);
    }
}

#[test]
fn jpeg_baseline_progressive_subsampling_and_grayscale_are_real_opaque_images() {
    for bytes in [
        JPEG_RGB,
        include_bytes!("fixtures/jpeg/rgb-422.jpg"),
        include_bytes!("fixtures/jpeg/rgb-420.jpg"),
        include_bytes!("fixtures/jpeg/rgb-progressive.jpg"),
    ] {
        assert_jpeg_quadrants(
            &jpeg_render(bytes, 32., 16.),
            JPEG_RGB_EXPECTED,
            [0, 1, 2, 3],
            3,
        );
    }
    for bytes in [
        JPEG_GRAY,
        include_bytes!("fixtures/jpeg/gray-progressive.jpg"),
    ] {
        assert_jpeg_quadrants(
            &jpeg_render(bytes, 32., 16.),
            [[32; 3], [128; 3], [192; 3], [240; 3]],
            [0, 1, 2, 3],
            1,
        );
    }
}

#[test]
fn jpeg_exif_all_eight_asymmetric_mappings_and_invalid_fallback() {
    // Authored visual quadrant permutations, independent of the native mapper.
    let orders = [
        [0, 1, 2, 3],
        [1, 0, 3, 2],
        [3, 2, 1, 0],
        [2, 3, 0, 1],
        [0, 2, 1, 3],
        [2, 0, 3, 1],
        [3, 1, 2, 0],
        [1, 3, 0, 2],
    ];
    for (i, order) in orders.into_iter().enumerate() {
        let source = jpeg_exif(JPEG_RGB, i as u16 + 1);
        let swapped = i >= 4;
        let image = jpeg_render(
            &source,
            if swapped { 16. } else { 32. },
            if swapped { 32. } else { 16. },
        );
        assert_jpeg_quadrants(&image, JPEG_RGB_EXPECTED, order, 3);
    }
    for source in [
        jpeg_exif(JPEG_RGB, 9),
        jpeg_segment(JPEG_RGB, 0xe1, b"Exif\0\0broken"),
    ] {
        assert_eq!(
            jpeg_render(&source, 32., 16.).data_as_u8_slice(),
            jpeg_render(JPEG_RGB, 32., 16.).data_as_u8_slice()
        );
    }
}

#[test]
fn jpeg_icc_rgb_swap_identity_and_linear_grayscale_convert_to_srgb() {
    let swapped = jpeg_icc(JPEG_RGB, SWAPPED_ICC);
    let colors = JPEG_RGB_EXPECTED.map(|[r, g, b]| [g, r, b]);
    assert_jpeg_quadrants(&jpeg_render(&swapped, 32., 16.), colors, [0, 1, 2, 3], 3);
    let identity = jpeg_icc(
        JPEG_RGB,
        &moxcms::ColorProfile::new_srgb().encode().unwrap(),
    );
    assert_jpeg_quadrants(
        &jpeg_render(&identity, 32., 16.),
        JPEG_RGB_EXPECTED,
        [0, 1, 2, 3],
        3,
    );
    let gray = jpeg_icc(
        JPEG_GRAY,
        &moxcms::ColorProfile::new_gray_with_gamma(1.)
            .encode()
            .unwrap(),
    );
    // IEC sRGB transfer of known linear gray values, rounded to byte samples.
    let colors = [32., 128., 192., 240.].map(|v: f64| {
        let linear = v / 255.;
        let srgb = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1. / 2.4) - 0.055
        };
        [(srgb * 255.).round() as u8; 3]
    });
    assert_jpeg_quadrants(&jpeg_render(&gray, 32., 16.), colors, [0, 1, 2, 3], 2);
}

#[test]
fn jpeg_shared_cache_integer_scale_and_paint_order_preserve_scene() {
    let mut scene = jpeg_scene(68., 52.);
    let Operation::Image { bounds, .. } = &mut scene.pages[0].operations[0] else {
        unreachable!()
    };
    *bounds = Rect {
        x: 2.,
        y: 1.,
        width: 64.,
        height: 48.,
    };
    scene.pages[0].operations.push(Operation::Path {
        bounds: Rect {
            x: 3.,
            y: 2.,
            width: 2.,
            height: 2.,
        },
        data: "M3 2H5V4H3Z".into(),
        fill: Some(Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        }),
        fill_rule: FillRule::NonZero,
        stroke: None,
        meta: OperationMeta::default(),
    });
    scene.pages.push(scene.pages[0].clone());
    let mut calls = 0;
    let pages = render_pages_png_with_images(
        &scene,
        |_| None,
        |_| {
            calls += 1;
            Some(JPEG_RGB)
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(pages[0], pages[1]);
    let image = Pixmap::from_png(Cursor::new(&pages[0])).unwrap();
    let pixel = |x: usize, y: usize| &image.data_as_u8_slice()[(y * 68 + x) * 4..][..4];
    assert_eq!(pixel(3, 2), [0, 0, 0, 255]);
    assert_eq!(pixel(0, 0), [255, 255, 255, 255]);
    for (x, y, color) in [
        (18, 13, JPEG_RGB_EXPECTED[0]),
        (50, 13, JPEG_RGB_EXPECTED[1]),
        (18, 37, JPEG_RGB_EXPECTED[2]),
        (50, 37, JPEG_RGB_EXPECTED[3]),
    ] {
        for c in 0..3 {
            assert!((i16::from(pixel(x, y)[c]) - i16::from(color[c])).abs() <= 3);
        }
    }
}

#[test]
fn jpeg_fractional_placement_clipping_retains_original_sampling_transform() {
    let original = jpeg_render(JPEG_RGB, 32., 16.);
    let mut scene = jpeg_scene(39.75, 31.5);
    let Operation::Image { bounds, .. } = &mut scene.pages[0].operations[0] else {
        unreachable!()
    };
    *bounds = Rect {
        x: 4.5,
        y: 2.25,
        width: 64.,
        height: 48.,
    };
    let image = Pixmap::from_png(Cursor::new(
        render_first_page_png_with_images(&scene, |_| None, |_| Some(JPEG_RGB)).unwrap(),
    ))
    .unwrap();
    for y in 0..32usize {
        for x in 0..40usize {
            let sy = (((y as f64 + 0.5 - 2.25) * 16. / 48.).floor() as i32).clamp(0, 15) as usize;
            let sx = (((x as f64 + 0.5 - 4.5) * 32. / 64.).floor() as i32).clamp(0, 31) as usize;
            // Intersect original positive destination bounds with the exact
            // fractional physical page, while sampling in the original bounds.
            let coverage_x = ((x as f64 + 1.).min(39.75) - (x as f64).max(4.5)).clamp(0., 1.);
            let coverage_y = ((y as f64 + 1.).min(31.5) - (y as f64).max(2.25)).clamp(0., 1.);
            let coverage = coverage_x * coverage_y;
            for c in 0..3 {
                let expected = original.data_as_u8_slice()[(sy * 32 + sx) * 4 + c] as f64
                    * coverage
                    + 255. * (1. - coverage);
                assert!(
                    (image.data_as_u8_slice()[(y * 40 + x) * 4 + c] as f64 - expected).abs() <= 1.,
                    "pixel{x},{y} channel{c}"
                );
            }
        }
    }
}

#[test]
fn jpeg_malformed_icc_sequences_precision_cmyk_and_truncation_fail_before_output() {
    let mut incomplete = b"ICC_PROFILE\0\x01\x02".to_vec();
    incomplete.extend(SWAPPED_ICC);
    let mut duplicate = b"ICC_PROFILE\0\x01\x01".to_vec();
    duplicate.extend(SWAPPED_ICC);
    let duplicate = jpeg_segment(&jpeg_segment(JPEG_RGB, 0xe2, &duplicate), 0xe2, &duplicate);
    let mut precision = JPEG_RGB.to_vec();
    let sof = precision
        .windows(2)
        .position(|x| x == [0xff, 0xc0])
        .unwrap();
    precision[sof + 4] = 12;
    for source in [
        jpeg_icc(JPEG_RGB, b"not ICC"),
        jpeg_segment(JPEG_RGB, 0xe2, &incomplete),
        duplicate,
        precision,
        include_bytes!("fixtures/jpeg/cmyk.jpg").to_vec(),
        JPEG_RGB[..JPEG_RGB.len() - 2].to_vec(),
    ] {
        assert!(matches!(
            render_first_page_png_with_images(&jpeg_scene(32., 16.), |_| None, |_| Some(&source)),
            Err(RasterError::InvalidImage { .. })
        ));
    }
    assert!(
        render_first_page_png_with_images(&jpeg_scene(32., 16.), |_| None, |_| Some(JPEG_RGB))
            .is_ok()
    );
}

#[test]
fn jpeg_declared_dimension_budget_rejects_before_entropy_decode() {
    let mut source = JPEG_RGB.to_vec();
    let sof = source.windows(2).position(|x| x == [0xff, 0xc0]).unwrap();
    source[sof + 7..sof + 9].copy_from_slice(&16_385u16.to_be_bytes());
    assert!(matches!(
        render_first_page_png_with_images(&jpeg_scene(32., 16.), |_| None, |_| Some(&source)),
        Err(RasterError::ImageLimitExceeded {
            limit: ImageLimit::DeclaredWidth,
            ..
        })
    ));
}

#[test]
fn jpeg_icc_segment_and_profile_budgets_reject_before_metadata_growth() {
    // Tiny APP2 bodies cannot force unbounded tuple allocation.
    let mut segments = JPEG_RGB.to_vec();
    for _ in 0..256 {
        segments = jpeg_segment(&segments, 0xe2, b"ICC_PROFILE\0\x01\xff");
    }
    assert!(
        matches!(render_first_page_png_with_images(&jpeg_scene(32.,16.), |_|None, |_|Some(&segments)),
        Err(RasterError::InvalidImage { message, .. }) if message == "JPEG ICC exceeds 254-segment admission limit")
    );
    // A valid padded profile isolates the aggregate admission bound. JPEG APP2
    // payloads are individually bounded by the format's 16-bit segment length.
    let mut profile = SWAPPED_ICC.to_vec();
    profile.resize(4 * 1024 * 1024 + 4, 0);
    let length = profile.len() as u32;
    profile[..4].copy_from_slice(&length.to_be_bytes());
    let parts: Vec<_> = profile.chunks(60_000).collect();
    let mut source = JPEG_RGB.to_vec();
    for (i, part) in parts.iter().enumerate() {
        let mut body = b"ICC_PROFILE\0".to_vec();
        body.extend([i as u8 + 1, parts.len() as u8]);
        body.extend(*part);
        source = jpeg_segment(&source, 0xe2, &body);
    }
    assert!(
        matches!(render_first_page_png_with_images(&jpeg_scene(32.,16.), |_|None, |_|Some(&source)),
        Err(RasterError::InvalidImage { message, .. }) if message == "JPEG ICC profile exceeds 4 MiB admission limit")
    );
}

#[test]
fn jpeg_codec_working_policy_rejects_large_coefficients_before_decode() {
    let mut source = JPEG_RGB.to_vec();
    let sof = source.windows(2).position(|x| x == [0xff, 0xc0]).unwrap();
    source[sof + 5..sof + 7].copy_from_slice(&8000u16.to_be_bytes());
    source[sof + 7..sof + 9].copy_from_slice(&8000u16.to_be_bytes());
    assert!(
        matches!(render_first_page_png_with_images(&jpeg_scene(32.,16.), |_|None, |_|Some(&source)),
        Err(RasterError::InvalidImage {message,..}) if message == "JPEG codec working-buffer reservation exceeds 256 MiB admission limit")
    );
}
