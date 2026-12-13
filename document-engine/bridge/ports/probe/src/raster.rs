/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::{HashMap, HashSet};

use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, NormalizedCoord, Size as FontSize};
use skrifa::outline::DrawSettings;
use std::fmt;
use std::io::{Cursor, Write};
use std::sync::Arc;

use vello_cpu::color::palette::css::WHITE;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{
    self, Affine, BezPath, PathEl, Point, Rect as KurboRect, Shape, Stroke as KurboStroke,
};
use vello_cpu::peniko::{self, Blob, FontData};
use vello_cpu::{
    Glyph, Image, ImageSource, Level, Pixmap, RenderContext, RenderMode, RenderSettings, Resources,
};

use crate::image_limits::{ImageBudget, ImageLimitExceeded, check_encoded_bytes};
use crate::{Color, DocumentScene, FillRule, ImageLimit, Operation, Page};

/// A variation coordinate retained for a font instance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterFontVariation {
    pub tag: u32,
    pub value: f32,
}

/// Borrowed font data supplied by the scene resource table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterFontResource<'a> {
    pub bytes: &'a [u8],
    pub face_index: u32,
    pub variations: &'a [RasterFontVariation],
    pub synthetic_bold: bool,
}

/// Exact target dimensions for a selected canonical page at an integer CSS scale.
/// Callers with fixed-point geometry must compute each extent as `ceil(app_units * scale / 60)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RasterPageResolution {
    pub scale: u32,
    pub width: u16,
    pub height: u16,
}

pub const RESOLUTION_MAX_PAGE_PIXELS: u64 = 16_000_000;
pub const RESOLUTION_MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
pub const RESOLUTION_MAX_RASTER_ESTIMATE_BYTES: u64 = 512 * 1024 * 1024;
const RESOLUTION_RESERVED_BYTES_PER_PIXEL: u64 = 24;
const RESOLUTION_FIXED_RESERVATION: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum RasterError {
    InvalidScene(&'static str),
    InvalidPageSize {
        width: f64,
        height: f64,
    },
    ValueOutOfRange {
        field: &'static str,
        value: f64,
    },
    MissingFont(String),
    UnsupportedFontVariations(String),
    InvalidFontVariations(String),
    UnsupportedOperation {
        index: usize,
        kind: &'static str,
    },
    InvalidPath {
        index: usize,
        message: String,
    },
    MissingImage(String),
    ImageLimitExceeded {
        resource: String,
        limit: ImageLimit,
        configured: u64,
        observed: u64,
    },
    InvalidImage {
        index: usize,
        resource: String,
        message: String,
    },
    PngEncoding(String),
    GeometryBudget(&'static str),
    ResolutionBudget(&'static str),
}

impl fmt::Display for RasterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResolutionBudget(message) => {
                write!(formatter, "preview resolution admission failed: {message}")
            },
            Self::GeometryBudget(message) => {
                write!(formatter, "page geometry budget exceeded: {message}")
            },
            Self::InvalidScene(message) => write!(formatter, "invalid document scene: {message}"),
            Self::InvalidPageSize { width, height } => write!(
                formatter,
                "page size {width}x{height} cannot be represented by the CPU raster backend"
            ),
            Self::ValueOutOfRange { field, value } => {
                write!(
                    formatter,
                    "{field} value {value} cannot be represented as f32"
                )
            },
            Self::MissingFont(font) => write!(formatter, "scene font resource not found: {font}"),
            Self::InvalidFontVariations(font) => write!(
                formatter,
                "font instance has nonfinite or duplicate variation coordinates: {font}"
            ),
            Self::UnsupportedFontVariations(font) => write!(
                formatter,
                "variable font instance is not supported by the structural raster backend: {font}"
            ),
            Self::UnsupportedOperation { index, kind } => {
                write!(
                    formatter,
                    "scene operation {index} has unsupported type {kind}"
                )
            },
            Self::InvalidPath { index, message } => {
                write!(
                    formatter,
                    "scene operation {index} has an invalid path: {message}"
                )
            },
            Self::MissingImage(resource) => {
                write!(formatter, "scene image resource not found: {resource}")
            },
            Self::ImageLimitExceeded {
                resource,
                limit,
                configured,
                observed,
            } => write!(
                formatter,
                "scene image resource {resource} exceeds the {limit} limit (configured {configured}, observed {observed})"
            ),
            Self::InvalidImage {
                index,
                resource,
                message,
            } => write!(
                formatter,
                "scene operation {index} image resource {resource} is invalid: {message}"
            ),
            Self::PngEncoding(message) => write!(formatter, "cannot encode scene PNG: {message}"),
        }
    }
}

impl std::error::Error for RasterError {}

// Immutable resource bytes are shared across instances; normalized locations and
// synthetic-bold identity stay keyed by the canonical font INSTANCE identifier.
#[derive(Default)]
struct RasterFontCache {
    instances: HashMap<String, CachedRasterFont>,
    blobs: HashMap<(usize, usize), Blob<u8>>,
}

struct CachedRasterFont {
    font: FontData,
    synthetic_bold: bool,
    location: Vec<NormalizedCoord>,
    normalized_bits: Vec<i16>,
    variable_outline: bool,
}

impl RasterFontCache {
    fn insert(
        &mut self,
        identity: &str,
        resource: RasterFontResource<'_>,
    ) -> Result<(), RasterError> {
        let mut tags = HashSet::new();
        if resource
            .variations
            .iter()
            .any(|v| !v.value.is_finite() || !tags.insert(v.tag))
        {
            return Err(RasterError::InvalidFontVariations(identity.into()));
        }
        // A borrowed immutable slice remains stable throughout this render. The
        // address/length pair shares exactly that resource, never its instance.
        let key = (resource.bytes.as_ptr() as usize, resource.bytes.len());
        let blob = self
            .blobs
            .entry(key)
            .or_insert_with(|| Blob::from(resource.bytes.to_vec()))
            .clone();
        let font = FontData::new(blob, resource.face_index);
        let mut location = Vec::new();
        let mut variable_outline = false;
        if !resource.variations.is_empty() {
            let face = skrifa::FontRef::from_index(font.data.as_ref(), font.index)
                .map_err(|_| RasterError::InvalidFontVariations(identity.into()))?;
            let axes = face.axes();
            // Same Skrifa version and design-space normalization as Krilla:
            // defaults for omitted axes, clamp to bounds, ignore unknown tags,
            // and apply avar (including cross-axis avar2) once for the instance.
            location = axes
                .location(
                    resource
                        .variations
                        .iter()
                        .map(|v| (skrifa::Tag::new(&v.tag.to_be_bytes()), v.value)),
                )
                .coords()
                .to_vec();
            // Unknown/default-only settings preserve the established default
            // bounds and clipping path byte for byte as well as default paint.
            variable_outline = location.iter().any(|value| value.to_bits() != 0);
        }
        let normalized_bits = location.iter().map(|value| value.to_bits()).collect();
        self.instances.insert(
            identity.into(),
            CachedRasterFont {
                font,
                synthetic_bold: resource.synthetic_bold,
                location,
                normalized_bits,
                variable_outline,
            },
        );
        Ok(())
    }
}

/// Rasterize the single page in a validated v1 scene without shaping or laying out text again.
///
/// This compatibility entry point paints positioned glyphs and SVG paths, treats links as
/// non-painting metadata, and returns `UnsupportedOperation` for images. Call
/// [`render_first_page_png_with_images`] when exact image resource bytes are available.
pub fn render_first_page_png<'font>(
    scene: &DocumentScene,
    resolve_font: impl FnMut(&str) -> Option<RasterFontResource<'font>>,
) -> Result<Vec<u8>, RasterError> {
    render_first_page_png_impl(scene, resolve_font, |_| None::<&'static [u8]>, false)
}

/// Rasterize the single page directly from its canonical scene and exact PNG resource bytes.
pub fn render_first_page_png_with_images<'font, 'image>(
    scene: &DocumentScene,
    resolve_font: impl FnMut(&str) -> Option<RasterFontResource<'font>>,
    resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
) -> Result<Vec<u8>, RasterError> {
    render_first_page_png_impl(scene, resolve_font, resolve_image, true)
}

/// Rasterize every canonical scene page into one PNG, preserving page-local geometry and paint.
/// Font and decoded image resources are cached across the whole document.
pub fn render_pages_png_with_images<'font, 'image>(
    scene: &DocumentScene,
    mut resolve_font: impl FnMut(&str) -> Option<RasterFontResource<'font>>,
    mut resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
) -> Result<Vec<Vec<u8>>, RasterError> {
    scene.validate().map_err(RasterError::InvalidScene)?;
    let mut fonts = RasterFontCache::default();
    let mut images = HashMap::<String, Arc<Pixmap>>::new();
    let mut image_budget = ImageBudget::default();
    scene
        .pages
        .iter()
        .map(|page| {
            render_page_png(
                page,
                &mut resolve_font,
                &mut resolve_image,
                true,
                &mut fonts,
                &mut images,
                &mut image_budget,
                None,
            )
        })
        .collect()
}

/// Replay one retained page at native resolution, without shaping, layout or bitmap resizing.
///
/// The separate resolution profile admits at most 16 million output pixels and 64 MiB of
/// encoded PNG. Its conservative 512 MiB working reservation is an admission estimate,
/// not an allocator or process RSS limit. Existing image limits are independently enforced.
pub fn render_page_png_with_images_at_resolution<'font, 'image>(
    scene: &DocumentScene,
    page_index: usize,
    resolution: RasterPageResolution,
    mut resolve_font: impl FnMut(&str) -> Option<RasterFontResource<'font>>,
    mut resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
) -> Result<Vec<u8>, RasterError> {
    scene.validate().map_err(RasterError::InvalidScene)?;
    let page = scene
        .pages
        .get(page_index)
        .ok_or(RasterError::ResolutionBudget(
            "page is outside the retained scene",
        ))?;
    let mut estimate = resolution_surface_reservation(page, resolution)?;
    let mut retained_fonts = HashMap::new();
    let mut font_blobs = HashSet::new();
    let mut retained_images = HashMap::new();
    let mut admitted_images = ImageBudget::default();
    let mut image_transient = 0_u64;
    for (index, operation) in page.operations.iter().enumerate() {
        match operation {
            Operation::Text { font, .. } if !retained_fonts.contains_key(font) => {
                let resource =
                    resolve_font(font).ok_or_else(|| RasterError::MissingFont(font.clone()))?;
                if font_blobs.insert((resource.bytes.as_ptr() as usize, resource.bytes.len())) {
                    estimate = resolution_reserve(estimate, resource.bytes.len() as u64)?;
                }
                retained_fonts.insert(font.clone(), resource);
            },
            Operation::Image { resource, .. } if !retained_images.contains_key(resource) => {
                let bytes = resolve_image(resource)
                    .ok_or_else(|| RasterError::MissingImage(resource.clone()))?;
                check_encoded_bytes(bytes.len()).map_err(|e| image_limit_error(resource, e))?;
                let (width, height, transient) =
                    resolution_image_reservation(index, resource, bytes)?;
                let charge = admitted_images
                    .check(width, height, 4)
                    .map_err(|e| image_limit_error(resource, e))?;
                admitted_images.commit(charge);
                let cache = width
                    .checked_mul(height)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or(RasterError::ResolutionBudget(
                        "image cache reservation overflow",
                    ))?;
                estimate = resolution_reserve(estimate, cache)?;
                image_transient = image_transient.max(transient);
                retained_images.insert(resource.clone(), bytes);
            },
            _ => {},
        }
    }
    resolution_reserve(estimate, image_transient)?;
    // Freeze resolver authority before any font copy, raster surface or image decode.
    let mut fonts = RasterFontCache::default();
    let mut images = HashMap::new();
    let mut image_budget = ImageBudget::default();
    render_page_png(
        page,
        &mut |identity| retained_fonts.get(identity).copied(),
        &mut |identity| retained_images.get(identity).copied(),
        true,
        &mut fonts,
        &mut images,
        &mut image_budget,
        Some(resolution),
    )
}

fn resolution_surface_reservation(
    page: &Page,
    resolution: RasterPageResolution,
) -> Result<u64, RasterError> {
    if !(1..=4).contains(&resolution.scale) || resolution.width == 0 || resolution.height == 0 {
        return Err(RasterError::ResolutionBudget(
            "scale must be 1..4 and extents positive",
        ));
    }
    for (logical, extent) in [
        (page.size.width, resolution.width),
        (page.size.height, resolution.height),
    ] {
        let scaled = logical * f64::from(resolution.scale);
        // A fixed-point extent that lands exactly on a pixel must not gain a
        // floating-point rounding pixel when checked against its logical adapter.
        let nearest = scaled.round();
        let tolerance = scaled.abs().max(1.0) * f64::EPSILON * 4.0;
        let exact = if (scaled - nearest).abs() <= tolerance {
            nearest
        } else {
            scaled
        };
        if exact.ceil() != f64::from(extent) {
            return Err(RasterError::ResolutionBudget(
                "target extents differ from physical page",
            ));
        }
    }
    let pixels = u64::from(resolution.width) * u64::from(resolution.height);
    if pixels > RESOLUTION_MAX_PAGE_PIXELS {
        return Err(RasterError::ResolutionBudget("per-page pixel limit"));
    }
    resolution_reserve(
        pixels * RESOLUTION_RESERVED_BYTES_PER_PIXEL,
        RESOLUTION_FIXED_RESERVATION,
    )
}

fn resolution_reserve(current: u64, additional: u64) -> Result<u64, RasterError> {
    current
        .checked_add(additional)
        .filter(|bytes| *bytes <= RESOLUTION_MAX_RASTER_ESTIMATE_BYTES)
        .ok_or(RasterError::ResolutionBudget(
            "estimated raster working-byte limit",
        ))
}

fn resolution_image_reservation(
    index: usize,
    resource: &str,
    bytes: &[u8],
) -> Result<(u64, u64, u64), RasterError> {
    let invalid = |message: &str| RasterError::InvalidImage {
        index,
        resource: resource.into(),
        message: message.into(),
    };
    if bytes.starts_with(b"\xff\xd8\xff") {
        let dimensions = imagesize::blob_size(bytes).map_err(|e| invalid(&e.to_string()))?;
        let (width, height) = (dimensions.width as u64, dimensions.height as u64);
        // Read the frame's sampling factors without allocating profiles or codec buffers.
        let mut offset = 2_usize;
        while bytes.get(offset) == Some(&0xff) {
            while bytes.get(offset) == Some(&0xff) {
                offset += 1;
            }
            let marker = *bytes
                .get(offset)
                .ok_or_else(|| invalid("truncated JPEG marker"))?;
            offset += 1;
            if matches!(marker, 0 | 0xd0..=0xda) {
                break;
            }
            let length = bytes
                .get(offset..offset + 2)
                .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                .ok_or_else(|| invalid("truncated JPEG segment length"))?;
            let end = offset
                .checked_add(length)
                .filter(|end| length >= 2 && *end <= bytes.len())
                .ok_or_else(|| invalid("truncated JPEG segment body"))?;
            if matches!(marker, 0xc0 | 0xc2) {
                let body = &bytes[offset + 2..end];
                if body.len() < 6
                    || !matches!(body[5], 1 | 3)
                    || body.len() != 6 + usize::from(body[5]) * 3
                {
                    return Err(invalid("invalid JPEG component header"));
                }
                let mut sampling_sum = 0_u64;
                for component in body[6..].chunks_exact(3) {
                    let (h, v) = (component[1] >> 4, component[1] & 15);
                    if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                        return Err(invalid("invalid JPEG sampling factors"));
                    }
                    sampling_sum += u64::from(h) * u64::from(v);
                }
                let transient = jpeg_working_reservation(width, height, sampling_sum)
                    .ok_or_else(|| invalid("JPEG working-buffer reservation overflow"))?;
                // Include ICC transform/profile working storage as well as the
                // orientation copy already covered by the JPEG reservation.
                let transient = transient
                    .checked_add(RESOLUTION_FIXED_RESERVATION)
                    .ok_or_else(|| invalid("JPEG working-buffer reservation overflow"))?;
                return Ok((width, height, transient));
            }
            offset = end;
        }
        return Err(invalid("JPEG has no supported frame header"));
    }
    let (width, height) = png_dimensions(bytes)
        .ok_or_else(|| invalid("PNG resource has no valid IHDR dimensions"))?;
    // Straight pixels, converted/oriented pixels and ancillary decompression.
    let transient = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(8))
        .and_then(|bytes| bytes.checked_add(RESOLUTION_FIXED_RESERVATION))
        .ok_or_else(|| invalid("PNG working-buffer reservation overflow"))?;
    Ok((width, height, transient))
}

