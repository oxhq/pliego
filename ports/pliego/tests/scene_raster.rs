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
            message: "CPU preview supports PNG resources only".into(),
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
