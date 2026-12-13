/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::io::Read;

use flate2::read::ZlibDecoder;
use pliego::pdf::{
    FontEmbeddingRestriction, PdfError, PdfFontResource, PdfFontVariation, render_document_pdf,
};
use pliego::{
    Color, DocumentScene, FillRule, Glyph, IMAGE_LIMITS, ImageLimit, Operation, OperationMeta,
    Page, Rect, Size, Utf8Range,
};

const DEJAVU_SANS: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../components/fonts/tests/support/dejavu-fonts-ttf-2.37/ttf/DejaVuSans.ttf"
));
const NOTO_SANS_DEVANAGARI: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/wpt/tests/fonts/noto/NotoSansDevanagari-Regular.ttf"
));
const IMAGE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/wpt/tests/images/lcp-1x1.png"
));
const FONT_ID: &str = "sha256:dejavu-sans-fixture";
const BOLD_FONT_ID: &str = "sha256:dejavu-sans-synthetic-bold-fixture";
const DEVANAGARI_FONT_ID: &str = "sha256:noto-sans-devanagari-fixture";
const IMAGE_ID: &str = "sha256:image-fixture";

const JPEG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/wpt/tests/images/computer.jpg"
));

fn jpeg_with_orientation(value: u8) -> Vec<u8> {
    // A single little-endian IFD0 Orientation SHORT, prepended to an existing
    // JPEG without changing its original encoded image or any other metadata.
    let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend_from_slice(&u16::from(value).to_le_bytes());
    exif.extend_from_slice(&[0; 6]);
    let mut jpeg = JPEG[..2].to_vec();
    jpeg.extend_from_slice(b"\xff\xe1");
    jpeg.extend_from_slice(&u16::try_from(exif.len() + 2).unwrap().to_be_bytes());
    jpeg.extend_from_slice(&exif);
    jpeg.extend_from_slice(&JPEG[2..]);
    jpeg
}