fn render_first_page_png_impl<'font, 'image>(
    scene: &DocumentScene,
    mut resolve_font: impl FnMut(&str) -> Option<RasterFontResource<'font>>,
    mut resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
    images_supported: bool,
) -> Result<Vec<u8>, RasterError> {
    scene.validate().map_err(RasterError::InvalidScene)?;
    let mut fonts = RasterFontCache::default();
    let mut images = HashMap::<String, Arc<Pixmap>>::new();
    let mut image_budget = ImageBudget::default();
    render_page_png(
        &scene.pages[0],
        &mut resolve_font,
        &mut resolve_image,
        images_supported,
        &mut fonts,
        &mut images,
        &mut image_budget,
        None,
    )
}

fn render_page_png<'font, 'image>(
    page: &Page,
    resolve_font: &mut impl FnMut(&str) -> Option<RasterFontResource<'font>>,
    resolve_image: &mut impl FnMut(&str) -> Option<&'image [u8]>,
    images_supported: bool,
    fonts: &mut RasterFontCache,
    images: &mut HashMap<String, Arc<Pixmap>>,
    image_budget: &mut ImageBudget,
    resolution: Option<RasterPageResolution>,
) -> Result<Vec<u8>, RasterError> {
    let (width, height) = if let Some(resolution) = resolution {
        (resolution.width, resolution.height)
    } else {
        (
            raster_dimension(page.size.width, page.size.width, page.size.height)?,
            raster_dimension(page.size.height, page.size.width, page.size.height)?,
        )
    };

    let mut context = RenderContext::new_with(
        width,
        height,
        RenderSettings {
            level: Level::baseline(),
            num_threads: 0,
            // Use the enabled f32 pipeline for coverage and compositing accuracy.
            render_mode: RenderMode::OptimizeQuality,
        },
    );
    let mut resources = Resources::new();
    context.set_paint(WHITE);
    context.fill_rect(&KurboRect::new(
        0.0,
        0.0,
        f64::from(width),
        f64::from(height),
    ));
    let raster_scale = resolution.map_or(1, |resolution| resolution.scale);
    if let Some(resolution) = resolution {
        // Geometry, clipping, glyph sizes/strokes and image paint transforms remain
        // in the retained logical coordinate system. Apply the native scale once.
        context.set_transform(Affine::scale(f64::from(resolution.scale)));
    }
    // Intersect paint geometry, not antialiased masks: multiplying two edge
    // coverages would incorrectly square coverage at the physical page edge.
    let page_rect = KurboRect::new(0.0, 0.0, page.size.width, page.size.height);
    for (index, operation) in page.operations.iter().enumerate() {
        match operation {
            Operation::Text {
                font,
                font_size,
                color,
                glyphs,
                ..
            } => {
                if !fonts.instances.contains_key(font) {
                    let resource =
                        resolve_font(font).ok_or_else(|| RasterError::MissingFont(font.clone()))?;
                    fonts.insert(font, resource)?;
                }
                let instance = &fonts.instances[font];
                let synthetic_bold = instance.synthetic_bold;
                let grouped_opacity = synthetic_bold && color.a < 1.0;
                if grouped_opacity {
                    context.push_opacity_layer(color.a as f32);
                    context.set_paint(AlphaColor::<Srgb>::new([
                        color.r as f32,
                        color.g as f32,
                        color.b as f32,
                        1.0,
                    ]));
                } else {
                    context.set_paint(raster_color(color));
                }

                let positioned_glyphs = glyphs
                    .iter()
                    .map(|glyph| {
                        Ok(Glyph {
                            id: glyph.id,
                            x: raster_value(glyph_raster_origin(glyph.x, raster_scale), "glyph.x")?,
                            y: raster_value(glyph_raster_origin(glyph.y, raster_scale), "glyph.y")?,
                        })
                    })
                    .collect::<Result<Vec<_>, RasterError>>()?;
                let font_size = raster_value(*font_size, "font_size")?;
                // Boundary inspection must use the same resolved face as painting,
                // including across pages; a resolver is not a second font authority.
                let cached_font = &instance.font;
                let face = ttf_parser::Face::parse(cached_font.data.as_ref(), cached_font.index)
                    .map_err(|_| RasterError::UnsupportedOperation {
                        index,
                        kind: "invalid-boundary-font",
                    })?;
                let variable_face = if instance.variable_outline {
                    Some(
                        skrifa::FontRef::from_index(cached_font.data.as_ref(), cached_font.index)
                            .map_err(|_| RasterError::InvalidFontVariations(font.clone()))?,
                    )
                } else {
                    None
                };
                let scale = f64::from(font_size) / f64::from(face.units_per_em());
                let mut outlines = HashMap::<u16, BezPath>::new();
                let mut boundary = Vec::new();
                for glyph in &positioned_glyphs {
                    let id =
                        u16::try_from(glyph.id).map_err(|_| RasterError::UnsupportedOperation {
                            index,
                            kind: "invalid-glyph-id",
                        })?;
                    let gid = ttf_parser::GlyphId(id);
                    if face.is_color_glyph(gid)
                        || face.glyph_raster_image(gid, u16::MAX).is_some()
                        || face.glyph_svg_image(gid).is_some()
                    {
                        return Err(RasterError::UnsupportedOperation {
                            index,
                            kind: "non-outline-boundary-glyph",
                        });
                    }
                    if let Some(variable_face) = &variable_face {
                        // Paint and clipping use the same engine, f32 size and
                        // normalized location. Default-face integer bounds are
                        // not authoritative for a nondefault variable instance.
                        let outline = if let Some(path) = outlines.get(&id) {
                            path.clone()
                        } else {
                            let glyph = variable_face
                                .outline_glyphs()
                                .get(skrifa::GlyphId::new(glyph.id))
                                .ok_or(RasterError::UnsupportedOperation {
                                    index,
                                    kind: "unknown-boundary-glyph-outline",
                                })?;
                            let mut builder = GlyphOutline(BezPath::new());
                            glyph
                                .draw(
                                    DrawSettings::unhinted(
                                        FontSize::new(font_size),
                                        LocationRef::new(&instance.location),
                                    ),
                                    &mut builder,
                                )
                                .map_err(|_| RasterError::UnsupportedOperation {
                                    index,
                                    kind: "invalid-variable-glyph-outline",
                                })?;
                            outlines.insert(id, builder.0.clone());
                            builder.0
                        };
                        let path = Affine::translate((f64::from(glyph.x), f64::from(glyph.y)))
                            * Affine::scale_non_uniform(1., -1.)
                            * outline;
                        let outset = if synthetic_bold {
                            let style = KurboStroke::new(f64::from(font_size / 24.));
                            style.width * style.miter_limit.max(1.)
                        } else {
                            0.
                        };
                        if !path.elements().is_empty()
                            && inside_page(path.bounding_box().inflate(outset, outset), page_rect)
                        {
                            boundary.push(None);
                        } else {
                            boundary.push(Some(path));
                        }
                        continue;
                    }
                    let bbox = face.glyph_bounding_box(gid);
                    let bounds = bbox.map(|b| {
                        KurboRect::new(
                            f64::from(glyph.x) + f64::from(b.x_min) * scale,
                            f64::from(glyph.y) - f64::from(b.y_max) * scale,
                            f64::from(glyph.x) + f64::from(b.x_max) * scale,
                            f64::from(glyph.y) - f64::from(b.y_min) * scale,
                        )
                    });
                    let outset = if synthetic_bold {
                        let style = KurboStroke::new(f64::from(font_size / 24.0));
                        style.width * style.miter_limit.max(1.0)
                    } else {
                        0.0
                    };
                    if bounds.is_some_and(|b| inside_page(b.inflate(outset, outset), page_rect)) {
                        boundary.push(None);
                        continue;
                    }
                    if bbox.is_none() && face.glyph_index(' ') == Some(gid) {
                        boundary.push(Some(BezPath::new()));
                        continue;
                    }
                    let outline = if let Some(path) = outlines.get(&id) {
                        path.clone()
                    } else {
                        let mut builder = GlyphOutline(BezPath::new());
                        face.outline_glyph(gid, &mut builder).ok_or(
                            RasterError::UnsupportedOperation {
                                index,
                                kind: "unknown-boundary-glyph-outline",
                            },
                        )?;
                        outlines.insert(id, builder.0.clone());
                        builder.0
                    };
                    boundary.push(Some(
                        Affine::translate((f64::from(glyph.x), f64::from(glyph.y)))
                            * Affine::scale_non_uniform(scale, -scale)
                            * outline,
                    ));
                }
                // Preserve glyph order and the existing fill-all/stroke-all ordering.
                let all_inside = boundary.iter().all(Option::is_none);
                if all_inside {
                    context
                        .glyph_run(&mut resources, &instance.font)
                        .font_size(font_size)
                        .normalized_coords(&instance.normalized_bits)
                        .hint(false)
                        .fill_glyphs(positioned_glyphs.iter().copied());
                } else {
                    for (glyph, outline) in positioned_glyphs.iter().zip(&boundary) {
                        if let Some(path) = outline {
                            context.set_fill_rule(peniko::Fill::NonZero);
                            context.fill_path(&clip_page_geometry(path, page_rect)?);
                        } else {
                            context
                                .glyph_run(&mut resources, &instance.font)
                                .font_size(font_size)
                                .normalized_coords(&instance.normalized_bits)
                                .hint(false)
                                .fill_glyphs(std::iter::once(*glyph));
                        }
                    }
                }
                if synthetic_bold {
                    let style = KurboStroke::new(f64::from(font_size / 24.0));
                    context.set_stroke(style.clone());
                    if all_inside {
                        context
                            .glyph_run(&mut resources, &instance.font)
                            .font_size(font_size)
                            .normalized_coords(&instance.normalized_bits)
                            .hint(false)
                            .stroke_glyphs(positioned_glyphs.iter().copied());
                    } else {
                        for (glyph, outline) in positioned_glyphs.iter().zip(&boundary) {
                            if let Some(path) = outline {
                                paint_page_stroke(&mut context, path, &style, page_rect)?;
                            } else {
                                context
                                    .glyph_run(&mut resources, &instance.font)
                                    .font_size(font_size)
                                    .normalized_coords(&instance.normalized_bits)
                                    .hint(false)
                                    .stroke_glyphs(std::iter::once(*glyph));
                            }
                        }
                    }
                }
                if grouped_opacity {
                    context.pop_layer();
                }
            },
            Operation::Link { .. } => {},
            Operation::Path {
                data,
                fill,
                fill_rule,
                stroke,
                ..
            } => {
                let path = BezPath::from_svg(data).map_err(|error| RasterError::InvalidPath {
                    index,
                    message: error.to_string(),
                })?;
                if let Some(fill) = fill {
                    context.set_fill_rule(match fill_rule {
                        FillRule::NonZero => peniko::Fill::NonZero,
                        FillRule::EvenOdd => peniko::Fill::EvenOdd,
                    });
                    context.set_paint(raster_color(fill));
                    context.fill_path(&clip_page_geometry(&path, page_rect)?);
                }
                if let Some(stroke) = stroke {
                    context.set_paint(raster_color(&stroke.color));
                    let style =
                        KurboStroke::new(raster_value(stroke.width, "path.stroke.width")?.into());
                    paint_page_stroke(&mut context, &path, &style, page_rect)?;
                }
            },
            Operation::Image {
                bounds, resource, ..
            } => {
                if !images_supported {
                    return Err(RasterError::UnsupportedOperation {
                        index,
                        kind: "image",
                    });
                }
                if !images.contains_key(resource) {
                    let bytes = resolve_image(resource)
                        .ok_or_else(|| RasterError::MissingImage(resource.clone()))?;
                    images.insert(
                        resource.clone(),
                        load_image(index, resource, bytes, image_budget)?,
                    );
                }
                let image = images[resource].clone();
                let x = f64::from(raster_value(bounds.x, "image.x")?);
                let y = f64::from(raster_value(bounds.y, "image.y")?);
                let width = f64::from(raster_value(bounds.width, "image.width")?);
                let height = f64::from(raster_value(bounds.height, "image.height")?);
                let destination = KurboRect::new(x, y, x + width, y + height);
                let transform = Affine::translate((x, y)).pre_scale_non_uniform(
                    width / f64::from(image.width()),
                    height / f64::from(image.height()),
                );
                context.set_paint(Image {
                    image: ImageSource::Pixmap(image),
                    sampler: peniko::ImageSampler {
                        quality: peniko::ImageQuality::Low,
                        ..Default::default()
                    },
                });
                context.set_paint_transform(transform);
                context.fill_rect(&destination.intersect(page_rect));
                context.reset_paint_transform();
            },
        }
    }

    context.flush();
    let mut pixmap = Pixmap::new(width, height);
    context.render_to_pixmap(&mut resources, &mut pixmap);
    if resolution.is_some() {
        // Release command/coverage buffers before the PNG codec's working buffers.
        drop(context);
        drop(resources);
        return encode_srgb_page_bounded(pixmap);
    }
    encode_srgb_page(pixmap).map_err(|error| RasterError::PngEncoding(error.to_string()))
}

