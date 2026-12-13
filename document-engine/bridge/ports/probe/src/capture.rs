/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::{
    DocumentScene,
    hybrid_canvas::{CanvasDiagnostics, CanvasResource},
    semantics::{DocumentSemantics, SemanticError},
};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SceneCapture {
    pub scene: DocumentScene,
    /// Fixed-point source authority for a future API 2 encoder.
    ///
    /// This ledger is deliberately absent from the API 1 scene/inspect serialization surface.
    #[serde(skip_serializing)]
    pub fixed_point_authority: CapturedFixedPointAuthority,
    #[serde(skip_serializing)]
    pub canvas_resources: Vec<CanvasResource>,
    #[serde(skip_serializing)]
    pub embedded_image_resources: Vec<CanvasResource>,
    pub canvas_diagnostics: Vec<CapturedCanvasDiagnostics>,
    pub font_resources: Vec<CapturedFontResource>,
    pub font_instances: Vec<CapturedFontInstance>,
    pub font_selections: Vec<CapturedFontSelection>,
    pub font_warnings: Vec<CapturedFontWarning>,
    pub unsupported_events: Vec<UnsupportedPaintEvent>,
    pub text_mapping_gaps: Vec<MissingTextMapping>,
    /// Internal UA-2 implementation checkpoint; absent on legacy snapshots.
    #[serde(skip_serializing)]
    pub document_semantics: Option<Result<DocumentSemantics, SemanticError>>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CapturedFixedPointAuthority {
    /// One entry per retained page, in page order. Legacy diagnostic fixtures can lack authority;
    /// real paged layout always emits both source and geometry.
    pub pages: Vec<CapturedPageAuthority>,
    /// One entry per final scene page and operation, in the exact emitted order.
    ///
    /// `None` means that operation cannot be encoded from retained fixed-point authority. This
    /// ledger is built alongside final operations; it must never be reconstructed by matching the
    /// dense paint-event ledger after pagination.
    pub page_operations: Vec<Vec<Option<CapturedOperationAuthority>>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CapturedOperationAuthority {
    Text {
        font_size_app_units: i32,
        glyphs: Vec<CapturedGlyphAppUnits>,
    },
    /// Exact operation bounds. `Operation` supplies the discriminant; a fixed-point encoder must
    /// regenerate and validate rectangle path data from these bounds rather than trusting the API
    /// 1 f64 path data.
    Bounds(CapturedRectAppUnits),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedPageAuthority {
    pub index: usize,
    pub style_source: Option<CapturedPageStyleSource>,
    pub app_units: Option<CapturedPageAppUnits>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[non_exhaustive]
#[serde(rename_all = "kebab-case")]
pub enum CapturedPageStyleSource {
    RequestDefaults,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CapturedPageAppUnits {
    pub width: i32,
    pub height: i32,
    pub margin_top: i32,
    pub margin_right: i32,
    pub margin_bottom: i32,
    pub margin_left: i32,
    pub available_inline_size: i32,
    pub available_block_size: i32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CapturedRectAppUnits {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CapturedGlyphAppUnits {
    pub x: i32,
    pub y: i32,
    pub advance: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CapturedCanvasDiagnostics {
    pub sequences: Vec<usize>,
    pub diagnostics: CanvasDiagnostics,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CapturedCanvasImageKey {
    pub namespace: u32,
    pub key: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CapturedFontResource {
    pub resource: String,
    pub bytes_base64: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CapturedFontInstance {
    pub id: String,
    pub resource: String,
    pub face_index: u32,
    pub variations: Vec<CapturedFontVariation>,
    pub synthetic_bold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CapturedFontVariation {
    pub tag: u32,
    pub value: f32,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapturedFontSource {
    Bundled,
    Data,
    Host,
    Memory,
    Remote,
    Unknown,
}

impl CapturedFontSource {
    pub fn is_host(self) -> bool {
        self == Self::Host
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CapturedFontSelection {
    pub instance: String,
    pub resource: String,
    pub face_index: u32,
    pub source: CapturedFontSource,
    pub requested_families: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_family: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CapturedFontWarning {
    pub code: &'static str,
    pub instance: String,
    pub requested_family: String,
    pub selected_family: String,
    pub fallback_chain: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UnsupportedPaintEvent {
    pub sequence: usize,
    pub kind: UnsupportedPaintKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MissingTextMapping {
    pub sequence: usize,
    pub glyph_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnsupportedPaintKind {
    Box,
    RootBackground,
    Outline,
    CollapsedTableBorders,
    Iframe,
    TextEffects,
    ContentGeometry,
    PagedFixedContent,
    UnresolvedPageCounter,
    SvgAnimation,
    SvgCompositing,
    SvgStroke,
    SvgPaint,
    SvgImage,
    SvgText,
    SvgInvalidPath,
}

impl UnsupportedPaintKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Box => "box",
            Self::RootBackground => "root-background",
            Self::Outline => "outline",
            Self::CollapsedTableBorders => "collapsed-table-borders",
            Self::Iframe => "iframe",
            Self::TextEffects => "text-effects",
            Self::ContentGeometry => "content-geometry",
            Self::PagedFixedContent => "paged-fixed-content",
            Self::UnresolvedPageCounter => "unresolved-page-counter",
            Self::SvgAnimation => "svg-animation",
            Self::SvgCompositing => "svg-compositing",
            Self::SvgStroke => "svg-stroke",
            Self::SvgPaint => "svg-paint",
            Self::SvgImage => "svg-image",
            Self::SvgText => "svg-text",
            Self::SvgInvalidPath => "svg-invalid-path",
        }
    }
}