#[test]
fn retained_jpeg_exif_controls_pdf_paint_without_reencoding_or_changing_bounds() {
    let expected_matrices = [
        // Final PDF coordinates include Krilla's 150pt page-height Y flip
        // and the image XObject's unit-square Y flip. Krilla combines these
        // with our destination transform into a single emitted matrix.
        "60 0 0 30 9 102 cm",
        "-60 0 0 30 69 102 cm",
        "-60 0 0 -30 69 132 cm",
        "60 0 0 -30 9 132 cm",
        "0 -30 -60 0 69 132 cm",
        "0 -30 60 0 9 132 cm",
        "0 30 60 0 9 102 cm",
        "0 30 -60 0 69 102 cm",
    ];
    for exif in 1..=8 {
        let jpeg = jpeg_with_orientation(exif);
        assert_eq!(
            pliego::image_orientation::jpeg_orientation(&jpeg).unwrap(),
            image::metadata::Orientation::from_exif(exif).unwrap(),
        );
        let mut source = image_only_scene();
        if let Operation::Image { bounds, .. } = &mut source.pages[0].operations[0] {
            *bounds = Rect {
                x: 12.,
                y: 24.,
                width: 80.,
                height: 40.,
            };
        }
        let before = source.clone();
        let pdf = render_document_pdf(&source, |_| None, |_| Some(jpeg.as_slice())).unwrap();
        assert_eq!(source, before);
        assert!(
            contains(&pdf, &jpeg),
            "EXIF {exif}: original DCT bytes must survive"
        );
        let streams = decoded_streams(&pdf);
        assert!(
            streams.iter().any(|stream| contains(
                stream,
                expected_matrices[usize::from(exif - 1)].as_bytes()
            )),
            "EXIF {exif}: expected oriented destination matrix {}; actual image content: {:?}",
            expected_matrices[usize::from(exif - 1)],
            streams
                .iter()
                .filter(|stream| contains(stream, b" Do"))
                .map(|stream| String::from_utf8_lossy(stream))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn absent_or_invalid_exif_uses_servo_identity_fallback() {
    use image::metadata::Orientation;
    assert_eq!(
        pliego::image_orientation::jpeg_orientation(JPEG).unwrap(),
        Orientation::NoTransforms
    );
    for invalid in [0, 9, u8::MAX] {
        assert_eq!(
            pliego::image_orientation::jpeg_orientation(&jpeg_with_orientation(invalid)).unwrap(),
            Orientation::NoTransforms
        );
    }
    let mut malformed = jpeg_with_orientation(6);
    malformed[16..20].copy_from_slice(&[255; 4]); // Invalid TIFF IFD offset.
    assert_eq!(
        pliego::image_orientation::jpeg_orientation(&malformed).unwrap(),
        Orientation::NoTransforms
    );
}

fn scene() -> DocumentScene {
    DocumentScene::new(Page {
        size: Size {
            width: 200.0,
            height: 200.0,
        },
        operations: vec![
            Operation::Text {
                text: "Hi".into(),
                font: FONT_ID.into(),
                font_size: 12.0,
                color: Color::default(),
                glyphs: vec![
                    Glyph {
                        id: 43,
                        x: 10.0,
                        y: 60.0,
                        advance: 10.0,
                        text_range: Some(Utf8Range { start: 0, end: 1 }),
                    },
                    Glyph {
                        id: 76,
                        x: 20.0,
                        y: 60.0,
                        advance: 4.0,
                        text_range: Some(Utf8Range { start: 1, end: 2 }),
                    },
                ],
                meta: OperationMeta::default(),
            },
            Operation::Path {
                bounds: Rect {
                    x: 10.0,
                    y: 10.0,
                    width: 20.0,
                    height: 20.0,
                },
                data: "M10 10L30 10L30 30Z".into(),
                fill: Some(Color {
                    r: 1.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                }),
                fill_rule: FillRule::NonZero,
                stroke: None,
                meta: OperationMeta::default(),
            },
            Operation::Image {
                bounds: Rect {
                    x: 10.0,
                    y: 80.0,
                    width: 16.0,
                    height: 16.0,
                },
                resource: IMAGE_ID.into(),
                meta: OperationMeta::default(),
            },
            Operation::Link {
                bounds: Rect {
                    x: 10.0,
                    y: 110.0,
                    width: 80.0,
                    height: 12.0,
                },
                target: "https://example.com".into(),
                meta: OperationMeta::default(),
            },
        ],
    })
}

fn two_page_scene() -> DocumentScene {
    let mut scene = scene();
    scene.pages.push(Page {
        size: Size {
            width: 320.0,
            height: 240.0,
        },
        operations: vec![
            Operation::Text {
                text: "Hi".into(),
                font: FONT_ID.into(),
                font_size: 12.0,
                color: Color::default(),
                glyphs: vec![
                    Glyph {
                        id: 43,
                        x: 40.0,
                        y: 80.0,
                        advance: 10.0,
                        text_range: Some(Utf8Range { start: 0, end: 1 }),
                    },
                    Glyph {
                        id: 76,
                        x: 50.0,
                        y: 80.0,
                        advance: 4.0,
                        text_range: Some(Utf8Range { start: 1, end: 2 }),
                    },
                ],
                meta: OperationMeta::default(),
            },
            Operation::Image {
                bounds: Rect {
                    x: 100.0,
                    y: 120.0,
                    width: 16.0,
                    height: 16.0,
                },
                resource: IMAGE_ID.into(),
                meta: OperationMeta::default(),
            },
            Operation::Link {
                bounds: Rect {
                    x: 40.0,
                    y: 50.0,
                    width: 80.0,
                    height: 20.0,
                },
                target: "https://example.com/page-2".into(),
                meta: OperationMeta::default(),
            },
        ],
    });
    scene
}

fn fixture_font(font: &str) -> Option<PdfFontResource<'static>> {
    (font == FONT_ID).then_some(PdfFontResource {
        bytes: DEJAVU_SANS,
        face_index: 0,
        variations: &[],
        synthetic_bold: false,
    })
}

fn fixture_image(image: &str) -> Option<&'static [u8]> {
    (image == IMAGE_ID).then_some(IMAGE)
}

fn image_only_scene() -> DocumentScene {
    let mut image_only = scene();
    image_only.pages[0]
        .operations
        .retain(|operation| matches!(operation, Operation::Image { .. }));
    image_only
}

fn png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
    let mut png = IMAGE.to_vec();
    png[16..20].copy_from_slice(&width.to_be_bytes());
    png[20..24].copy_from_slice(&height.to_be_bytes());
    png
}