fn encode_srgb_page(pixmap: Pixmap) -> Result<Vec<u8>, png::EncodingError> {
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, pixmap.width() as u32, pixmap.height() as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_srgb(png::SrgbRenderingIntent::RelativeColorimetric);
    let mut writer = encoder.write_header()?;
    let pixels = pixmap.take_unpremultiplied();
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b, p.a]).collect();
    writer.write_image_data(&bytes)?;
    writer.finish()?;
    Ok(output)
}

struct BoundedPngOutput {
    bytes: Vec<u8>,
    limit: u64,
}

impl Write for BoundedPngOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let length = self
            .bytes
            .len()
            .checked_add(bytes.len())
            .filter(|length| *length as u64 <= self.limit)
            .ok_or_else(|| {
                std::io::Error::other("preview exceeds actual encoded-output byte limit")
            })?;
        // Reserve exactly the admitted length before growth; a doubling allocation
        // would otherwise exceed the advertised output reservation near the cap.
        self.bytes
            .try_reserve_exact(length - self.bytes.len())
            .map_err(std::io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encode_srgb_page_bounded(pixmap: Pixmap) -> Result<Vec<u8>, RasterError> {
    let mut output = BoundedPngOutput {
        bytes: Vec::new(),
        limit: RESOLUTION_MAX_OUTPUT_BYTES,
    };
    let encode = || -> Result<(), png::EncodingError> {
        let mut encoder =
            png::Encoder::new(&mut output, pixmap.width() as u32, pixmap.height() as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::RelativeColorimetric);
        let mut writer = encoder.write_header()?;
        let pixels = pixmap.take_unpremultiplied();
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b, p.a]).collect();
        writer.write_image_data(&bytes)?;
        writer.finish()?;
        Ok(())
    };
    encode().map_err(|e| RasterError::PngEncoding(e.to_string()))?;
    Ok(output.bytes)
}

fn load_image(
    index: usize,
    resource: &str,
    bytes: &[u8],
    image_budget: &mut ImageBudget,
) -> Result<Arc<Pixmap>, RasterError> {
    if bytes.starts_with(b"\xff\xd8\xff") {
        return load_jpeg(index, resource, bytes, image_budget);
    }
    load_png(index, resource, bytes, image_budget)
}

fn load_png(
    index: usize,
    resource: &str,
    bytes: &[u8],
    image_budget: &mut ImageBudget,
) -> Result<Arc<Pixmap>, RasterError> {
    check_encoded_bytes(bytes.len()).map_err(|error| image_limit_error(resource, error))?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(RasterError::InvalidImage {
            index,
            resource: resource.into(),
            message: "CPU preview supports PNG and JPEG resources only".into(),
        });
    }
    let (width, height) = png_dimensions(bytes).ok_or_else(|| RasterError::InvalidImage {
        index,
        resource: resource.into(),
        message: "PNG resource has no valid IHDR dimensions".into(),
    })?;
    let charge = image_budget
        .check(width, height, 4)
        .map_err(|error| image_limit_error(resource, error))?;
    let pixmap = if png_has_icc(index, resource, bytes)? {
        load_profiled_png(index, resource, bytes, width, height)?
    } else {
        // Preserve the established metadata-free decode/quantization path.
        Pixmap::from_png(Cursor::new(bytes)).map_err(|error| RasterError::InvalidImage {
            index,
            resource: resource.into(),
            message: error.to_string(),
        })?
    };
    image_budget.commit(charge);
    Ok(Arc::new(pixmap))
}

// JPEG metadata is interpreted from framed markers, never arbitrary byte searches.
// ICC APP2 chunks must form one complete, unique, bounded ordered sequence.
fn jpeg_profile(
    index: usize,
    resource: &str,
    bytes: &[u8],
) -> Result<Option<Vec<u8>>, RasterError> {
    let invalid = |message: &str| RasterError::InvalidImage {
        index,
        resource: resource.into(),
        message: message.into(),
    };
    let mut offset = 2_usize;
    let mut chunks = Vec::new();
    let mut seen = [false; 256];
    let mut declared_count = None;
    let mut profile_bytes = 0_usize;
    let mut scans = 0;
    let mut ended = false;
    let mut frame_seen = false;
    while offset < bytes.len() {
        if bytes[offset] != 0xff {
            return Err(invalid("invalid JPEG marker framing"));
        }
        while bytes.get(offset) == Some(&0xff) {
            offset += 1;
        }
        let marker = *bytes
            .get(offset)
            .ok_or_else(|| invalid("truncated JPEG marker"))?;
        offset += 1;
        if marker == 0xd9 {
            ended = true;
            break;
        }
        if marker == 0xd8 || marker == 0 || matches!(marker, 0xd0..=0xd7) {
            return Err(invalid("unexpected JPEG standalone marker"));
        }
        let length_bytes = bytes
            .get(offset..offset + 2)
            .ok_or_else(|| invalid("truncated JPEG segment length"))?;
        let length = u16::from_be_bytes(length_bytes.try_into().unwrap()) as usize;
        let end = offset
            .checked_add(length)
            .filter(|end| length >= 2 && *end <= bytes.len())
            .ok_or_else(|| invalid("truncated JPEG segment body"))?;
        let body = &bytes[offset + 2..end];
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            if !matches!(marker, 0xc0 | 0xc2) || body.first() != Some(&8) {
                return Err(invalid(
                    "JPEG preview requires 8-bit baseline or progressive Huffman coding",
                ));
            }
            if frame_seen || body.len() < 6 {
                return Err(invalid("invalid JPEG frame header"));
            }
            frame_seen = true;
            let components = usize::from(body[5]);
            if !matches!(components, 1 | 3) {
                return Err(invalid(
                    "JPEG preview requires grayscale, RGB or YCbCr pixels; CMYK/YCCK are unsupported",
                ));
            }
            if body.len() != 6 + components * 3 {
                return Err(invalid("invalid JPEG component header"));
            }
            let mut sampling_sum = 0_u64;
            for component in body[6..].chunks_exact(3) {
                let (h, v) = (component[1] >> 4, component[1] & 15);
                if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                    return Err(invalid("invalid JPEG sampling factors"));
                }
                sampling_sum += u64::from(h) * u64::from(v);
            }
            let height = u64::from(u16::from_be_bytes(body[1..3].try_into().unwrap()));
            let width = u64::from(u16::from_be_bytes(body[3..5].try_into().unwrap()));
            check_jpeg_working_reservation(width, height, sampling_sum)
                .map_err(|message| invalid(message))?;
        }
        if marker == 0xe2 && body.starts_with(b"ICC_PROFILE") {
            if body.len() < 14 || &body[..12] != b"ICC_PROFILE\0" || body[12] == 0 || body[13] == 0
            {
                return Err(invalid("malformed JPEG ICC segment"));
            }
            // Krilla's shared JPEG metadata decoder admits fewer than 255 ICC
            // segments. Bound tuple growth and validate authority before push.
            let (sequence, count) = (body[12], body[13]);
            if count == 255 || chunks.len() >= 254 {
                return Err(invalid("JPEG ICC exceeds 254-segment admission limit"));
            }
            if sequence > count
                || seen[usize::from(sequence)]
                || declared_count.is_some_and(|expected| expected != count)
            {
                return Err(invalid("incomplete or duplicate JPEG ICC sequence"));
            }
            declared_count = Some(count);
            seen[usize::from(sequence)] = true;
            profile_bytes = profile_bytes
                .checked_add(body.len() - 14)
                .filter(|n| *n <= ICC_PROFILE_BYTES)
                .ok_or_else(|| invalid("JPEG ICC profile exceeds 4 MiB admission limit"))?;
            chunks.push((body[12], body[13], &body[14..]));
        }
        offset = end;
        if marker == 0xda {
            scans += 1;
            if scans > 100 {
                return Err(invalid("JPEG exceeds 100-scan admission limit"));
            }
            // Skip entropy-coded bytes, byte stuffing, fill and restart markers.
            while offset < bytes.len() {
                if bytes[offset] != 0xff {
                    offset += 1;
                    continue;
                }
                let start = offset;
                while bytes.get(offset) == Some(&0xff) {
                    offset += 1;
                }
                match bytes.get(offset) {
                    Some(0 | 0xd0..=0xd7) => offset += 1,
                    Some(_) => {
                        offset = start;
                        break;
                    },
                    None => return Err(invalid("truncated JPEG entropy marker")),
                }
            }
        }
    }
    if !ended {
        return Err(invalid("JPEG has no complete end marker"));
    }
    if chunks.is_empty() {
        return Ok(None);
    }
    chunks.sort_by_key(|chunk| chunk.0);
    if chunks
        .iter()
        .enumerate()
        .any(|(i, chunk)| usize::from(chunk.0) != i + 1 || usize::from(chunk.1) != chunks.len())
    {
        return Err(invalid("incomplete or duplicate JPEG ICC sequence"));
    }
    let mut profile = Vec::with_capacity(profile_bytes);
    for (_, _, bytes) in chunks {
        profile.extend_from_slice(bytes);
    }
    Ok(Some(profile))
}

