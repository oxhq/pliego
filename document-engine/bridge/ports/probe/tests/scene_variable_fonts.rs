/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use pliego::raster::{
    RasterFontResource, RasterFontVariation, render_first_page_png, render_pages_png_with_images,
};
use pliego::{Color, DocumentScene, Glyph, Operation, OperationMeta, Page, Size};
use std::io::Cursor;
use vello_cpu::Pixmap;

const MATCHING: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/wpt/tests/css/css-fonts/matching/resources/variabletest_matching.ttf"
));
const INTER: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/wpt/tests/css/css-fonts/support/fonts/Inter-VF.subset.ttf"
));
const ROBOTO: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/wpt/tests/css/css-fonts/support/fonts/RobotoExtremo-VF.subset.ttf"
));
fn axis(tag: &[u8; 4], value: f32) -> RasterFontVariation {
    RasterFontVariation {
        tag: u32::from_be_bytes(*tag),
        value,
    }
}
fn scene(id: u32) -> DocumentScene {
    DocumentScene::new(Page {
        size: Size {
            width: 400.0,
            height: 300.0,
        },
        operations: vec![Operation::Text {
            text: "deliberately unrelated authored text".into(),
            font: "instance".into(),
            font_size: 100.0,
            color: Color::default(),
            glyphs: vec![Glyph {
                id,
                x: 10.0,
                y: 210.0,
                advance: 0.0,
                text_range: None,
            }],
            meta: OperationMeta::default(),
        }],
    })
}
fn render(
    s: &DocumentScene,
    bytes: &[u8],
    variations: &[RasterFontVariation],
    bold: bool,
) -> Vec<u8> {
    render_first_page_png(s, |_| {
        Some(RasterFontResource {
            bytes,
            face_index: 0,
            variations,
            synthetic_bold: bold,
        })
    })
    .unwrap()
}
fn bounds(png: &[u8]) -> (u32, u32, u32, u32) {
    let image = Pixmap::from_png(Cursor::new(png)).unwrap();
    let mut bbox = (u32::MAX, u32::MAX, 0, 0);
    for (i, pixel) in image.data_as_u8_slice().chunks_exact(4).enumerate() {
        if pixel[0] < 250 {
            let x = i as u32 % u32::from(image.width());
            let y = i as u32 / u32::from(image.width());
            bbox.0 = bbox.0.min(x);
            bbox.1 = bbox.1.min(y);
            bbox.2 = bbox.2.max(x + 1);
            bbox.3 = bbox.3.max(y + 1);
        }
    }
    assert_ne!(bbox.0, u32::MAX, "fixture must produce ink");
    bbox
}

#[test]
fn matching_axes_follow_independent_freetype_geometry_and_nonlinear_avar() {
    // Independent Pillow/FreeType measurements at 100 px, anchor ls. These are
    // visible mask bounds, not the larger FreeType anchor/allocation box.
    // M: nonlinear avar makes wdth125 width140, not linear width120.
    let cases = [
        (2, vec![], 100, 29, 47),
        (2, vec![axis(b"wdth", 125.0)], 140, 29, 47),
        (2, vec![axis(b"wdth", 150.0)], 160, 29, 47),
        (2, vec![axis(b"wdth", 200.0)], 180, 29, 47),
        (3, vec![axis(b"slnt", 45.0)], 60, 47, 65),
        (4, vec![axis(b"ital", 1.0)], 180, 65, 82),
    ];
    for (id, axes, width, ink_top, ink_bottom) in cases {
        let b = bounds(&render(&scene(id), MATCHING, &axes, false));
        for (actual, expected) in [
            (b.0, 10),
            (b.1, 110 + ink_top),
            (b.2, 10 + width),
            (b.3, 110 + ink_bottom),
        ] {
            assert!(
                actual.abs_diff(expected) <= 1,
                "gid{id} axes{axes:?}: bounds{b:?}, expected width{width}, mask y{ink_top}..{ink_bottom} relative to baseline100"
            );
        }
    }
}