fn render_image(image: &[u8]) -> Result<Vec<u8>, PdfError> {
    render_document_pdf(
        &image_only_scene(),
        |_| None,
        |resource| (resource == IMAGE_ID).then_some(image),
    )
}

#[test]
fn emits_a_deterministic_structural_pdf_with_selectable_unicode() {
    let first = render_document_pdf(&scene(), fixture_font, fixture_image).unwrap();
    let second = render_document_pdf(&scene(), fixture_font, fixture_image).unwrap();

    assert_eq!(first, second);
    assert!(first.starts_with(b"%PDF-"));
    assert_eq!(number_array(&first, b"/MediaBox"), [0.0, 0.0, 150.0, 150.0]);
    for marker in [
        b"/MediaBox".as_slice(),
        b"/ToUnicode".as_slice(),
        b"/FontFile2".as_slice(),
        b"/Annots".as_slice(),
        b"https://example.com/".as_slice(),
    ] {
        assert!(contains(&first, marker), "missing PDF marker {marker:?}");
    }
    assert!(
        contains(&first, b"/Subtype/Image") || contains(&first, b"/Subtype /Image"),
        "the scene image must remain a PDF image object"
    );
    assert!(
        decoded_streams(&first)
            .iter()
            .any(|stream| contains(stream, b"7.5 7.5 m")),
        "the scene vector path must use PDF points and remain vector content"
    );

    let cmap = referenced_stream(&first, b"/ToUnicode");
    assert!(
        contains(&cmap, b"0048"),
        "ToUnicode must map the retained H cluster"
    );
    assert!(
        contains(&cmap, b"0069"),
        "ToUnicode must map the retained i cluster"
    );
}

#[test]
fn synthetic_bold_strokes_text_without_losing_unicode() {
    let regular = render_document_pdf(&scene(), fixture_font, fixture_image).unwrap();
    let bold = render_document_pdf(
        &scene(),
        |font| {
            (font == FONT_ID).then_some(PdfFontResource {
                bytes: DEJAVU_SANS,
                face_index: 0,
                variations: &[],
                synthetic_bold: true,
            })
        },
        fixture_image,
    )
    .unwrap();

    assert_ne!(regular, bold);
    assert!(
        decoded_streams(&bold)
            .iter()
            .any(|stream| contains(stream, b"2 Tr")),
        "synthetic bold must use PDF fill-and-stroke text rendering"
    );
    assert_eq!(
        referenced_stream(&regular, b"/ToUnicode"),
        referenced_stream(&bold, b"/ToUnicode")
    );
}

#[test]
fn translucent_synthetic_bold_uses_one_isolated_opacity_group() {
    let text = |font: &str, x: f64, alpha: f64| Operation::Text {
        text: "H".into(),
        font: font.into(),
        font_size: 32.0,
        color: Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: alpha,
        },
        glyphs: vec![Glyph {
            id: 43,
            x,
            y: 50.0,
            advance: 24.0,
            text_range: Some(Utf8Range { start: 0, end: 1 }),
        }],
        meta: OperationMeta::default(),
    };
    let scene = DocumentScene::new(Page {
        size: Size {
            width: 160.0,
            height: 80.0,
        },
        operations: vec![
            text(FONT_ID, 10.0, 1.0),
            text(BOLD_FONT_ID, 60.0, 0.5),
            text(FONT_ID, 110.0, 1.0),
        ],
    });
    let pdf = render_document_pdf(
        &scene,
        |font| {
            [FONT_ID, BOLD_FONT_ID]
                .contains(&font)
                .then_some(PdfFontResource {
                    bytes: DEJAVU_SANS,
                    face_index: 0,
                    variations: &[],
                    synthetic_bold: font == BOLD_FONT_ID,
                })
        },
        |_| None,
    )
    .unwrap();

    assert_eq!(
        decoded_streams(&pdf)
            .iter()
            .filter(|stream| contains(stream, b"2 Tr"))
            .count(),
        1,
        "only the synthetic-bold run should use fill-and-stroke"
    );
    assert!(contains(&pdf, b"/Transparency"));
    assert!(contains(&pdf, b"/ca") && contains(&pdf, b"/CA"));
}