// Conservative per-image admission reservation, not a process RSS guarantee.
// zune progressive coefficients use MCU_x*MCU_y*64*sum(h_i*v_i) i16s.
// ceil(width/8),ceil(height/8) upper-bound MCU counts even for separate scans.
// Reserve coefficients for baseline too, 8B/pixel for simultaneous RGBA
// orientation buffers, and generous scanline/metadata overhead. Existing image
// cache/document limits are independent of this transient working policy.
fn check_jpeg_working_reservation(
    width: u64,
    height: u64,
    sampling_sum: u64,
) -> Result<(), &'static str> {
    let reservation = jpeg_working_reservation(width, height, sampling_sum);
    if reservation.is_none_or(|bytes| bytes > 256 * 1024 * 1024) {
        return Err("JPEG codec working-buffer reservation exceeds 256 MiB admission limit");
    }
    Ok(())
}

fn jpeg_working_reservation(width: u64, height: u64, sampling_sum: u64) -> Option<u64> {
    width
        .div_ceil(8)
        .checked_mul(height.div_ceil(8))
        .and_then(|n| n.checked_mul(128))
        .and_then(|n| n.checked_mul(sampling_sum))
        .and_then(|n| {
            width
                .checked_mul(height)
                .and_then(|p| p.checked_mul(8))
                .and_then(|p| n.checked_add(p))
        })
        .and_then(|n| {
            width
                .div_ceil(8)
                .checked_mul(8 * 4096)
                .and_then(|rows| n.checked_add(rows))
        })
        .and_then(|n| n.checked_add(8 * 1024 * 1024))
}

fn load_jpeg(
    index: usize,
    resource: &str,
    bytes: &[u8],
    image_budget: &mut ImageBudget,
) -> Result<Arc<Pixmap>, RasterError> {
    use moxcms::{
        ColorProfile, DataColorSpace, Layout, ParsingOptions, RenderingIntent, TransformOptions,
    };
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };
    let invalid = |message: String| RasterError::InvalidImage {
        index,
        resource: resource.into(),
        message,
    };
    check_encoded_bytes(bytes.len()).map_err(|e| image_limit_error(resource, e))?;
    let dimensions = imagesize::blob_size(bytes).map_err(|e| invalid(e.to_string()))?;
    let charge = image_budget
        .check(dimensions.width as u64, dimensions.height as u64, 4)
        .map_err(|e| image_limit_error(resource, e))?;
    let profile = jpeg_profile(index, resource, bytes)?;
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(16_384)
        .set_max_height(16_384)
        .jpeg_set_max_scans(100);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|e| invalid(e.to_string()))?;
    let gray =
        match decoder.input_colorspace() {
            Some(ColorSpace::Luma) => true,
            Some(ColorSpace::RGB | ColorSpace::YCbCr) => false,
            _ => return Err(invalid(
                "JPEG preview requires grayscale, RGB or YCbCr pixels; CMYK/YCCK are unsupported"
                    .into(),
            )),
        };
    if decoder.dimensions() != Some((dimensions.width, dimensions.height)) {
        return Err(invalid(
            "JPEG decoder dimensions differ from admitted dimensions".into(),
        ));
    }
    // Decode samples without orientation; color-manage before the shared
    // EXIF mapping, retaining the original canonical destination bounds.
    decoder.set_options(decoder.options().clone().jpeg_set_out_colorspace(if gray {
        ColorSpace::Luma
    } else {
        ColorSpace::RGB
    }));
    let channels = if gray { 1 } else { 3 };
    let expected = dimensions.width * dimensions.height * channels;
    if decoder.output_buffer_size() != Some(expected) {
        return Err(invalid("JPEG output buffer size differs".into()));
    }
    let transform = if let Some(profile) = profile {
        let source = ColorProfile::new_from_slice_with_options(
            &profile,
            ParsingOptions {
                max_profile_size: ICC_PROFILE_BYTES + 1,
                max_allowed_clut_size: ICC_CLUT_BYTES,
                max_allowed_trc_size: ICC_TRC_ELEMENTS,
            },
        )
        .map_err(|e| invalid(format!("invalid or over-budget JPEG ICC profile: {e}")))?;
        if source.color_space
            != if gray {
                DataColorSpace::Gray
            } else {
                DataColorSpace::Rgb
            }
        {
            return Err(invalid(
                "JPEG ICC profile does not match its pixel color space".into(),
            ));
        }
        Some(
            source
                .create_transform_8bit(
                    if gray { Layout::Gray } else { Layout::Rgb },
                    &ColorProfile::new_srgb(),
                    Layout::Rgba,
                    TransformOptions {
                        rendering_intent: RenderingIntent::RelativeColorimetric,
                        allow_use_cicp_transfer: false,
                        ..TransformOptions::default()
                    },
                )
                .map_err(|e| invalid(format!("unsupported JPEG ICC transform: {e}")))?,
        )
    } else {
        None
    };
    let mut decoded = vec![0; expected];
    decoder
        .decode_into(&mut decoded)
        .map_err(|e| invalid(e.to_string()))?;
    drop(decoder);
    let mut pixmap = Pixmap::new(dimensions.width as u16, dimensions.height as u16);
    let target = pixmap.data_as_u8_slice_mut();
    if let Some(transform) = transform {
        for (src, dst) in decoded
            .chunks_exact(dimensions.width * channels)
            .zip(target.chunks_exact_mut(dimensions.width * 4))
        {
            transform
                .transform(src, dst)
                .map_err(|e| invalid(format!("JPEG ICC conversion failed: {e}")))?;
            for pixel in dst.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
    } else {
        for (src, dst) in decoded
            .chunks_exact(channels)
            .zip(target.chunks_exact_mut(4))
        {
            dst.copy_from_slice(&[
                src[0],
                src[if gray { 0 } else { 1 }],
                src[if gray { 0 } else { 2 }],
                255,
            ]);
        }
    }
    drop(decoded);
    pixmap.set_may_have_transparency(false);
    let orientation = crate::image_orientation::jpeg_orientation(bytes).map_err(invalid)?;
    let pixmap = orient_jpeg_pixmap(pixmap, orientation);
    image_budget.commit(charge);
    Ok(Arc::new(pixmap))
}

fn orient_jpeg_pixmap(source: Pixmap, orientation: image::metadata::Orientation) -> Pixmap {
    use image::metadata::Orientation::*;
    if orientation == NoTransforms {
        return source;
    }
    let (width, height) = (source.width(), source.height());
    let swapped = matches!(
        orientation,
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH
    );
    let mut target = Pixmap::new(
        if swapped { height } else { width },
        if swapped { width } else { height },
    );
    for y in 0..height {
        for x in 0..width {
            let (dx, dy) = match orientation {
                NoTransforms => (x, y),
                FlipHorizontal => (width - 1 - x, y),
                Rotate180 => (width - 1 - x, height - 1 - y),
                FlipVertical => (x, height - 1 - y),
                Rotate90 => (height - 1 - y, x),
                Rotate270 => (y, width - 1 - x),
                Rotate90FlipH => (y, x),
                Rotate270FlipH => (height - 1 - y, width - 1 - x),
            };
            let from = (usize::from(y) * usize::from(width) + usize::from(x)) * 4;
            let to = (usize::from(dy) * usize::from(target.width()) + usize::from(dx)) * 4;
            target.data_as_u8_slice_mut()[to..to + 4]
                .copy_from_slice(&source.data_as_u8_slice()[from..from + 4]);
        }
    }
    target.set_may_have_transparency(false);
    target
}

// Admission limits, not a claim that every RGB ICC profile is supported.
const ICC_PROFILE_BYTES: usize = 4 * 1024 * 1024;
const ICC_CLUT_BYTES: usize = 1024 * 1024;
const ICC_TRC_ELEMENTS: usize = 65_536;

// PNG decoders may discard malformed ancillary ICC chunks. Independently detect
// their framed presence so a broken color authority can never become untagged.
fn png_has_icc(index: usize, resource: &str, bytes: &[u8]) -> Result<bool, RasterError> {
    let invalid = |message: &str| RasterError::InvalidImage {
        index,
        resource: resource.into(),
        message: message.into(),
    };
    let mut found = false;
    let mut offset = 8_usize;
    while offset < bytes.len() {
        let header_end = offset
            .checked_add(8)
            .ok_or_else(|| invalid("PNG chunk offset overflow"))?;
        let header = bytes
            .get(offset..header_end)
            .ok_or_else(|| invalid("PNG chunk header is truncated"))?;
        let length = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let end = header_end
            .checked_add(length)
            .and_then(|end| end.checked_add(4))
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| invalid("PNG chunk body or CRC is truncated"))?;
        let kind = &header[4..8];
        if kind == b"iCCP" {
            if found {
                return Err(invalid("duplicate PNG ICC profile"));
            }
            found = true;
        }
        if kind == b"IEND" {
            break;
        }
        offset = end;
    }
    Ok(found)
}

fn load_profiled_png(
    index: usize,
    resource: &str,
    bytes: &[u8],
    width: u64,
    height: u64,
) -> Result<Pixmap, RasterError> {
    use moxcms::{
        ColorProfile, DataColorSpace, Layout, ParsingOptions, RenderingIntent, TransformOptions,
    };
    let invalid = |message: String| RasterError::InvalidImage {
        index,
        resource: resource.into(),
        message,
    };
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    // Bounds ancillary decompression too, before the ICC parser sees the data.
    decoder.set_limits(png::Limits {
        bytes: 64 * 1024 * 1024,
    });
    decoder.set_transformations(png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|e| invalid(e.to_string()))?;
    let info = reader.info();
    if info.bit_depth != png::BitDepth::Eight
        || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
    {
        return Err(invalid(
            "ICC PNG preview requires RGB/RGBA8 source pixels".into(),
        ));
    }
    let icc = info
        .icc_profile
        .as_deref()
        .ok_or_else(|| invalid("PNG ICC profile is malformed or unavailable".into()))?;
    if icc.len() > ICC_PROFILE_BYTES {
        return Err(invalid(
            "PNG ICC profile exceeds 4 MiB admission limit".into(),
        ));
    }
    let source = ColorProfile::new_from_slice_with_options(
        icc,
        ParsingOptions {
            max_profile_size: ICC_PROFILE_BYTES + 1,
            max_allowed_clut_size: ICC_CLUT_BYTES,
            max_allowed_trc_size: ICC_TRC_ELEMENTS,
        },
    )
    .map_err(|e| invalid(format!("invalid or over-budget PNG ICC profile: {e}")))?;
    if source.color_space != DataColorSpace::Rgb {
        return Err(invalid("PNG ICC profile must describe RGB pixels".into()));
    }
    let transform = source
        .create_transform_8bit(
            Layout::Rgba,
            &ColorProfile::new_srgb(),
            Layout::Rgba,
            TransformOptions {
                rendering_intent: RenderingIntent::RelativeColorimetric,
                allow_use_cicp_transfer: false,
                ..TransformOptions::default()
            },
        )
        .map_err(|e| invalid(format!("unsupported PNG ICC transform: {e}")))?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| invalid("PNG ICC pixel buffer size overflow".into()))?;
    let expected = width as usize * height as usize * 4;
    if size != expected {
        return Err(invalid("PNG ICC RGBA buffer size mismatch".into()));
    }
    let mut straight = vec![0_u8; size];
    let frame = reader
        .next_frame(&mut straight)
        .map_err(|e| invalid(e.to_string()))?;
    if frame.color_type != png::ColorType::Rgba || frame.buffer_size() != expected {
        return Err(invalid(
            "PNG ICC decoder did not produce RGBA8 pixels".into(),
        ));
    }
    let mut pixmap = Pixmap::new(width as u16, height as u16);
    let target = pixmap.data_as_u8_slice_mut();
    for (src, dst) in straight
        .chunks_exact(width as usize * 4)
        .zip(target.chunks_exact_mut(width as usize * 4))
    {
        transform
            .transform(src, dst)
            .map_err(|e| invalid(format!("PNG ICC conversion failed: {e}")))?;
        for (original, pixel) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            // Alpha is coverage, never color-managed. Match Vello's floor
            // premultiplication exactly, after transforming straight RGB.
            pixel[3] = original[3];
            for channel in &mut pixel[..3] {
                *channel = ((*channel as u16 * original[3] as u16) / 255) as u8;
            }
        }
    }
    pixmap.set_may_have_transparency(straight.chunks_exact(4).any(|p| p[3] != 255));
    Ok(pixmap)
}