#[test]
fn defaults_clamping_unknown_axes_and_axis_order_are_stable() {
    for id in 2..=5 {
        let s = scene(id);
        let default = render(&s, MATCHING, &[], false);
        assert_eq!(
            default,
            render(
                &s,
                MATCHING,
                &[
                    axis(b"wdth", 100.0),
                    axis(b"slnt", 0.0),
                    axis(b"ital", 0.0),
                    axis(b"wght", 400.0)
                ],
                false
            )
        );
        assert_eq!(
            default,
            render(&s, MATCHING, &[axis(b"NOPE", 12345.0)], false)
        );
        assert_eq!(
            render(&s, MATCHING, &[axis(b"wdth", 200.0)], false),
            render(&s, MATCHING, &[axis(b"wdth", 300.0)], false)
        );
        assert_eq!(
            render(&s, MATCHING, &[axis(b"wdth", 50.0)], false),
            render(&s, MATCHING, &[axis(b"wdth", -500.0)], false)
        );
        let axes = [
            axis(b"wdth", 150.0),
            axis(b"slnt", 45.0),
            axis(b"ital", 1.0),
            axis(b"wght", 900.0),
        ];
        let mut reverse = axes;
        reverse.reverse();
        assert_eq!(
            render(&s, MATCHING, &axes, false),
            render(&s, MATCHING, &reverse, false)
        );
        if id < 5 {
            let b = bounds(&render(&s, MATCHING, &axes, false));
            let width = match id {
                2 => 160,
                3 => 60,
                _ => 180,
            };
            assert!((b.2 - b.0).abs_diff(width) <= 1);
        }
    }
}

#[test]
fn positioned_ids_are_not_reshaped_from_text_or_advance() {
    let axes = [axis(b"wdth", 125.0)];
    let original = scene(2);
    let expected = render(&original, MATCHING, &axes, false);
    let mut changed = original.clone();
    if let Operation::Text { text, glyphs, .. } = &mut changed.pages[0].operations[0] {
        *text = "N O P must not select other glyphs".into();
        glyphs[0].advance = 300.0;
    }
    assert_eq!(expected, render(&changed, MATCHING, &axes, false));
    if let Operation::Text { glyphs, .. } = &mut changed.pages[0].operations[0] {
        glyphs[0].x += 17.0;
    }
    let a = bounds(&expected);
    let b = bounds(&render(&changed, MATCHING, &axes, false));
    assert_eq!(b, (a.0 + 17, a.1, a.2 + 17, a.3));
}

#[test]
fn distinct_instances_sharing_font_bytes_do_not_alias_across_pages() {
    let a = [axis(b"wdth", 125.0)];
    let b = [axis(b"wdth", 200.0)];
    let first = scene(2);
    let mut second = first.pages[0].clone();
    if let Operation::Text { font, .. } = &mut second.operations[0] {
        *font = "wide-instance".into();
    }
    let mut combined = first.clone();
    combined.pages.push(second);
    combined.pages.push(first.pages[0].clone());
    let mut calls = 0;
    let pages = render_pages_png_with_images(
        &combined,
        |id| {
            calls += 1;
            Some(RasterFontResource {
                bytes: MATCHING,
                face_index: 0,
                variations: if id == "instance" { &a } else { &b },
                synthetic_bold: false,
            })
        },
        |_| None,
    )
    .unwrap();
    assert_eq!(
        calls, 2,
        "resolve once per instance, not once per page or byte buffer"
    );
    assert_eq!(pages[0], pages[2]);
    assert_eq!(pages[0], render(&first, MATCHING, &a, false));
    assert_eq!(pages[1], render(&first, MATCHING, &b, false));
    assert_ne!(pages[0], pages[1]);
}

#[test]
fn variable_instance_boundary_and_synthetic_bold_keep_alpha_single_applied() {
    let axes = [axis(b"wdth", 200.0)];
    let mut s = scene(2);
    s.pages[0].size = Size {
        width: 189.5,
        height: 210.5,
    };
    if let Operation::Text { glyphs, .. } = &mut s.pages[0].operations[0] {
        glyphs[0].x = 9.75;
        glyphs[0].y = 210.25;
    }
    let opaque = render(&s, MATCHING, &axes, true);
    if let Operation::Text { color, .. } = &mut s.pages[0].operations[0] {
        color.a = 0.5;
    }
    let translucent = render(&s, MATCHING, &axes, true);
    let o = Pixmap::from_png(Cursor::new(opaque)).unwrap();
    let t = Pixmap::from_png(Cursor::new(translucent)).unwrap();
    assert_eq!((o.width(), o.height()), (190, 211));
    let mut ink = 0;
    for (a, b) in o
        .data_as_u8_slice()
        .chunks_exact(4)
        .zip(t.data_as_u8_slice().chunks_exact(4))
    {
        assert_eq!(b[3], 255);
        if a[0] < 250 {
            ink += 1;
            assert!((f64::from(b[0]) - (f64::from(a[0]) + 255.0) / 2.0).abs() <= 1.0);
        }
    }
    assert!(
        ink > 1000,
        "boundary control must contain substantial variable glyph ink"
    );
    // This checks translucent coverage exists; the separate exact-edge test below isolates clipping from outline antialiasing.
    assert!(
        t.data_as_u8_slice()
            .chunks_exact(4)
            .any(|p| p[0] > 127 && p[0] < 255)
    );
}