#[test]
fn emits_every_page_with_local_geometry_and_shared_resources() {
    let mut font_resolutions = 0;
    let mut image_resolutions = 0;
    let pdf = render_document_pdf(
        &two_page_scene(),
        |font| {
            font_resolutions += 1;
            fixture_font(font)
        },
        |image| {
            image_resolutions += 1;
            fixture_image(image)
        },
    )
    .unwrap();

    assert_eq!(
        number_arrays::<4>(&pdf, b"/MediaBox"),
        vec![[0.0, 0.0, 150.0, 150.0], [0.0, 0.0, 240.0, 180.0]]
    );
    assert!(contains(&pdf, b"/Count 2"));
    let streams = decoded_streams(&pdf);
    assert!(
        streams
            .iter()
            .any(|stream| contains(stream, b"1 0 0 -1 7.5 45 Tm")),
        "page 1 text must retain its scaled page-local origin"
    );
    assert!(
        streams
            .iter()
            .any(|stream| contains(stream, b"1 0 0 -1 30 60 Tm")),
        "page 2 text must retain its scaled page-local origin"
    );
    let mut link_rects = number_arrays::<4>(&pdf, b"/Rect");
    link_rects.sort_by(|left, right| left[0].total_cmp(&right[0]));
    assert_eq!(
        link_rects,
        vec![[7.5, 58.5, 67.5, 67.5], [30.0, 127.5, 90.0, 142.5]]
    );
    assert!(contains(&pdf, b"https://example.com/"));
    assert!(contains(&pdf, b"https://example.com/page-2"));

    assert_eq!(font_resolutions, 1);
    assert_eq!(image_resolutions, 1);
    assert_eq!(occurrences(&pdf, b"/FontFile2"), 1);
    assert_eq!(
        occurrences(&pdf, b"/Subtype/Image") + occurrences(&pdf, b"/Subtype /Image"),
        1
    );
}

#[test]
fn preserves_shared_text_clusters_with_actual_text() {
    let mut clustered = scene();
    let Operation::Text { glyphs, .. } = &mut clustered.pages[0].operations[0] else {
        unreachable!()
    };
    for glyph in glyphs {
        glyph.text_range = Some(Utf8Range { start: 0, end: 2 });
    }

    let pdf = render_document_pdf(&clustered, fixture_font, fixture_image).unwrap();
    assert!(
        decoded_streams(&pdf)
            .iter()
            .any(|stream| contains(stream, b"/ActualText")),
        "glyphs sharing a shaping cluster must expose one ActualText span"
    );
}