const PAGE_CLIP_TOLERANCE: f64 = 1.0 / 1024.0;

fn bounded_page_flatten(path: &BezPath) -> Result<BezPath, RasterError> {
    if path.elements().len() > 4096 {
        return Err(RasterError::GeometryBudget("input elements"));
    }
    let mut plan = Vec::new();
    let mut current = Point::ZERO;
    let mut start = Point::ZERO;
    let mut total = 0_usize;
    for element in path.iter() {
        let (points, acceleration) = match element {
            PathEl::MoveTo(p) | PathEl::LineTo(p) => (vec![p], 0.0),
            PathEl::QuadTo(a, b) => (
                vec![a, b],
                (current.to_vec2() - a.to_vec2() * 2.0 + b.to_vec2()).hypot() * 2.0,
            ),
            PathEl::CurveTo(a, b, c) => (
                vec![a, b, c],
                ((current.to_vec2() - a.to_vec2() * 2.0 + b.to_vec2())
                    .hypot()
                    .max((a.to_vec2() - b.to_vec2() * 2.0 + c.to_vec2()).hypot()))
                    * 6.0,
            ),
            PathEl::ClosePath => (vec![], 0.0),
        };
        if points.iter().any(|p| {
            !p.x.is_finite()
                || !p.y.is_finite()
                || p.x.abs() > 1_000_000.0
                || p.y.abs() > 1_000_000.0
        }) || !acceleration.is_finite()
        {
            return Err(RasterError::GeometryBudget("coordinate extent"));
        }
        // Linear interpolation error <= max ||B''|| / (8*n*n).
        // Bound every allocation and iteration before emitting any segments.
        let steps = (acceleration / (8.0 * PAGE_CLIP_TOLERANCE))
            .sqrt()
            .ceil()
            .max(1.0) as usize;
        total = total
            .checked_add(steps)
            .filter(|n| *n <= 32768)
            .ok_or(RasterError::GeometryBudget("flattened vertices"))?;
        plan.push((element, steps, current));
        match element {
            PathEl::MoveTo(p) => {
                current = p;
                start = p;
            },
            PathEl::LineTo(p) | PathEl::QuadTo(_, p) | PathEl::CurveTo(_, _, p) => current = p,
            PathEl::ClosePath => current = start,
        }
    }
    let mut output = BezPath::new();
    for (element, steps, origin) in plan {
        match element {
            PathEl::MoveTo(p) => output.move_to(p),
            PathEl::LineTo(p) => output.line_to(p),
            PathEl::ClosePath => output.close_path(),
            PathEl::QuadTo(a, b) => {
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    output.line_to(origin.lerp(a, t).lerp(a.lerp(b, t), t));
                }
            },
            PathEl::CurveTo(a, b, c) => {
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    let ab = a.lerp(b, t);
                    output.line_to(
                        origin
                            .lerp(a, t)
                            .lerp(ab, t)
                            .lerp(ab.lerp(b.lerp(c, t), t), t),
                    );
                }
            },
        }
    }
    Ok(output)
}

fn inside_page(bounds: KurboRect, page: KurboRect) -> bool {
    bounds.x0 >= page.x0 && bounds.y0 >= page.y0 && bounds.x1 <= page.x1 && bounds.y1 <= page.y1
}

fn paint_page_stroke(
    context: &mut RenderContext,
    path: &BezPath,
    style: &KurboStroke,
    page: KurboRect,
) -> Result<(), RasterError> {
    // Include miter expansion in the conservative fast-path bounds.
    let outset = style.width * style.miter_limit.max(1.0);
    if inside_page(path.bounding_box().inflate(outset, outset), page) {
        context.set_stroke(style.clone());
        context.stroke_path(path);
    } else {
        let linear = bounded_page_flatten(path)?;
        // A full turn needs no more than this conservative chord subdivision
        // bound. Reserve for two caps/joins per input vertex before expansion.
        if !style.width.is_finite() || !(0.0..=65536.0).contains(&style.width) {
            return Err(RasterError::GeometryBudget("stroke expansion"));
        }
        let arc_steps =
            ((std::f64::consts::TAU * (style.width / PAGE_CLIP_TOLERANCE).sqrt()).ceil() as usize)
                .checked_add(16)
                .ok_or(RasterError::GeometryBudget("stroke expansion"))?;
        if linear
            .elements()
            .len()
            .checked_mul(arc_steps)
            .is_none_or(|n| n > 262144)
        {
            return Err(RasterError::GeometryBudget("stroke expansion"));
        }
        let outline = kurbo::stroke(
            linear.iter(),
            style,
            &kurbo::StrokeOpts::default(),
            PAGE_CLIP_TOLERANCE,
        );
        if outline.elements().len() > 262144 {
            return Err(RasterError::GeometryBudget("stroke output"));
        }
        context.set_fill_rule(peniko::Fill::NonZero);
        let clipped = clip_page_geometry(&outline, page)?;
        context.fill_path(&normalize_stroke_winding(&clipped));
    }
    Ok(())
}

/// Remove redundant local offset loops before Vello integrates their winding.
/// Kurbo's inner joins can contain winding-two triangles. Their filled area is
/// unchanged by removing one winding, but averaging first and clamping later
/// would give those triangles too much antialias coverage.
fn normalize_stroke_winding(path: &BezPath) -> BezPath {
    if path
        .iter()
        .any(|element| matches!(element, PathEl::QuadTo(..) | PathEl::CurveTo(..)))
    {
        // Only normalize contours already linearized by page clipping. Curve
        // flattening would require a separate geometric approximation argument.
        return path.clone();
    }
    let mut contours = Vec::<Vec<Point>>::new();
    let mut points = Vec::new();
    for element in path.iter() {
        match element {
            PathEl::MoveTo(point) => {
                if !points.is_empty() {
                    return path.clone();
                }
                points.push(point);
            },
            PathEl::LineTo(point) => {
                if points.is_empty() {
                    return path.clone();
                }
                points.push(point);
            },
            PathEl::ClosePath => {
                while points.len() > 1 && points.first() == points.last() {
                    points.pop();
                }
                contours.push(std::mem::take(&mut points));
            },
            _ => unreachable!("stroke normalization uses linear contours"),
        }
    }
    if !points.is_empty() {
        return path.clone();
    }
    let contour_path = |contours: &[Vec<Point>]| {
        let mut result = BezPath::new();
        for contour in contours {
            if let Some(first) = contour.first() {
                result.move_to(*first);
                for point in &contour[1..] {
                    result.line_to(*point);
                }
                result.close_path();
            }
        }
        result
    };
    let mut current = contour_path(&contours);
    let mut changed = false;
    // Charge candidate, intersection, winding, and replacement work to one
    // bound. Unproved or over-budget contours retain their original geometry.
    let mut work = 1_048_576_usize;
    for contour_index in 0..contours.len() {
        let mut index = 0;
        while contours[contour_index].len() >= 4 && index < contours[contour_index].len() {
            let count = contours[contour_index].len();
            let contour = &contours[contour_index];
            let [a, b, c, d] = std::array::from_fn(|offset| contour[(index + offset) % count]);
            let extent = [a, b, c, d]
                .into_iter()
                .fold(1.0_f64, |value, p| value.max(p.x.abs()).max(p.y.abs()));
            let epsilon = 128.0 * f64::EPSILON * extent * extent;
            if work == 0 {
                return if changed { current } else { path.clone() };
            }
            work -= 1;
            let ab = b - a;
            let cd = d - c;
            let cross = ab.cross(cd);
            if cross.abs() <= epsilon {
                index += 1;
                continue;
            }
            let t = (c - a).cross(cd) / cross;
            let u = (c - a).cross(ab) / cross;
            let margin = 128.0 * f64::EPSILON;
            if !(margin..1.0 - margin).contains(&t) || !(margin..1.0 - margin).contains(&u) {
                index += 1;
                continue;
            }
            let intersection = a.lerp(b, t);
            let area = (b - intersection).cross(c - intersection);
            if area.abs() <= 8.0 * epsilon {
                index += 1;
                continue;
            }
            let cost = current.elements().len().saturating_mul(4);
            if work < cost {
                return if changed { current } else { path.clone() };
            }
            work -= cost;
            let triangle = [intersection, b, c];
            let separate = contours.iter().enumerate().all(|(other_index, other)| {
                (0..other.len()).all(|edge| {
                    (other_index == contour_index
                        && (0..3).any(|offset| edge == (index + offset) % count))
                        || !stroke_edge_meets_triangle(
                            other[edge],
                            other[(edge + 1) % other.len()],
                            triangle,
                            epsilon,
                        )
                })
            });
            let center = intersection + ((b - intersection) + (c - intersection)) / 3.0;
            let loop_winding = if area > 0.0 { 1 } else { -1 };
            if !separate || current.winding(center) * loop_winding < 2 {
                index += 1;
                continue;
            }
            // The three removed edges differ from the replacement only by this
            // triangle. Other edges cannot change winding anywhere inside it;
            // removing one of at least two equal windings preserves NonZero.
            let contour = &mut contours[contour_index];
            contour.rotate_left(index);
            contour.splice(1..3, [intersection]);
            current = contour_path(&contours);
            changed = true;
            index = 0;
        }
    }
    if changed { current } else { path.clone() }
}

fn stroke_edge_meets_triangle(a: Point, b: Point, triangle: [Point; 3], epsilon: f64) -> bool {
    let extent = triangle
        .into_iter()
        .chain([a, b])
        .fold(1.0_f64, |value, p| value.max(p.x.abs()).max(p.y.abs()));
    let epsilon = epsilon.max(128.0 * f64::EPSILON * extent * extent);
    let sign = (triangle[1] - triangle[0])
        .cross(triangle[2] - triangle[0])
        .signum();
    let (mut lower, mut upper) = (0.0_f64, 1.0_f64);
    for edge in 0..3 {
        let p = triangle[edge];
        let tangent = triangle[(edge + 1) % 3] - p;
        let start = sign * tangent.cross(a - p) + epsilon;
        let end = sign * tangent.cross(b - p) + epsilon;
        if start < 0.0 && end < 0.0 {
            return false;
        }
        if (start < 0.0) != (end < 0.0) {
            let t = start / (start - end);
            if start < 0.0 {
                lower = lower.max(t);
            } else {
                upper = upper.min(t);
            }
            if lower > upper {
                return false;
            }
        }
    }
    true
}