#[test]
fn real_inter_and_roboto_instances_change_ink_without_changing_page_geometry() {
    for bytes in [INTER, ROBOTO] {
        // Several preselected IDs avoid coupling this test to either fixture's cmap
        // or shaping; the native scene already owns those IDs and positions.
        let mut s = scene(1);
        if let Operation::Text { glyphs, .. } = &mut s.pages[0].operations[0] {
            *glyphs = (1..=3)
                .map(|id| Glyph {
                    id,
                    x: 10.0 + f64::from(id - 1) * 45.0,
                    y: 180.0,
                    advance: 45.0,
                    text_range: None,
                })
                .collect();
        }
        let light = render(&s, bytes, &[axis(b"wght", 100.0)], false);
        let heavy = render(&s, bytes, &[axis(b"wght", 900.0)], false);
        assert_ne!(
            light, heavy,
            "real fixture's weight instances must change pixels"
        );
        for png in [&light, &heavy] {
            let p = Pixmap::from_png(Cursor::new(png)).unwrap();
            assert_eq!((p.width(), p.height()), (400, 300));
            bounds(png);
        }
    }
}

#[test]
fn weight_changes_visible_ink_despite_constant_freetype_allocation_box() {
    // Independent glyf/gvar decode: P base right contour x800 font units;
    // wght-min right-point deltas -600, max +1000. All y deltas are zero,
    // preserving the175-unit bar height (UPEM1000). Thus at100px the
    // unhinted areas are350/1400/3150, unlike hinted FreeType mask areas.
    for (weight, width, expected) in [
        (100.0, 20.0, 350.0),
        (400.0, 80.0, 1400.0),
        (900.0, 180.0, 3150.0),
    ] {
        let png = render(&scene(5), MATCHING, &[axis(b"wght", weight)], false);
        let image = Pixmap::from_png(Cursor::new(&png)).unwrap();
        let area: f64 = image
            .data_as_u8_slice()
            .chunks_exact(4)
            .map(|p| f64::from(255 - p[0]) / 255.0)
            .sum();
        // One 8-bit coverage step per pixel in the independent ink rectangle.
        let boundary_rounding_budget = width * 18.0 / 255.0 + 1.0;
        assert!(
            (area - expected).abs() <= boundary_rounding_budget,
            "wght{weight} ink{area}, independent analytic area{expected}, 8-bit coverage quantization budget{boundary_rounding_budget}"
        );
        let b = bounds(&png);
        assert!((f64::from(b.2 - b.0) - width).abs() <= 1.0);
        assert!((b.3 - b.1).abs_diff(18) <= 1);
    }
}
#[test]
fn variable_outline_is_clipped_at_exact_fractional_physical_page_edges() {
    // Independently decoded M contour has y525..700 font units (UPEM1000).
    // At wdth125/font100, positioned at (10.25,100), its unhinted ink spans
    // x10.25..150.25/y30..47.5 before clipping to the149.5x45.5 page.
    // Samples below lie away from glyph edges, isolating physical-page clipping.
    let mut s = scene(2);
    s.pages[0].size = Size {
        width: 149.5,
        height: 45.5,
    };
    if let Operation::Text { color, glyphs, .. } = &mut s.pages[0].operations[0] {
        color.a = 0.5;
        glyphs[0].x = 10.25;
        glyphs[0].y = 100.0;
    }
    let png = render(&s, MATCHING, &[axis(b"wdth", 125.0)], false);
    let image = Pixmap::from_png(Cursor::new(png)).unwrap();
    assert_eq!((image.width(), image.height()), (150, 46));
    for (x, y, expected) in [
        (149_usize, 45_usize, 223),
        (149, 35, 191),
        (100, 45, 191),
        (100, 35, 128),
    ] {
        let offset = (y * usize::from(image.width()) + x) * 4;
        let pixel = &image.data_as_u8_slice()[offset..offset + 4];
        assert_eq!(pixel[3], 255);
        for &channel in &pixel[..3] {
            assert!(
                i32::from(channel).abs_diff(expected) <= 1,
                "pixel({x},{y})={pixel:?}, expectedRGB{expected}"
            );
        }
    }
    // Default width100 leaves this same edge sample white; accidental default
    // outlines or a failed variation location cannot satisfy the clipping test.
    let default = Pixmap::from_png(Cursor::new(render(&s, MATCHING, &[], false))).unwrap();
    let offset = (35 * usize::from(default.width()) + 149) * 4;
    assert_eq!(
        &default.data_as_u8_slice()[offset..offset + 4],
        &[255, 255, 255, 255]
    );
}
