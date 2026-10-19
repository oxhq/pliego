/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Canonical profile-null and explicit PDF/UA-2 semantic artifact encoding.
//!
//! Export consumes only final-operation-aligned fixed-point authority and fails
//! instead of recovering geometry from the API 1 floating-point scene. Explicit
//! semantic export replays the public resource; publication must independently
//! establish conformance evidence for the exact output.

use std::collections::BTreeMap;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use pliego::capture::{
    CapturedFontInstance, CapturedOperationAuthority, CapturedPageAppUnits,
    CapturedPageStyleSource, CapturedRectAppUnits, SceneCapture,
};
use pliego::pdf::{
    PdfFontResource, PdfFontVariation, render_document_pdf, render_document_pdf_ua2_with_semantics,
};
use pliego::semantics::DocumentSemantics;
use pliego::raster::{
    RESOLUTION_MAX_PAGE_PIXELS, RasterFontResource, RasterFontVariation, RasterPageResolution,
    render_page_png_with_images_at_resolution, render_pages_png_with_images,
};
use pliego::{
    Color, DocumentScene, FillRule, Glyph, Operation, OperationMeta, Page, Rect, Size, Utf8Range,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{closed_object, hex_lower, required, validate_request};

#[path = "ua2_semantics.rs"]
mod ua2_semantics;

const SCENE_MEDIA_TYPE: &str = "application/vnd.pliego.document-scene+json";
const FONT_MEDIA_TYPE: &str = "application/octet-stream";
pub(crate) const DOCUMENT_SEMANTICS_MEDIA_TYPE: &str = ua2_semantics::MEDIA_TYPE;

// Private development admission settings, not throughput or codec-size guarantees.
const PREVIEW_MAX_PAGES: usize = 100;
const PREVIEW_MAX_PAGE_PIXELS: u64 = 4_000_000;
const PREVIEW_MAX_TOTAL_PIXELS: u64 = 100_000_000;
const PREVIEW_MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
// Reserve five bytes per pixel plus 64 KiB per page before raster allocation. This
// deliberately limits effective total pixels to below 13.42 million (less per-page
// overhead), even though the independent pixel ceiling is larger. It is an admission
// policy, not a proof of the PNG encoder's maximum size; actual bytes are checked too.
const PREVIEW_RESERVED_BYTES_PER_PIXEL: u64 = 5;
const PREVIEW_RESERVED_BYTES_PER_PAGE: u64 = 64 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EncodedResource {
    pub(crate) media_type: &'static str,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EncodedProfileNullScene {
    pub(crate) bytes: Vec<u8>,
    pub(crate) sha256: String,
    pub(crate) media_type: &'static str,
    pub(crate) resources: BTreeMap<String, EncodedResource>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ArtifactError(String);

impl ArtifactError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ArtifactError {}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicDocumentScene {
    schema: PublicSceneSchema,
    version: u32,
    app_units_per_css_px: u32,
    request_page: PublicRequestPage,
    semantic_layer: Option<ua2_semantics::SemanticLayerRef>,
    pages: Vec<PublicPage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum PublicSceneSchema {
    #[serde(rename = "pliego.document-scene")]
    DocumentScene,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicRequestPage {
    size: PublicPageSize,
    margins_app_units: PublicMargins,
    geometry_authority: GeometryAuthority,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum PublicPageSize {
    Named(NamedPageSize),
    Explicit(ExplicitPageSize),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamedPageSize {
    name: A4Name,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExplicitPageSize {
    width_app_units: i32,
    height_app_units: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum A4Name {
    #[serde(rename = "A4")]
    A4,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum GeometryAuthority {
    #[serde(rename = "request-only-v1")]
    RequestOnlyV1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicMargins {
    top: i32,
    right: i32,
    bottom: i32,
    left: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicPage {
    number: u32,
    style_source: PublicPageStyleSource,
    size_app_units: PublicSize,
    margins_app_units: PublicMargins,
    operations: Vec<PublicOperation>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum PublicPageStyleSource {
    #[serde(rename = "request-defaults")]
    RequestDefaults,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicSize {
    width: i32,
    height: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum PublicOperation {
    Text {
        text: String,
        font: PublicFontInstance,
        font_size_app_units: i32,
        color: PublicColor,
        glyphs: Vec<PublicGlyph>,
    },
    Path {
        bounds: PublicRect,
        data: String,
        fill: PublicColor,
        fill_rule: PublicFillRule,
    },
    Image {
        bounds: PublicRect,
        resource: String,
        media_type: PublicImageMediaType,
    },
    Link {
        bounds: PublicRect,
        target: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicFontInstance {
    resource: String,
    face_index: u32,
    variations: Vec<PublicFontVariation>,
    synthetic_bold: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicFontVariation {
    tag: u32,
    value_f32_bits: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicGlyph {
    id: u32,
    x: i32,
    y: i32,
    advance: i32,
    text_range: PublicTextRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicTextRange {
    start: u32,
    end: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicColor {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum PublicFillRule {
    #[serde(rename = "non-zero")]
    NonZero,
    #[serde(rename = "even-odd")]
    EvenOdd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum PublicImageMediaType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/gif")]
    Gif,
    #[serde(rename = "image/webp")]
    Webp,
}

impl PublicImageMediaType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

pub(crate) fn encode_profile_null_scene<'a>(
    request: &Value,
    capture: &SceneCapture,
    mut resolve_image: impl FnMut(&str) -> Option<&'a [u8]>,
) -> Result<EncodedProfileNullScene, ArtifactError> {
    validate_request(request).map_err(ArtifactError::new)?;
    let request_object =
        closed_object(request, "$", super::TOP_LEVEL_FIELDS).map_err(ArtifactError::new)?;
    if !required(request_object, "$", "profile")
        .map_err(ArtifactError::new)?
        .is_null()
    {
        return Err(ArtifactError::new(
            "profile-null scene encoding requires profile: null",
        ));
    }
    let request_page: PublicRequestPage = serde_json::from_value(
        required(request_object, "$", "page")
            .map_err(ArtifactError::new)?
            .clone(),
    )
    .map_err(|error| ArtifactError::new(format!("cannot bind accepted request page: {error}")))?;
    let (request_width, request_height) = request_page_dimensions(&request_page);

    if !capture.unsupported_events.is_empty() || !capture.text_mapping_gaps.is_empty() {
        // Keep diagnostics bounded by the finite kind set, not document size. The
        // first event/glyph location permits a minimized input to explain a failure
        // without publishing partial scene data or exposing document text.
        let mut kinds = Vec::new();
        for event in &capture.unsupported_events {
            let kind = event.kind.as_str();
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        let mut limitations = Vec::new();
        if let Some(first) = capture.unsupported_events.first() {
            limitations.push(format!(
                "unsupported paint kinds: {} ({} events; first sequence {})",
                kinds.join(", "),
                capture.unsupported_events.len(),
                first.sequence,
            ));
        }
        if let Some(first) = capture.text_mapping_gaps.first() {
            limitations.push(format!(
                "text mapping gaps: {} (first sequence {}, glyph {})",
                capture.text_mapping_gaps.len(),
                first.sequence,
                first.glyph_index,
            ));
        }
        return Err(ArtifactError::new(format!(
            "capture is incomplete: {}",
            limitations.join("; "),
        )));
    }
    if capture.scene.pages.is_empty() {
        return Err(ArtifactError::new(
            "canonical scene requires at least one page",
        ));
    }
    if capture.scene.pages.len() != capture.fixed_point_authority.pages.len() ||
        capture.scene.pages.len() != capture.fixed_point_authority.page_operations.len()
    {
        return Err(ArtifactError::new(
            "fixed-point page authority does not match final scene pages",
        ));
    }

    let font_instances = unique_font_instances(&capture.font_instances)?;
    let font_resources = decoded_font_resources(capture)?;
    let captured_images = captured_image_resources(capture)?;
    let mut resources = BTreeMap::new();
    let mut encoded_font_instances = BTreeMap::new();
    let mut pages = Vec::with_capacity(capture.scene.pages.len());

    for (page_index, ((scene_page, page_authority), operation_authority)) in capture
        .scene
        .pages
        .iter()
        .zip(&capture.fixed_point_authority.pages)
        .zip(&capture.fixed_point_authority.page_operations)
        .enumerate()
    {
        if scene_page.operations.len() != operation_authority.len() {
            return Err(ArtifactError::new(format!(
                "fixed-point operation authority does not match page {}",
                page_index + 1
            )));
        }
        let page_app_units = exact_page(
            page_index,
            page_authority.index,
            page_authority.style_source,
            page_authority.app_units,
            request_width,
            request_height,
            request_page.margins_app_units,
        )?;
        let operations = scene_page
            .operations
            .iter()
            .zip(operation_authority)
            .enumerate()
            .map(|(operation_index, (operation, authority))| {
                encode_operation(
                    page_index,
                    operation_index,
                    operation,
                    authority.as_ref(),
                    &font_instances,
                    &font_resources,
                    &captured_images,
                    &mut resolve_image,
                    &mut resources,
                    &mut encoded_font_instances,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        pages.push(PublicPage {
            number: u32::try_from(page_index + 1)
                .map_err(|_| ArtifactError::new("page count exceeds unsigned 32-bit range"))?,
            style_source: PublicPageStyleSource::RequestDefaults,
            size_app_units: PublicSize {
                width: page_app_units.width,
                height: page_app_units.height,
            },
            margins_app_units: PublicMargins {
                top: page_app_units.margin_top,
                right: page_app_units.margin_right,
                bottom: page_app_units.margin_bottom,
                left: page_app_units.margin_left,
            },
            operations,
        });
    }

    let scene = PublicDocumentScene {
        schema: PublicSceneSchema::DocumentScene,
        version: 2,
        app_units_per_css_px: 60,
        request_page,
        semantic_layer: None,
        pages,
    };
    let mut bytes = serde_json::to_vec(&scene).map_err(|error| {
        ArtifactError::new(format!("cannot serialize canonical scene: {error}"))
    })?;
    bytes.push(b'\n');
    let sha256 = content_address(&bytes);
    Ok(EncodedProfileNullScene {
        bytes,
        sha256,
        media_type: SCENE_MEDIA_TYPE,
        resources,
    })
}

/// Encode the retained author-semantic checkpoint using the same fixed-point
/// public scene as the ordinary codec. This function does not establish PDF/UA
/// conformance; publication still needs evidence for the exact emitted PDF.
pub(crate) fn encode_profile_scene<'a>(
    request: &Value,
    capture: &SceneCapture,
    semantics: &DocumentSemantics,
    resolve_image: impl FnMut(&str) -> Option<&'a [u8]>,
) -> Result<EncodedProfileNullScene, ArtifactError> {
    validate_request(request).map_err(ArtifactError::new)?;
    ua2_semantics::Profile::from_request(&request["profile"])?;
    match capture.document_semantics.as_ref() {
        Some(Ok(retained)) if retained == semantics => {},
        Some(Err(error)) => {
            return Err(ArtifactError::new(format!("retained author semantics were rejected: {error}")));
        },
        _ => return Err(ArtifactError::new("semantic encoding requires the retained author checkpoint")),
    }
    // Reuse the existing ordinary encoder without changing its admission or
    // byte encoding. The private capture scene is never passed to PDF export.
    let mut ordinary_request = request.clone();
    ordinary_request["profile"] = Value::Null;
    let mut encoded = encode_profile_null_scene(&ordinary_request, capture, resolve_image)?;
    let canonical = decode_pdf_adapter_input(&encoded)?;
    let semantic_bytes = ua2_semantics::encode(semantics, &canonical.scene)?;
    let resource = content_address(&semantic_bytes);
    bind_resource(
        &mut encoded.resources,
        &resource,
        DOCUMENT_SEMANTICS_MEDIA_TYPE,
        &semantic_bytes,
        "semantic layer",
    )?;
    let mut public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes)
        .map_err(|error| ArtifactError::new(format!("cannot bind semantic layer: {error}")))?;
    public.semantic_layer = Some(ua2_semantics::SemanticLayerRef::new(resource));
    encoded.bytes = serde_json::to_vec(&public)
        .map_err(|error| ArtifactError::new(format!("cannot encode semantic scene: {error}")))?;
    encoded.bytes.push(b'\n');
    encoded.sha256 = content_address(&encoded.bytes);
    // The public replay is the last admission boundary even for a newly captured
    // checkpoint. No capture-time-only semantics bypass this validation.
    decode_pdf_adapter_input(&encoded)?;
    Ok(encoded)
}

#[derive(Debug)]
struct PdfAdapterInput {
    scene: DocumentScene,
    fonts: BTreeMap<String, PdfFontBinding>,
    semantics: Option<DocumentSemantics>,
    semantic_resource: Option<String>,
}

#[derive(Debug, PartialEq)]
struct PdfFontBinding {
    resource: String,
    face_index: u32,
    variations: Vec<PdfFontVariation>,
    synthetic_bold: bool,
}

/// Render PDF exclusively from the canonical DocumentScene v2 bytes and their exact resource
/// closure. The capture-time floating-point scene is deliberately not an input to this boundary.
pub(crate) fn render_profile_null_pdf(
    encoded: &EncodedProfileNullScene,
) -> Result<Vec<u8>, ArtifactError> {
    let input = decode_pdf_adapter_input(encoded)?;
    if input.semantics.is_some() {
        return Err(ArtifactError::new("semantic scene requires explicit profile PDF export"));
    }
    render_document_pdf(
        &input.scene,
        |identity| {
            let binding = input.fonts.get(identity)?;
            let resource = encoded.resources.get(&binding.resource)?;
            Some(PdfFontResource {
                bytes: &resource.bytes,
                face_index: binding.face_index,
                variations: &binding.variations,
                synthetic_bold: binding.synthetic_bold,
            })
        },
        |resource| {
            encoded
                .resources
                .get(resource)
                .map(|entry| entry.bytes.as_slice())
        },
    )
    .map_err(|error| ArtifactError::new(format!("canonical scene PDF rendering failed: {error}")))
}

/// Replay the exact canonical scene and semantic resource before explicit UA-2
/// export. There is no fallback to the ordinary PDF or capture-time geometry.
pub(crate) fn render_profile_pdf(
    encoded: &EncodedProfileNullScene,
) -> Result<Vec<u8>, ArtifactError> {
    let input = decode_pdf_adapter_input(encoded)?;
    let semantics = input.semantics.as_ref()
        .ok_or_else(|| ArtifactError::new("profile PDF export requires a semantic layer"))?;
    render_document_pdf_ua2_with_semantics(
        &input.scene,
        |identity| {
            let binding = input.fonts.get(identity)?;
            let resource = encoded.resources.get(&binding.resource)?;
            Some(PdfFontResource {
                bytes: &resource.bytes,
                face_index: binding.face_index,
                variations: &binding.variations,
                synthetic_bold: binding.synthetic_bold,
            })
        },
        |resource| encoded.resources.get(resource).map(|entry| entry.bytes.as_slice()),
        semantics,
    )
    .map_err(|error| ArtifactError::new(format!("canonical semantic scene PDF rendering failed: {error}")))
}

/// Identify the semantic resource only after strict canonical scene/resource
/// replay. Evidence resources are separate result authority and must already be
/// verified and removed from this scene-consumed closure by their caller.
pub(crate) fn profile_semantic_resource(
    encoded: &EncodedProfileNullScene,
) -> Result<String, ArtifactError> {
    decode_pdf_adapter_input(encoded)?.semantic_resource
        .ok_or_else(|| ArtifactError::new("profile scene requires a semantic layer"))
}

/// Produce structural native PNG pages from the same strict public v2 bytes and resource
/// closure as PDF. This does not re-enter capture, layout, or text shaping. ADR 0015's
/// one-CSS-pixel mapping and structural-preview limitations still apply; this is not a
/// claim of PDF pixel parity and is deliberately not part of API 2 delivery yet.
pub(crate) fn render_profile_null_preview(
    encoded: &EncodedProfileNullScene,
) -> Result<Vec<Vec<u8>>, ArtifactError> {
    let input = decode_pdf_adapter_input(encoded)?;
    // The strict decoder above establishes canonical bytes and valid positive page
    // boxes. Re-read those integer dimensions for checked ceiling conversion rather
    // than recovering app units from the adapter's floating-point CSS coordinates.
    let public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes)
        .map_err(|error| ArtifactError::new(format!("cannot decode preview geometry: {error}")))?;
    check_preview_geometry_budget(public.pages.iter().map(|page| page.size_app_units))?;
    // Keep exact validated user-space coordinates alive for every resolver borrow.
    // Axis normalization belongs to the font adapter, as in the PDF path; it must
    // not alter the retained scene, infer axes, or merge distinct instance IDs.
    let variations: BTreeMap<_, Vec<_>> = input
        .fonts
        .iter()
        .map(|(identity, binding)| {
            (
                identity.clone(),
                binding
                    .variations
                    .iter()
                    .map(|variation| RasterFontVariation {
                        tag: variation.tag,
                        value: variation.value,
                    })
                    .collect(),
            )
        })
        .collect();
    // Reject unsupported images before rendering any page.
    for resource in encoded.resources.values() {
        if resource.media_type != FONT_MEDIA_TYPE
            && resource.media_type != DOCUMENT_SEMANTICS_MEDIA_TYPE
            && !matches!(resource.media_type, "image/png" | "image/jpeg")
        {
            return Err(ArtifactError::new(format!(
                "canonical scene preview requires PNG or JPEG images, found {}",
                resource.media_type
            )));
        }
    }
    let pages = render_pages_png_with_images(
        &input.scene,
        |identity| {
            let binding = input.fonts.get(identity)?;
            let resource = encoded.resources.get(&binding.resource)?;
            Some(RasterFontResource {
                bytes: &resource.bytes,
                face_index: binding.face_index,
                variations: variations.get(identity)?.as_slice(),
                synthetic_bold: binding.synthetic_bold,
            })
        },
        |resource| {
            encoded
                .resources
                .get(resource)
                .map(|entry| entry.bytes.as_slice())
        },
    )
    .map_err(|error| {
        ArtifactError::new(format!("canonical scene preview rendering failed: {error}"))
    })?;
    check_preview_output_budget(pages.iter().map(|page| page.len() as u64))?;
    Ok(pages)
}

pub(crate) struct ResolutionPreview {
    pub(crate) png: Vec<u8>,
    pub(crate) width: u16,
    pub(crate) height: u16,
}

/// Replay only the selected page with exact fixed-point target extents. Retained
/// scene/resources remain immutable; the raster context applies the native scale.
pub(crate) fn render_profile_null_preview_resolution(
    encoded: &EncodedProfileNullScene,
    page_number: u32,
    scale: u32,
) -> Result<ResolutionPreview, ArtifactError> {
    if !(1..=4).contains(&scale) || page_number == 0 {
        return Err(ArtifactError::new(
            "preview resolution requires page >= 1 and scale 1..4",
        ));
    }
    let public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes)
        .map_err(|error| ArtifactError::new(format!("cannot decode preview geometry: {error}")))?;
    if public.pages.len() > PREVIEW_MAX_PAGES {
        return Err(ArtifactError::new(
            "preview exceeds 100-page admission limit",
        ));
    }
    let page_index = usize::try_from(page_number - 1)
        .map_err(|_| ArtifactError::new("preview page index overflow"))?;
    let page = public
        .pages
        .get(page_index)
        .ok_or_else(|| ArtifactError::new("preview page is outside the retained scene"))?;
    let width = resolution_pixel_extent(page.size_app_units.width, scale)?;
    let height = resolution_pixel_extent(page.size_app_units.height, scale)?;
    if u64::from(width) * u64::from(height) > RESOLUTION_MAX_PAGE_PIXELS {
        return Err(ArtifactError::new(
            "preview resolution exceeds per-page pixel admission limit",
        ));
    }
    // Establish canonical identity, complete resource closure and font-instance
    // authority through exactly the adapter used by the PDF and v1 preview paths.
    let input = decode_pdf_adapter_input(encoded)?;
    let variations: BTreeMap<_, Vec<_>> = input
        .fonts
        .iter()
        .map(|(identity, binding)| {
            (
                identity.clone(),
                binding
                    .variations
                    .iter()
                    .map(|variation| RasterFontVariation {
                        tag: variation.tag,
                        value: variation.value,
                    })
                    .collect(),
            )
        })
        .collect();
    for resource in encoded.resources.values() {
        if resource.media_type != FONT_MEDIA_TYPE
            && resource.media_type != DOCUMENT_SEMANTICS_MEDIA_TYPE
            && !matches!(resource.media_type, "image/png" | "image/jpeg")
        {
            return Err(ArtifactError::new(format!(
                "canonical scene preview requires PNG or JPEG images, found {}",
                resource.media_type
            )));
        }
    }
    let png = render_page_png_with_images_at_resolution(
        &input.scene,
        page_index,
        RasterPageResolution {
            scale,
            width,
            height,
        },
        |identity| {
            let binding = input.fonts.get(identity)?;
            let resource = encoded.resources.get(&binding.resource)?;
            Some(RasterFontResource {
                bytes: &resource.bytes,
                face_index: binding.face_index,
                variations: variations.get(identity)?.as_slice(),
                synthetic_bold: binding.synthetic_bold,
            })
        },
        |resource| {
            encoded
                .resources
                .get(resource)
                .map(|entry| entry.bytes.as_slice())
        },
    )
    .map_err(|error| {
        ArtifactError::new(format!("canonical scene preview rendering failed: {error}"))
    })?;
    check_preview_output_budget([png.len() as u64])?;
    Ok(ResolutionPreview { png, width, height })
}

fn resolution_pixel_extent(app_units: i32, scale: u32) -> Result<u16, ArtifactError> {
    let units = u64::try_from(app_units)
        .ok()
        .filter(|units| *units > 0)
        .ok_or_else(|| ArtifactError::new("preview page extent must be positive"))?;
    if !(1..=4).contains(&scale) {
        return Err(ArtifactError::new("preview resolution scale must be 1..4"));
    }
    let pixels = units
        .checked_mul(u64::from(scale))
        .and_then(|units| units.checked_add(59))
        .ok_or_else(|| ArtifactError::new("preview page extent overflow"))?
        / 60;
    u16::try_from(pixels)
        .map_err(|_| ArtifactError::new("preview page extent exceeds raster u16 limit"))
}

fn preview_pixel_extent(app_units: i32) -> Result<u64, ArtifactError> {
    let units = u64::try_from(app_units)
        .ok()
        .filter(|units| *units > 0)
        .ok_or_else(|| ArtifactError::new("preview page extent must be positive"))?;
    let pixels = units
        .checked_add(59)
        .ok_or_else(|| ArtifactError::new("preview page extent overflow"))?
        / 60;
    if pixels > u64::from(u16::MAX) {
        return Err(ArtifactError::new(
            "preview page extent exceeds raster u16 limit",
        ));
    }
    Ok(pixels)
}

fn check_preview_geometry_budget(
    sizes: impl IntoIterator<Item = PublicSize>,
) -> Result<(), ArtifactError> {
    let mut page_count = 0_usize;
    let mut total_pixels = 0_u64;
    let mut reserved_bytes = 0_u64;
    for size in sizes {
        page_count = page_count
            .checked_add(1)
            .ok_or_else(|| ArtifactError::new("preview page count overflow"))?;
        if page_count > PREVIEW_MAX_PAGES {
            return Err(ArtifactError::new(
                "preview exceeds 100-page admission limit",
            ));
        }
        let pixels = preview_pixel_extent(size.width)?
            .checked_mul(preview_pixel_extent(size.height)?)
            .ok_or_else(|| ArtifactError::new("preview page pixel count overflow"))?;
        if pixels > PREVIEW_MAX_PAGE_PIXELS {
            return Err(ArtifactError::new(
                "preview exceeds per-page pixel admission limit",
            ));
        }
        total_pixels = total_pixels
            .checked_add(pixels)
            .ok_or_else(|| ArtifactError::new("preview total pixel count overflow"))?;
        if total_pixels > PREVIEW_MAX_TOTAL_PIXELS {
            return Err(ArtifactError::new(
                "preview exceeds total pixel admission limit",
            ));
        }
        reserved_bytes = pixels
            .checked_mul(PREVIEW_RESERVED_BYTES_PER_PIXEL)
            .and_then(|bytes| bytes.checked_add(PREVIEW_RESERVED_BYTES_PER_PAGE))
            .and_then(|bytes| reserved_bytes.checked_add(bytes))
            .ok_or_else(|| ArtifactError::new("preview output reservation overflow"))?;
    }
    if reserved_bytes > PREVIEW_MAX_OUTPUT_BYTES {
        return Err(ArtifactError::new(
            "preview exceeds encoded-output reservation limit",
        ));
    }
    Ok(())
}

fn check_preview_output_budget(
    lengths: impl IntoIterator<Item = u64>,
) -> Result<(), ArtifactError> {
    let mut total = 0_u64;
    for length in lengths {
        total = total
            .checked_add(length)
            .ok_or_else(|| ArtifactError::new("preview encoded-output byte count overflow"))?;
        if total > PREVIEW_MAX_OUTPUT_BYTES {
            return Err(ArtifactError::new(
                "preview exceeds actual encoded-output byte limit",
            ));
        }
    }
    Ok(())
}

fn decode_pdf_adapter_input(
    encoded: &EncodedProfileNullScene,
) -> Result<PdfAdapterInput, ArtifactError> {
    if encoded.media_type != SCENE_MEDIA_TYPE {
        return Err(ArtifactError::new(format!(
            "canonical scene has unexpected media type {}",
            encoded.media_type
        )));
    }
    let observed_identity = content_address(&encoded.bytes);
    if encoded.sha256 != observed_identity {
        return Err(ArtifactError::new(format!(
            "canonical scene identity {} does not match retained bytes {observed_identity}",
            encoded.sha256
        )));
    }

    let public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes)
        .map_err(|error| ArtifactError::new(format!("cannot decode canonical scene: {error}")))?;
    let mut canonical = serde_json::to_vec(&public).map_err(|error| {
        ArtifactError::new(format!("cannot re-encode canonical scene: {error}"))
    })?;
    canonical.push(b'\n');
    if canonical != encoded.bytes {
        return Err(ArtifactError::new(
            "canonical scene bytes are not the strict DocumentScene v2 encoding",
        ));
    }

    public_scene_to_pdf_input(&public, &encoded.resources)
}

fn public_scene_to_pdf_input(
    public: &PublicDocumentScene,
    resources: &BTreeMap<String, EncodedResource>,
) -> Result<PdfAdapterInput, ArtifactError> {
    if public.version != 2 {
        return Err(ArtifactError::new(format!(
            "unsupported canonical scene version {}",
            public.version
        )));
    }
    if public.app_units_per_css_px != 60 {
        return Err(ArtifactError::new(format!(
            "unsupported canonical scene app-unit scale {}",
            public.app_units_per_css_px
        )));
    }
    if public.pages.is_empty() {
        return Err(ArtifactError::new(
            "canonical scene requires at least one page",
        ));
    }

    for (resource, body) in resources {
        require_content_address(resource, &body.bytes)?;
        if body.bytes.is_empty() {
            return Err(ArtifactError::new(format!(
                "canonical scene resource {resource} is empty"
            )));
        }
    }

    let (request_width, request_height) = request_page_dimensions(&public.request_page);
    validate_page_box(
        request_width,
        request_height,
        public.request_page.margins_app_units,
        "accepted request page",
    )?;

    let mut required_resources = BTreeMap::<String, &'static str>::new();
    let mut fonts = BTreeMap::<String, PdfFontBinding>::new();
    let mut pages = Vec::with_capacity(public.pages.len());
    for (page_index, source_page) in public.pages.iter().enumerate() {
        let number = u32::try_from(page_index + 1)
            .map_err(|_| ArtifactError::new("canonical scene page count exceeds u32"))?;
        if source_page.number != number {
            return Err(ArtifactError::new(format!(
                "canonical scene page {} has non-sequential number {}",
                page_index + 1,
                source_page.number
            )));
        }
        if source_page.size_app_units.width != request_width ||
            source_page.size_app_units.height != request_height ||
            source_page.margins_app_units != public.request_page.margins_app_units
        {
            return Err(ArtifactError::new(format!(
                "canonical scene page {} does not resolve the accepted request page",
                page_index + 1
            )));
        }
        validate_page_box(
            source_page.size_app_units.width,
            source_page.size_app_units.height,
            source_page.margins_app_units,
            &format!("canonical scene page {}", page_index + 1),
        )?;

        let mut operations = Vec::with_capacity(source_page.operations.len());
        for (operation_index, operation) in source_page.operations.iter().enumerate() {
            let location = format!(
                "canonical scene page {} operation {}",
                page_index + 1,
                operation_index
            );
            operations.push(public_operation_to_pdf(
                operation,
                &location,
                resources,
                &mut required_resources,
                &mut fonts,
            )?);
        }
        pages.push(Page {
            size: Size {
                width: app_units_to_css(source_page.size_app_units.width),
                height: app_units_to_css(source_page.size_app_units.height),
            },
            operations,
        });
    }

    let scene = DocumentScene {
        schema: pliego::SCHEMA.into(),
        version: pliego::SCHEMA_VERSION,
        pages,
    };
    let (semantics, semantic_resource) = match &public.semantic_layer {
        Some(layer) => {
            layer.validate()?;
            require_pdf_resource(
                &layer.resource,
                DOCUMENT_SEMANTICS_MEDIA_TYPE,
                "semantic layer",
                resources,
                &mut required_resources,
            )?;
            let document = ua2_semantics::decode(
                layer,
                &resources[&layer.resource].bytes,
                &scene,
            )?;
            (Some(document), Some(layer.resource.clone()))
        },
        None => (None, None),
    };
    if let Some(resource) = resources
        .keys()
        .find(|resource| !required_resources.contains_key(*resource))
    {
        return Err(ArtifactError::new(format!(
            "canonical scene resource closure contains unreferenced resource {resource}"
        )));
    }
    if resources.len() != required_resources.len() {
        return Err(ArtifactError::new(
            "canonical scene resource closure is incomplete",
        ));
    }

    Ok(PdfAdapterInput {
        scene,
        fonts,
        semantics,
        semantic_resource,
    })
}

fn validate_page_box(
    width: i32,
    height: i32,
    margins: PublicMargins,
    location: &str,
) -> Result<(), ArtifactError> {
    if width <= 0 || height <= 0 {
        return Err(ArtifactError::new(format!(
            "{location} has non-positive fixed-point dimensions"
        )));
    }
    if [margins.top, margins.right, margins.bottom, margins.left]
        .into_iter()
        .any(|margin| margin < 0)
    {
        return Err(ArtifactError::new(format!(
            "{location} has negative fixed-point margins"
        )));
    }
    let inline = width
        .checked_sub(margins.left)
        .and_then(|value| value.checked_sub(margins.right));
    let block = height
        .checked_sub(margins.top)
        .and_then(|value| value.checked_sub(margins.bottom));
    if inline.is_none_or(|value| value <= 0) || block.is_none_or(|value| value <= 0) {
        return Err(ArtifactError::new(format!(
            "{location} has no positive fixed-point content box"
        )));
    }
    Ok(())
}

fn public_operation_to_pdf(
    operation: &PublicOperation,
    location: &str,
    resources: &BTreeMap<String, EncodedResource>,
    required_resources: &mut BTreeMap<String, &'static str>,
    fonts: &mut BTreeMap<String, PdfFontBinding>,
) -> Result<Operation, ArtifactError> {
    match operation {
        PublicOperation::Text {
            text,
            font,
            font_size_app_units,
            color,
            glyphs,
        } => {
            if text.is_empty() || text.len() > u32::MAX as usize {
                return Err(ArtifactError::new(format!(
                    "{location} text is empty or exceeds u32 UTF-8 bytes"
                )));
            }
            if *font_size_app_units <= 0 || glyphs.is_empty() {
                return Err(ArtifactError::new(format!(
                    "{location} has non-positive font size or no glyphs"
                )));
            }
            require_pdf_resource(
                &font.resource,
                FONT_MEDIA_TYPE,
                location,
                resources,
                required_resources,
            )?;
            let mut previous_tag = None;
            let variations = font
                .variations
                .iter()
                .map(|variation| {
                    if previous_tag.is_some_and(|tag| tag >= variation.tag) {
                        return Err(ArtifactError::new(format!(
                            "{location} font variation tags are not strictly ascending"
                        )));
                    }
                    previous_tag = Some(variation.tag);
                    let value = f32::from_bits(variation.value_f32_bits);
                    if !value.is_finite() || (value == 0.0 && value.is_sign_negative()) {
                        return Err(ArtifactError::new(format!(
                            "{location} font variation is not canonical finite binary32"
                        )));
                    }
                    Ok(PdfFontVariation {
                        tag: variation.tag,
                        value,
                    })
                })
                .collect::<Result<Vec<_>, ArtifactError>>()?;
            let identity = pdf_font_identity(font)?;
            let binding = PdfFontBinding {
                resource: font.resource.clone(),
                face_index: font.face_index,
                variations,
                synthetic_bold: font.synthetic_bold,
            };
            if let Some(existing) = fonts.get(&identity) &&
                existing != &binding
            {
                return Err(ArtifactError::new(format!(
                    "{location} font tuple identity collision"
                )));
            }
            fonts.entry(identity.clone()).or_insert(binding);

            let glyphs = glyphs
                .iter()
                .enumerate()
                .map(|(glyph_index, glyph)| {
                    if glyph.id > u32::from(u16::MAX)
                        || glyph.x < 0
                        || glyph.y < 0
                        || glyph.advance < 0
                    {
                        return Err(ArtifactError::new(format!(
                            "{location} glyph {glyph_index} cannot be represented by the PDF backend"
                        )));
                    }
                    validate_text_range(text, glyph.text_range.start, glyph.text_range.end)
                        .map_err(|message| {
                            ArtifactError::new(format!(
                                "{location} glyph {glyph_index} {message}"
                            ))
                        })?;
                    Ok(Glyph {
                        id: glyph.id,
                        x: app_units_to_css(glyph.x),
                        y: app_units_to_css(glyph.y),
                        advance: app_units_to_css(glyph.advance),
                        text_range: Some(Utf8Range {
                            start: glyph.text_range.start,
                            end: glyph.text_range.end,
                        }),
                    })
                })
                .collect::<Result<Vec<_>, ArtifactError>>()?;
            Ok(Operation::Text {
                text: text.clone(),
                font: identity,
                font_size: app_units_to_css(*font_size_app_units),
                color: pdf_color(*color),
                glyphs,
                meta: OperationMeta::default(),
            })
        },
        PublicOperation::Path {
            bounds,
            data,
            fill,
            fill_rule,
        } => {
            validate_pdf_rect(*bounds, false, location)?;
            let expected = rectangle_path(*bounds, location)?;
            if data != &expected {
                return Err(ArtifactError::new(format!(
                    "{location} path data does not match canonical fixed-point bounds"
                )));
            }
            Ok(Operation::Path {
                bounds: pdf_rect(*bounds),
                data: pdf_rectangle_path(*bounds, location)?,
                fill: Some(pdf_color(*fill)),
                fill_rule: match fill_rule {
                    PublicFillRule::NonZero => FillRule::NonZero,
                    PublicFillRule::EvenOdd => FillRule::EvenOdd,
                },
                stroke: None,
                meta: OperationMeta::default(),
            })
        },
        PublicOperation::Image {
            bounds,
            resource,
            media_type,
        } => {
            validate_pdf_rect(*bounds, true, location)?;
            require_pdf_resource(
                resource,
                media_type.as_str(),
                location,
                resources,
                required_resources,
            )?;
            Ok(Operation::Image {
                bounds: pdf_rect(*bounds),
                resource: resource.clone(),
                meta: OperationMeta::default(),
            })
        },
        PublicOperation::Link { bounds, target } => {
            validate_pdf_rect(*bounds, true, location)?;
            if !canonical_link_target(target) {
                return Err(ArtifactError::new(format!(
                    "{location} link target is not canonical"
                )));
            }
            Ok(Operation::Link {
                bounds: pdf_rect(*bounds),
                target: target.clone(),
                meta: OperationMeta::default(),
            })
        },
    }
}

fn require_pdf_resource(
    resource: &str,
    media_type: &'static str,
    location: &str,
    resources: &BTreeMap<String, EncodedResource>,
    required_resources: &mut BTreeMap<String, &'static str>,
) -> Result<(), ArtifactError> {
    let body = resources.get(resource).ok_or_else(|| {
        ArtifactError::new(format!(
            "{location} references missing canonical resource {resource}"
        ))
    })?;
    if body.media_type != media_type {
        return Err(ArtifactError::new(format!(
            "{location} resource {resource} media type {} does not match {media_type}",
            body.media_type
        )));
    }
    if media_type != FONT_MEDIA_TYPE && media_type != DOCUMENT_SEMANTICS_MEDIA_TYPE &&
        image_media_type(&body.bytes).map(PublicImageMediaType::as_str) != Some(media_type)
    {
        return Err(ArtifactError::new(format!(
            "{location} resource {resource} bytes do not match {media_type}"
        )));
    }
    if let Some(existing) = required_resources.insert(resource.to_owned(), media_type) &&
        existing != media_type
    {
        return Err(ArtifactError::new(format!(
            "{location} resource {resource} has conflicting media identities"
        )));
    }
    Ok(())
}

fn pdf_font_identity(font: &PublicFontInstance) -> Result<String, ArtifactError> {
    let tuple = serde_json::to_vec(font)
        .map_err(|error| ArtifactError::new(format!("cannot encode PDF font tuple: {error}")))?;
    Ok(format!("pliego-font-instance:{}", content_address(&tuple)))
}

fn validate_pdf_rect(
    bounds: PublicRect,
    require_area: bool,
    location: &str,
) -> Result<(), ArtifactError> {
    if bounds.x < 0 || bounds.y < 0 || bounds.width < 0 || bounds.height < 0 {
        return Err(ArtifactError::new(format!(
            "{location} has PDF-incompatible negative fixed-point bounds"
        )));
    }
    bounds.x.checked_add(bounds.width).ok_or_else(|| {
        ArtifactError::new(format!("{location} rectangle right edge exceeds i32"))
    })?;
    bounds.y.checked_add(bounds.height).ok_or_else(|| {
        ArtifactError::new(format!("{location} rectangle bottom edge exceeds i32"))
    })?;
    if require_area && (bounds.width == 0 || bounds.height == 0) {
        return Err(ArtifactError::new(format!(
            "{location} has an empty PDF rectangle"
        )));
    }
    Ok(())
}

fn pdf_rect(bounds: PublicRect) -> Rect {
    Rect {
        x: app_units_to_css(bounds.x),
        y: app_units_to_css(bounds.y),
        width: app_units_to_css(bounds.width),
        height: app_units_to_css(bounds.height),
    }
}

fn pdf_rectangle_path(bounds: PublicRect, location: &str) -> Result<String, ArtifactError> {
    let right = bounds.x.checked_add(bounds.width).ok_or_else(|| {
        ArtifactError::new(format!("{location} rectangle right edge exceeds i32"))
    })?;
    let bottom = bounds.y.checked_add(bounds.height).ok_or_else(|| {
        ArtifactError::new(format!("{location} rectangle bottom edge exceeds i32"))
    })?;
    Ok(format!(
        "M {} {} L {} {} L {} {} L {} {} Z",
        app_units_to_css(bounds.x),
        app_units_to_css(bounds.y),
        app_units_to_css(right),
        app_units_to_css(bounds.y),
        app_units_to_css(right),
        app_units_to_css(bottom),
        app_units_to_css(bounds.x),
        app_units_to_css(bottom)
    ))
}

fn pdf_color(color: PublicColor) -> Color {
    Color {
        r: f64::from(color.r) / 255.0,
        g: f64::from(color.g) / 255.0,
        b: f64::from(color.b) / 255.0,
        a: f64::from(color.a) / 255.0,
    }
}

fn app_units_to_css(value: i32) -> f64 {
    f64::from(value) / 60.0
}

fn request_page_dimensions(page: &PublicRequestPage) -> (i32, i32) {
    match page.size {
        PublicPageSize::Named(_) => (47_622, 67_351),
        PublicPageSize::Explicit(ref size) => (size.width_app_units, size.height_app_units),
    }
}

fn exact_page(
    page_index: usize,
    authority_index: usize,
    style_source: Option<CapturedPageStyleSource>,
    app_units: Option<CapturedPageAppUnits>,
    request_width: i32,
    request_height: i32,
    request_margins: PublicMargins,
) -> Result<CapturedPageAppUnits, ArtifactError> {
    if authority_index != page_index ||
        !matches!(style_source, Some(CapturedPageStyleSource::RequestDefaults))
    {
        return Err(ArtifactError::new(format!(
            "page {} lacks request-default fixed-point provenance",
            page_index + 1
        )));
    }
    let page = app_units.ok_or_else(|| {
        ArtifactError::new(format!(
            "page {} lacks fixed-point geometry authority",
            page_index + 1
        ))
    })?;
    if page.width != request_width ||
        page.height != request_height ||
        page.margin_top != request_margins.top ||
        page.margin_right != request_margins.right ||
        page.margin_bottom != request_margins.bottom ||
        page.margin_left != request_margins.left
    {
        return Err(ArtifactError::new(format!(
            "page {} geometry does not resolve the accepted request",
            page_index + 1
        )));
    }
    let expected_inline = page
        .width
        .checked_sub(page.margin_left)
        .and_then(|value| value.checked_sub(page.margin_right));
    let expected_block = page
        .height
        .checked_sub(page.margin_top)
        .and_then(|value| value.checked_sub(page.margin_bottom));
    if page.width <= 0 ||
        page.height <= 0 ||
        expected_inline != Some(page.available_inline_size) ||
        expected_block != Some(page.available_block_size) ||
        page.available_inline_size <= 0 ||
        page.available_block_size <= 0
    {
        return Err(ArtifactError::new(format!(
            "page {} fixed-point content box is invalid",
            page_index + 1
        )));
    }
    Ok(page)
}

#[allow(clippy::too_many_arguments)]
fn encode_operation<'a>(
    page_index: usize,
    operation_index: usize,
    operation: &Operation,
    authority: Option<&CapturedOperationAuthority>,
    font_instances: &BTreeMap<&str, &CapturedFontInstance>,
    font_resources: &BTreeMap<&str, Vec<u8>>,
    captured_images: &BTreeMap<&str, &[u8]>,
    resolve_image: &mut impl FnMut(&str) -> Option<&'a [u8]>,
    resources: &mut BTreeMap<String, EncodedResource>,
    encoded_font_instances: &mut BTreeMap<String, PublicFontInstance>,
) -> Result<PublicOperation, ArtifactError> {
    let location = format!("page {} operation {}", page_index + 1, operation_index);
    let authority = authority.ok_or_else(|| {
        ArtifactError::new(format!("{location} has no exact fixed-point authority"))
    })?;
    match (operation, authority) {
        (
            Operation::Text {
                text,
                font,
                color,
                glyphs,
                ..
            },
            CapturedOperationAuthority::Text {
                font_size_app_units,
                glyphs: exact_glyphs,
            },
        ) => {
            if text.is_empty() || text.len() > u32::MAX as usize {
                return Err(ArtifactError::new(format!(
                    "{location} text is empty or exceeds unsigned 32-bit UTF-8 bytes"
                )));
            }
            if *font_size_app_units <= 0 || glyphs.is_empty() || glyphs.len() != exact_glyphs.len()
            {
                return Err(ArtifactError::new(format!(
                    "{location} has incomplete text fixed-point authority"
                )));
            }
            let instance = font_instances.get(font.as_str()).ok_or_else(|| {
                ArtifactError::new(format!(
                    "{location} references unknown font instance {font}"
                ))
            })?;
            let public_font = if let Some(encoded) = encoded_font_instances.get(font.as_str()) {
                encoded.clone()
            } else {
                let encoded = encode_font(instance, font_resources, resources, &location)?;
                encoded_font_instances.insert(instance.id.clone(), encoded.clone());
                encoded
            };
            let glyphs = glyphs
                .iter()
                .zip(exact_glyphs)
                .enumerate()
                .map(|(glyph_index, (glyph, exact))| {
                    let range = glyph.text_range.ok_or_else(|| {
                        ArtifactError::new(format!(
                            "{location} glyph {glyph_index} lacks a UTF-8 text range"
                        ))
                    })?;
                    validate_text_range(text, range.start, range.end).map_err(|message| {
                        ArtifactError::new(format!("{location} glyph {glyph_index} {message}"))
                    })?;
                    Ok(PublicGlyph {
                        id: glyph.id,
                        x: exact.x,
                        y: exact.y,
                        advance: exact.advance,
                        text_range: PublicTextRange {
                            start: range.start,
                            end: range.end,
                        },
                    })
                })
                .collect::<Result<Vec<_>, ArtifactError>>()?;
            Ok(PublicOperation::Text {
                text: text.clone(),
                font: public_font,
                font_size_app_units: *font_size_app_units,
                color: rgba8(*color, &location)?,
                glyphs,
            })
        },
        (
            Operation::Path {
                fill,
                fill_rule,
                stroke,
                ..
            },
            CapturedOperationAuthority::Bounds(bounds),
        ) => {
            if stroke.is_some() {
                return Err(ArtifactError::new(format!(
                    "{location} lacks exact stroke-width authority"
                )));
            }
            let fill = fill
                .as_ref()
                .ok_or_else(|| ArtifactError::new(format!("{location} path has no fill")))?;
            let bounds = public_rect(*bounds, &location)?;
            Ok(PublicOperation::Path {
                bounds,
                data: rectangle_path(bounds, &location)?,
                fill: rgba8(*fill, &location)?,
                fill_rule: match fill_rule {
                    FillRule::NonZero => PublicFillRule::NonZero,
                    FillRule::EvenOdd => PublicFillRule::EvenOdd,
                },
            })
        },
        (Operation::Image { resource, .. }, CapturedOperationAuthority::Bounds(bounds)) => {
            let bytes = captured_images
                .get(resource.as_str())
                .copied()
                .or_else(|| resolve_image(resource))
                .ok_or_else(|| {
                    ArtifactError::new(format!(
                        "{location} references missing image resource {resource}"
                    ))
                })?;
            let media_type = image_media_type(bytes).ok_or_else(|| {
                ArtifactError::new(format!(
                    "{location} image resource {resource} has unsupported bytes"
                ))
            })?;
            bind_resource(resources, resource, media_type.as_str(), bytes, &location)?;
            Ok(PublicOperation::Image {
                bounds: public_rect(*bounds, &location)?,
                resource: resource.clone(),
                media_type,
            })
        },
        (Operation::Link { target, .. }, CapturedOperationAuthority::Bounds(bounds)) => {
            if !canonical_link_target(target) {
                return Err(ArtifactError::new(format!(
                    "{location} target is not a canonical absolute URL"
                )));
            }
            Ok(PublicOperation::Link {
                bounds: public_rect(*bounds, &location)?,
                target: target.clone(),
            })
        },
        _ => Err(ArtifactError::new(format!(
            "{location} operation kind does not match fixed-point authority"
        ))),
    }
}

fn unique_font_instances(
    instances: &[CapturedFontInstance],
) -> Result<BTreeMap<&str, &CapturedFontInstance>, ArtifactError> {
    let mut result = BTreeMap::new();
    for instance in instances {
        if result.insert(instance.id.as_str(), instance).is_some() {
            return Err(ArtifactError::new(format!(
                "duplicate captured font instance {}",
                instance.id
            )));
        }
    }
    Ok(result)
}

fn decoded_font_resources(
    capture: &SceneCapture,
) -> Result<BTreeMap<&str, Vec<u8>>, ArtifactError> {
    let mut result = BTreeMap::new();
    for resource in &capture.font_resources {
        let bytes = BASE64_STANDARD
            .decode(&resource.bytes_base64)
            .map_err(|error| {
                ArtifactError::new(format!(
                    "cannot decode font resource {}: {error}",
                    resource.resource
                ))
            })?;
        if BASE64_STANDARD.encode(&bytes) != resource.bytes_base64 {
            return Err(ArtifactError::new(format!(
                "font resource {} is not canonical padded base64",
                resource.resource
            )));
        }
        require_content_address(&resource.resource, &bytes)?;
        if result.insert(resource.resource.as_str(), bytes).is_some() {
            return Err(ArtifactError::new(format!(
                "duplicate captured font resource {}",
                resource.resource
            )));
        }
    }
    Ok(result)
}

fn captured_image_resources(
    capture: &SceneCapture,
) -> Result<BTreeMap<&str, &[u8]>, ArtifactError> {
    let mut result = BTreeMap::new();
    for resource in capture
        .canvas_resources
        .iter()
        .chain(&capture.embedded_image_resources)
    {
        require_content_address(&resource.resource, &resource.png)?;
        if let Some(existing) = result.insert(resource.resource.as_str(), resource.png.as_slice()) &&
            existing != resource.png
        {
            return Err(ArtifactError::new(format!(
                "captured image resource {} has conflicting bytes",
                resource.resource
            )));
        }
    }
    Ok(result)
}

fn encode_font(
    instance: &CapturedFontInstance,
    font_resources: &BTreeMap<&str, Vec<u8>>,
    resources: &mut BTreeMap<String, EncodedResource>,
    location: &str,
) -> Result<PublicFontInstance, ArtifactError> {
    let bytes = font_resources
        .get(instance.resource.as_str())
        .ok_or_else(|| {
            ArtifactError::new(format!(
                "{location} font instance references missing resource {}",
                instance.resource
            ))
        })?;
    bind_resource(
        resources,
        &instance.resource,
        FONT_MEDIA_TYPE,
        bytes,
        location,
    )?;
    let mut previous_tag = None;
    let variations = instance
        .variations
        .iter()
        .map(|variation| {
            if previous_tag.is_some_and(|tag| tag >= variation.tag) {
                return Err(ArtifactError::new(format!(
                    "{location} font variation tags are not strictly ascending"
                )));
            }
            previous_tag = Some(variation.tag);
            if !variation.value.is_finite() ||
                (variation.value == 0.0 && variation.value.is_sign_negative())
            {
                return Err(ArtifactError::new(format!(
                    "{location} font variation is not canonical finite binary32"
                )));
            }
            Ok(PublicFontVariation {
                tag: variation.tag,
                value_f32_bits: variation.value.to_bits(),
            })
        })
        .collect::<Result<Vec<_>, ArtifactError>>()?;
    Ok(PublicFontInstance {
        resource: instance.resource.clone(),
        face_index: instance.face_index,
        variations,
        synthetic_bold: instance.synthetic_bold,
    })
}

fn bind_resource(
    resources: &mut BTreeMap<String, EncodedResource>,
    resource: &str,
    media_type: &'static str,
    bytes: &[u8],
    location: &str,
) -> Result<(), ArtifactError> {
    require_content_address(resource, bytes)?;
    if bytes.is_empty() {
        return Err(ArtifactError::new(format!(
            "{location} resource {resource} is empty"
        )));
    }
    let candidate = EncodedResource {
        media_type,
        bytes: bytes.to_vec(),
    };
    if let Some(existing) = resources.get(resource) &&
        existing != &candidate
    {
        return Err(ArtifactError::new(format!(
            "{location} resource {resource} has conflicting bytes or media type"
        )));
    }
    resources.entry(resource.to_owned()).or_insert(candidate);
    Ok(())
}

fn public_rect(bounds: CapturedRectAppUnits, location: &str) -> Result<PublicRect, ArtifactError> {
    if bounds.width < 0 || bounds.height < 0 {
        return Err(ArtifactError::new(format!(
            "{location} has negative fixed-point bounds"
        )));
    }
    Ok(PublicRect {
        x: bounds.x,
        y: bounds.y,
        width: bounds.width,
        height: bounds.height,
    })
}

fn rectangle_path(bounds: PublicRect, location: &str) -> Result<String, ArtifactError> {
    let right = bounds.x.checked_add(bounds.width).ok_or_else(|| {
        ArtifactError::new(format!("{location} rectangle right edge exceeds i32"))
    })?;
    let bottom = bounds.y.checked_add(bounds.height).ok_or_else(|| {
        ArtifactError::new(format!("{location} rectangle bottom edge exceeds i32"))
    })?;
    Ok(format!(
        "M {} {} L {} {} L {} {} L {} {} Z",
        bounds.x, bounds.y, right, bounds.y, right, bottom, bounds.x, bottom
    ))
}

fn rgba8(color: Color, location: &str) -> Result<PublicColor, ArtifactError> {
    let channel = |value: f64| {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(ArtifactError::new(format!(
                "{location} has a color channel outside [0, 1]"
            )));
        }
        Ok((value * 255.0).round() as u8)
    };
    Ok(PublicColor {
        r: channel(color.r)?,
        g: channel(color.g)?,
        b: channel(color.b)?,
        a: channel(color.a)?,
    })
}

fn validate_text_range(text: &str, start: u32, end: u32) -> Result<(), &'static str> {
    let start = usize::try_from(start).map_err(|_| "range start does not fit usize")?;
    let end = usize::try_from(end).map_err(|_| "range end does not fit usize")?;
    if start >= end || end > text.len() {
        return Err("range is empty or outside UTF-8 text");
    }
    if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return Err("range is not on UTF-8 boundaries");
    }
    Ok(())
}

fn image_media_type(bytes: &[u8]) -> Option<PublicImageMediaType> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(PublicImageMediaType::Png)
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(PublicImageMediaType::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(PublicImageMediaType::Gif)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(PublicImageMediaType::Webp)
    } else {
        None
    }
}

fn canonical_link_target(target: &str) -> bool {
    if target.len() > 8_192 ||
        !target.is_ascii() ||
        target.ends_with(['?', '#']) ||
        !canonical_percent_encoding(target)
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(target) else {
        return false;
    };
    if parsed.as_str() != target {
        return false;
    }
    match parsed.scheme() {
        "http" | "https" => {
            parsed.host_str().is_some() &&
                parsed.username().is_empty() &&
                parsed.password().is_none() &&
                parsed.path().starts_with('/') &&
                decoded_path_has_no_dot_segments(parsed.path())
        },
        "mailto" => {
            if parsed.host_str().is_some() || parsed.fragment().is_some() {
                return false;
            }
            let Some((local, domain)) = parsed.path().rsplit_once('@') else {
                return false;
            };
            !local.is_empty() && !domain.is_empty() && domain == domain.to_ascii_lowercase()
        },
        _ => false,
    }
}

fn decoded_path_has_no_dot_segments(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut segment = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let decoded = if bytes[index] == b'%' {
            let Some(high) = bytes.get(index + 1).and_then(|byte| hex_nibble(*byte)) else {
                return false;
            };
            let Some(low) = bytes.get(index + 2).and_then(|byte| hex_nibble(*byte)) else {
                return false;
            };
            index += 3;
            high * 16 + low
        } else {
            let decoded = bytes[index];
            index += 1;
            decoded
        };
        if decoded == b'/' {
            if segment == b"." || segment == b".." {
                return false;
            }
            segment.clear();
        } else {
            segment.push(decoded);
        }
    }
    segment != b"." && segment != b".."
}

fn canonical_percent_encoding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        let Some((&high, rest)) = bytes.get(index + 1).zip(bytes.get(index + 2..)) else {
            return false;
        };
        let Some(&low) = rest.first() else {
            return false;
        };
        let Some(decoded) = hex_nibble(high).and_then(|high| {
            hex_nibble(low).map(|low| high.saturating_mul(16).saturating_add(low))
        }) else {
            return false;
        };
        if decoded.is_ascii_alphanumeric() || b"-._~".contains(&decoded) {
            return false;
        }
        index += 3;
    }
    true
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn require_content_address(resource: &str, bytes: &[u8]) -> Result<(), ArtifactError> {
    if resource != content_address(bytes) {
        return Err(ArtifactError::new(format!(
            "resource {resource} does not match retained bytes"
        )));
    }
    Ok(())
}

fn content_address(bytes: &[u8]) -> String {
    format!("sha256:{}", hex_lower(&Sha256::digest(bytes)))
}

#[cfg(test)]
mod tests {
    use pliego::capture::{
        CapturedFixedPointAuthority, CapturedFontResource, CapturedFontVariation,
        CapturedGlyphAppUnits, CapturedPageAuthority,
    };
    use pliego::hybrid_canvas::CanvasResource;
    use pliego::{DocumentScene, Glyph, OperationMeta, Page, Rect, Size, Stroke, Utf8Range};

    use super::*;

    /// Trusted retained-corpus diagnosis only. This is not a public preview profile
    /// and cannot qualify the ordinary 96 DPI product gate.
    #[test]
    #[ignore = "requires explicit retained input and fresh output diagnostic paths"]
    fn diagnostic_symmetric_coverage() {
        use std::fs;
        use std::path::PathBuf;
        use vello_cpu::kurbo::{Affine, BezPath};

        let input_path = PathBuf::from(
            std::env::var_os("PLIEGO_DIAGNOSTIC_INPUT")
                .expect("PLIEGO_DIAGNOSTIC_INPUT is required"),
        );
        let output_path = PathBuf::from(
            std::env::var_os("PLIEGO_DIAGNOSTIC_OUTPUT")
                .expect("PLIEGO_DIAGNOSTIC_OUTPUT is required"),
        );
        assert!(!output_path.exists(), "diagnostic output must be fresh");
        assert_eq!(input_path.file_name(), Some(std::ffi::OsStr::new("input")));
        // Match production authority: the job root has a protected private DACL;
        // input inherits it and must be bound through that protected parent.
        let job = crate::session::BoundDirectory::open_private(
            input_path.parent().expect("input must have a job parent").to_path_buf(),
        ).unwrap();
        let bound = job.open_child(std::ffi::OsStr::new("input")).unwrap();
        let manifest = fs::read(input_path.join("bundle.json")).unwrap();
        let manifest_hash = content_address(&manifest);
        let (encoded, source) =
            super::super::preview::load_bundle_for_diagnostic(&bound, &manifest_hash).unwrap();
        // Exercise normal admission on the exact retained input before allowing
        // this separate, scale-aware trusted-corpus diagnostic budget.
        let public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes).unwrap();
        check_preview_geometry_budget(public.pages.iter().map(|page| page.size_app_units)).unwrap();
        let mut input = decode_pdf_adapter_input(&encoded).unwrap();
        assert!(input.scene.pages.len() <= 13, "diagnostic page limit");
        assert!(input.fonts.values().all(|font| font.variations.is_empty()));
        assert!(
            encoded
                .resources
                .values()
                .all(|resource| resource.media_type == FONT_MEDIA_TYPE
                    || resource.media_type == "image/png")
        );
        let mut total_pixels = 0_u64;
        for page in &mut input.scene.pages {
            // Preserve the exact physical extent and its paint clip. Paper-edge
            // padding belongs outside rendering, identically for native and PDF.
            page.size.width *= 4.0;
            page.size.height *= 4.0;
            assert!(page.size.width.ceil() <= f64::from(u16::MAX));
            assert!(page.size.height.ceil() <= f64::from(u16::MAX));
            let pixels = (page.size.width.ceil() as u64)
                .checked_mul(page.size.height.ceil() as u64)
                .unwrap();
            assert!(pixels <= 16_000_000, "diagnostic per-page pixel limit");
            total_pixels = total_pixels.checked_add(pixels).unwrap();
            assert!(total_pixels <= 200_000_000, "diagnostic total pixel limit");
            let scale_rect = |rect: &mut Rect| {
                rect.x *= 4.0;
                rect.y *= 4.0;
                rect.width *= 4.0;
                rect.height *= 4.0;
            };
            for operation in &mut page.operations {
                match operation {
                    Operation::Text {
                        font_size, glyphs, ..
                    } => {
                        *font_size *= 4.0;
                        for glyph in glyphs {
                            glyph.x *= 4.0;
                            glyph.y *= 4.0;
                            glyph.advance *= 4.0;
                        }
                    },
                    Operation::Path {
                        bounds,
                        data,
                        stroke,
                        ..
                    } => {
                        scale_rect(bounds);
                        let path = BezPath::from_svg(data).unwrap();
                        *data = (Affine::scale(4.0) * path).to_svg();
                        if let Some(stroke) = stroke {
                            stroke.width *= 4.0;
                        }
                    },
                    Operation::Image { bounds, .. } | Operation::Link { bounds, .. } => {
                        scale_rect(bounds);
                    },
                }
            }
        }
        let pages = render_pages_png_with_images(
            &input.scene,
            |identity| {
                let font = input.fonts.get(identity)?;
                Some(RasterFontResource {
                    bytes: &encoded.resources.get(&font.resource)?.bytes,
                    face_index: font.face_index,
                    variations: &[],
                    synthetic_bold: font.synthetic_bold,
                })
            },
            |resource| {
                encoded
                    .resources
                    .get(resource)
                    .map(|entry| entry.bytes.as_slice())
            },
        )
        .unwrap();
        fs::create_dir(&output_path).unwrap();
        let mut descriptors = Vec::new();
        for (index, bytes) in pages.iter().enumerate() {
            let name = format!("page-{:04}-384.png", index + 1);
            fs::write(output_path.join(&name), bytes).unwrap();
            descriptors.push(serde_json::json!({
                "page": index + 1, "path": name, "sha256": content_address(bytes),
                "bytes": bytes.len(), "width": input.scene.pages[index].size.width.ceil() as u64,
                "height": input.scene.pages[index].size.height.ceil() as u64,
                "physical_scaled_width": input.scene.pages[index].size.width,
                "physical_scaled_height": input.scene.pages[index].size.height,
            }));
        }
        let report = serde_json::json!({
            "schema": "pliego.diagnostic-symmetric-coverage", "version": 1,
            "diagnostic_only": true, "native_scale": 4, "comparison_dpi": 96,
            "source": source, "source_commit": option_env!("PLIEGO_SOURCE_COMMIT"),
            "test_binary_sha256": content_address(&fs::read(std::env::current_exe().unwrap()).unwrap()),
            "paper_padding": "external only: pad native AND PDF from ceil(original CSS extent * 4) to ceil(original CSS extent) * 4; white right/bottom only",
            "comparison_required": "native AND PDF preserve physical scaled extent and exact paint clip; identical external white padding, then RGB BOX 4:1 on BOTH",
            "total_pixels": total_pixels, "pages": descriptors,
        });
        fs::write(
            output_path.join("diagnostic.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        )
        .unwrap();
    }

    const FONT_RESOURCE: &str =
        "sha256:bf0cf8c8fff21d37f18617edb5677ed60cd2ea9dae07bfc8571d9f11da706a00";
    const IMAGE_RESOURCE: &str =
        "sha256:2fae544893c4d6cdb5e76b60c9a0395b828b2b76a9bdbcd498b2392d9179758a";
    const FONT_BYTES: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/api2/fixtures/delivery/resources/bf0cf8c8fff21d37f18617edb5677ed60cd2ea9dae07bfc8571d9f11da706a00"
    ));
    const IMAGE_BYTES: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/api2/fixtures/delivery/resources/2fae544893c4d6cdb5e76b60c9a0395b828b2b76a9bdbcd498b2392d9179758a"
    ));
    const REQUEST: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/api2/goldens/accepted/render-request.a4.json"
    ));
    const PDF_FONT_BYTES: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/text-scene/Ahem.ttf"
    ));
    const EXPECTED_SCENE: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/api2/fixtures/delivery/scene.json"
    ));

    fn fixture_capture() -> SceneCapture {
        let page = CapturedPageAppUnits {
            width: 47_622,
            height: 67_351,
            margin_top: 2_880,
            margin_right: 2_880,
            margin_bottom: 2_880,
            margin_left: 2_880,
            available_inline_size: 41_862,
            available_block_size: 61_591,
        };
        let bounds = |x, y, width, height| CapturedRectAppUnits {
            x,
            y,
            width,
            height,
        };
        SceneCapture {
            scene: DocumentScene {
                schema: pliego::SCHEMA.into(),
                version: pliego::SCHEMA_VERSION,
                pages: vec![Page {
                    size: Size {
                        width: 47_622.0 / 60.0,
                        height: 67_351.0 / 60.0,
                    },
                    operations: vec![
                        Operation::Text {
                            text: "Invoice".into(),
                            font: "internal-font-instance".into(),
                            font_size: 18.0,
                            color: Color::default(),
                            glyphs: vec![Glyph {
                                id: 42,
                                x: 48.0,
                                y: 72.0,
                                advance: 54.0,
                                text_range: Some(Utf8Range { start: 0, end: 7 }),
                            }],
                            meta: OperationMeta::default(),
                        },
                        Operation::Path {
                            bounds: Rect {
                                x: 48.0,
                                y: 96.0,
                                width: 697.7,
                                height: 1.0,
                            },
                            data: "legacy-float-path-is-not-authority".into(),
                            fill: Some(Color {
                                r: 64.0 / 255.0,
                                g: 64.0 / 255.0,
                                b: 64.0 / 255.0,
                                a: 1.0,
                            }),
                            fill_rule: FillRule::NonZero,
                            stroke: None,
                            meta: OperationMeta::default(),
                        },
                        Operation::Image {
                            bounds: Rect {
                                x: 48.0,
                                y: 120.0,
                                width: 64.0,
                                height: 64.0,
                            },
                            resource: IMAGE_RESOURCE.into(),
                            meta: OperationMeta::default(),
                        },
                        Operation::Link {
                            bounds: Rect {
                                x: 48.0,
                                y: 200.0,
                                width: 120.0,
                                height: 18.0,
                            },
                            target: "https://example.test/invoices/42".into(),
                            meta: OperationMeta::default(),
                        },
                    ],
                }],
            },
            fixed_point_authority: CapturedFixedPointAuthority {
                pages: vec![CapturedPageAuthority {
                    index: 0,
                    style_source: Some(CapturedPageStyleSource::RequestDefaults),
                    app_units: Some(page),
                }],
                page_operations: vec![vec![
                    Some(CapturedOperationAuthority::Text {
                        font_size_app_units: 1_080,
                        glyphs: vec![CapturedGlyphAppUnits {
                            x: 2_880,
                            y: 4_320,
                            advance: 3_240,
                        }],
                    }),
                    Some(CapturedOperationAuthority::Bounds(bounds(
                        2_880, 5_760, 41_862, 60,
                    ))),
                    Some(CapturedOperationAuthority::Bounds(bounds(
                        2_880, 7_200, 3_840, 3_840,
                    ))),
                    Some(CapturedOperationAuthority::Bounds(bounds(
                        2_880, 12_000, 7_200, 1_080,
                    ))),
                ]],
            },
            canvas_resources: vec![CanvasResource {
                resource: IMAGE_RESOURCE.into(),
                png: IMAGE_BYTES.to_vec(),
            }],
            embedded_image_resources: vec![],
            canvas_diagnostics: vec![],
            font_resources: vec![CapturedFontResource {
                resource: FONT_RESOURCE.into(),
                bytes_base64: BASE64_STANDARD.encode(FONT_BYTES),
            }],
            font_instances: vec![CapturedFontInstance {
                id: "internal-font-instance".into(),
                resource: FONT_RESOURCE.into(),
                face_index: 2,
                variations: vec![CapturedFontVariation {
                    tag: 2_003_265_652,
                    value: f32::from_bits(1_137_180_672),
                }],
                synthetic_bold: true,
            }],
            font_selections: vec![],
            font_warnings: vec![],
            unsupported_events: vec![],
            text_mapping_gaps: vec![],
            document_semantics: None,
        }
    }

    fn renderable_encoded_scene() -> EncodedProfileNullScene {
        let mut capture = fixture_capture();
        let font_resource = content_address(PDF_FONT_BYTES);
        capture.font_resources = vec![CapturedFontResource {
            resource: font_resource.clone(),
            bytes_base64: BASE64_STANDARD.encode(PDF_FONT_BYTES),
        }];
        capture.font_instances[0].resource = font_resource;
        capture.font_instances[0].face_index = 0;
        capture.font_instances[0].variations.clear();
        capture.font_instances[0].synthetic_bold = false;
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        encode_profile_null_scene(&request, &capture, |_| None).unwrap()
    }

    fn replace_public_scene(encoded: &mut EncodedProfileNullScene, public: &PublicDocumentScene) {
        encoded.bytes = serde_json::to_vec(public).unwrap();
        encoded.bytes.push(b'\n');
        encoded.sha256 = content_address(&encoded.bytes);
    }

    fn semantic_capture() -> (SceneCapture, DocumentSemantics) {
        use pliego::semantics::{
            SemanticArtifact, SemanticArtifactKind, SemanticContentRef, SemanticItem,
            SemanticNode, SemanticRole,
        };
        let mut capture = fixture_capture();
        // Links are outside the admitted author vocabulary. Keep one text,
        // one explicit decoration and one image with an authored alternative.
        capture.scene.pages[0].operations.truncate(3);
        capture.fixed_point_authority.page_operations[0].truncate(3);
        let font_resource = content_address(PDF_FONT_BYTES);
        capture.font_resources = vec![CapturedFontResource {
            resource: font_resource.clone(),
            bytes_base64: BASE64_STANDARD.encode(PDF_FONT_BYTES),
        }];
        capture.font_instances[0].resource = font_resource;
        capture.font_instances[0].face_index = 0;
        capture.font_instances[0].variations.clear();
        capture.font_instances[0].synthetic_bold = false;
        let reference = |operation_index| SemanticContentRef { page_index: 0, operation_index };
        let semantics = DocumentSemantics {
            title: "Canonical semantic checkpoint".into(),
            language: "en".into(),
            nodes: vec![
                SemanticNode {
                    id: 0, parent: None, role: SemanticRole::Paragraph,
                    items: vec![SemanticItem::Content(reference(0))],
                },
                SemanticNode {
                    id: 1, parent: None, role: SemanticRole::Figure { alt: "Caf\u{e9} mark".into() },
                    items: vec![SemanticItem::Content(reference(2))],
                },
            ],
            artifacts: vec![SemanticArtifact { reference: reference(1), kind: SemanticArtifactKind::Decoration }],
        };
        capture.document_semantics = Some(Ok(semantics.clone()));
        (capture, semantics)
    }

    fn semantic_request() -> Value {
        let mut request: Value = serde_json::from_slice(REQUEST).unwrap();
        request["profile"] = serde_json::json!({"schema":"pliego.profile.pdfua2-2024","version":1});
        request
    }

    fn semantic_encoded_scene() -> EncodedProfileNullScene {
        let (capture, semantics) = semantic_capture();
        encode_profile_scene(&semantic_request(), &capture, &semantics, |_| None).unwrap()
    }

    fn replace_semantic_bytes(encoded: &mut EncodedProfileNullScene, bytes: Vec<u8>) {
        let mut public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes).unwrap();
        let layer = public.semantic_layer.as_mut().unwrap();
        encoded.resources.remove(&layer.resource).unwrap();
        layer.resource = content_address(&bytes);
        encoded.resources.insert(layer.resource.clone(), EncodedResource {
            media_type: DOCUMENT_SEMANTICS_MEDIA_TYPE, bytes,
        });
        replace_public_scene(encoded, &public);
    }

    #[test]
    fn semantic_profile_requires_exact_profile_and_retained_author_checkpoint() {
        let (mut capture, semantics) = semantic_capture();
        let mut request = semantic_request();
        assert!(encode_profile_null_scene(&request, &capture, |_| None).is_err());
        request["profile"]["version"] = Value::from(2);
        assert!(encode_profile_scene(&request, &capture, &semantics, |_| None).is_err());
        request["profile"] = Value::Null;
        assert!(encode_profile_scene(&request, &capture, &semantics, |_| None).is_err());
        capture.document_semantics = None;
        assert!(encode_profile_scene(&semantic_request(), &capture, &semantics, |_| None).is_err());
        capture.document_semantics = Some(Ok(semantics.clone()));
        let mut changed = semantics.clone();
        changed.title.push_str(" changed");
        assert!(encode_profile_scene(&semantic_request(), &capture, &changed, |_| None).is_err());
    }

    #[test]
    fn semantic_profile_replays_actual_model_from_exact_public_resource_closure() {
        let encoded = semantic_encoded_scene();
        let public: Value = serde_json::from_slice(&encoded.bytes).unwrap();
        let resource = profile_semantic_resource(&encoded).unwrap();
        assert_eq!(public["semantic_layer"], serde_json::json!({
            "schema":"pliego.document-semantics.pdfua2-2024", "version":1,
            "profile":{"schema":"pliego.profile.pdfua2-2024","version":1},
            "resource":resource, "media_type":DOCUMENT_SEMANTICS_MEDIA_TYPE,
        }));
        let body = &encoded.resources[&resource];
        assert_eq!(content_address(&body.bytes), resource);
        assert_eq!(body.media_type, DOCUMENT_SEMANTICS_MEDIA_TYPE);
        assert!(body.bytes.ends_with(b"\n"));
        let resource_json: Value = serde_json::from_slice(&body.bytes).unwrap();
        assert_eq!(resource_json["document"]["nodes"][1]["role"]["alt"], "Caf\u{e9} mark");
        assert_eq!(decode_pdf_adapter_input(&encoded).unwrap().semantics, Some(semantic_capture().1));
        assert!(render_profile_null_pdf(&encoded).is_err());
        assert!(render_profile_pdf(&renderable_encoded_scene()).is_err());
    }

    #[test]
    fn semantic_profile_rejects_missing_forged_extra_or_wrong_media_resources() {
        let encoded = semantic_encoded_scene();
        let resource = profile_semantic_resource(&encoded).unwrap();
        let mut missing = encoded.clone();
        missing.resources.remove(&resource);
        assert!(decode_pdf_adapter_input(&missing).is_err());
        let mut forged = encoded.clone();
        forged.resources.get_mut(&resource).unwrap().bytes.push(b' ');
        assert!(decode_pdf_adapter_input(&forged).is_err());
        let mut wrong_media = encoded.clone();
        wrong_media.resources.get_mut(&resource).unwrap().media_type = FONT_MEDIA_TYPE;
        assert!(decode_pdf_adapter_input(&wrong_media).is_err());
        let mut extra = encoded.clone();
        extra.resources.insert(content_address(b"{}\n"), EncodedResource {
            media_type: DOCUMENT_SEMANTICS_MEDIA_TYPE, bytes: b"{}\n".to_vec(),
        });
        assert!(decode_pdf_adapter_input(&extra).is_err());
    }

    #[test]
    fn semantic_profile_rehash_cannot_hide_noncanonical_unknown_or_invalid_model() {
        let encoded = semantic_encoded_scene();
        let resource = profile_semantic_resource(&encoded).unwrap();
        let original = String::from_utf8(encoded.resources[&resource].bytes.clone()).unwrap();
        let mut whitespace = encoded.clone();
        replace_semantic_bytes(&mut whitespace, format!(" {original}").into_bytes());
        assert!(decode_pdf_adapter_input(&whitespace).unwrap_err().to_string().contains("not canonical"));
        let mut unknown = encoded.clone();
        replace_semantic_bytes(&mut unknown, original.replacen('{', "{\"unexpected\":true,", 1).into_bytes());
        assert!(decode_pdf_adapter_input(&unknown).unwrap_err().to_string().contains("cannot decode semantic resource"));
        let mut invalid = encoded.clone();
        let bad_reference = original.replacen("\"operation_index\":0", "\"operation_index\":99", 1);
        assert_ne!(bad_reference, original);
        replace_semantic_bytes(&mut invalid, bad_reference.into_bytes());
        assert!(decode_pdf_adapter_input(&invalid).unwrap_err().to_string().contains("does not match canonical scene"));
        // Preview validates the same model before entering the raster backend.
        assert!(render_profile_null_preview(&invalid).is_err());
    }

    #[test]
    fn semantic_profile_rejects_layer_and_resource_version_mismatches() {
        let encoded = semantic_encoded_scene();
        let resource = profile_semantic_resource(&encoded).unwrap();
        let original = String::from_utf8(encoded.resources[&resource].bytes.clone()).unwrap();
        let mut wrong_resource = encoded.clone();
        replace_semantic_bytes(&mut wrong_resource, original.replacen("\"version\":1", "\"version\":2", 1).into_bytes());
        assert!(decode_pdf_adapter_input(&wrong_resource).unwrap_err().to_string().contains("profile/version differ"));
        let mut wrong_layer = encoded.clone();
        let mut public: PublicDocumentScene = serde_json::from_slice(&wrong_layer.bytes).unwrap();
        let mut layer = serde_json::to_value(public.semantic_layer.as_ref().unwrap()).unwrap();
        layer["version"] = Value::from(2);
        public.semantic_layer = Some(serde_json::from_value(layer).unwrap());
        replace_public_scene(&mut wrong_layer, &public);
        assert!(decode_pdf_adapter_input(&wrong_layer).unwrap_err().to_string().contains("semantic layer version"));
    }

    #[test]
    fn semantic_profile_pdf_and_preview_use_the_same_public_scene() {
        let encoded = semantic_encoded_scene();
        let pdf = render_profile_pdf(&encoded).unwrap();
        assert!(pdf.starts_with(b"%PDF-2.0"));
        let (capture, _) = semantic_capture();
        let ordinary = encode_profile_null_scene(
            &serde_json::from_slice::<Value>(REQUEST).unwrap(), &capture, |_| None,
        ).unwrap();
        assert_eq!(render_profile_null_preview(&encoded).unwrap(), render_profile_null_preview(&ordinary).unwrap());
    }

    #[test]
    fn preview_admission_uses_checked_integer_ceiling_without_raster_allocations() {
        assert_eq!(preview_pixel_extent(1).unwrap(), 1);
        assert_eq!(preview_pixel_extent(60).unwrap(), 1);
        assert_eq!(preview_pixel_extent(61).unwrap(), 2);
        for extent in [-1, 0, i32::MAX] {
            assert!(preview_pixel_extent(extent).is_err());
        }
        let tiny = PublicSize {
            width: 60,
            height: 60,
        };
        assert!(check_preview_geometry_budget(std::iter::repeat_n(tiny, 100)).is_ok());
        assert!(
            check_preview_geometry_budget(std::iter::repeat_n(tiny, 101))
                .unwrap_err()
                .to_string()
                .contains("100-page")
        );
        let maximum = PublicSize {
            width: 120_000,
            height: 120_000,
        };
        assert!(check_preview_geometry_budget([maximum]).is_ok());
        let over_page = PublicSize {
            width: 120_001,
            ..maximum
        };
        assert!(check_preview_geometry_budget([over_page])
            .unwrap_err()
            .to_string()
            .contains("per-page pixel"));
        assert!(
            check_preview_geometry_budget(std::iter::repeat_n(maximum, 26))
                .unwrap_err()
                .to_string()
                .contains("total pixel")
        );
        assert!(
            check_preview_geometry_budget(std::iter::repeat_n(maximum, 4))
                .unwrap_err()
                .to_string()
                .contains("encoded-output reservation")
        );
    }

    #[test]
    fn resolution_admission_uses_exact_integer_scaled_extents() {
        for scale in 1..=4 {
            assert_eq!(resolution_pixel_extent(60, scale).unwrap(), scale as u16);
            assert_eq!(
                resolution_pixel_extent(61, scale).unwrap(),
                scale as u16 + 1
            );
            assert_eq!(
                resolution_pixel_extent(20, scale).unwrap(),
                (scale as u16).div_ceil(3)
            );
        }
        for extent in [-1, 0, i32::MAX] {
            assert!(resolution_pixel_extent(extent, 4).is_err());
        }
        for scale in [0, 5, u32::MAX] {
            assert!(resolution_pixel_extent(60, scale).is_err());
        }
    }

    #[test]
    fn resolution_adapter_selects_native_page_and_preserves_retained_authority() {
        let mut encoded = renderable_encoded_scene();
        let mut public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes).unwrap();
        let mut second = public.pages[0].clone();
        second.number = 2;
        public.pages.push(second);
        replace_public_scene(&mut encoded, &public);
        let retained = encoded.clone();
        let ordinary = render_profile_null_preview(&encoded).unwrap();
        let first = render_profile_null_preview_resolution(&encoded, 1, 1).unwrap();
        assert_eq!(first.png, ordinary[0]);
        let second = render_profile_null_preview_resolution(&encoded, 2, 3).unwrap();
        assert_eq!(
            u64::from(second.width),
            (u64::try_from(public.pages[1].size_app_units.width).unwrap() * 3).div_ceil(60)
        );
        assert_eq!(
            u64::from(second.height),
            (u64::try_from(public.pages[1].size_app_units.height).unwrap() * 3).div_ceil(60)
        );
        assert_eq!(
            second.png,
            render_profile_null_preview_resolution(&encoded, 2, 3)
                .unwrap()
                .png
        );
        assert_eq!(encoded, retained);
        assert!(render_profile_null_preview_resolution(&encoded, 0, 1).is_err());
        assert!(render_profile_null_preview_resolution(&encoded, 3, 1).is_err());
        assert!(render_profile_null_preview_resolution(&encoded, 1, 5).is_err());
        let mut changed = encoded.clone();
        changed.bytes.push(b' ');
        assert!(render_profile_null_preview_resolution(&changed, 1, 1).is_err());
    }

    #[test]
    fn preview_actual_output_bytes_have_an_independent_aggregate_limit() {
        assert!(check_preview_output_budget([PREVIEW_MAX_OUTPUT_BYTES]).is_ok());
        assert!(check_preview_output_budget([PREVIEW_MAX_OUTPUT_BYTES, 1])
            .unwrap_err()
            .to_string()
            .contains("actual encoded-output byte limit"));
        assert!(check_preview_output_budget([u64::MAX]).is_err());
    }

    #[test]
    fn preview_adapter_renders_all_canonical_pages_repeatably() {
        let mut encoded = renderable_encoded_scene();
        let mut public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes).unwrap();
        let mut second = public.pages[0].clone();
        second.number = 2;
        public.pages.push(second);
        replace_public_scene(&mut encoded, &public);
        let retained = encoded.clone();
        let pages = render_profile_null_preview(&encoded).unwrap();
        assert_eq!(pages.len(), 2);
        assert!(pages[0].starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(pages[0], pages[1]);
        assert_eq!(pages, render_profile_null_preview(&encoded).unwrap());
        assert_eq!(encoded, retained);

        // The adapter must preserve the exact font binding, including synthetic bold.
        let PublicOperation::Text { font, .. } = &mut public.pages[0].operations[0] else {
            unreachable!();
        };
        font.synthetic_bold = true;
        replace_public_scene(&mut encoded, &public);
        let bold = render_profile_null_preview(&encoded).unwrap();
        assert_ne!(bold[0], pages[0]);
        assert_eq!(bold[1], pages[1]);
    }

    #[test]
    fn preview_adapter_rejects_tampering_and_noncanonical_bytes() {
        let encoded = renderable_encoded_scene();
        let mut changed = encoded.clone();
        changed.bytes.push(b' ');
        assert!(
            render_profile_null_preview(&changed)
                .unwrap_err()
                .to_string()
                .contains("does not match retained bytes")
        );
        changed.sha256 = content_address(&changed.bytes);
        assert!(
            render_profile_null_preview(&changed)
                .unwrap_err()
                .to_string()
                .contains("not the strict DocumentScene v2 encoding")
        );
        let mut forged = encoded.clone();
        forged
            .resources
            .get_mut(IMAGE_RESOURCE)
            .unwrap()
            .bytes
            .push(0);
        assert!(
            render_profile_null_preview(&forged)
                .unwrap_err()
                .to_string()
                .contains("does not match retained bytes")
        );
        let mut missing = encoded.clone();
        missing.resources.remove(IMAGE_RESOURCE);
        assert!(render_profile_null_preview(&missing).is_err());
        let mut extra = encoded;
        let bytes = b"extra";
        extra.resources.insert(
            content_address(bytes),
            EncodedResource {
                media_type: FONT_MEDIA_TYPE,
                bytes: bytes.to_vec(),
            },
        );
        assert!(
            render_profile_null_preview(&extra)
                .unwrap_err()
                .to_string()
                .contains("contains unreferenced resource")
        );
    }

    #[test]
    fn preview_adapter_rejects_nonfinite_variations_and_unsupported_images_before_painting() {
        let mut varied = renderable_encoded_scene();
        let mut public: PublicDocumentScene = serde_json::from_slice(&varied.bytes).unwrap();
        let PublicOperation::Text { font, .. } = &mut public.pages[0].operations[0] else {
            unreachable!();
        };
        font.variations.push(PublicFontVariation {
            tag: u32::from_be_bytes(*b"wght"),
            value_f32_bits: f32::NAN.to_bits(),
        });
        replace_public_scene(&mut varied, &public);
        assert!(
            render_profile_null_preview(&varied)
                .unwrap_err()
                .to_string()
                .contains("not canonical finite binary32")
        );

        let mut gif = renderable_encoded_scene();
        let mut public: PublicDocumentScene = serde_json::from_slice(&gif.bytes).unwrap();
        let bytes = b"GIF89aunsupported";
        let identity = content_address(bytes);
        let PublicOperation::Image {
            resource,
            media_type,
            ..
        } = &mut public.pages[0].operations[2]
        else {
            unreachable!();
        };
        *resource = identity.clone();
        *media_type = PublicImageMediaType::Gif;
        gif.resources.remove(IMAGE_RESOURCE);
        gif.resources.insert(
            identity,
            EncodedResource {
                media_type: "image/gif",
                bytes: bytes.to_vec(),
            },
        );
        replace_public_scene(&mut gif, &public);
        assert!(
            render_profile_null_preview(&gif)
                .unwrap_err()
                .to_string()
                .contains("requires PNG or JPEG images, found image/gif")
        );
    }

    #[test]
    fn preview_adapter_preserves_two_variable_instances_of_one_retained_font() {
        // WPT's M glyph has an independently authored width-axis response.
        // Identical retained glyph IDs/positions on both pages must therefore
        // paint different ink when only their instance coordinates differ.
        let bytes = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/wpt/tests/css/css-fonts/matching/resources/variabletest_matching.ttf"
        ));
        let resource = content_address(bytes);
        let mut encoded = renderable_encoded_scene();
        let mut public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes).unwrap();
        public.pages[0].operations.truncate(1);
        let PublicOperation::Text {
            text,
            font,
            font_size_app_units,
            glyphs,
            ..
        } = &mut public.pages[0].operations[0]
        else {
            unreachable!()
        };
        *text = "M".into();
        *font_size_app_units = 64 * 60;
        font.resource = resource.clone();
        font.variations = vec![PublicFontVariation {
            tag: u32::from_be_bytes(*b"wdth"),
            value_f32_bits: 100.0_f32.to_bits(),
        }];
        glyphs[0].id = 2;
        glyphs[0].text_range = PublicTextRange { start: 0, end: 1 };
        let mut second = public.pages[0].clone();
        second.number = 2;
        let PublicOperation::Text { font, .. } = &mut second.operations[0] else {
            unreachable!()
        };
        font.variations[0].value_f32_bits = 125.0_f32.to_bits();
        public.pages.push(second);
        encoded.resources.clear();
        encoded.resources.insert(
            resource.clone(),
            EncodedResource {
                media_type: FONT_MEDIA_TYPE,
                bytes: bytes.to_vec(),
            },
        );
        replace_public_scene(&mut encoded, &public);

        let retained = encoded.clone();
        let adapter = decode_pdf_adapter_input(&encoded).unwrap();
        assert_eq!(
            adapter.fonts.len(),
            2,
            "coordinate tuples need distinct instance IDs"
        );
        let mut coordinate_bits = adapter
            .fonts
            .values()
            .map(|binding| {
                assert_eq!(binding.resource, resource);
                assert_eq!(binding.variations[0].tag, u32::from_be_bytes(*b"wdth"));
                binding.variations[0].value.to_bits()
            })
            .collect::<Vec<_>>();
        coordinate_bits.sort_unstable();
        assert_eq!(
            coordinate_bits,
            vec![100.0_f32.to_bits(), 125.0_f32.to_bits()]
        );
        let pdf = render_profile_null_pdf(&encoded).unwrap();
        let pages = render_profile_null_preview(&encoded).unwrap();
        assert_eq!(pages.len(), 2);
        let first = image::load_from_memory(&pages[0]).unwrap().to_rgba8();
        let second = image::load_from_memory(&pages[1]).unwrap().to_rgba8();
        assert_eq!(first.dimensions(), second.dimensions());
        assert!(
            first.as_raw() != second.as_raw(),
            "retained width axis must affect actual pixels"
        );
        assert_eq!(pages, render_profile_null_preview(&encoded).unwrap());
        assert_eq!(
            encoded, retained,
            "preview must not rewrite scene or resource authority"
        );
        assert_eq!(
            pdf,
            render_profile_null_pdf(&encoded).unwrap(),
            "preview must not change PDF authority"
        );
    }

    #[test]
    fn preview_adapter_accepts_canonical_jpeg_and_preserves_exact_resource_authority() {
        let mut encoded = renderable_encoded_scene();
        let mut public: PublicDocumentScene = serde_json::from_slice(&encoded.bytes).unwrap();
        let bytes = include_bytes!("../../tests/fixtures/jpeg/rgb-444.jpg");
        let identity = content_address(bytes);
        let PublicOperation::Image { resource, media_type, .. } = &mut public.pages[0].operations[2]
        else { unreachable!() };
        *resource = identity.clone();
        *media_type = PublicImageMediaType::Jpeg;
        encoded.resources.remove(IMAGE_RESOURCE);
        encoded.resources.insert(
            identity.clone(),
            EncodedResource {
                media_type: "image/jpeg",
                bytes: bytes.to_vec(),
            },
        );
        replace_public_scene(&mut encoded, &public);
        let retained = encoded.clone();
        let pages = render_profile_null_preview(&encoded).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages, render_profile_null_preview(&encoded).unwrap());
        assert_eq!(encoded, retained);
        encoded.resources.get_mut(&identity).unwrap().bytes.push(0);
        assert!(render_profile_null_preview(&encoded).unwrap_err().to_string()
            .contains("does not match retained bytes"));
    }

    #[test]
    fn exact_authority_encodes_the_canonical_profile_null_scene_and_resource_closure() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let encoded = encode_profile_null_scene(&request, &fixture_capture(), |_| None).unwrap();

        assert_eq!(encoded.bytes, EXPECTED_SCENE);
        assert_eq!(encoded.sha256, content_address(EXPECTED_SCENE));
        assert_eq!(encoded.media_type, SCENE_MEDIA_TYPE);
        assert_eq!(encoded.resources.len(), 2);
        assert_eq!(encoded.resources[FONT_RESOURCE].media_type, FONT_MEDIA_TYPE);
        assert_eq!(encoded.resources[FONT_RESOURCE].bytes, FONT_BYTES);
        assert_eq!(encoded.resources[IMAGE_RESOURCE].media_type, "image/png");
        assert_eq!(encoded.resources[IMAGE_RESOURCE].bytes, IMAGE_BYTES);
    }

    #[test]
    fn repeated_font_instances_preserve_canonical_bytes_across_pages() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut capture = fixture_capture();
        let text = capture.scene.pages[0].operations[0].clone();
        let authority = capture.fixed_point_authority.page_operations[0][0].clone();
        capture.scene.pages[0].operations.push(text);
        capture.fixed_point_authority.page_operations[0].push(authority);
        capture.scene.pages.push(capture.scene.pages[0].clone());
        let mut page_authority = capture.fixed_point_authority.pages[0].clone();
        page_authority.index = 1;
        capture.fixed_point_authority.pages.push(page_authority);
        capture
            .fixed_point_authority
            .page_operations
            .push(capture.fixed_point_authority.page_operations[0].clone());

        let mut expected: PublicDocumentScene = serde_json::from_slice(EXPECTED_SCENE).unwrap();
        let text = expected.pages[0].operations[0].clone();
        expected.pages[0].operations.push(text);
        let mut second_page = expected.pages[0].clone();
        second_page.number = 2;
        expected.pages.push(second_page);
        let mut expected_bytes = serde_json::to_vec(&expected).unwrap();
        expected_bytes.push(b'\n');

        let encoded = encode_profile_null_scene(&request, &capture, |_| None).unwrap();
        assert_eq!(encoded.bytes, expected_bytes);
        assert_eq!(encoded.sha256, content_address(&expected_bytes));
        assert_eq!(encoded.resources.len(), 2);
        assert_eq!(encoded.resources[FONT_RESOURCE].bytes, FONT_BYTES);
        assert_eq!(encoded.resources[IMAGE_RESOURCE].bytes, IMAGE_BYTES);
    }

    #[test]
    fn shared_font_bytes_keep_distinct_instances_and_call_local_state() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut capture = fixture_capture();
        let mut second = capture.font_instances[0].clone();
        second.id = "second-instance".into();
        second.face_index = 1;
        second.synthetic_bold = false;
        second.variations = vec![CapturedFontVariation {
            tag: 3,
            value: 0.25,
        }];
        capture.font_instances.push(second);
        let text = capture.scene.pages[0].operations[0].clone();
        let authority = capture.fixed_point_authority.page_operations[0][0].clone();
        capture.scene.pages[0].operations.push(text.clone());
        capture.fixed_point_authority.page_operations[0].push(authority.clone());
        let mut second_text = text;
        let Operation::Text { font, .. } = &mut second_text else {
            unreachable!()
        };
        *font = "second-instance".into();
        capture.scene.pages[0].operations.push(second_text);
        capture.fixed_point_authority.page_operations[0].push(authority);

        let encoded = encode_profile_null_scene(&request, &capture, |_| None).unwrap();
        let public: Value = serde_json::from_slice(&encoded.bytes).unwrap();
        let operations = public["pages"][0]["operations"].as_array().unwrap();
        assert_eq!(operations[0]["font"], operations[4]["font"]);
        assert_eq!(operations[5]["font"]["resource"], FONT_RESOURCE);
        assert_eq!(operations[5]["font"]["face_index"], 1);
        assert_eq!(operations[5]["font"]["synthetic_bold"], false);
        assert_eq!(
            operations[5]["font"]["variations"],
            serde_json::json!([
                {"tag": 3, "value_f32_bits": 0.25_f32.to_bits()}
            ])
        );
        assert_eq!(encoded.resources.len(), 2);

        capture.font_instances[0].face_index = 7;
        let encoded_again = encode_profile_null_scene(&request, &capture, |_| None).unwrap();
        let public_again: Value = serde_json::from_slice(&encoded_again.bytes).unwrap();
        assert_eq!(
            public_again["pages"][0]["operations"][0]["font"]["face_index"],
            7
        );
        assert_eq!(
            public_again["pages"][0]["operations"][4]["font"]["face_index"],
            7
        );
    }

    #[test]
    fn later_font_instances_are_validated_lazily_after_cache_hits() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        for variations in [
            vec![CapturedFontVariation {
                tag: 1,
                value: f32::NAN,
            }],
            vec![CapturedFontVariation {
                tag: 1,
                value: -0.0,
            }],
            vec![
                CapturedFontVariation { tag: 1, value: 0.0 },
                CapturedFontVariation { tag: 1, value: 1.0 },
            ],
            vec![
                CapturedFontVariation { tag: 2, value: 0.0 },
                CapturedFontVariation { tag: 1, value: 1.0 },
            ],
        ] {
            let mut capture = fixture_capture();
            let mut second = capture.font_instances[0].clone();
            second.id = "later-invalid-instance".into();
            second.variations = variations;
            capture.font_instances.push(second);
            // An unreferenced invalid instance must remain unencoded.
            assert_eq!(
                encode_profile_null_scene(&request, &capture, |_| None)
                    .unwrap()
                    .bytes,
                EXPECTED_SCENE
            );
            let mut text = capture.scene.pages[0].operations[0].clone();
            let authority = capture.fixed_point_authority.page_operations[0][0].clone();
            capture.scene.pages[0].operations.push(text.clone());
            capture.fixed_point_authority.page_operations[0].push(authority.clone());
            let Operation::Text { font, .. } = &mut text else {
                unreachable!()
            };
            *font = "later-invalid-instance".into();
            capture.scene.pages[0].operations.push(text);
            capture.fixed_point_authority.page_operations[0].push(authority);
            let error = encode_profile_null_scene(&request, &capture, |_| None)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("page 1 operation 5 font variation"),
                "{error}"
            );
        }
    }

    #[test]
    fn repeated_font_instances_still_reject_image_media_conflicts_in_both_orders() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        for image_first in [false, true] {
            let mut capture = fixture_capture();
            capture.font_resources = vec![CapturedFontResource {
                resource: IMAGE_RESOURCE.into(),
                bytes_base64: BASE64_STANDARD.encode(IMAGE_BYTES),
            }];
            capture.font_instances[0].resource = IMAGE_RESOURCE.into();
            let text = capture.scene.pages[0].operations[0].clone();
            let image = capture.scene.pages[0].operations[2].clone();
            let text_authority = capture.fixed_point_authority.page_operations[0][0].clone();
            let image_authority = capture.fixed_point_authority.page_operations[0][2].clone();
            let (operations, authorities) = if image_first {
                (
                    vec![image, text.clone(), text],
                    vec![image_authority, text_authority.clone(), text_authority],
                )
            } else {
                (
                    vec![text.clone(), text, image],
                    vec![text_authority.clone(), text_authority, image_authority],
                )
            };
            capture.scene.pages[0].operations = operations;
            capture.fixed_point_authority.page_operations[0] = authorities;
            let error = encode_profile_null_scene(&request, &capture, |_| None).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("conflicting bytes or media type")
            );
        }
    }

    #[test]
    fn incomplete_capture_reports_bounded_kinds_and_first_locations() {
        use pliego::capture::{MissingTextMapping, UnsupportedPaintEvent, UnsupportedPaintKind};

        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut capture = fixture_capture();
        capture.unsupported_events = vec![
            UnsupportedPaintEvent {
                sequence: 2,
                kind: UnsupportedPaintKind::CollapsedTableBorders,
            },
            UnsupportedPaintEvent {
                sequence: 3,
                kind: UnsupportedPaintKind::Outline,
            },
        ];
        capture
            .unsupported_events
            .extend((4..10_004).map(|sequence| UnsupportedPaintEvent {
                sequence,
                kind: UnsupportedPaintKind::CollapsedTableBorders,
            }));
        let error = encode_profile_null_scene(&request, &capture, |_| None).unwrap_err();
        assert_eq!(
            error.to_string(),
            "capture is incomplete: unsupported paint kinds: collapsed-table-borders, outline (10002 events; first sequence 2)"
        );

        capture.text_mapping_gaps.push(MissingTextMapping {
            sequence: 9,
            glyph_index: 4,
        });
        let error = encode_profile_null_scene(&request, &capture, |_| None).unwrap_err();
        assert!(
            error
                .to_string()
                .ends_with("; text mapping gaps: 1 (first sequence 9, glyph 4)")
        );
        capture.unsupported_events.clear();
        let error = encode_profile_null_scene(&request, &capture, |_| None).unwrap_err();
        assert_eq!(
            error.to_string(),
            "capture is incomplete: text mapping gaps: 1 (first sequence 9, glyph 4)"
        );
    }

    #[test]
    fn pdf_adapter_uses_fixed_point_scene_authority_and_preserves_resource_identities() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut capture = fixture_capture();
        capture.scene.pages[0].size.width = 1.25;
        let Operation::Text {
            font_size, glyphs, ..
        } = &mut capture.scene.pages[0].operations[0]
        else {
            unreachable!();
        };
        *font_size = 999.5;
        glyphs[0].x = 777.25;
        let Operation::Path { bounds, data, .. } = &mut capture.scene.pages[0].operations[1] else {
            unreachable!();
        };
        bounds.x = 321.5;
        *data = "capture-floating-path-must-not-cross-the-adapter".into();

        let encoded = encode_profile_null_scene(&request, &capture, |_| None).unwrap();
        assert_eq!(encoded.bytes, EXPECTED_SCENE);
        let input = decode_pdf_adapter_input(&encoded).unwrap();
        assert_eq!(input.scene.pages[0].size.width, 47_622.0 / 60.0);
        let Operation::Text {
            font,
            font_size,
            glyphs,
            ..
        } = &input.scene.pages[0].operations[0]
        else {
            unreachable!();
        };
        assert_eq!(*font_size, 18.0);
        assert_eq!(glyphs[0].x, 48.0);
        let binding = &input.fonts[font];
        assert_eq!(binding.resource, FONT_RESOURCE);
        assert_eq!(binding.face_index, 2);
        assert_eq!(binding.variations.len(), 1);
        assert_eq!(binding.variations[0].tag, 2_003_265_652);
        assert_eq!(binding.variations[0].value.to_bits(), 1_137_180_672);
        assert!(binding.synthetic_bold);
        let Operation::Path { bounds, data, .. } = &input.scene.pages[0].operations[1] else {
            unreachable!();
        };
        assert_eq!(bounds.x, 48.0);
        assert_eq!(data, "M 48 96 L 745.7 96 L 745.7 97 L 48 97 Z");
        let Operation::Image { resource, .. } = &input.scene.pages[0].operations[2] else {
            unreachable!();
        };
        assert_eq!(resource, IMAGE_RESOURCE);

        let pdf = render_profile_null_pdf(&renderable_encoded_scene()).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pdf.len() > 1_000);
    }

    #[test]
    fn pdf_adapter_requires_strict_canonical_scene_bytes_and_identity() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let encoded = encode_profile_null_scene(&request, &fixture_capture(), |_| None).unwrap();

        let mut mismatched_identity = encoded.clone();
        mismatched_identity.bytes.push(b' ');
        assert!(
            decode_pdf_adapter_input(&mismatched_identity)
                .unwrap_err()
                .to_string()
                .contains("does not match retained bytes")
        );

        let mut noncanonical = encoded.clone();
        noncanonical.bytes.push(b' ');
        noncanonical.sha256 = content_address(&noncanonical.bytes);
        assert!(
            decode_pdf_adapter_input(&noncanonical)
                .unwrap_err()
                .to_string()
                .contains("not the strict DocumentScene v2 encoding")
        );

        let mut unknown_member = encoded.clone();
        let mut value: Value = serde_json::from_slice(&unknown_member.bytes).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), Value::Bool(true));
        unknown_member.bytes = serde_json::to_vec(&value).unwrap();
        unknown_member.bytes.push(b'\n');
        unknown_member.sha256 = content_address(&unknown_member.bytes);
        assert!(
            decode_pdf_adapter_input(&unknown_member)
                .unwrap_err()
                .to_string()
                .contains("unknown field")
        );
    }

    #[test]
    fn pdf_adapter_fails_closed_on_missing_forged_or_extra_resources() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let encoded = encode_profile_null_scene(&request, &fixture_capture(), |_| None).unwrap();

        let mut missing = encoded.clone();
        missing.resources.remove(IMAGE_RESOURCE);
        assert!(
            decode_pdf_adapter_input(&missing)
                .unwrap_err()
                .to_string()
                .contains("references missing canonical resource")
        );

        let mut forged = encoded.clone();
        forged
            .resources
            .get_mut(IMAGE_RESOURCE)
            .unwrap()
            .bytes
            .push(0);
        assert!(
            decode_pdf_adapter_input(&forged)
                .unwrap_err()
                .to_string()
                .contains("does not match retained bytes")
        );

        let mut wrong_media = encoded.clone();
        wrong_media
            .resources
            .get_mut(IMAGE_RESOURCE)
            .unwrap()
            .media_type = FONT_MEDIA_TYPE;
        assert!(
            decode_pdf_adapter_input(&wrong_media)
                .unwrap_err()
                .to_string()
                .contains("media type application/octet-stream does not match image/png")
        );

        let mut extra = encoded;
        let bytes = b"unreferenced";
        extra.resources.insert(
            content_address(bytes),
            EncodedResource {
                media_type: FONT_MEDIA_TYPE,
                bytes: bytes.to_vec(),
            },
        );
        assert!(
            decode_pdf_adapter_input(&extra)
                .unwrap_err()
                .to_string()
                .contains("contains unreferenced resource")
        );
    }

    #[test]
    fn encoder_fails_instead_of_recovering_missing_or_mismatched_operation_authority() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut missing = fixture_capture();
        missing.fixed_point_authority.page_operations[0][0] = None;
        let error = encode_profile_null_scene(&request, &missing, |_| None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("has no exact fixed-point authority")
        );

        let mut mismatched = fixture_capture();
        mismatched.fixed_point_authority.page_operations[0][0] =
            Some(CapturedOperationAuthority::Bounds(CapturedRectAppUnits {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }));
        let error = encode_profile_null_scene(&request, &mismatched, |_| None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not match fixed-point authority")
        );
    }

    #[test]
    fn encoder_rejects_unproven_stroke_width_and_noncanonical_links() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut stroke = fixture_capture();
        let Operation::Path { stroke: value, .. } = &mut stroke.scene.pages[0].operations[1] else {
            unreachable!();
        };
        *value = Some(Stroke {
            color: Color::default(),
            width: 1.0,
        });
        let error = encode_profile_null_scene(&request, &stroke, |_| None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("lacks exact stroke-width authority")
        );

        let mut link = fixture_capture();
        let Operation::Link { target, .. } = &mut link.scene.pages[0].operations[3] else {
            unreachable!();
        };
        *target = "https://example.test:443/invoices/42".into();
        let error = encode_profile_null_scene(&request, &link, |_| None).unwrap_err();
        assert!(error.to_string().contains("not a canonical absolute URL"));
    }

    #[test]
    fn canonical_link_targets_match_the_public_contract() {
        for target in [
            "https://example.test/a%2Fb",
            "https://example.test:8443/path",
            "mailto:user@example.test",
        ] {
            assert!(canonical_link_target(target), "should accept {target}");
        }
        let exact_limit = format!("https://example.test/{}", "a".repeat(8_192 - 21));
        assert_eq!(exact_limit.len(), 8_192);
        assert!(canonical_link_target(&exact_limit));

        for target in [
            "https://example.test/a%2F..%2Fb",
            "https://user@example.test/a",
            "https://example.test:443/a",
            "https://example.test/a/../b",
            "https://example.test/a/%2E%2E/b",
            "https://example.test/a%2fb",
            "https://example.test/%41",
            "https://example.test",
            "mailto:user@Example.test",
            "https://example.test/café",
            "https://example.test/path?",
            "https://example.test/path#",
        ] {
            assert!(!canonical_link_target(target), "should reject {target}");
        }
        assert!(!canonical_link_target(&format!("{exact_limit}a")));
    }

    #[test]
    fn encoder_rejects_unbound_page_geometry_and_unrepresentable_paths() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let assert_error = |capture: &SceneCapture, expected: &str| {
            let error = encode_profile_null_scene(&request, capture, |_| None).unwrap_err();
            assert!(
                error.to_string().contains(expected),
                "expected {expected:?}, observed {error}"
            );
        };

        let mut empty = fixture_capture();
        empty.scene.pages.clear();
        empty.fixed_point_authority.pages.clear();
        empty.fixed_point_authority.page_operations.clear();
        assert_error(&empty, "requires at least one page");

        let mut missing_page_vector = fixture_capture();
        missing_page_vector.fixed_point_authority.pages.clear();
        assert_error(
            &missing_page_vector,
            "fixed-point page authority does not match final scene pages",
        );

        let mut missing_operation_vector = fixture_capture();
        missing_operation_vector
            .fixed_point_authority
            .page_operations
            .clear();
        assert_error(
            &missing_operation_vector,
            "fixed-point page authority does not match final scene pages",
        );

        let mut short_operation_vector = fixture_capture();
        short_operation_vector.fixed_point_authority.page_operations[0].pop();
        assert_error(
            &short_operation_vector,
            "fixed-point operation authority does not match page 1",
        );

        let mut wrong_index = fixture_capture();
        wrong_index.fixed_point_authority.pages[0].index = 1;
        assert_error(
            &wrong_index,
            "page 1 lacks request-default fixed-point provenance",
        );

        let mut wrong_style = fixture_capture();
        wrong_style.fixed_point_authority.pages[0].style_source = None;
        assert_error(
            &wrong_style,
            "page 1 lacks request-default fixed-point provenance",
        );

        let mut missing_geometry = fixture_capture();
        missing_geometry.fixed_point_authority.pages[0].app_units = None;
        assert_error(
            &missing_geometry,
            "page 1 lacks fixed-point geometry authority",
        );

        let mut wrong_page = fixture_capture();
        wrong_page.fixed_point_authority.pages[0]
            .app_units
            .as_mut()
            .unwrap()
            .width += 1;
        assert_error(&wrong_page, "does not resolve the accepted request");

        let mut invalid_content_box = fixture_capture();
        invalid_content_box.fixed_point_authority.pages[0]
            .app_units
            .as_mut()
            .unwrap()
            .available_inline_size += 1;
        assert_error(&invalid_content_box, "fixed-point content box is invalid");

        let mut negative = fixture_capture();
        negative.fixed_point_authority.page_operations[0][1] =
            Some(CapturedOperationAuthority::Bounds(CapturedRectAppUnits {
                x: 0,
                y: 0,
                width: -1,
                height: 1,
            }));
        assert_error(&negative, "has negative fixed-point bounds");

        let mut overflow = fixture_capture();
        overflow.fixed_point_authority.page_operations[0][1] =
            Some(CapturedOperationAuthority::Bounds(CapturedRectAppUnits {
                x: i32::MAX,
                y: 0,
                width: 1,
                height: 1,
            }));
        assert_error(&overflow, "rectangle right edge exceeds i32");

        let mut bottom_overflow = fixture_capture();
        bottom_overflow.fixed_point_authority.page_operations[0][1] =
            Some(CapturedOperationAuthority::Bounds(CapturedRectAppUnits {
                x: 0,
                y: i32::MAX,
                width: 1,
                height: 1,
            }));
        assert_error(&bottom_overflow, "rectangle bottom edge exceeds i32");

        let mut invalid_color = fixture_capture();
        let Operation::Path { fill, .. } = &mut invalid_color.scene.pages[0].operations[1] else {
            unreachable!();
        };
        fill.as_mut().unwrap().r = f64::NAN;
        assert_error(&invalid_color, "color channel outside [0, 1]");
    }

    #[test]
    fn encoder_preserves_visual_order_utf8_ranges_and_canonical_variations() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut bidi = fixture_capture();
        let Operation::Text { text, glyphs, .. } = &mut bidi.scene.pages[0].operations[0] else {
            unreachable!();
        };
        *text = "אב".into();
        *glyphs = vec![
            Glyph {
                id: 1,
                x: 2.0,
                y: 3.0,
                advance: 4.0,
                text_range: Some(Utf8Range { start: 2, end: 4 }),
            },
            Glyph {
                id: 2,
                x: 6.0,
                y: 3.0,
                advance: 4.0,
                text_range: Some(Utf8Range { start: 0, end: 2 }),
            },
        ];
        let Some(CapturedOperationAuthority::Text { glyphs, .. }) =
            &mut bidi.fixed_point_authority.page_operations[0][0]
        else {
            unreachable!();
        };
        *glyphs = vec![
            CapturedGlyphAppUnits {
                x: 120,
                y: 180,
                advance: 240,
            },
            CapturedGlyphAppUnits {
                x: 360,
                y: 180,
                advance: 240,
            },
        ];
        bidi.font_instances[0].variations = vec![
            CapturedFontVariation { tag: 1, value: 0.0 },
            CapturedFontVariation {
                tag: 2,
                value: f32::from_bits(1),
            },
            CapturedFontVariation {
                tag: 3,
                value: f32::from_bits(0x8000_0001),
            },
            CapturedFontVariation {
                tag: 4,
                value: f32::MAX,
            },
        ];
        let encoded = encode_profile_null_scene(&request, &bidi, |_| None).unwrap();
        let scene: Value = serde_json::from_slice(&encoded.bytes).unwrap();
        let glyphs = scene["pages"][0]["operations"][0]["glyphs"]
            .as_array()
            .unwrap();
        assert_eq!(
            glyphs[0]["text_range"],
            serde_json::json!({"start": 2, "end": 4})
        );
        assert_eq!(
            glyphs[1]["text_range"],
            serde_json::json!({"start": 0, "end": 2})
        );
        let variations = scene["pages"][0]["operations"][0]["font"]["variations"]
            .as_array()
            .unwrap();
        assert_eq!(
            variations
                .iter()
                .map(|variation| variation["value_f32_bits"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            vec![0, 1, 0x8000_0001, u64::from(f32::MAX.to_bits())]
        );

        for range in [
            Utf8Range { start: 0, end: 0 },
            Utf8Range { start: 0, end: 5 },
            Utf8Range { start: 1, end: 2 },
        ] {
            let mut invalid = bidi.clone();
            let Operation::Text { glyphs, .. } = &mut invalid.scene.pages[0].operations[0] else {
                unreachable!();
            };
            glyphs[0].text_range = Some(range);
            let error = encode_profile_null_scene(&request, &invalid, |_| None).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("range is empty or outside UTF-8 text") ||
                    error
                        .to_string()
                        .contains("range is not on UTF-8 boundaries")
            );
        }

        for (variations, expected) in [
            (
                vec![
                    CapturedFontVariation { tag: 2, value: 1.0 },
                    CapturedFontVariation { tag: 1, value: 1.0 },
                ],
                "tags are not strictly ascending",
            ),
            (
                vec![
                    CapturedFontVariation { tag: 1, value: 1.0 },
                    CapturedFontVariation { tag: 1, value: 2.0 },
                ],
                "tags are not strictly ascending",
            ),
            (
                vec![CapturedFontVariation {
                    tag: 1,
                    value: -0.0,
                }],
                "not canonical finite binary32",
            ),
            (
                vec![CapturedFontVariation {
                    tag: 1,
                    value: f32::NAN,
                }],
                "not canonical finite binary32",
            ),
        ] {
            let mut invalid = fixture_capture();
            invalid.font_instances[0].variations = variations;
            assert!(
                encode_profile_null_scene(&request, &invalid, |_| None)
                    .unwrap_err()
                    .to_string()
                    .contains(expected)
            );
        }
    }

    #[test]
    fn encoder_binds_supported_image_signatures_and_rejects_missing_or_forged_bodies() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        for (bytes, media_type) in [
            (b"\x89PNG\r\n\x1a\n".as_slice(), "image/png"),
            (b"\xff\xd8\xffjpeg".as_slice(), "image/jpeg"),
            (b"GIF87a".as_slice(), "image/gif"),
            (b"GIF89a".as_slice(), "image/gif"),
            (b"RIFFxxxxWEBP".as_slice(), "image/webp"),
        ] {
            let resource = content_address(bytes);
            let mut capture = fixture_capture();
            let Operation::Image {
                resource: operation_resource,
                ..
            } = &mut capture.scene.pages[0].operations[2]
            else {
                unreachable!();
            };
            *operation_resource = resource.clone();
            capture.canvas_resources = vec![CanvasResource {
                resource: resource.clone(),
                png: bytes.to_vec(),
            }];
            let encoded = encode_profile_null_scene(&request, &capture, |_| None).unwrap();
            assert_eq!(encoded.resources[&resource].media_type, media_type);
            assert_eq!(encoded.resources[&resource].bytes, bytes);
        }

        let mut resolver_backed = fixture_capture();
        resolver_backed.canvas_resources.clear();
        let encoded = encode_profile_null_scene(&request, &resolver_backed, |resource| {
            (resource == IMAGE_RESOURCE).then_some(IMAGE_BYTES)
        })
        .unwrap();
        assert_eq!(encoded.resources[IMAGE_RESOURCE].media_type, "image/png");
        assert_eq!(encoded.resources[IMAGE_RESOURCE].bytes, IMAGE_BYTES);

        let mut unsupported = fixture_capture();
        let bytes = b"<svg xmlns='http://www.w3.org/2000/svg'/>";
        let resource = content_address(bytes);
        let Operation::Image {
            resource: operation_resource,
            ..
        } = &mut unsupported.scene.pages[0].operations[2]
        else {
            unreachable!();
        };
        *operation_resource = resource.clone();
        unsupported.canvas_resources = vec![CanvasResource {
            resource,
            png: bytes.to_vec(),
        }];
        assert!(
            encode_profile_null_scene(&request, &unsupported, |_| None)
                .unwrap_err()
                .to_string()
                .contains("has unsupported bytes")
        );

        let mut missing = fixture_capture();
        missing.canvas_resources.clear();
        assert!(
            encode_profile_null_scene(&request, &missing, |_| None)
                .unwrap_err()
                .to_string()
                .contains("references missing image resource")
        );

        let mut forged = fixture_capture();
        forged.canvas_resources[0].png.push(0);
        assert!(
            encode_profile_null_scene(&request, &forged, |_| None)
                .unwrap_err()
                .to_string()
                .contains("does not match retained bytes")
        );
    }

    #[test]
    fn encoder_emits_only_referenced_resources_and_rejects_media_conflicts() {
        let request: Value = serde_json::from_slice(REQUEST).unwrap();
        let mut closure = fixture_capture();
        let unused_font = b"unused-font";
        closure.font_resources.push(CapturedFontResource {
            resource: content_address(unused_font),
            bytes_base64: BASE64_STANDARD.encode(unused_font),
        });
        let unused_image = b"unused-image";
        closure.canvas_resources.push(CanvasResource {
            resource: content_address(unused_image),
            png: unused_image.to_vec(),
        });
        let repeated_image = closure.scene.pages[0].operations[2].clone();
        closure.scene.pages[0].operations.push(repeated_image);
        let repeated_authority = closure.fixed_point_authority.page_operations[0][2].clone();
        closure.fixed_point_authority.page_operations[0].push(repeated_authority);
        let encoded = encode_profile_null_scene(&request, &closure, |_| None).unwrap();
        assert_eq!(encoded.resources.len(), 2);
        assert_eq!(encoded.resources[IMAGE_RESOURCE].bytes, IMAGE_BYTES);
        assert_eq!(encoded.resources[FONT_RESOURCE].bytes, FONT_BYTES);

        let mut conflict = fixture_capture();
        conflict.font_resources = vec![CapturedFontResource {
            resource: IMAGE_RESOURCE.into(),
            bytes_base64: BASE64_STANDARD.encode(IMAGE_BYTES),
        }];
        conflict.font_instances[0].resource = IMAGE_RESOURCE.into();
        assert!(
            encode_profile_null_scene(&request, &conflict, |_| None)
                .unwrap_err()
                .to_string()
                .contains("conflicting bytes or media type")
        );
    }
}