fn clip_page_geometry(path: &BezPath, page: KurboRect) -> Result<BezPath, RasterError> {
    if inside_page(path.bounding_box(), page) {
        return Ok(path.clone());
    }
    let linear = bounded_page_flatten(path)?;
    let mut result = BezPath::new();
    let mut contour = Vec::<Point>::new();
    let emit = |points: &mut Vec<Point>, result: &mut BezPath| {
        for edge in 0..4 {
            let input = std::mem::take(points);
            if input.is_empty() {
                break;
            }
            let coordinate = |p: Point| if edge < 2 { p.x } else { p.y };
            let limit = match edge {
                0 => page.x0,
                1 => page.x1,
                2 => page.y0,
                _ => page.y1,
            };
            let inside = |p: Point| {
                if edge % 2 == 0 {
                    coordinate(p) >= limit
                } else {
                    coordinate(p) <= limit
                }
            };
            let mut previous = *input.last().unwrap();
            for current in input {
                if inside(previous) != inside(current) {
                    let t = (limit - coordinate(previous))
                        / (coordinate(current) - coordinate(previous));
                    points.push(previous.lerp(current, t));
                }
                if inside(current) {
                    points.push(current);
                }
                previous = current;
            }
        }
        if points.len() >= 3 {
            if let Some(first) = points.first() {
                result.move_to(*first);
                for point in points.iter().skip(1) {
                    result.line_to(*point);
                }
                result.close_path();
            }
        }
        points.clear();
    };
    // Fill semantics implicitly close open subpaths; keep each contour's winding
    // and the caller's fill rule. Only crossing paths are flattened.
    let mut current = Point::ZERO;
    let mut start = Point::ZERO;
    for element in linear.iter() {
        match element {
            PathEl::MoveTo(point) => {
                emit(&mut contour, &mut result);
                contour.push(point);
                current = point;
                start = point;
            },
            PathEl::LineTo(point) => {
                if contour.is_empty() {
                    contour.push(current);
                }
                contour.push(point);
                current = point;
            },
            PathEl::ClosePath => {
                emit(&mut contour, &mut result);
                current = start;
            },
            _ => unreachable!("flatten emits only linear path elements"),
        }
    }
    emit(&mut contour, &mut result);
    Ok(result)
}

struct GlyphOutline(BezPath);
impl ttf_parser::OutlineBuilder for GlyphOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to((f64::from(x), f64::from(y)));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to((f64::from(x), f64::from(y)));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0
            .quad_to((f64::from(x1), f64::from(y1)), (f64::from(x), f64::from(y)));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.curve_to(
            (f64::from(x1), f64::from(y1)),
            (f64::from(x2), f64::from(y2)),
            (f64::from(x), f64::from(y)),
        );
    }
    fn close(&mut self) {
        self.0.close_path();
    }
}