#[test]
fn preserves_canonical_subpixel_origins_across_vertical_singleton_groups() {
    // A public v2 app unit is 1/60 CSS px. At 32px this offset is below
    // Krilla's singleton 0.001em shortcut, which must not erase the origin.
    // A larger offset is a control, and a far interior glyph checks that an
    // opacity Form retains its original extent when the next origin goes back.
    for (middle_x, middle_id, middle_advance, synthetic_bold, alpha) in [
        (28.0 + 1.0 / 60.0, 76, 0.0, false, 1.0),
        (28.0 - 1.0 / 60.0, 76, 0.0, false, 1.0),
        (52.0 + 1.0 / 60.0, 76, 0.0, false, 1.0),
        (28.0 + 1.0 / 60.0, 76, 0.0, true, 0.5),
        (120.0, 43, 24.0, true, 0.5),
    ] {
        for shared_cluster in [false, true] {
            let text = if middle_id == 43 { "HHH" } else { "HiH" };
            let source = DocumentScene::new(Page {
                size: Size {
                    width: 200.0,
                    height: 200.0,
                },
                operations: vec![Operation::Text {
                    text: text.into(),
                    font: FONT_ID.into(),
                    font_size: 32.0,
                    color: Color {
                        a: alpha,
                        ..Color::default()
                    },
                    glyphs: [
                        (43, 20.0, 30.0, 8.0),
                        (middle_id, middle_x, 29.0, middle_advance),
                        (43, 28.0, 30.0, 8.0),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (id, x, y, advance))| Glyph {
                        id,
                        x,
                        y,
                        advance,
                        text_range: Some(if shared_cluster {
                            Utf8Range { start: 0, end: 3 }
                        } else {
                            Utf8Range {
                                start: index as u32,
                                end: index as u32 + 1,
                            }
                        }),
                    })
                    .collect(),
                    meta: OperationMeta::default(),
                }],
            });
            let before = source.clone();
            let pdf = render_document_pdf(
                &source,
                |font| {
                    let mut resource = fixture_font(font)?;
                    resource.synthetic_bold = synthetic_bold;
                    Some(resource)
                },
                |_| None,
            )
            .unwrap();
            assert_eq!(
                source, before,
                "PDF export must not rewrite retained geometry"
            );
            let streams = decoded_streams(&pdf);
            if synthetic_bold {
                assert!(contains(&pdf, b"/Transparency"));
                if middle_x == 120.0 {
                    assert!(
                        number_arrays::<4>(&pdf, b"/BBox")
                            .iter()
                            .any(|bounds| bounds[2] >= 108.0),
                        "the isolated Form must retain the interior glyph's original 144px extent"
                    );
                }
            }
            let origins: Vec<_> = streams
                .iter()
                .flat_map(|stream| {
                    let content = String::from_utf8_lossy(stream);
                    content
                        .match_indices(" Tm")
                        .filter_map(|(offset, _)| {
                            let font_command = content[..offset]
                                .rsplit_once(" Tf")
                                .expect("text font precedes matrix")
                                .0;
                            assert_eq!(
                                font_command
                                    .split_whitespace()
                                    .last()
                                    .unwrap()
                                    .parse::<f64>()
                                    .unwrap(),
                                24.0
                            );
                            let mut values: Vec<f64> = content[..offset]
                                .split_whitespace()
                                .rev()
                                .take(6)
                                .map(str::parse)
                                .collect::<Result<_, _>>()
                                .ok()?;
                            values.reverse();
                            if values.len() != 6 {
                                return None;
                            }
                            // These fixtures deliberately make every group a single
                            // two-byte CID. Its first origin depends only on Tm and
                            // any TJ numbers before that string, not on font widths.
                            let showing = content[offset + 3..].trim_start();
                            let adjustment = if let Some(array) = showing.strip_prefix('[') {
                                let prefix = array
                                    .split_once('(')
                                    .expect("one CID string follows TJ adjustment")
                                    .0;
                                prefix
                                    .split_whitespace()
                                    .map(|number| {
                                        number
                                            .parse::<f64>()
                                            .expect("numeric leading TJ adjustment")
                                    })
                                    .sum::<f64>()
                            } else {
                                assert!(showing.starts_with('('), "singleton must use Tj or TJ");
                                0.0
                            };
                            Some([values[4] - adjustment * 24.0 / 1000.0, values[5]])
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            let expected = [[15.0, 22.5], [middle_x * 0.75, 21.75], [21.0, 22.5]];
            assert_eq!(
                origins.len(),
                expected.len(),
                "each vertical group must retain its text matrix"
            );
            for (actual, expected) in origins.iter().zip(expected) {
                for (actual, expected) in actual.iter().zip(expected) {
                    assert!(
                        (actual - expected).abs() < 0.75 / 1024.0,
                        "PDF origin {actual} differs from retained {expected}; middle_x={middle_x}, shared_cluster={shared_cluster}"
                    );
                }
            }
            if shared_cluster {
                assert_eq!(
                    streams
                        .iter()
                        .map(|stream| occurrences(stream, b"/ActualText"))
                        .sum::<usize>(),
                    1,
                    "the complete shaping cluster must remain one ActualText span"
                );
                assert!(
                    streams
                        .iter()
                        .any(|stream| contains(stream, format!("({text})").as_bytes()))
                );
            }
        }
    }
}

#[test]
fn emits_descending_rtl_ranges_as_one_logical_actual_text_span() {
    let mut rtl = scene();
    let Operation::Text { glyphs, .. } = &mut rtl.pages[0].operations[0] else {
        unreachable!()
    };
    glyphs[0].text_range = Some(Utf8Range { start: 1, end: 2 });
    glyphs[1].text_range = Some(Utf8Range { start: 0, end: 1 });

    let pdf = render_document_pdf(&rtl, fixture_font, fixture_image).unwrap();
    assert!(
        decoded_streams(&pdf)
            .iter()
            .any(|stream| { contains(stream, b"/ActualText") && contains(stream, b"(Hi)") })
    );
}

#[test]
fn emits_positioned_devanagari_marks_as_one_actual_text_span() {
    let scene = DocumentScene::new(Page {
        size: Size {
            width: 100.0,
            height: 50.0,
        },
        operations: vec![Operation::Text {
            text: "ङ्ङम".into(),
            font: DEVANAGARI_FONT_ID.into(),
            font_size: 16.0,
            color: Color::default(),
            glyphs: vec![
                Glyph {
                    id: 29,
                    x: 10.0,
                    y: 30.0,
                    advance: 11.0,
                    text_range: Some(Utf8Range { start: 0, end: 3 }),
                },
                Glyph {
                    id: 81,
                    x: 18.833_334,
                    y: 30.0,
                    advance: 0.0,
                    text_range: Some(Utf8Range { start: 3, end: 6 }),
                },
                Glyph {
                    id: 29,
                    x: 21.0,
                    y: 30.0,
                    advance: 11.0,
                    text_range: Some(Utf8Range { start: 6, end: 9 }),
                },
                Glyph {
                    id: 50,
                    x: 32.0,
                    y: 30.0,
                    advance: 10.0,
                    text_range: Some(Utf8Range { start: 9, end: 12 }),
                },
            ],
            meta: OperationMeta::default(),
        }],
    });
    let pdf = render_document_pdf(
        &scene,
        |font| {
            (font == DEVANAGARI_FONT_ID).then_some(PdfFontResource {
                bytes: NOTO_SANS_DEVANAGARI,
                face_index: 0,
                variations: &[],
                synthetic_bold: false,
            })
        },
        |_| None,
    )
    .unwrap();

    assert!(
        decoded_streams(&pdf).iter().any(|stream| {
            contains(stream, b"/ActualText") && contains(stream, b"0919094D0919")
        })
    );
}

#[test]
fn bounds_image_decoding_and_recovers_after_each_typed_rejection() {
    let encoded = vec![0; usize::try_from(IMAGE_LIMITS.encoded_bytes + 1).unwrap()];
    assert_eq!(
        render_image(&encoded),
        Err(PdfError::ImageLimitExceeded {
            resource: IMAGE_ID.into(),
            limit: ImageLimit::EncodedBytes,
            configured: IMAGE_LIMITS.encoded_bytes,
            observed: IMAGE_LIMITS.encoded_bytes + 1,
        })
    );
    assert!(render_image(IMAGE).is_ok());
    drop(encoded);

    let dimension = png_with_dimensions(IMAGE_LIMITS.declared_dimension as u32 + 1, 1);
    assert_eq!(
        render_image(&dimension),
        Err(PdfError::ImageLimitExceeded {
            resource: IMAGE_ID.into(),
            limit: ImageLimit::DeclaredWidth,
            configured: IMAGE_LIMITS.declared_dimension,
            observed: IMAGE_LIMITS.declared_dimension + 1,
        })
    );
    assert!(render_image(IMAGE).is_ok());

    let height = png_with_dimensions(1, IMAGE_LIMITS.declared_dimension as u32 + 1);
    assert_eq!(
        render_image(&height),
        Err(PdfError::ImageLimitExceeded {
            resource: IMAGE_ID.into(),
            limit: ImageLimit::DeclaredHeight,
            configured: IMAGE_LIMITS.declared_dimension,
            observed: IMAGE_LIMITS.declared_dimension + 1,
        })
    );
    assert!(render_image(IMAGE).is_ok());

    let pixels = png_with_dimensions(7_122, 14_041);
    assert_eq!(
        render_image(&pixels),
        Err(PdfError::ImageLimitExceeded {
            resource: IMAGE_ID.into(),
            limit: ImageLimit::DecodedPixels,
            configured: IMAGE_LIMITS.decoded_pixels,
            observed: 100_000_002,
        })
    );
    assert!(render_image(IMAGE).is_ok());

    let mut decompressed = png_with_dimensions(8_283, 4_051);
    decompressed[24] = 16;
    decompressed[25] = 6;
    assert_eq!(
        render_image(&decompressed),
        Err(PdfError::ImageLimitExceeded {
            resource: IMAGE_ID.into(),
            limit: ImageLimit::DecompressedBytes,
            configured: IMAGE_LIMITS.decompressed_bytes,
            observed: IMAGE_LIMITS.decompressed_bytes + 8,
        })
    );

    assert!(render_image(IMAGE).is_ok());
}

#[test]
fn rejects_a_malformed_pdf_image_and_recovers_on_the_next_render() {
    assert_eq!(
        render_image(b"not an image"),
        Err(PdfError::InvalidImage {
            resource: IMAGE_ID.into(),
            message: "unsupported image format".into(),
        })
    );
    assert!(render_image(IMAGE).is_ok());
}

#[test]
fn rejects_unmapped_text_and_unsafe_or_oversized_resources() {
    let mut missing_mapping = scene();
    let Operation::Text { glyphs, .. } = &mut missing_mapping.pages[0].operations[0] else {
        unreachable!()
    };
    glyphs[0].text_range = None;
    assert_eq!(
        render_document_pdf(&missing_mapping, fixture_font, fixture_image),
        Err(PdfError::MissingTextMapping {
            operation: 0,
            glyph: 0,
        })
    );

    let mut invalid_mapping = scene();
    let Operation::Text { glyphs, .. } = &mut invalid_mapping.pages[0].operations[0] else {
        unreachable!()
    };
    glyphs[0].text_range = Some(Utf8Range { start: 0, end: 3 });
    assert_eq!(
        render_document_pdf(&invalid_mapping, fixture_font, fixture_image),
        Err(PdfError::InvalidTextMapping {
            operation: 0,
            glyph: 0,
        })
    );

    let mut unsafe_link = scene();
    let Operation::Link { target, .. } = &mut unsafe_link.pages[0].operations[3] else {
        unreachable!()
    };
    *target = "javascript:alert(1)".into();
    assert!(matches!(
        render_document_pdf(&unsafe_link, fixture_font, fixture_image),
        Err(PdfError::UnsafeLink { operation: 3, .. })
    ));

    let mut huge_png = IMAGE.to_vec();
    huge_png[16..20].copy_from_slice(&20_000u32.to_be_bytes());
    huge_png[20..24].copy_from_slice(&20_000u32.to_be_bytes());
    assert_eq!(
        render_document_pdf(&scene(), fixture_font, |image| {
            (image == IMAGE_ID).then_some(huge_png.as_slice())
        }),
        Err(PdfError::ImageLimitExceeded {
            resource: IMAGE_ID.into(),
            limit: ImageLimit::DeclaredWidth,
            configured: IMAGE_LIMITS.declared_dimension,
            observed: 20_000,
        })
    );

    let variations = [PdfFontVariation {
        tag: u32::from_be_bytes(*b"wght"),
        value: f32::NAN,
    }];
    assert_eq!(
        render_document_pdf(
            &scene(),
            |font| {
                (font == FONT_ID).then_some(PdfFontResource {
                    bytes: DEJAVU_SANS,
                    face_index: 0,
                    variations: &variations,
                    synthetic_bold: false,
                })
            },
            fixture_image,
        ),
        Err(PdfError::InvalidFontVariation(FONT_ID.into()))
    );
}

#[test]
fn enforces_font_embedding_and_subsetting_rights() {
    for (fs_type, restriction) in [
        (0x0002, FontEmbeddingRestriction::RestrictedLicense),
        (0x0100, FontEmbeddingRestriction::NoSubsetting),
        (0x0200, FontEmbeddingRestriction::BitmapOnly),
    ] {
        let font = font_with_fs_type(fs_type);
        assert_eq!(
            render_document_pdf(
                &scene(),
                |resource| {
                    (resource == FONT_ID).then_some(PdfFontResource {
                        bytes: &font,
                        face_index: 0,
                        variations: &[],
                        synthetic_bold: false,
                    })
                },
                fixture_image,
            ),
            Err(PdfError::RestrictedFontEmbedding {
                resource: FONT_ID.into(),
                restriction,
            })
        );
    }

    for fs_type in [0x0000, 0x0008] {
        let font = font_with_fs_type(fs_type);
        assert!(
            render_document_pdf(
                &scene(),
                |resource| {
                    (resource == FONT_ID).then_some(PdfFontResource {
                        bytes: &font,
                        face_index: 0,
                        variations: &[],
                        synthetic_bold: false,
                    })
                },
                fixture_image,
            )
            .is_ok(),
            "installable/editable fsType {fs_type:#06x} should permit subsetting"
        );
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

fn number_array<const N: usize>(pdf: &[u8], key: &[u8]) -> [f32; N] {
    number_arrays(pdf, key).into_iter().next().unwrap()
}

fn number_arrays<const N: usize>(pdf: &[u8], key: &[u8]) -> Vec<[f32; N]> {
    let mut arrays = Vec::new();
    let mut offset = 0;
    while let Some(key_offset) = position(&pdf[offset..], key) {
        let after_key = &pdf[offset + key_offset + key.len()..];
        let start = position(after_key, b"[").unwrap() + 1;
        let end = start + position(&after_key[start..], b"]").unwrap();
        arrays.push(
            std::str::from_utf8(&after_key[start..end])
                .unwrap()
                .split_ascii_whitespace()
                .map(|value| value.parse().unwrap())
                .collect::<Vec<_>>()
                .try_into()
                .ok()
                .unwrap(),
        );
        offset += key_offset + key.len() + end + 1;
    }
    arrays
}

fn referenced_stream(pdf: &[u8], key: &[u8]) -> Vec<u8> {
    let key_offset = position(pdf, key).unwrap() + key.len();
    let value = pdf[key_offset..]
        .iter()
        .copied()
        .skip_while(|byte| byte.is_ascii_whitespace())
        .take_while(|byte| byte.is_ascii_digit())
        .collect::<Vec<_>>();
    let object = [String::from_utf8(value).unwrap(), " 0 obj".into()].concat();
    let object_offset = position(pdf, object.as_bytes()).unwrap();
    let object_end = object_offset + position(&pdf[object_offset..], b"endobj").unwrap();
    decode_stream(&pdf[object_offset..object_end]).unwrap()
}

fn decoded_streams(pdf: &[u8]) -> Vec<Vec<u8>> {
    let mut streams = Vec::new();
    let mut offset = 0;
    while let Some(end) = position(&pdf[offset..], b"endobj") {
        let object_end = offset + end + b"endobj".len();
        if let Some(stream) = decode_stream(&pdf[offset..object_end]) {
            streams.push(stream);
        }
        offset = object_end;
    }
    streams
}

fn decode_stream(object: &[u8]) -> Option<Vec<u8>> {
    let keyword = position(object, b"stream")?;
    let mut start = keyword + b"stream".len();
    if object.get(start..start + 2) == Some(b"\r\n") {
        start += 2;
    } else if object.get(start) == Some(&b'\n') {
        start += 1;
    } else {
        return None;
    }
    let mut end = start + position(&object[start..], b"endstream")?;
    while end > start && matches!(object[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    let encoded = &object[start..end];
    if contains(&object[..keyword], b"/FlateDecode") {
        let mut decoded = Vec::new();
        ZlibDecoder::new(encoded).read_to_end(&mut decoded).ok()?;
        Some(decoded)
    } else {
        Some(encoded.to_vec())
    }
}

fn font_with_fs_type(fs_type: u16) -> Vec<u8> {
    let mut font = DEJAVU_SANS.to_vec();
    let table_count = usize::from(u16::from_be_bytes(font[4..6].try_into().unwrap()));
    for index in 0..table_count {
        let record = 12 + index * 16;
        if &font[record..record + 4] == b"OS/2" {
            let table =
                u32::from_be_bytes(font[record + 8..record + 12].try_into().unwrap()) as usize;
            font[table + 8..table + 10].copy_from_slice(&fs_type.to_be_bytes());
            return font;
        }
    }
    panic!("fixture font has no OS/2 table")
}