impl skrifa::outline::OutlinePen for GlyphOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        ttf_parser::OutlineBuilder::move_to(self, x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        ttf_parser::OutlineBuilder::line_to(self, x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        ttf_parser::OutlineBuilder::quad_to(self, x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        ttf_parser::OutlineBuilder::curve_to(self, x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        ttf_parser::OutlineBuilder::close(self);
    }
}

fn image_limit_error(resource: &str, error: ImageLimitExceeded) -> RasterError {
    RasterError::ImageLimitExceeded {
        resource: resource.into(),
        limit: error.limit,
        configured: error.configured,
        observed: error.observed,
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u64, u64)> {
    let header = bytes.get(8..24)?;
    if header[..4] != 13_u32.to_be_bytes() || &header[4..8] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(header[8..12].try_into().ok()?);
    let height = u32::from_be_bytes(header[12..16].try_into().ok()?);
    (width != 0 && height != 0).then(|| (u64::from(width), u64::from(height)))
}

fn raster_color(color: &Color) -> AlphaColor<Srgb> {
    AlphaColor::new([
        color.r as f32,
        color.g as f32,
        color.b as f32,
        color.a as f32,
    ])
}

fn raster_dimension(value: f64, width: f64, height: f64) -> Result<u16, RasterError> {
    let value = value.ceil();
    if value >= 1.0 && value <= f64::from(u16::MAX) {
        Ok(value as u16)
    } else {
        Err(RasterError::InvalidPageSize { width, height })
    }
}

/// The Cairo reference paints unhinted glyphs at the nearest quarter device pixel.
/// Its PHASE/POSITION split rounds ties toward positive infinity, including for
/// negative origins. Apply that paint phase before f32 conversion and bounds/
/// clipping inspection; canonical scene positions and PDF text remain unchanged.
fn glyph_raster_origin(value: f64, scale: u32) -> f64 {
    let scale = f64::from(scale);
    (4.0 * (value * scale + 0.125)).floor() / (4.0 * scale)
}

fn raster_value(value: f64, field: &'static str) -> Result<f32, RasterError> {
    if value.is_finite() && value >= f64::from(f32::MIN) && value <= f64::from(f32::MAX) {
        Ok(value as f32)
    } else {
        Err(RasterError::ValueOutOfRange { field, value })
    }
}

#[cfg(test)]
mod quality_tests {
    use super::*;
    use crate::{Glyph as SceneGlyph, OperationMeta, Rect, Size, Utf8Range};

    fn rectangle(x: f64, width: f64, color: Color) -> Operation {
        Operation::Path {
            bounds: Rect {
                x,
                y: 0.0,
                width,
                height: 4.0,
            },
            data: format!("M {x} 0 L {} 0 L {} 4 L {x} 4 Z", x + width, x + width),
            fill: Some(color),
            fill_rule: FillRule::NonZero,
            stroke: None,
            meta: OperationMeta::default(),
        }
    }

    fn render(operations: Vec<Operation>) -> Pixmap {
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 8.0,
                height: 4.0,
            },
            operations,
        });
        let png = render_first_page_png(&scene, |_| None).unwrap();
        Pixmap::from_png(Cursor::new(png)).unwrap()
    }

    fn pixel(image: &Pixmap, x: usize, y: usize) -> &[u8] {
        let offset = (y * usize::from(image.width()) + x) * 4;
        &image.data_as_u8_slice()[offset..offset + 4]
    }

    fn near(actual: &[u8], expected: [f64; 4]) {
        // One output quantization level, independent of any PDF rasterizer.
        for (actual, expected) in actual.iter().zip(expected) {
            assert!(
                (f64::from(*actual) - expected).abs() <= 1.0,
                "actual={actual}, expected={expected}"
            );
        }
    }

    #[test]
    fn glyph_phase_uses_device_quarters_and_positive_ties() {
        // Independently enumerated Cairo PHASE/POSITION boundary values. In
        // particular, a negative halfway origin must not round away from zero.
        let cases = [
            (-0.376, -0.5),
            (-0.375, -0.25),
            (-0.374, -0.25),
            (-0.126, -0.25),
            (-0.125, 0.0),
            (-0.124, 0.0),
            (0.124, 0.0),
            (0.125, 0.25),
            (0.126, 0.25),
            (0.374, 0.25),
            (0.375, 0.5),
            (0.376, 0.5),
            (4096.125, 4096.25),
        ];
        for scale in 1..=4 {
            for (device_origin, expected_device_origin) in cases {
                assert_eq!(
                    glyph_raster_origin(device_origin / f64::from(scale), scale),
                    expected_device_origin / f64::from(scale),
                    "device_origin={device_origin}, scale={scale}"
                );
            }
        }
        assert_eq!(glyph_raster_origin(0.1, 1), 0.0);
        assert_eq!(glyph_raster_origin(0.1, 3), 1.0 / 12.0);
    }

    #[test]
    fn resolution_native_fractional_page_replays_geometry_without_resampling() {
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![rectangle(
                0.0,
                4.0,
                Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
            )],
        });
        let retained = scene.clone();
        let png = render_page_png_with_images_at_resolution(
            &scene,
            0,
            RasterPageResolution {
                scale: 3,
                width: 7,
                height: 11,
            },
            |_| None,
            |_| None,
        )
        .unwrap();
        let image = Pixmap::from_png(Cursor::new(&png)).unwrap();
        assert_eq!((image.width(), image.height()), (7, 11));
        near(pixel(&image, 6, 2), [63.75, 63.75, 63.75, 255.0]);
        near(pixel(&image, 6, 10), [159.375, 159.375, 159.375, 255.0]);
        assert_eq!(scene, retained);
        assert_eq!(
            png,
            render_page_png_with_images_at_resolution(
                &scene,
                0,
                RasterPageResolution {
                    scale: 3,
                    width: 7,
                    height: 11
                },
                |_| None,
                |_| None,
            )
            .unwrap()
        );
        let ordinary = Pixmap::from_png(Cursor::new(
            render_first_page_png(&scene, |_| None).unwrap(),
        ))
        .unwrap();
        assert_ne!(pixel(&image, 6, 2), pixel(&ordinary, 2, 0));
    }

    #[test]
    fn resolution_scale_one_preserves_legacy_png_bytes_and_selects_one_page() {
        let mut scene = DocumentScene::new(Page {
            size: Size {
                width: 8.0,
                height: 4.0,
            },
            operations: vec![rectangle(
                0.25,
                2.0,
                Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.5,
                },
            )],
        });
        let legacy = render_first_page_png(&scene, |_| None).unwrap();
        let resolution = RasterPageResolution {
            scale: 1,
            width: 8,
            height: 4,
        };
        assert_eq!(
            legacy,
            render_page_png_with_images_at_resolution(&scene, 0, resolution, |_| None, |_| None)
                .unwrap()
        );
        scene.pages.push(Page {
            size: scene.pages[0].size.clone(),
            operations: vec![],
        });
        assert_ne!(
            legacy,
            render_page_png_with_images_at_resolution(&scene, 1, resolution, |_| None, |_| None)
                .unwrap()
        );
    }

    #[test]
    fn resolution_budget_rejects_before_resource_resolution_or_surface_creation() {
        let page = Page {
            size: Size {
                width: 4000.0,
                height: 4001.0,
            },
            operations: vec![],
        };
        let scene = DocumentScene::new(page);
        assert!(matches!(
            render_page_png_with_images_at_resolution(
                &scene,
                0,
                RasterPageResolution {
                    scale: 1,
                    width: 4000,
                    height: 4001
                },
                |_| panic!("must reject before font resolution"),
                |_| panic!("must reject before image resolution"),
            ),
            Err(RasterError::ResolutionBudget("per-page pixel limit"))
        ));
        assert!(resolution_reserve(RESOLUTION_MAX_RASTER_ESTIMATE_BYTES, 0).is_ok());
        assert!(resolution_reserve(RESOLUTION_MAX_RASTER_ESTIMATE_BYTES, 1).is_err());
        assert!(resolution_reserve(u64::MAX, 1).is_err());
        for scale in [0, 5, u32::MAX] {
            assert!(
                resolution_surface_reservation(
                    &scene.pages[0],
                    RasterPageResolution {
                        scale,
                        width: 1,
                        height: 1
                    }
                )
                .is_err()
            );
        }
        assert!(
            resolution_surface_reservation(
                &scene.pages[0],
                RasterPageResolution {
                    scale: 1,
                    width: 3999,
                    height: 4001
                }
            )
            .is_err()
        );
    }

    #[test]
    fn resolution_output_writer_checks_limit_before_vector_growth() {
        let mut output = BoundedPngOutput {
            bytes: Vec::new(),
            limit: 4,
        };
        output.write_all(b"1234").unwrap();
        let capacity = output.bytes.capacity();
        assert!(output.write_all(b"5").is_err());
        assert_eq!(output.bytes, b"1234");
        assert_eq!(output.bytes.capacity(), capacity);
    }

    #[test]
    fn resolution_combined_image_estimate_rejects_before_decode() {
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 8.0,
                height: 4.0,
            },
            operations: vec![Operation::Image {
                bounds: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                resource: "large-header-only".into(),
                meta: OperationMeta::default(),
            }],
        });
        // 64 million source pixels pass the existing 256 MiB cache limit. The
        // combined page/cache/codec estimate must reject before this deliberately
        // incomplete PNG reaches a decoder or allocates its declared pixel arrays.
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        header.extend_from_slice(&8000_u32.to_be_bytes());
        header.extend_from_slice(&8000_u32.to_be_bytes());
        assert!(ImageBudget::default().check(8000, 8000, 4).is_ok());
        assert!(matches!(
            render_page_png_with_images_at_resolution(
                &scene,
                0,
                RasterPageResolution {
                    scale: 4,
                    width: 32,
                    height: 16
                },
                |_| panic!("image-only page has no font"),
                |_| Some(header.as_slice()),
            ),
            Err(RasterError::ResolutionBudget(
                "estimated raster working-byte limit"
            ))
        ));
    }

    #[test]
    fn quality_opaque_interior_preserves_srgb_channels() {
        let image = render(vec![rectangle(
            1.0,
            4.0,
            Color {
                r: 23.0 / 255.0,
                g: 37.0 / 255.0,
                b: 84.0 / 255.0,
                a: 1.0,
            },
        )]);
        near(pixel(&image, 2, 2), [23.0, 37.0, 84.0, 255.0]);
        near(pixel(&image, 0, 2), [255.0; 4]);
    }

    #[test]
    fn quality_fractional_edge_matches_rectangle_area() {
        let image = render(vec![rectangle(
            0.25,
            2.0,
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        )]);
        // Unit-square intersection areas are .75, 1, .25 at this scanline.
        near(pixel(&image, 0, 2), [63.75, 63.75, 63.75, 255.0]);
        near(pixel(&image, 1, 2), [0.0, 0.0, 0.0, 255.0]);
        near(pixel(&image, 2, 2), [191.25, 191.25, 191.25, 255.0]);
    }

    #[test]
    fn quality_fractional_page_clips_overflow_to_physical_extent() {
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![rectangle(
                0.0,
                8.0,
                Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
            )],
        });
        let png = render_first_page_png(&scene, |_| None).unwrap();
        let image = Pixmap::from_png(Cursor::new(png)).unwrap();
        // Ceil-sized raster padding is white. Coverage belongs to the exact
        // physical page: .25 on the right, .5 below, .125 at their corner.
        near(pixel(&image, 2, 1), [191.25, 191.25, 191.25, 255.0]);
        near(pixel(&image, 1, 3), [127.5, 127.5, 127.5, 255.0]);
        near(pixel(&image, 2, 3), [223.125, 223.125, 223.125, 255.0]);
    }

    #[test]
    fn quality_fractional_page_clip_also_bounds_images() {
        let mut black = Pixmap::new(1, 1);
        black
            .data_as_u8_slice_mut()
            .copy_from_slice(&[0, 0, 0, 255]);
        let resource = black.into_png().unwrap();
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![Operation::Image {
                bounds: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 8.0,
                    height: 4.0,
                },
                resource: "black-png".into(),
                meta: OperationMeta::default(),
            }],
        });
        let png =
            render_first_page_png_with_images(&scene, |_| None, |_| Some(resource.as_slice()))
                .unwrap();
        let image = Pixmap::from_png(Cursor::new(png)).unwrap();
        near(pixel(&image, 2, 1), [191.25, 191.25, 191.25, 255.0]);
        near(pixel(&image, 1, 3), [127.5, 127.5, 127.5, 255.0]);
        near(pixel(&image, 2, 3), [223.125, 223.125, 223.125, 255.0]);
    }

    #[test]
    fn quality_fractional_page_aligned_shape_does_not_double_antialias() {
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![Operation::Path {
                bounds: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 2.25,
                    height: 3.5,
                },
                data: "M 0 0 L 2.25 0 L 2.25 3.5 L 0 3.5 Z".into(),
                fill: Some(Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                }),
                fill_rule: FillRule::NonZero,
                stroke: None,
                meta: OperationMeta::default(),
            }],
        });
        let png = render_first_page_png(&scene, |_| None).unwrap();
        let image = Pixmap::from_png(Cursor::new(png)).unwrap();
        // Intersection of identical geometry is the same geometry; coverage
        // must not be multiplied by the fractional clip coverage again.
        near(pixel(&image, 2, 1), [191.25, 191.25, 191.25, 255.0]);
        near(pixel(&image, 1, 3), [127.5, 127.5, 127.5, 255.0]);
        near(pixel(&image, 2, 3), [223.125, 223.125, 223.125, 255.0]);
    }

    #[test]
    fn quality_page_geometry_clips_curve_and_stroke() {
        let page = KurboRect::new(0.0, 0.0, 2.25, 3.5);
        let curved = BezPath::from_svg("M 0 0 Q 4 0 4 2 L 4 4 L 0 4 Z").unwrap();
        let clipped = clip_page_geometry(&curved, page).unwrap();
        assert!(inside_page(clipped.bounding_box(), page));
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![Operation::Path {
                bounds: Rect {
                    x: 0.0,
                    y: 1.5,
                    width: 4.0,
                    height: 1.0,
                },
                data: "M 0 2 L 4 2".into(),
                fill: None,
                fill_rule: FillRule::NonZero,
                stroke: Some(crate::Stroke {
                    width: 1.0,
                    color: Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    },
                }),
                meta: OperationMeta::default(),
            }],
        });
        let image = Pixmap::from_png(Cursor::new(
            render_first_page_png(&scene, |_| None).unwrap(),
        ))
        .unwrap();
        // Half-height stroke intersecting a quarter-width terminal pixel.
        near(pixel(&image, 2, 1), [223.125, 223.125, 223.125, 255.0]);
        near(pixel(&image, 2, 2), [223.125, 223.125, 223.125, 255.0]);
    }

    #[test]
    fn quality_close_then_line_retains_subpath_current_point() {
        let render_svg = |data: &str| {
            let scene = DocumentScene::new(Page {
                size: Size {
                    width: 2.25,
                    height: 3.5,
                },
                operations: vec![Operation::Path {
                    bounds: Rect {
                        x: 0.0,
                        y: 1.0,
                        width: 4.0,
                        height: 2.0,
                    },
                    data: data.into(),
                    fill: Some(Color::default()),
                    fill_rule: FillRule::NonZero,
                    stroke: None,
                    meta: OperationMeta::default(),
                }],
            });
            render_first_page_png(&scene, |_| None).unwrap()
        };
        let continued = render_svg("M -1 1 L 3 1 L 3 2 Z L 3 3 L -1 3 Z");
        let explicit = render_svg("M -1 1 L 3 1 L 3 2 Z M -1 1 L 3 3 L -1 3 Z");
        assert_eq!(
            continued, explicit,
            "Z must restore the prior subpath start before L"
        );
    }

    #[test]
    fn quality_boundary_expansion_budgets_reject_before_work() {
        let huge = BezPath::from_svg("M 0 0 C 999999 999999 -999999 -999999 4 4 Z").unwrap();
        assert!(matches!(
            bounded_page_flatten(&huge),
            Err(RasterError::GeometryBudget("flattened vertices"))
        ));
        let mut many = BezPath::new();
        many.move_to((0.0, 0.0));
        for _ in 0..4096 {
            many.line_to((1.0, 1.0));
        }
        assert!(matches!(
            bounded_page_flatten(&many),
            Err(RasterError::GeometryBudget("input elements"))
        ));
        let mut context = RenderContext::new(4, 4);
        let line = BezPath::from_svg("M 0 2 L 8 2").unwrap();
        assert!(matches!(
            paint_page_stroke(
                &mut context,
                &line,
                &KurboStroke::new(1_000_000.0),
                KurboRect::new(0.0, 0.0, 2.25, 3.5)
            ),
            Err(RasterError::GeometryBudget("stroke expansion"))
        ));
    }

    #[test]
    fn quality_page_geometry_clips_positioned_ahem_outline() {
        const AHEM: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/text-scene/Ahem.ttf"
        ));
        let face = ttf_parser::Face::parse(AHEM, 0).unwrap();
        let id = face.glyph_index('R').unwrap().0;
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![Operation::Text {
                text: "R".into(),
                font: "ahem".into(),
                font_size: 4.0,
                color: Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
                glyphs: vec![SceneGlyph {
                    id: u32::from(id),
                    x: 0.0,
                    y: 3.2,
                    advance: 4.0,
                    text_range: Some(Utf8Range { start: 0, end: 1 }),
                }],
                meta: OperationMeta::default(),
            }],
        });
        let png = render_first_page_png(&scene, |_| {
            Some(RasterFontResource {
                bytes: AHEM,
                face_index: 0,
                variations: &[],
                synthetic_bold: false,
            })
        })
        .unwrap();
        let image = Pixmap::from_png(Cursor::new(png)).unwrap();
        near(pixel(&image, 2, 1), [191.25, 191.25, 191.25, 255.0]);
        near(pixel(&image, 1, 3), [127.5, 127.5, 127.5, 255.0]);
        near(pixel(&image, 2, 3), [223.125, 223.125, 223.125, 255.0]);
    }

    #[test]
    fn glyph_phase_clips_scaled_ahem_without_mutating_scene() {
        const AHEM: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/text-scene/Ahem.ttf"
        ));
        let face = ttf_parser::Face::parse(AHEM, 0).unwrap();
        let id = face.glyph_index('R').unwrap();
        let bounds = face.glyph_bounding_box(id).unwrap();
        assert_eq!(face.units_per_em(), 1000);
        assert_eq!(
            (bounds.x_min, bounds.y_min, bounds.x_max, bounds.y_max),
            (0, -200, 1000, 800)
        );
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![Operation::Text {
                text: "R".into(),
                font: "ahem".into(),
                font_size: 4.0,
                color: Color::default(),
                glyphs: vec![SceneGlyph {
                    id: u32::from(id.0),
                    x: 0.12,
                    y: 3.2,
                    advance: 4.0,
                    text_range: Some(Utf8Range { start: 0, end: 1 }),
                }],
                meta: OperationMeta::default(),
            }],
        });
        let retained = scene.clone();
        // The 4px Ahem square starts at device x=[0,.25,.25,.5] and
        // device y=[.05,.1,-.1,-.05]. Physical page edges are never phased.
        // These independent rectangle-area coverages exercise both the glyph
        // phase and the fractional right/bottom page clipping at each scale.
        let cases = [
            (1, 3, 4, 1.0, 0.95, 0.25, 0.5),
            (2, 5, 7, 0.75, 0.9, 0.5, 1.0),
            (3, 7, 11, 0.75, 1.0, 0.75, 0.5),
            (4, 9, 14, 0.5, 1.0, 1.0, 1.0),
        ];
        for (scale, width, height, left, top, right, bottom) in cases {
            let png = render_page_png_with_images_at_resolution(
                &scene,
                0,
                RasterPageResolution {
                    scale,
                    width,
                    height,
                },
                |_| {
                    Some(RasterFontResource {
                        bytes: AHEM,
                        face_index: 0,
                        variations: &[],
                        synthetic_bold: false,
                    })
                },
                |_| None,
            )
            .unwrap();
            let image = Pixmap::from_png(Cursor::new(png)).unwrap();
            let gray = |coverage: f64| {
                let value = 255.0 * (1.0 - coverage);
                [value, value, value, 255.0]
            };
            near(pixel(&image, 0, 0), gray(left * top));
            near(pixel(&image, 0, 1), gray(left));
            near(pixel(&image, usize::from(width - 1), 1), gray(right));
            near(
                pixel(&image, usize::from(width - 1), usize::from(height - 1)),
                gray(right * bottom),
            );
            assert_eq!(scene, retained);
        }
    }

    #[test]
    fn glyph_phase_is_shared_by_clipped_synthetic_fill_and_stroke() {
        const AHEM: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/text-scene/Ahem.ttf"
        ));
        let face = ttf_parser::Face::parse(AHEM, 0).unwrap();
        let id = face.glyph_index('R').unwrap().0;
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 2.25,
                height: 3.5,
            },
            operations: vec![Operation::Text {
                text: "R".into(),
                font: "ahem".into(),
                font_size: 4.0,
                color: Color {
                    a: 0.5,
                    ..Color::default()
                },
                glyphs: vec![SceneGlyph {
                    id: u32::from(id),
                    x: 0.13,
                    y: 3.2,
                    advance: 4.0,
                    text_range: Some(Utf8Range { start: 0, end: 1 }),
                }],
                meta: OperationMeta::default(),
            }],
        });
        let retained = scene.clone();
        let mut phased_scene = scene.clone();
        let Operation::Text { glyphs, .. } = &mut phased_scene.pages[0].operations[0] else {
            unreachable!();
        };
        // Source-derived quarter-pixel origins, authored independently of the
        // helper under test. Both the fill and expanded stroke cross the page.
        glyphs[0].x = 0.25;
        glyphs[0].y = 3.25;
        let render = |scene: &DocumentScene| {
            render_first_page_png(scene, |_| {
                Some(RasterFontResource {
                    bytes: AHEM,
                    face_index: 0,
                    variations: &[],
                    synthetic_bold: true,
                })
            })
            .unwrap()
        };
        let png = render(&scene);
        assert_eq!(png, render(&phased_scene));
        let image = Pixmap::from_png(Cursor::new(png)).unwrap();
        near(pixel(&image, 1, 1), [127.5, 127.5, 127.5, 255.0]);
        assert_eq!(scene, retained);
    }

    #[test]
    fn quality_clipped_synthetic_bold_uses_area_at_inner_corners() {
        const AHEM: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/text-scene/Ahem.ttf"
        ));
        let face = ttf_parser::Face::parse(AHEM, 0).unwrap();
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 200.5,
                height: 160.5,
            },
            operations: vec![Operation::Text {
                text: "R".into(),
                font: "ahem".into(),
                font_size: 16.0,
                color: Color::default(),
                glyphs: vec![SceneGlyph {
                    id: u32::from(face.glyph_index('R').unwrap().0),
                    x: 190.1,
                    y: 140.9,
                    advance: 16.0,
                    text_range: Some(Utf8Range { start: 0, end: 1 }),
                }],
                meta: OperationMeta::default(),
            }],
        });
        let retained = scene.clone();
        // Independently enumerated device origins. Ahem R is a 16px square
        // from baseline-12.8 to baseline+3.2; the round stroke has radius 1/3px.
        for (scale, x, baseline, sample_y) in [
            (1, 190.0_f64, 141.0, [128, 144]),
            (2, 380.25, 281.75, [256, 287]),
            (3, 570.25, 422.75, [384, 431]),
            (4, 760.5, 563.5, [512, 575]),
        ] {
            let width = (200.5_f64 * f64::from(scale)).ceil() as u16;
            let height = (160.5_f64 * f64::from(scale)).ceil() as u16;
            let png = render_page_png_with_images_at_resolution(
                &scene,
                0,
                RasterPageResolution {
                    scale,
                    width,
                    height,
                },
                |_| {
                    Some(RasterFontResource {
                        bytes: AHEM,
                        face_index: 0,
                        variations: &[],
                        synthetic_bold: true,
                    })
                },
                |_| None,
            )
            .unwrap();
            let image = Pixmap::from_png(Cursor::new(png)).unwrap();
            let factor = f64::from(scale);
            let top = baseline - 12.8 * factor;
            let bottom = baseline + 3.2 * factor;
            let radius = factor / 3.0;
            let sample_x = x.floor() as usize;
            let overlap = |start: f64, end: f64, pixel: usize| {
                ((pixel as f64 + 1.0).min(end) - (pixel as f64).max(start)).max(0.0)
            };
            for y in sample_y {
                let fill = overlap(x, x + 16.0 * factor, sample_x) * overlap(top, bottom, y);
                let inner = overlap(x + radius, x + 16.0 * factor - radius, sample_x)
                    * overlap(top + radius, bottom - radius, y);
                // The intersections with the outer bounding rectangle lie
                // inside the round contour at these independently chosen pixels.
                let outer = overlap(x - radius, x + 16.0 * factor + radius, sample_x)
                    * overlap(top - radius, bottom + radius, y);
                // Two black source-over paints give 255*(1-fill)*(1-outer+inner).
                // In particular,
                // scale1 predicts 15.866.. /95.2, and scale2 lower predicts2.567..
                let expected = 255.0 * (1.0 - fill) * (1.0 - outer + inner);
                near(
                    pixel(&image, sample_x, y),
                    [expected, expected, expected, 255.0],
                );
            }
            if scale == 2 {
                // The other affected pixel intersects the lower-left round
                // join. Integrate sqrt((2/3)^2-u^2) from u=0 to1/4 exactly.
                let outer = 0.65 + 55.0_f64.sqrt() / 96.0 + (2.0 / 9.0) * (3.0_f64 / 8.0).asin();
                let expected = 255.0 * (1.0 - 0.75 * 0.15) * (1.0 - outer);
                near(
                    pixel(&image, 380, 288),
                    [expected, expected, expected, 255.0],
                );
            }
            let edge = if scale % 2 == 1 { 127.5 } else { 0.0 };
            near(
                pixel(&image, usize::from(width - 1), baseline as usize),
                [edge, edge, edge, 255.0],
            );
            assert_eq!(scene, retained);
        }
    }

    #[test]
    fn stroke_winding_normalization_preserves_nonzero_area_and_reversal() {
        let path = kurbo::stroke(
            KurboRect::new(2.0, 2.0, 10.0, 10.0).to_path(0.001).iter(),
            &KurboStroke::new(2.0),
            &kurbo::StrokeOpts::default(),
            0.001,
        );
        let path = bounded_page_flatten(&path).unwrap();
        for original in [path.clone(), path.reverse_subpaths()] {
            let normalized = normalize_stroke_winding(&original);
            assert_eq!(original.bounding_box(), normalized.bounding_box());
            let loop_center = Point::new(2.75, 2.75);
            assert_eq!(original.winding(loop_center).abs(), 2);
            assert_eq!(normalized.winding(loop_center).abs(), 1);
            assert_eq!(normalized.winding(Point::new(6.0, 6.0)), 0);
            for y in 0..96 {
                for x in 0..96 {
                    let point =
                        Point::new((f64::from(x) + 0.37) / 8.0, (f64::from(y) + 0.61) / 8.0);
                    assert_eq!(original.winding(point) != 0, normalized.winding(point) != 0);
                }
            }
        }
    }

    #[test]
    fn stroke_winding_normalization_keeps_real_loops_and_other_edges() {
        let mut bowtie = BezPath::new();
        bowtie.move_to((0.0, 0.0));
        bowtie.line_to((4.0, 4.0));
        bowtie.line_to((0.0, 4.0));
        bowtie.line_to((4.0, 0.0));
        bowtie.close_path();
        assert_eq!(normalize_stroke_winding(&bowtie), bowtie);
        let path = kurbo::stroke(
            KurboRect::new(2.0, 2.0, 10.0, 10.0).to_path(0.001).iter(),
            &KurboStroke::new(2.0),
            &kurbo::StrokeOpts::default(),
            0.001,
        );
        assert_eq!(normalize_stroke_winding(&path), path);
        let path = bounded_page_flatten(&path).unwrap();
        // Crossing, boundary-touching, and interior zero-area contours all make
        // the proof uncertain. Shared coordinates do not justify skipping edges.
        for (a, b) in [
            ((2.5, 1.5), (2.5, 3.5)),
            ((3.0, 2.0), (4.0, 1.0)),
            ((2.75, 2.75), (2.8, 2.8)),
        ] {
            let mut obstructed = path.clone();
            obstructed.move_to(a);
            obstructed.line_to(b);
            obstructed.close_path();
            let normalized = normalize_stroke_winding(&obstructed);
            assert_eq!(normalized.winding(Point::new(2.75, 2.75)).abs(), 2);
        }
        let mut open = path.clone();
        open.move_to((2.75, 2.75));
        open.line_to((2.8, 2.8));
        assert_eq!(normalize_stroke_winding(&open), open);
        let hole = KurboRect::new(0.0, 0.0, 12.0, 12.0).to_path(0.001);
        let mut hole = hole;
        hole.extend(
            KurboRect::new(2.0, 2.0, 10.0, 10.0)
                .to_path(0.001)
                .reverse_subpaths()
                .iter(),
        );
        assert_eq!(normalize_stroke_winding(&hole), hole);
    }

    #[test]
    fn glyph_phase_clips_nondefault_variable_outline_from_the_same_origin() {
        const MATCHING: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/wpt/tests/css/css-fonts/matching/resources/variabletest_matching.ttf"
        ));
        let variations = [RasterFontVariation {
            tag: u32::from_be_bytes(*b"wdth"),
            value: 125.0,
        }];
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 149.5,
                height: 45.5,
            },
            operations: vec![Operation::Text {
                text: "M".into(),
                font: "matching".into(),
                font_size: 100.0,
                color: Color {
                    a: 0.5,
                    ..Color::default()
                },
                glyphs: vec![SceneGlyph {
                    id: 2,
                    x: 10.13,
                    y: 100.1,
                    advance: 0.0,
                    text_range: Some(Utf8Range { start: 0, end: 1 }),
                }],
                meta: OperationMeta::default(),
            }],
        });
        let retained = scene.clone();
        let render = |variations: &[RasterFontVariation]| {
            render_first_page_png(&scene, |_| {
                Some(RasterFontResource {
                    bytes: MATCHING,
                    face_index: 0,
                    variations,
                    synthetic_bold: false,
                })
            })
            .unwrap()
        };
        let image = Pixmap::from_png(Cursor::new(render(&variations))).unwrap();
        // Independent glyf/gvar/avar decode: at wdth125 the rectangle is
        // x0..140/y-70..-52.5 at 100px. Quarter-phase origins (10.25,100)
        // put it at x10.25..150.25/y30..47.5 before physical-page clipping.
        for (x, y, gray) in [
            (10, 35, 159.375),
            (100, 29, 255.0),
            (100, 30, 127.5),
            (149, 35, 191.25),
            (100, 45, 191.25),
            (149, 45, 223.125),
        ] {
            near(pixel(&image, x, y), [gray, gray, gray, 255.0]);
        }
        let default = Pixmap::from_png(Cursor::new(render(&[]))).unwrap();
        assert_eq!(pixel(&default, 149, 35), &[255, 255, 255, 255]);
        assert_eq!(scene, retained);
    }

    #[test]
    fn quality_translucent_overlap_matches_source_over() {
        let image = render(vec![
            rectangle(
                0.0,
                4.0,
                Color {
                    r: 1.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.5,
                },
            ),
            rectangle(
                2.0,
                4.0,
                Color {
                    r: 0.0,
                    g: 0.0,
                    b: 1.0,
                    a: 0.5,
                },
            ),
        ]);
        near(pixel(&image, 1, 2), [255.0, 127.5, 127.5, 255.0]);
        near(pixel(&image, 3, 2), [127.5, 63.75, 191.25, 255.0]);
    }

    #[test]
    fn quality_repeated_low_alpha_preserves_accumulated_coverage() {
        let image = render(
            (0..32)
                .map(|_| {
                    rectangle(
                        0.0,
                        4.0,
                        Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 1.0 / 255.0,
                        },
                    )
                })
                .collect(),
        );
        let expected = 255.0 * (254.0_f64 / 255.0).powi(32);
        let actual = pixel(&image, 2, 2);
        eprintln!("low-alpha32 actual={actual:?}, analytic={expected:.8}");
        near(actual, [expected, expected, expected, 255.0]);
    }

    #[test]
    fn quality_synthetic_bold_opacity_is_applied_once() {
        const FONT: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../components/fonts/tests/support/dejavu-fonts-ttf-2.37/ttf/DejaVuSans.ttf"
        ));
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 64.0,
                height: 64.0,
            },
            operations: vec![Operation::Text {
                text: "notdef".into(),
                font: "fixture".into(),
                font_size: 32.0,
                color: Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.5,
                },
                glyphs: vec![SceneGlyph {
                    id: 0,
                    x: 8.0,
                    y: 40.0,
                    advance: 20.0,
                    text_range: Some(Utf8Range { start: 0, end: 6 }),
                }],
                meta: OperationMeta::default(),
            }],
        });
        let png = render_first_page_png(&scene, |_| {
            Some(RasterFontResource {
                bytes: FONT,
                face_index: 0,
                variations: &[],
                synthetic_bold: true,
            })
        })
        .unwrap();
        let image = Pixmap::from_png(Cursor::new(png)).unwrap();
        let mut covered = 0;
        for rgba in image.data_as_u8_slice().chunks_exact(4) {
            // A .5-opacity black group over white cannot darken below 127.5,
            // even where synthetic-bold stroke overlaps the glyph fill.
            assert!(rgba[..3].iter().all(|value| *value >= 127));
            // Values above 128 can be antialiased edge pixels with coverage
            // below one; they cannot assert the fully covered 127.5 result.
            if rgba[0] <= 128 {
                near(rgba, [127.5, 127.5, 127.5, 255.0]);
                covered += 1;
            }
        }
        assert!(
            covered > 10,
            "fixture must exercise fully covered glyph pixels"
        );
    }
}

#[cfg(test)]
mod font_instance_tests {
    use super::*;

    #[test]
    fn immutable_font_bytes_are_shared_without_mixing_instance_locations() {
        let bytes = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/wpt/tests/css/css-fonts/matching/resources/variabletest_matching.ttf"
        ));
        let regular = [RasterFontVariation {
            tag: u32::from_be_bytes(*b"wdth"),
            value: 100.,
        }];
        let wide = [RasterFontVariation {
            tag: u32::from_be_bytes(*b"wdth"),
            value: 125.,
        }];
        let mut cache = RasterFontCache::default();
        for (id, variations) in [("regular", regular.as_slice()), ("wide", wide.as_slice())] {
            cache
                .insert(
                    id,
                    RasterFontResource {
                        bytes,
                        face_index: 0,
                        variations,
                        synthetic_bold: false,
                    },
                )
                .unwrap();
        }
        assert_eq!(cache.blobs.len(), 1);
        assert_eq!(
            cache.instances["regular"].font.data.as_ref().as_ptr(),
            cache.instances["wide"].font.data.as_ref().as_ptr()
        );
        assert_ne!(
            cache.instances["regular"].normalized_bits,
            cache.instances["wide"].normalized_bits
        );
    }
}
