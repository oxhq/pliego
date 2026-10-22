/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::fmt;

use krilla::action::{Action, LinkAction};
use krilla::annotation::{Annotation, LinkAnnotation, Target};
use krilla::color::rgb;
use krilla::configure::{ConfigurationBuilder, PdfVersion};
use krilla::geom::{PathBuilder, Point, Rect as PdfRect, Size as PdfSize, Transform};
use krilla::image::Image;
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::{Fill, FillRule as PdfFillRule, Stroke as PdfStroke};
use krilla::tagging::{Artifact, ArtifactType, ContentTag, Identifier, ListNumbering,
    SpanTag, TableHeaderScope, Tag as StructureTag, TagGroup, TagId, TagTree};
use krilla::text::{Font, GlyphId, KrillaGlyph, Tag};
use krilla::{Data, Document, SerializeSettings};
use unicode_segmentation::UnicodeSegmentation;
use url::Url;
use vello_cpu::kurbo::{BezPath, PathEl};

use crate::image_limits::{ImageBudget, ImageLimitExceeded, check_encoded_bytes};
use crate::image_orientation::{jpeg_orientation, normalized_transform};
use crate::semantics::{DocumentSemantics, SemanticArtifactKind, SemanticContentRef,
    SemanticItem, SemanticListNumbering, SemanticRole, SemanticTableScope};
use crate::{Color, DocumentScene, FillRule, ImageLimit, Operation};

const MAX_RESOURCE_BYTES: usize = 64 * 1024 * 1024;
const MAX_LINK_BYTES: usize = 8 * 1024;
pub const CSS_PX_TO_PDF_PT: f64 = 72.0 / 96.0;

// Optional lowering of tiny, opaque integer-aligned PNG grids. These limits
// bound extra inspection/cache work and expansion across repeated placements;
// exhaustion retains the existing image representation and admission policy.
const PDF_GRID_INSPECTION_BYTES: usize = 1024 * 1024;
const PDF_GRID_CELL_BUDGET: usize = 4096;

struct CachedPdfImage {
    image: Image,
    orientation: image::metadata::Orientation,
    grid: Option<TinyRgbGrid>,
}

fn cache_tiny_png_grid(
    bytes: &[u8],
    inspected_bytes: &mut usize,
    cached_cells: &mut usize,
) -> Option<TinyRgbGrid> {
    if bytes.len() > 4096 || *cached_cells >= PDF_GRID_CELL_BUDGET {
        return None;
    }
    let inspected = inspected_bytes.checked_add(bytes.len())?;
    if inspected > PDF_GRID_INSPECTION_BYTES {
        return None;
    }
    *inspected_bytes = inspected;
    let grid = tiny_png_grid(bytes)?;
    let cells = cached_cells.checked_add(grid.colors.len())?;
    if cells > PDF_GRID_CELL_BUDGET {
        return None;
    }
    *cached_cells = cells;
    Some(grid)
}

/// A variation coordinate retained for a PDF font instance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PdfFontVariation {
    pub tag: u32,
    pub value: f32,
}

/// Borrowed exact font data supplied by the scene resource table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PdfFontResource<'a> {
    pub bytes: &'a [u8],
    pub face_index: u32,
    pub variations: &'a [PdfFontVariation],
    pub synthetic_bold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontEmbeddingRestriction {
    RestrictedLicense,
    NoSubsetting,
    BitmapOnly,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PdfError {
    InvalidScene(&'static str),
    InvalidSemantics(String),
    InvalidUa2Text(String),
    InvalidPageSize {
        width: f64,
        height: f64,
    },
    InvalidFontSize(f64),
    ValueOutOfRange {
        field: &'static str,
        value: f64,
    },
    MissingTextMapping {
        operation: usize,
        glyph: usize,
    },
    InvalidTextMapping {
        operation: usize,
        glyph: usize,
    },
    InvalidGlyph {
        operation: usize,
        glyph: usize,
    },
    MissingFont(String),
    InvalidFont(String),
    InvalidFontVariation(String),
    RestrictedFontEmbedding {
        resource: String,
        restriction: FontEmbeddingRestriction,
    },
    MissingImage(String),
    ResourceTooLarge {
        resource: String,
        bytes: usize,
    },
    ImageLimitExceeded {
        resource: String,
        limit: ImageLimit,
        configured: u64,
        observed: u64,
    },
    InvalidImage {
        resource: String,
        message: String,
    },
    InvalidPath {
        operation: usize,
        message: String,
    },
    InvalidRectangle {
        operation: usize,
        kind: &'static str,
    },
    UnsafeLink {
        operation: usize,
        target: String,
    },
    FontEmbedding(String),
    Backend(String),
}

impl fmt::Display for PdfError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScene(message) => write!(formatter, "invalid document scene: {message}"),
            Self::InvalidSemantics(message) => write!(formatter, "invalid document semantics: {message}"),
            Self::InvalidUa2Text(message) => write!(formatter, "unsupported PDF/UA-2 text: {message}"),
            Self::InvalidPageSize { width, height } => {
                write!(formatter, "invalid PDF page size {width}x{height}")
            },
            Self::InvalidFontSize(size) => write!(formatter, "invalid PDF font size {size}"),
            Self::ValueOutOfRange { field, value } => {
                write!(
                    formatter,
                    "{field} value {value} cannot be represented as f32"
                )
            },
            Self::MissingTextMapping { operation, glyph } => write!(
                formatter,
                "scene text operation {operation} glyph {glyph} has no source-text mapping"
            ),
            Self::InvalidTextMapping { operation, glyph } => write!(
                formatter,
                "scene text operation {operation} glyph {glyph} has an invalid source-text mapping"
            ),
            Self::InvalidGlyph { operation, glyph } => write!(
                formatter,
                "scene text operation {operation} glyph {glyph} is outside the OpenType glyph range"
            ),
            Self::MissingFont(resource) => {
                write!(formatter, "scene font resource not found: {resource}")
            },
            Self::InvalidFont(resource) => {
                write!(formatter, "scene font resource is invalid: {resource}")
            },
            Self::InvalidFontVariation(resource) => write!(
                formatter,
                "scene font resource has an invalid variation coordinate: {resource}"
            ),
            Self::RestrictedFontEmbedding {
                resource,
                restriction,
            } => {
                let reason = match restriction {
                    FontEmbeddingRestriction::RestrictedLicense => "has a restricted license",
                    FontEmbeddingRestriction::NoSubsetting => "prohibits subsetting",
                    FontEmbeddingRestriction::BitmapOnly => "permits bitmap embedding only",
                };
                write!(
                    formatter,
                    "scene font resource cannot be embedded by the PDF backend ({reason}): {resource}"
                )
            },
            Self::MissingImage(resource) => {
                write!(formatter, "scene image resource not found: {resource}")
            },
            Self::ResourceTooLarge { resource, bytes } => write!(
                formatter,
                "scene resource {resource} is too large for PDF export ({bytes} bytes)"
            ),
            Self::ImageLimitExceeded {
                resource,
                limit,
                configured,
                observed,
            } => write!(
                formatter,
                "scene image resource {resource} exceeds the {limit} limit (configured {configured}, observed {observed})"
            ),
            Self::InvalidImage { resource, message } => {
                write!(
                    formatter,
                    "scene image resource {resource} is invalid: {message}"
                )
            },
            Self::InvalidPath { operation, message } => {
                write!(
                    formatter,
                    "scene path operation {operation} is invalid: {message}"
                )
            },
            Self::InvalidRectangle { operation, kind } => {
                write!(
                    formatter,
                    "scene {kind} operation {operation} has an empty rectangle"
                )
            },
            Self::UnsafeLink { operation, target } => write!(
                formatter,
                "scene link operation {operation} has a disallowed target: {target}"
            ),
            Self::FontEmbedding(message) => {
                write!(formatter, "failed to embed scene font: {message}")
            },
            Self::Backend(message) => write!(formatter, "failed to serialize PDF: {message}"),
        }
    }
}

impl std::error::Error for PdfError {}

/// Serialize the validated scene directly to PDF without reshaping or laying out text again.
pub fn render_document_pdf<'font, 'image>(
    scene: &DocumentScene,
    resolve_font: impl FnMut(&str) -> Option<PdfFontResource<'font>>,
    resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
) -> Result<Vec<u8>, PdfError> {
    render_document_pdf_internal(scene, resolve_font, resolve_image, PdfExportIntent::Ordinary)
}

/// Export retained content with an explicit, validated semantic reading order.
///
/// This selects tagged PDF 2.0. It does not assert PDF/UA-2 conformance or use
/// the unrelated PDF/UA-1 validator as a substitute. Unsupported or incomplete
/// semantics fail before any PDF is returned; the ordinary export API is unchanged.
pub fn render_document_pdf_with_semantics<'font, 'image>(
    scene: &DocumentScene,
    resolve_font: impl FnMut(&str) -> Option<PdfFontResource<'font>>,
    resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
    semantics: &DocumentSemantics,
) -> Result<Vec<u8>, PdfError> {
    render_document_pdf_internal(scene, resolve_font, resolve_image, PdfExportIntent::Tagged(semantics))
}

/// Explicitly declare PDF/UA-2 for the supported author-semantic subset.
///
/// The author must supply accurate roles, reading order, title and language.
/// Complete ownership, source mappings and supported font resources are checked;
/// unsupported input returns an error. These checks cannot establish authorial
/// correctness or replace independent PDF/UA-2 validation and accessibility review.
#[doc(hidden)]
pub fn render_document_pdf_ua2_with_semantics<'font, 'image>(
    scene: &DocumentScene,
    resolve_font: impl FnMut(&str) -> Option<PdfFontResource<'font>>,
    resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
    semantics: &DocumentSemantics,
) -> Result<Vec<u8>, PdfError> {
    render_document_pdf_internal(scene, resolve_font, resolve_image, PdfExportIntent::Ua2(semantics))
}

#[derive(Clone, Copy)]
enum PdfExportIntent<'a> {
    Ordinary,
    Tagged(&'a DocumentSemantics),
    Ua2(&'a DocumentSemantics),
}

fn render_document_pdf_internal<'font, 'image>(
    scene: &DocumentScene,
    mut resolve_font: impl FnMut(&str) -> Option<PdfFontResource<'font>>,
    mut resolve_image: impl FnMut(&str) -> Option<&'image [u8]>,
    intent: PdfExportIntent<'_>,
) -> Result<Vec<u8>, PdfError> {
    let semantics = match intent {
        PdfExportIntent::Ordinary => None,
        PdfExportIntent::Tagged(value) | PdfExportIntent::Ua2(value) => Some(value),
    };
    let ua2 = matches!(intent, PdfExportIntent::Ua2(_));
    if let Err(message) = scene.validate() {
        if message.starts_with("glyph text range") {
            validate_text_mappings(scene)?;
        }
        return Err(PdfError::InvalidScene(message));
    }
    validate_text_mappings(scene)?;
    if let Some(semantics) = semantics {
        semantics.validate(scene).map_err(|error| PdfError::InvalidSemantics(error.to_string()))?;
    }
    // Compute one bounded description per logical Link, before decoding any
    // resources. The validated model owns the document-wide description budget;
    // annotation fragments must never derive a name from a URL or paint order.
    let mut semantic_annotation_owners = HashMap::<SemanticContentRef, u32>::new();
    let mut semantic_link_labels = HashMap::<u32, String>::new();
    if let Some(semantics) = semantics {
        for node in &semantics.nodes {
            if matches!(node.role, SemanticRole::Link { .. }) {
                let label = semantics.link_label(scene, node.id)
                    .map_err(|error| PdfError::InvalidSemantics(error.to_string()))?;
                semantic_link_labels.insert(node.id, label);
                for item in &node.items {
                    if let SemanticItem::Annotation(reference) = item {
                        if semantic_annotation_owners.insert(*reference, node.id).is_some() {
                            return Err(PdfError::InvalidSemantics("annotation has multiple semantic owners".into()));
                        }
                    }
                }
            }
        }
    }

    let mut settings = SerializeSettings::default();
    settings.enable_tagging = semantics.is_some();
    if semantics.is_some() {
        settings.configuration = ConfigurationBuilder::new()
            .with_version(PdfVersion::Pdf20)
            .finish()
            .map_err(|error| PdfError::Backend(format!("PDF 2.0 configuration: {error:?}")))?;
    }
    // Resolve and validate the UA-2 subset before opening any PDF page or tag.
    // Reuse exactly these resources when painting; do not resolve fonts twice.
    let mut fonts = if ua2 {
        validate_ua2_text_resources(scene, &mut resolve_font)?
    } else {
        HashMap::<String, (Font, bool)>::new()
    };
    let mut document = Document::new_with(settings);
    if let Some(semantics) = semantics {
        let mut metadata = krilla::metadata::Metadata::new()
            .title(semantics.title.clone()).language(semantics.language.clone());
        if ua2 {
            metadata = metadata.pdf_ua_identification(krilla::metadata::PdfUaIdentification::Ua2_2024);
        }
        document.set_metadata(metadata);
    }
    let artifacts = semantics.map(|semantics| semantics.artifacts.iter()
        .map(|artifact| (artifact.reference, artifact.kind))
        .collect::<HashMap<_, _>>()).unwrap_or_default();
    let mut semantic_identifiers = HashMap::<SemanticContentRef, Identifier>::new();
    let mut images = HashMap::<String, CachedPdfImage>::new();
    let mut image_budget = ImageBudget::default();
    let mut inspected_grid_bytes = 0;
    let mut cached_grid_cells = 0;
    let mut remaining_grid_cells = PDF_GRID_CELL_BUDGET;
    for (page_index, source_page) in scene.pages.iter().enumerate() {
        let width = pdf_length(source_page.size.width, "page.width")?;
        let height = pdf_length(source_page.size.height, "page.height")?;
        let page_settings =
            PageSettings::from_wh(width, height).ok_or(PdfError::InvalidPageSize {
                width: source_page.size.width,
                height: source_page.size.height,
            })?;
        let mut page = document.start_page_with(page_settings);
        let mut annotations = Vec::<Annotation>::new();
        let mut tagged_annotations = Vec::<(SemanticContentRef, Annotation)>::new();

        {
            let mut surface = page.surface();
            for (operation_index, operation) in source_page.operations.iter().enumerate() {
                let content_ref = SemanticContentRef { page_index, operation_index };
                // A Link operation is an interactive rectangle, not painted
                // content. Its annotation Identifier supplies an OBJR instead
                // of an empty MCID in the marked-content stream.
                let tagged_paint = semantics.is_some() && !matches!(operation, Operation::Link { .. });
                // Validation covers every operation exactly once and refuses
                // unsupported operations. Only author-classified artifacts are excluded.
                if tagged_paint {
                    let tag = if let Some(kind) = artifacts.get(&content_ref) {
                        let kind = match kind {
                            SemanticArtifactKind::RepeatedTableHeader { .. } => ArtifactType::PaginationOther,
                            SemanticArtifactKind::DecorativeImage | SemanticArtifactKind::Decoration => ArtifactType::Layout,
                        };
                        ContentTag::Artifact(Artifact::with_kind(kind))
                    } else if matches!(operation, Operation::Text { .. }) {
                        ContentTag::Span(SpanTag::empty())
                    } else {
                        ContentTag::Other
                    };
                    let identifier = surface.start_tagged(tag);
                    if !artifacts.contains_key(&content_ref) {
                        semantic_identifiers.insert(content_ref, identifier);
                    }
                }
                // Close the outer marked-content section even when drawing
                // fails. Surface::drop requires balanced tags on Result errors.
                let draw_result = (|| -> Result<(), PdfError> {
                match operation {
                    Operation::Text {
                        text,
                        font,
                        font_size,
                        color,
                        glyphs,
                        ..
                    } => {
                        let Some(first_glyph) = glyphs.first() else {
                            return Ok(());
                        };
                        let source_font_size = *font_size;
                        let font_size = pdf_length(source_font_size, "font_size")?;
                        if font_size <= 0.0 {
                            return Err(PdfError::InvalidFontSize(source_font_size));
                        }
                        if !fonts.contains_key(font) {
                            let resource = resolve_font(font)
                                .ok_or_else(|| PdfError::MissingFont(font.clone()))?;
                            fonts.insert(
                                font.clone(),
                                (load_font(font, resource)?, resource.synthetic_bold),
                            );
                        }
                        let (pdf_font, synthetic_bold) = fonts[font].clone();
                        let text_opacity = pdf_opacity(color.a)?;
                        surface.set_fill(Some(Fill {
                            paint: pdf_color(color).into(),
                            opacity: if synthetic_bold {
                                NormalizedF32::ONE
                            } else {
                                text_opacity
                            },
                            rule: PdfFillRule::NonZero,
                        }));
                        surface.set_stroke(synthetic_bold.then(|| PdfStroke {
                            paint: pdf_color(color).into(),
                            opacity: NormalizedF32::ONE,
                            width: font_size / 24.0,
                            ..PdfStroke::default()
                        }));

                        // Keep the run intact so Krilla can span shared shaping clusters with ActualText.
                        let text_ranges = pdf_text_ranges(text, glyphs, operation_index)?;
                        let mut cursor_x = first_glyph.x;
                        let mut pdf_glyphs = Vec::with_capacity(glyphs.len());
                        for (glyph_index, (glyph, range)) in
                            glyphs.iter().zip(text_ranges).enumerate()
                        {
                            if glyph.id > u16::MAX.into() {
                                return Err(PdfError::InvalidGlyph {
                                    operation: operation_index,
                                    glyph: glyph_index,
                                });
                            }
                            pdf_glyphs.push(KrillaGlyph::new(
                                GlyphId::new(glyph.id),
                                pdf_number(glyph.advance / source_font_size, "glyph.advance")?,
                                pdf_number(
                                    (glyph.x - cursor_x) / source_font_size,
                                    "glyph.x_offset",
                                )?,
                                pdf_number(
                                    (first_glyph.y - glyph.y) / source_font_size,
                                    "glyph.y_offset",
                                )?,
                                0.0,
                                range,
                                None,
                            ));
                            cursor_x += glyph.advance;
                        }
                        let origin = Point::from_xy(
                            pdf_length(first_glyph.x, "glyph.x")?,
                            pdf_length(first_glyph.y, "glyph.y")?,
                        );
                        if synthetic_bold && text_opacity != NormalizedF32::ONE {
                            surface.push_opacity(text_opacity);
                        }
                        surface.draw_glyphs(
                            origin,
                            &pdf_glyphs,
                            pdf_font,
                            text,
                            font_size,
                            false,
                        );
                        if synthetic_bold && text_opacity != NormalizedF32::ONE {
                            surface.pop();
                        }
                    },
                    Operation::Path {
                        data,
                        fill,
                        fill_rule,
                        stroke,
                        ..
                    } => {
                        surface.set_fill(
                            fill.as_ref()
                                .map(|color| pdf_fill(color, *fill_rule))
                                .transpose()?,
                        );
                        surface.set_stroke(match stroke {
                            Some(stroke) => Some(PdfStroke {
                                paint: pdf_color(&stroke.color).into(),
                                opacity: pdf_opacity(stroke.color.a)?,
                                width: pdf_length(stroke.width, "path.stroke.width")?,
                                ..PdfStroke::default()
                            }),
                            None => None,
                        });
                        let path = pdf_path(data, operation_index)?;
                        surface.draw_path(&path);
                    },
                    Operation::Image {
                        bounds, resource, ..
                    } => {
                        if !images.contains_key(resource) {
                            let bytes = resolve_image(resource)
                                .ok_or_else(|| PdfError::MissingImage(resource.clone()))?;
                            // Keep the ordinary decoder/admission authoritative even
                            // when this optional representation is available.
                            let (image, orientation) =
                                load_image(resource, bytes, &mut image_budget)?;
                            let grid = cache_tiny_png_grid(
                                bytes,
                                &mut inspected_grid_bytes,
                                &mut cached_grid_cells,
                            );
                            images.insert(
                                resource.clone(),
                                CachedPdfImage {
                                    image,
                                    orientation,
                                    grid,
                                },
                            );
                        }
                        let size = PdfSize::from_wh(
                            pdf_length(bounds.width, "image.width")?,
                            pdf_length(bounds.height, "image.height")?,
                        )
                        .ok_or(PdfError::InvalidRectangle {
                            operation: operation_index,
                            kind: "image",
                        })?;
                        let CachedPdfImage {
                            image,
                            orientation,
                            grid,
                        } = &images[resource];
                        let x = pdf_length(bounds.x, "image.x")?;
                        let y = pdf_length(bounds.y, "image.y")?;
                        if *orientation == image::metadata::Orientation::NoTransforms {
                            let paths = grid.as_ref().and_then(|grid| {
                                grid_rectangles(
                                    grid,
                                    bounds,
                                    &source_page.size,
                                    &mut remaining_grid_cells,
                                )?
                                .into_iter()
                                .map(|([x, y, width, height], color)| {
                                    let mut builder = PathBuilder::new();
                                    builder.push_rect(PdfRect::from_xywh(x, y, width, height)?);
                                    Some((builder.finish()?, color))
                                })
                                .collect::<Option<Vec<_>>>()
                            });
                            if let Some(paths) = paths {
                                // PDF graphics-state push/pop does not restore Krilla's
                                // logical fill/stroke values, so preserve both explicitly.
                                let old_fill = surface.get_fill().cloned();
                                let old_stroke = surface.get_stroke().cloned();
                                surface.push_transform(&Transform::identity());
                                surface.set_stroke(None);
                                for (path, [r, g, b]) in paths {
                                    surface.set_fill(Some(Fill {
                                        paint: rgb::Color::new(r, g, b).into(),
                                        opacity: NormalizedF32::ONE,
                                        rule: PdfFillRule::NonZero,
                                    }));
                                    surface.draw_path(&path);
                                }
                                surface.pop();
                                surface.set_fill(old_fill);
                                surface.set_stroke(old_stroke);
                                return Ok(());
                            }
                        }
                        if *orientation == image::metadata::Orientation::NoTransforms {
                            surface.push_transform(&Transform::from_translate(x, y));
                            surface.draw_image(image.clone(), size);
                        } else {
                            let [a, b, c, d, e, f] = normalized_transform(*orientation);
                            let width = pdf_length(bounds.width, "image.width")?;
                            let height = pdf_length(bounds.height, "image.height")?;
                            surface.push_transform(&Transform::from_row(
                                width * a,
                                height * b,
                                width * c,
                                height * d,
                                x + width * e,
                                y + height * f,
                            ));
                            surface.draw_image(image.clone(), PdfSize::from_wh(1., 1.).unwrap());
                        }
                        surface.pop();
                    },
                    Operation::Link { bounds, target, .. } => {
                        let rect = PdfRect::from_xywh(
                            pdf_length(bounds.x, "link.x")?,
                            pdf_length(bounds.y, "link.y")?,
                            pdf_length(bounds.width, "link.width")?,
                            pdf_length(bounds.height, "link.height")?,
                        )
                        .ok_or(PdfError::InvalidRectangle {
                            operation: operation_index,
                            kind: "link",
                        })?;
                        let target = safe_link_target(target, operation_index)?;
                        let link = LinkAnnotation::new(
                            rect,
                            Target::Action(Action::from(LinkAction::new(target))),
                        );
                        if semantics.is_some() {
                            let owner = semantic_annotation_owners.get(&content_ref)
                                .ok_or_else(|| PdfError::InvalidSemantics("link annotation has no semantic owner".into()))?;
                            let label = semantic_link_labels.get(owner)
                                .ok_or_else(|| PdfError::InvalidSemantics("link annotation has no logical description".into()))?;
                            tagged_annotations.push((content_ref, Annotation::new_link(link, Some(label.clone()))));
                        } else {
                            // Preserve the exact ordinary annotation API and
                            // optional-description behavior.
                            annotations.push(link.into());
                        }
                    },
                }
                Ok(())
                })();
                if tagged_paint {
                    surface.end_tagged();
                }
                draw_result?;
            }
            surface.finish();
        }

        for annotation in annotations {
            page.add_annotation(annotation);
        }
        for (reference, annotation) in tagged_annotations {
            let identifier = page.add_tagged_annotation(annotation);
            if semantic_identifiers.insert(reference, identifier).is_some() {
                return Err(PdfError::InvalidSemantics("annotation reference was emitted twice".into()));
            }
        }
        page.finish();
    }
    if let Some(semantics) = semantics {
        document.set_tag_tree(semantic_tag_tree(semantics, &mut semantic_identifiers)?);
    }
    document.finish().map_err(|error| match error {
        krilla::error::KrillaError::Font(_, message) => PdfError::FontEmbedding(message),
        error => PdfError::Backend(error.to_string()),
    })
}

fn semantic_tag_tree(
    semantics: &DocumentSemantics,
    identifiers: &mut HashMap<SemanticContentRef, Identifier>,
) -> Result<TagTree, PdfError> {
    let mut tree = TagTree::new().with_lang(Some(semantics.language.clone()));
    // Parent IDs precede their children. Build bottom-up, consuming each child
    // once, but append items in the exact retained source order. An item's MCID
    // may belong to any page; pagination never splits or duplicates its owner.
    let mut groups = vec![None; semantics.nodes.len()];
    for node in semantics.nodes.iter().rev() {
        let mut group = semantic_tag_group(node)?;
        for item in &node.items {
            match item {
                SemanticItem::Content(content_ref) => {
                    let identifier = identifiers.remove(content_ref)
                        .ok_or_else(|| PdfError::InvalidSemantics("semantic content was not painted".into()))?;
                    group.push(identifier);
                },
                SemanticItem::Annotation(reference) => {
                    let identifier = identifiers.remove(reference)
                        .ok_or_else(|| PdfError::InvalidSemantics("semantic annotation was not emitted".into()))?;
                    group.push(identifier);
                },
                SemanticItem::Child(id) => {
                    let child = groups.get_mut(*id as usize).and_then(Option::take)
                        .ok_or_else(|| PdfError::InvalidSemantics("semantic child was absent or consumed twice".into()))?;
                    group.push(child);
                },
            }
        }
        let target = groups.get_mut(node.id as usize)
            .ok_or_else(|| PdfError::InvalidSemantics("semantic node ID outside tree".into()))?;
        *target = Some(group);
    }
    for node in &semantics.nodes {
        if node.parent.is_none() {
            tree.push(groups[node.id as usize].take()
                .ok_or_else(|| PdfError::InvalidSemantics("semantic root was consumed".into()))?);
        }
    }
    if groups.iter().any(Option::is_some) {
        return Err(PdfError::InvalidSemantics("semantic node is disconnected from the document".into()));
    }
    if !identifiers.is_empty() {
        return Err(PdfError::InvalidSemantics("painted content has no semantic owner".into()));
    }
    Ok(tree)
}

fn semantic_header_id(id: u32) -> TagId {
    TagId::from(format!("pliego-semantic-{id}").into_bytes())
}

fn semantic_tag_group(node: &crate::semantics::SemanticNode) -> Result<TagGroup, PdfError> {
    let span = |value: u32| {
        if value > i32::MAX as u32 {
            return Err(PdfError::InvalidSemantics("table cell span exceeds the PDF integer range".into()));
        }
        std::num::NonZeroU32::new(value)
            .ok_or_else(|| PdfError::InvalidSemantics("zero table cell span".into()))
    };
    Ok(match &node.role {
        SemanticRole::Section => TagGroup::new(StructureTag::Section),
        SemanticRole::Division => TagGroup::new(StructureTag::Div),
        SemanticRole::Link { .. } => TagGroup::new(StructureTag::Link),
        SemanticRole::Heading { level } => TagGroup::new(StructureTag::Hn(
            std::num::NonZeroU16::new(u16::from(*level))
                .ok_or_else(|| PdfError::InvalidSemantics("zero heading level".into()))?, None)),
        SemanticRole::Paragraph => TagGroup::new(StructureTag::P),
        SemanticRole::Strong => TagGroup::new(StructureTag::Strong),
        SemanticRole::Emphasis => TagGroup::new(StructureTag::Em),
        SemanticRole::Figure { alt } => TagGroup::new(StructureTag::Figure(Some(alt.clone()))),
        SemanticRole::List { numbering } => TagGroup::new(StructureTag::L(match numbering {
            SemanticListNumbering::None => ListNumbering::None,
            SemanticListNumbering::Unordered => ListNumbering::Disc,
            SemanticListNumbering::Decimal => ListNumbering::Decimal,
            SemanticListNumbering::LowerRoman => ListNumbering::LowerRoman,
            SemanticListNumbering::UpperRoman => ListNumbering::UpperRoman,
            SemanticListNumbering::LowerAlpha => ListNumbering::LowerAlpha,
            SemanticListNumbering::UpperAlpha => ListNumbering::UpperAlpha,
        })),
        SemanticRole::ListItem => TagGroup::new(StructureTag::LI),
        SemanticRole::ListLabel => TagGroup::new(StructureTag::Lbl),
        SemanticRole::ListBody => TagGroup::new(StructureTag::LBody),
        SemanticRole::Table => TagGroup::new(StructureTag::Table),
        SemanticRole::TableRow { .. } => TagGroup::new(StructureTag::TR),
        SemanticRole::TableHeader { scope, headers, row_span, col_span } => {
            let scope = match scope {
                SemanticTableScope::Row => TableHeaderScope::Row,
                SemanticTableScope::Column => TableHeaderScope::Column,
                SemanticTableScope::Both => TableHeaderScope::Both,
            };
            TagGroup::new(StructureTag::TH(scope).with_id(Some(semantic_header_id(node.id)))
                .with_headers((!headers.is_empty()).then(|| headers.iter().copied().map(semantic_header_id)))
                .with_row_span(Some(span(*row_span)?)).with_col_span(Some(span(*col_span)?)))
        },
        SemanticRole::TableData { headers, row_span, col_span } => {
            TagGroup::new(StructureTag::TD
                .with_headers((!headers.is_empty()).then(|| headers.iter().copied().map(semantic_header_id)))
                .with_row_span(Some(span(*row_span)?)).with_col_span(Some(span(*col_span)?)))
        },
    })
}

#[cfg(test)]
mod semantic_pdf20_tests {
    use super::*;
    use crate::semantics::{SemanticArtifact, SemanticNode};
    use crate::{Glyph, OperationMeta, Page, Size, Utf8Range};

    const FONT: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../components/fonts/tests/support/dejavu-fonts-ttf-2.37/ttf/DejaVuSans.ttf"));

    fn scene_and_semantics() -> (DocumentScene, DocumentSemantics) {
        let text = |value: &str, glyph| Operation::Text {
            text: value.into(), font: "fixture-font".into(), font_size: 16.,
            color: Color::default(), glyphs: vec![Glyph { id: glyph, x: 8., y: 20.,
                advance: 12., text_range: Some(Utf8Range { start: 0, end: 1 }) }],
            meta: OperationMeta::default(),
        };
        // Paint order intentionally differs from the author reading order.
        let scene = DocumentScene::new(Page { size: Size { width: 100., height: 100. },
            operations: vec![text("B", 37), text("A", 36)] });
        let semantics = DocumentSemantics { title: "Fixture title".into(), language: "en-US".into(),
            nodes: vec![
                SemanticNode { id: 0, parent: None, role: SemanticRole::Heading { level: 1 },
                    items: vec![SemanticItem::Content(SemanticContentRef { page_index: 0, operation_index: 1 })] },
                SemanticNode { id: 1, parent: None, role: SemanticRole::Paragraph,
                    items: vec![SemanticItem::Content(SemanticContentRef { page_index: 0, operation_index: 0 })] },
            ], artifacts: vec![] };
        (scene, semantics)
    }

    fn font(_: &str) -> Option<PdfFontResource<'static>> {
        Some(PdfFontResource { bytes: FONT, face_index: 0, variations: &[], synthetic_bold: false })
    }

    fn value_after_key<'a>(object: &'a str, key: &str) -> Option<&'a str> {
        let pattern = format!("/{key}");
        object.match_indices(&pattern).find_map(|(start, _)| {
            let rest = &object[start + pattern.len()..];
            let delimiter = rest.chars().next()?;
            (delimiter.is_whitespace() || "/<>()[]".contains(delimiter))
                .then(|| rest.trim_start())
        })
    }

    fn has_name(object: &str, key: &str, value: &str) -> bool {
        value_after_key(object, key).and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|name| name.split(|c: char| c.is_whitespace() || "/<>()[]".contains(c))
                .next() == Some(value))
    }

    fn element<'a>(pdf: &'a str, role: &str) -> &'a str {
        // Product PDFs stay compact. Read PDF name delimiters instead of
        // requiring pretty-print spaces/newlines that production does not emit.
        pdf.split("endobj").find(|object| has_name(object, "Type", "StructElem")
            && has_name(object, "S", role)).expect("structure element")
    }

    fn reference(object: &str) -> String {
        let header = object.lines().find(|line| line.ends_with(" 0 obj")).expect("object header");
        header.replace(" obj", " R")
    }

    #[test]
    fn semantic_pdf20_keeps_author_order_independent_of_paint_order() {
        let (scene, semantics) = scene_and_semantics();
        let original = scene.clone();
        let bytes = render_document_pdf_with_semantics(&scene, font, |_| None, &semantics).unwrap();
        if let Some(path) = std::env::var_os("PLIEGO_PDF20_TEST_OUTPUT") {
            std::fs::write(path, &bytes).unwrap();
        }
        assert_eq!(scene, original);
        let pdf = String::from_utf8_lossy(&bytes);
        assert!(pdf.starts_with("%PDF-2.0"));
        let document = element(&pdf, "Document");
        let heading = reference(element(&pdf, "H1"));
        let paragraph = reference(element(&pdf, "P"));
        assert!(document.find(&heading).unwrap() < document.find(&paragraph).unwrap());
        let children = |object: &str| value_after_key(object, "K").unwrap().strip_prefix('[').unwrap()
            .split(']').next().unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(children(element(&pdf, "H1")), "1");
        assert_eq!(children(element(&pdf, "P")), "0");
        // The parent array indexes paint MCIDs, unlike the Document's reading
        // order: MCID0 belongs to P, while MCID1 belongs to H1.
        assert!(pdf.contains(&format!("[{paragraph} {heading}]")));
        assert!(pdf.contains("/ParentTree"));
        assert!(value_after_key(&pdf, "Lang").unwrap().starts_with("(en-US)"));
        assert!(pdf.contains("Fixture title"));
        assert!(pdf.contains("http://iso.org/pdf2/ssn"));
        assert!(!pdf.contains("pdfuaid:part"));
    }

    #[test]
    fn missing_semantic_owner_fails_before_resolving_resources() {
        let (scene, mut semantics) = scene_and_semantics();
        semantics.nodes.pop();
        let result = render_document_pdf_with_semantics(&scene,
            |_| panic!("invalid semantics must precede font resolution"),
            |_| panic!("invalid semantics must precede image resolution"), &semantics);
        assert!(matches!(result, Err(PdfError::InvalidSemantics(_))));
    }

    #[test]
    fn semantic_missing_font_returns_error_without_panicking_on_open_tag() {
        let (scene, semantics) = scene_and_semantics();
        let result = std::panic::catch_unwind(||
            render_document_pdf_with_semantics(&scene, |_| None, |_| None, &semantics));
        assert!(matches!(result, Ok(Err(PdfError::MissingFont(_)))));
    }

    #[test]
    fn semantic_invalid_font_returns_error_without_panicking_on_open_tag() {
        let (scene, semantics) = scene_and_semantics();
        let result = std::panic::catch_unwind(|| render_document_pdf_with_semantics(&scene,
            |_| Some(PdfFontResource { bytes: b"not an OpenType font", face_index: 0,
                variations: &[], synthetic_bold: false }), |_| None, &semantics));
        assert!(matches!(result, Ok(Err(PdfError::InvalidFont(_)))));
    }

    #[test]
    fn unrepresentable_bold_origin_returns_error_before_opening_opacity_in_both_modes() {
        let (mut scene, semantics) = scene_and_semantics();
        if let Operation::Text { color, glyphs, .. } = &mut scene.pages[0].operations[0] {
            color.a = 0.5;
            glyphs[0].x = 1e300;
        }
        scene.validate().unwrap();
        semantics.validate(&scene).unwrap();
        let bold_font = |_: &str| Some(PdfFontResource {
            bytes: FONT, face_index: 0, variations: &[], synthetic_bold: true });
        let ordinary = std::panic::catch_unwind(|| render_document_pdf(&scene, bold_font, |_| None));
        assert!(matches!(ordinary, Ok(Err(PdfError::ValueOutOfRange { field: "glyph.x", .. }))));
        let semantic = std::panic::catch_unwind(||
            render_document_pdf_with_semantics(&scene, bold_font, |_| None, &semantics));
        assert!(matches!(semantic, Ok(Err(PdfError::ValueOutOfRange { field: "glyph.x", .. }))));
    }

    #[test]
    fn real_content_cannot_be_silently_classified_as_artifact() {
        let (scene, mut semantics) = scene_and_semantics();
        let paragraph = semantics.nodes.pop().unwrap();
        semantics.artifacts.extend(paragraph.items.into_iter().filter_map(|item| match item {
            SemanticItem::Content(reference) => Some(SemanticArtifact { reference, kind: SemanticArtifactKind::Decoration }),
            SemanticItem::Child(_) | SemanticItem::Annotation(_) => None,
        }));
        assert!(matches!(render_document_pdf_with_semantics(&scene, font, |_| None, &semantics),
            Err(PdfError::InvalidSemantics(_))));
    }

    #[test]
    fn ordinary_export_keeps_pdf17_without_tag_tree_or_semantic_metadata() {
        let (scene, _) = scene_and_semantics();
        let bytes = render_document_pdf(&scene, font, |_| None).unwrap();
        let pdf = String::from_utf8_lossy(&bytes);
        assert!(pdf.starts_with("%PDF-1.7"));
        assert!(!pdf.contains("/StructTreeRoot"));
        assert!(!pdf.contains("Fixture title"));
        assert!(!pdf.contains("pdfuaid:part"));
        assert!(!pdf.contains("/DisplayDocTitle"));
    }

    #[test]
    fn ua2_declaration_is_explicit_and_sets_both_identification_fields_and_title_preference() {
        let (scene, semantics) = scene_and_semantics();
        let bytes = render_document_pdf_ua2_with_semantics(&scene, font, |_| None, &semantics).unwrap();
        if let Some(path) = std::env::var_os("PLIEGO_UA2_TEST_OUTPUT") {
            std::fs::write(path, &bytes).unwrap();
        }
        let pdf = String::from_utf8_lossy(&bytes);
        assert!(pdf.starts_with("%PDF-2.0"));
        assert!(pdf.contains("http://www.aiim.org/pdfua/ns/id/"));
        assert!(pdf.contains("<pdfuaid:part>2</pdfuaid:part>"));
        assert!(pdf.contains("<pdfuaid:rev>2024</pdfuaid:rev>"));
        assert!(value_after_key(&pdf, "DisplayDocTitle").unwrap().starts_with("true"));
        let tagged = render_document_pdf_with_semantics(&scene, font, |_| None, &semantics).unwrap();
        let tagged = String::from_utf8_lossy(&tagged);
        assert!(!tagged.contains("pdfuaid:part"));
        assert!(!tagged.contains("pdfuaid:rev"));
        assert!(!tagged.contains("/DisplayDocTitle"));
    }

    #[test]
    fn ua2_rejects_notdef_before_resolving_fonts_without_changing_tagged_export() {
        let (mut scene, semantics) = scene_and_semantics();
        if let Operation::Text { glyphs, .. } = &mut scene.pages[0].operations[0] { glyphs[0].id = 0; }
        let result = render_document_pdf_ua2_with_semantics(&scene,
            |_| panic!(".notdef admission must precede font resolution"), |_| None, &semantics);
        assert!(matches!(result, Err(PdfError::InvalidUa2Text(_))));
        assert!(render_document_pdf_with_semantics(&scene, font, |_| None, &semantics).is_ok());
    }

    #[test]
    fn ua2_rejects_prohibited_unicode_before_resolving_fonts() {
        for prohibited in ['\0', '\u{FEFF}', '\u{FFFE}'] {
            let (mut scene, semantics) = scene_and_semantics();
            if let Operation::Text { text, glyphs, .. } = &mut scene.pages[0].operations[0] {
                *text = prohibited.to_string();
                glyphs[0].text_range = Some(Utf8Range { start: 0, end: text.len() as u32 });
            }
            let result = render_document_pdf_ua2_with_semantics(&scene,
                |_| panic!("Unicode admission must precede font resolution"), |_| None, &semantics);
            assert!(matches!(result, Err(PdfError::InvalidUa2Text(_))));
        }
    }

    #[test]
    fn ua2_rejects_glyph_outside_the_supplied_font() {
        let (mut scene, semantics) = scene_and_semantics();
        if let Operation::Text { glyphs, .. } = &mut scene.pages[0].operations[0] { glyphs[0].id = 65534; }
        let result = std::panic::catch_unwind(||
            render_document_pdf_ua2_with_semantics(&scene, font, |_| None, &semantics));
        assert!(matches!(result, Ok(Err(PdfError::InvalidGlyph { .. }))));
    }

    #[test]
    fn vendor_ua2_declaration_keeps_mandatory_text_errors_without_ua1_validator() {
        for (glyph, text) in [(0, "A"), (36, "\0"), (36, "")] {
            let render = |declare| {
                let mut settings = SerializeSettings::default();
                settings.configuration = ConfigurationBuilder::new().with_version(PdfVersion::Pdf20).finish().unwrap();
                assert!(settings.configuration.validators().accessibility().is_none());
                let mut document = Document::new_with(settings);
                let mut metadata = krilla::metadata::Metadata::new().title("Title".into()).language("en-US".into());
                if declare { metadata = metadata.pdf_ua_identification(krilla::metadata::PdfUaIdentification::Ua2_2024); }
                document.set_metadata(metadata);
                let mut page = document.start_page();
                let mut surface = page.surface();
                let identifier = surface.start_tagged(ContentTag::Span(SpanTag::empty()));
                let font = Font::new(Data::from(FONT.to_vec()), 0).unwrap();
                surface.draw_glyphs(Point::from_xy(8., 20.),
                    &[KrillaGlyph::new(GlyphId::new(glyph), 0.5, 0., 0., 0., 0..text.len(), None)],
                    font, text, 16., false);
                surface.end_tagged();
                surface.finish();
                page.finish();
                let mut tree = TagTree::new().with_lang(Some("en-US".into()));
                let mut paragraph = TagGroup::new(StructureTag::P);
                paragraph.push(identifier);
                tree.push(paragraph);
                document.set_tag_tree(tree);
                document.finish()
            };
            assert!(matches!(render(true), Err(krilla::error::KrillaError::PdfUa2Text(_))));
            assert!(render(false).is_ok(), "no declaration keeps existing validator-free behavior");
        }
    }

    #[test]
    fn ua2_rejects_last_resort_font_name_from_actual_font_records() {
        let (scene, semantics) = scene_and_semantics();
        // Same-width name replacement keeps the real, otherwise usable fixture
        // font intact. Both the ASCII and UTF-16BE name records are replaced.
        let mut bytes = FONT.to_vec();
        let mut replacements = 0;
        for (from, to) in [(b"DejaVuSans".as_slice(), b"LastResort".as_slice()),
            (b"\0D\0e\0j\0a\0V\0u\0S\0a\0n\0s".as_slice(), b"\0L\0a\0s\0t\0R\0e\0s\0o\0r\0t".as_slice())] {
            let offsets = bytes.windows(from.len()).enumerate().filter_map(|(i, value)|
                (value == from).then_some(i)).collect::<Vec<_>>();
            for offset in offsets { bytes[offset..offset + to.len()].copy_from_slice(to); replacements += 1; }
        }
        assert!(replacements > 0);
        let resolver = |_: &str| Some(PdfFontResource { bytes: &bytes, face_index: 0,
            variations: &[], synthetic_bold: false });
        let result = render_document_pdf_ua2_with_semantics(&scene, resolver, |_| None, &semantics);
        assert!(matches!(result, Err(PdfError::InvalidUa2Text(message)) if message.contains("LastResort")));
    }

    #[test]
    fn ua2_rejects_last_resort_head_flag_even_with_an_ordinary_font_name() {
        let (scene, semantics) = scene_and_semantics();
        let mut bytes = FONT.to_vec();
        let count = usize::from(read_u16(&bytes, 4).unwrap());
        let record = (0..count).map(|index| 12 + index * 16)
            .find(|offset| &bytes[*offset..*offset + 4] == b"head").unwrap();
        let head = read_u32(&bytes, record + 8).unwrap() as usize;
        let flags = read_u16(&bytes, head + 16).unwrap();
        assert_eq!(flags & 0x4000, 0);
        bytes[head + 16..head + 18].copy_from_slice(&(flags | 0x4000).to_be_bytes());
        let resolver = |_: &str| Some(PdfFontResource { bytes: &bytes, face_index: 0,
            variations: &[], synthetic_bold: false });
        let result = render_document_pdf_ua2_with_semantics(&scene, resolver, |_| None, &semantics);
        assert!(matches!(result, Err(PdfError::InvalidUa2Text(message)) if message.contains("LastResort")));
        assert!(render_document_pdf(&scene, resolver, |_| None).is_ok());
        assert!(render_document_pdf_with_semantics(&scene, resolver, |_| None, &semantics).is_ok());
    }

    fn content(page_index: usize, operation_index: usize) -> SemanticItem {
        SemanticItem::Content(SemanticContentRef { page_index, operation_index })
    }

    fn node(id: u32, parent: Option<u32>, role: SemanticRole, items: Vec<SemanticItem>) -> SemanticNode {
        SemanticNode { id, parent, role, items }
    }

    fn text_operation(text: &str, glyph: u32) -> Operation {
        let (mut scene, _) = scene_and_semantics();
        let mut operation = scene.pages[0].operations.remove(0);
        if let Operation::Text { text: value, glyphs, .. } = &mut operation {
            *value = text.into();
            glyphs[0].id = glyph;
            glyphs[0].text_range = Some(Utf8Range { start: 0, end: text.len() as u32 });
        }
        operation
    }

    fn compact(value: &str) -> String {
        value.chars().filter(|c| !c.is_whitespace()).collect()
    }

    fn parent_tree_refs(pdf: &str, key: usize) -> Vec<String> {
        let root = pdf.split("endobj").find(|object| has_name(object,"Type","StructTreeRoot")).unwrap();
        let nums = value_after_key(root,"Nums").unwrap().strip_prefix('[').unwrap().split(']').next().unwrap();
        let tokens = nums.split_whitespace().collect::<Vec<_>>();
        assert_eq!(tokens.len() % 4,0);
        let entry = tokens.chunks_exact(4).find(|entry| entry[0].parse::<usize>().unwrap() == key).unwrap();
        assert_eq!(entry[3],"R");
        let header = format!("{} {} obj",entry[1],entry[2]);
        let object = pdf.split("endobj").find(|object| object.lines().any(|line| line == header)).unwrap();
        let items = object.split_once('[').unwrap().1.split(']').next().unwrap().split_whitespace().collect::<Vec<_>>();
        assert_eq!(items.len() % 3,0);
        items.chunks_exact(3).map(|reference| {
            assert_eq!(reference[2],"R");
            reference.join(" ")
        }).collect()
    }

    fn output_extended_fixture(name: &str, bytes: &[u8]) {
        if let Some(directory) = std::env::var_os("PLIEGO_UA2_EXTENDED_TEST_OUTPUT_DIR") {
            std::fs::write(std::path::Path::new(&directory).join(name), bytes).unwrap();
        }
    }

    fn annotation(page_index: usize, operation_index: usize) -> SemanticItem {
        SemanticItem::Annotation(SemanticContentRef { page_index, operation_index })
    }

    fn link_operation(width: f64) -> Operation {
        Operation::Link {
            bounds: crate::Rect { x: 8., y: 8., width, height: 16. },
            target: "https://example.test/report".into(),
            meta: OperationMeta::default(),
        }
    }

    fn integer_after_key(object: &str, key: &str) -> usize {
        value_after_key(object, key).unwrap()
            .split(|c: char| c.is_whitespace() || "/<>()[]".contains(c))
            .next().unwrap().parse().unwrap()
    }

    fn parent_tree_direct_ref(pdf: &str, key: usize) -> String {
        let root = pdf.split("endobj").find(|object| has_name(object, "Type", "StructTreeRoot")).unwrap();
        let nums = value_after_key(root, "Nums").unwrap().strip_prefix('[').unwrap().split(']').next().unwrap();
        let tokens = nums.split_whitespace().collect::<Vec<_>>();
        let entry = tokens.chunks_exact(4).find(|entry| entry[0].parse::<usize>().unwrap() == key).unwrap();
        assert_eq!(entry[3], "R");
        entry[1..].join(" ")
    }

    #[test]
    fn ua2_section_link_connects_real_annotation_and_preserves_logical_order() {
        let mut before = text_operation("B", 37);
        if let Operation::Text { glyphs, .. } = &mut before { glyphs[0].x = 20.; }
        let scene = DocumentScene::new(Page { size: Size { width: 100., height: 100. },
            operations: vec![before, text_operation("A", 36), link_operation(12.)] });
        let semantics = DocumentSemantics {
            title: "Authored section and link".into(), language: "en-US".into(), artifacts: vec![],
            nodes: vec![
                node(0, None, SemanticRole::Section, vec![SemanticItem::Child(1)]),
                node(1, Some(0), SemanticRole::Paragraph, vec![SemanticItem::Child(2), content(0, 0)]),
                node(2, Some(1), SemanticRole::Link { target: "https://example.test/report".into() },
                    vec![annotation(0, 2), content(0, 1)]),
            ],
        };
        let ordinary = render_document_pdf(&scene, font, |_| None).unwrap();
        let bytes = render_document_pdf_ua2_with_semantics(&scene, font, |_| None, &semantics).unwrap();
        output_extended_fixture("section-link.pdf", &bytes);
        let pdf = String::from_utf8_lossy(&bytes);
        let section = element(&pdf, "Sect");
        let paragraph = element(&pdf, "P");
        let link = element(&pdf, "Link");
        assert!(compact(value_after_key(section, "K").unwrap()).starts_with(&format!("[{}]", compact(&reference(paragraph)))));
        assert!(compact(value_after_key(paragraph, "K").unwrap()).starts_with(&format!("[{}0]", compact(&reference(link)))),
            "logical Link(A) must precede B even though B painted first");
        let annot = pdf.split("endobj").find(|object| has_name(object, "Subtype", "Link")).unwrap();
        assert!(value_after_key(annot, "Contents").unwrap().starts_with("(A)"));
        // The first /URI is the /S name value, followed by the actual /URI key.
        assert!(annot.match_indices("/URI").any(|(offset, _)|
            annot[offset + 4..].trim_start().starts_with("(https://example.test/report)")));
        let page = pdf.split("endobj").find(|object| has_name(object, "Type", "Page")).unwrap();
        assert!(has_name(page, "Tabs", "S"));
        let annotation_key = integer_after_key(annot, "StructParent");
        let page_key = integer_after_key(page, "StructParents");
        assert_ne!(annotation_key, page_key);
        assert_eq!(parent_tree_direct_ref(&pdf, annotation_key), reference(link));
        assert_eq!(parent_tree_refs(&pdf, page_key), vec![reference(paragraph), reference(link)],
            "annotation rectangles must not allocate a third, empty MCID");
        let children = value_after_key(link, "K").unwrap();
        let objr = children.split(">>").next().unwrap();
        assert!(has_name(objr, "Type", "OBJR"));
        assert!(compact(value_after_key(objr, "Obj").unwrap()).starts_with(&compact(&reference(annot))));
        assert!(compact(value_after_key(objr, "Pg").unwrap()).starts_with(&compact(&reference(page))));
        assert!(compact(children).contains(">>1]"), "Link owns the painted A MCID after its OBJR");
        assert_eq!(ordinary, render_document_pdf(&scene, font, |_| None).unwrap());
        assert!(!String::from_utf8_lossy(&ordinary).contains("/StructParent"));
    }

    #[test]
    fn ua2_strong_emphasis_mixed_nested_order_and_links_are_real_pdf20_tags() {
        let mut operations=(b'A'..=b'M').rev().map(|letter| {
            let mut operation=text_operation(&char::from(letter).to_string(),u32::from(letter-b'A')+36);
            if let Operation::Text { glyphs,.. }=&mut operation { glyphs[0].x=8.0+f64::from(letter-b'A')*12.0; }
            operation
        }).collect::<Vec<_>>();
        operations.extend([link_operation(12.),link_operation(36.)]);
        for (index,x) in [(13,56.0),(14,116.0)] {
            if let Operation::Link { bounds,.. }=&mut operations[index] { bounds.x=x; }
        }
        let scene=DocumentScene::new(Page { size:Size { width:200.,height:100. },operations });
        let c=|letter:u8| content(0,usize::from(b'M'-letter));
        let semantics=DocumentSemantics { title:"Authored strong and emphasis".into(),language:"en-US".into(),artifacts:vec![],nodes:vec![
            node(0,None,SemanticRole::Section,vec![SemanticItem::Child(1)]),
            node(1,Some(0),SemanticRole::Paragraph,vec![c(b'A'),SemanticItem::Child(2),c(b'I'),SemanticItem::Child(6),c(b'M')]),
            node(2,Some(1),SemanticRole::Strong,vec![c(b'B'),SemanticItem::Child(3),c(b'H')]),
            node(3,Some(2),SemanticRole::Emphasis,vec![c(b'C'),SemanticItem::Child(4),c(b'G')]),
            node(4,Some(3),SemanticRole::Strong,vec![c(b'D'),SemanticItem::Child(5),c(b'F')]),
            node(5,Some(4),SemanticRole::Link { target:"https://example.test/report".into() },vec![c(b'E'),annotation(0,13)]),
            node(6,Some(1),SemanticRole::Link { target:"https://example.test/report".into() },vec![c(b'J'),SemanticItem::Child(7),c(b'L'),annotation(0,14)]),
            node(7,Some(6),SemanticRole::Emphasis,vec![c(b'K')]),
        ] };
        assert_eq!(semantics.link_label(&scene,5).unwrap(),"E");
        assert_eq!(semantics.link_label(&scene,6).unwrap(),"JKL");
        let ordinary=render_document_pdf(&scene,font,|_|None).unwrap();
        let bytes=render_document_pdf_ua2_with_semantics(&scene,font,|_|None,&semantics).unwrap();
        output_extended_fixture("strong-emphasis-mixed.pdf",&bytes);
        let pdf=String::from_utf8_lossy(&bytes);
        let objects=pdf.split("endobj").collect::<Vec<_>>();
        let find=|role:&str,first:&str| *objects.iter().find(|object| has_name(object,"S",role)
            && value_after_key(object,"K").is_some_and(|value| value.starts_with(first))).unwrap();
        let paragraph=element(&pdf,"P");
        let outer_strong=find("Strong","[11"); let inner_strong=find("Strong","[9");
        let outer_em=find("Em","[10"); let inner_em=find("Em","[2]");
        let first_link=find("Link","[8"); let second_link=find("Link","[3");
        for (role,count) in [("Strong",2),("Em",2),("Link",2)] {
            assert_eq!(objects.iter().filter(|object|has_name(object,"S",role)).count(),count);
        }
        let namespace=*objects.iter().find(|object|has_name(object,"Type","Namespace")&&object.contains("http://iso.org/pdf2/ssn")).unwrap();
        for object in [outer_strong,inner_strong,outer_em,inner_em] {
            assert!(compact(value_after_key(object,"NS").unwrap()).starts_with(&compact(&reference(namespace))));
        }
        for (object,expected) in [
            (outer_strong,format!("[11{}5]",compact(&reference(outer_em)))),
            (outer_em,format!("[10{}6]",compact(&reference(inner_strong)))),
            (inner_strong,format!("[9{}7]",compact(&reference(first_link)))),
            (paragraph,format!("[12{}4{}0]",compact(&reference(outer_strong)),compact(&reference(second_link)))),
        ] { assert!(compact(value_after_key(object,"K").unwrap()).starts_with(&expected)); }
        let owners=[paragraph,second_link,inner_em,second_link,paragraph,outer_strong,outer_em,
            inner_strong,first_link,inner_strong,outer_em,outer_strong,paragraph];
        let page=*objects.iter().find(|object|has_name(object,"Type","Page")).unwrap();
        let page_key=integer_after_key(page,"StructParents");
        assert_eq!(parent_tree_refs(&pdf,page_key),owners.into_iter().map(reference).collect::<Vec<_>>());
        let annotations=objects.iter().filter(|object|has_name(object,"Subtype","Link")).collect::<Vec<_>>();
        for (label,owner) in [("E",first_link),("JKL",second_link)] {
            let annotation=annotations.iter().find(|object|value_after_key(object,"Contents").is_some_and(|value|value.starts_with(&format!("({label})")))).unwrap();
            assert_eq!(parent_tree_direct_ref(&pdf,integer_after_key(annotation,"StructParent")),reference(owner));
        }
        assert_eq!(ordinary,render_document_pdf(&scene,font,|_|None).unwrap());
        assert!(ordinary.starts_with(b"%PDF-1.7"));
        assert!(!String::from_utf8_lossy(&ordinary).contains("/StructTreeRoot"));
    }
    #[test]
    fn ua2_neutral_division_preserves_raw_text_and_nested_data_structures() {
        let operations=(b'A'..=b'H').rev().map(|letter| {
            let mut operation=text_operation(&char::from(letter).to_string(),u32::from(letter-b'A')+36);
            if let Operation::Text { glyphs,.. }=&mut operation { glyphs[0].x=8.0+f64::from(letter-b'A')*12.0; }
            operation
        }).collect();
        let scene=DocumentScene::new(Page { size:Size {width:120.,height:100.},operations });
        let c=|letter:u8|content(0,usize::from(b'H'-letter));
        let semantics=DocumentSemantics { title:"Explicit neutral author divisions".into(),language:"en-US".into(),artifacts:vec![],nodes:vec![
            node(0,None,SemanticRole::Division,vec![SemanticItem::Child(1),SemanticItem::Child(3),SemanticItem::Child(4),SemanticItem::Child(11)]),
            node(1,Some(0),SemanticRole::Paragraph,vec![c(b'A'),SemanticItem::Child(2)]),
            node(2,Some(1),SemanticRole::Strong,vec![c(b'B')]),
            node(3,Some(0),SemanticRole::Division,vec![]),
            node(4,Some(0),SemanticRole::Table,vec![SemanticItem::Child(5),SemanticItem::Child(8)]),
            node(5,Some(4),SemanticRole::TableRow {group:0},vec![SemanticItem::Child(6),SemanticItem::Child(7)]),
            node(6,Some(5),SemanticRole::TableHeader {scope:SemanticTableScope::Column,headers:vec![],row_span:1,col_span:1},vec![c(b'C')]),
            node(7,Some(5),SemanticRole::TableHeader {scope:SemanticTableScope::Column,headers:vec![],row_span:1,col_span:1},vec![c(b'D')]),
            node(8,Some(4),SemanticRole::TableRow {group:1},vec![SemanticItem::Child(9),SemanticItem::Child(10)]),
            node(9,Some(8),SemanticRole::TableData {headers:vec![6],row_span:1,col_span:1},vec![c(b'E')]),
            node(10,Some(8),SemanticRole::TableData {headers:vec![7],row_span:1,col_span:1},vec![c(b'F')]),
            node(11,Some(0),SemanticRole::List {numbering:SemanticListNumbering::None},vec![SemanticItem::Child(12)]),
            node(12,Some(11),SemanticRole::ListItem,vec![SemanticItem::Child(13)]),
            node(13,Some(12),SemanticRole::ListBody,vec![c(b'G'),c(b'H')]),
        ]};
        let ordinary=render_document_pdf(&scene,font,|_|None).unwrap();
        let bytes=render_document_pdf_ua2_with_semantics(&scene,font,|_|None,&semantics).unwrap();
        output_extended_fixture("division-presentation-nested.pdf",&bytes);
        let pdf=String::from_utf8_lossy(&bytes); let objects=pdf.split("endobj").collect::<Vec<_>>();
        for (role,count) in [("Div",2),("P",1),("Strong",1),("Table",1),("TR",2),("TH",2),("TD",2),("L",1),("LI",1),("LBody",1)] {
            assert_eq!(objects.iter().filter(|object|has_name(object,"S",role)).count(),count);
        }
        let division=*objects.iter().find(|object|has_name(object,"S","Div")&&value_after_key(object,"K").is_some_and(|value|value.starts_with("[") && !value.starts_with("[]"))).unwrap();
        let empty=*objects.iter().find(|object|has_name(object,"S","Div")&&value_after_key(object,"K").is_some_and(|value|value.starts_with("[]"))).unwrap();
        let namespace=*objects.iter().find(|object|has_name(object,"Type","Namespace")&&object.contains("http://iso.org/pdf2/ssn")).unwrap();
        for div in [division,empty] {
            assert!(compact(value_after_key(div,"NS").unwrap()).starts_with(&compact(&reference(namespace))));
        }
        let paragraph=element(&pdf,"P");let strong=element(&pdf,"Strong");let table=element(&pdf,"Table");let list=element(&pdf,"L");let body=element(&pdf,"LBody");
        let header=|first:&str|*objects.iter().find(|object|has_name(object,"S","TH")&&value_after_key(object,"K").is_some_and(|value|value.starts_with(first))).unwrap();
        let cell=|first:&str|*objects.iter().find(|object|has_name(object,"S","TD")&&value_after_key(object,"K").is_some_and(|value|value.starts_with(first))).unwrap();
        let first=header("[5]");let second=header("[4]");let left=cell("[3]");let right=cell("[2]");
        let expected=format!("[{}{}{}{}]",compact(&reference(paragraph)),compact(&reference(empty)),compact(&reference(table)),compact(&reference(list)));
        assert!(compact(value_after_key(division,"K").unwrap()).starts_with(&expected));
        for (cell,id) in [(left,6),(right,7)] {
            let expected=format!("[({})]",String::from_utf8(semantic_header_id(id).as_bytes().to_vec()).unwrap());
            assert!(compact(value_after_key(cell,"Headers").unwrap()).starts_with(&expected));
        }
        let page=*objects.iter().find(|object|has_name(object,"Type","Page")).unwrap();
        assert_eq!(parent_tree_refs(&pdf,integer_after_key(page,"StructParents")),
            [body,body,right,left,second,first,strong,paragraph].into_iter().map(reference).collect::<Vec<_>>());
        assert_eq!(ordinary,render_document_pdf(&scene,font,|_|None).unwrap());
        assert!(ordinary.starts_with(b"%PDF-1.7"));assert!(!String::from_utf8_lossy(&ordinary).contains("/StructTreeRoot"));
    }

    #[test]
    fn ua2_section_link_keeps_each_fragment_objr_on_its_exact_page() {
        let mut scene = DocumentScene::new(Page { size: Size { width: 100., height: 100. },
            operations: vec![text_operation("B", 37), text_operation("A", 36), link_operation(24.)] });
        scene.pages.push(Page { size: Size { width: 100., height: 100. },
            operations: vec![text_operation("C", 38), link_operation(12.)] });
        let semantics = DocumentSemantics {
            title: "Authored fragmented link".into(), language: "en-US".into(), artifacts: vec![],
            nodes: vec![
                node(0, None, SemanticRole::Section, vec![SemanticItem::Child(1)]),
                node(1, Some(0), SemanticRole::Paragraph, vec![SemanticItem::Child(2)]),
                node(2, Some(1), SemanticRole::Link { target: "https://example.test/report".into() },
                    vec![annotation(0, 2), annotation(1, 1), content(0, 1), content(0, 0), content(1, 0)]),
            ],
        };
        let bytes = render_document_pdf_ua2_with_semantics(&scene, font, |_| None, &semantics).unwrap();
        output_extended_fixture("link-fragments-pages.pdf", &bytes);
        let pdf = String::from_utf8_lossy(&bytes);
        let links = pdf.split("endobj").filter(|object| has_name(object, "S", "Link")).collect::<Vec<_>>();
        assert_eq!(links.len(), 1, "fragmentation must preserve one logical Link");
        let link = links[0];
        let annotations = pdf.split("endobj").filter(|object| has_name(object, "Subtype", "Link")).collect::<Vec<_>>();
        let pages = pdf.split("endobj").filter(|object| has_name(object, "Type", "Page")).collect::<Vec<_>>();
        assert_eq!(annotations.len(), 2, "each retained rectangle remains an annotation");
        assert_eq!(pages.len(), 2);
        let children = value_after_key(link, "K").unwrap();
        let objrs = children.split(">>").filter(|part| has_name(part, "Type", "OBJR")).collect::<Vec<_>>();
        assert_eq!(objrs.len(), 2);
        let mut page_keys = Vec::new();
        let mut annotation_keys = Vec::new();
        let mut owner_counts = Vec::new();
        for annot in &annotations {
            assert!(value_after_key(annot, "Contents").unwrap().starts_with("(ABC)"),
                "every physical fragment uses the complete logical label");
            let page = pages.iter().find(|page| compact(value_after_key(page, "Annots").unwrap())
                .starts_with(&format!("[{}]", compact(&reference(annot))))).unwrap();
            assert!(has_name(page, "Tabs", "S"));
            let annotation_key = integer_after_key(annot, "StructParent");
            let page_key = integer_after_key(page, "StructParents");
            annotation_keys.push(annotation_key);
            page_keys.push(page_key);
            assert_eq!(parent_tree_direct_ref(&pdf, annotation_key), reference(link));
            let owners = parent_tree_refs(&pdf, page_key);
            assert!(owners.iter().all(|owner| *owner == reference(link)));
            owner_counts.push(owners.len());
            let rect = value_after_key(annot, "Rect").unwrap().strip_prefix('[').unwrap()
                .split(']').next().unwrap().split_whitespace()
                .map(|number| number.parse::<f32>().unwrap()).collect::<Vec<_>>();
            assert_eq!(rect, vec![6., 57., if owners.len() == 2 { 24. } else { 15. }, 69.],
                "each source rectangle keeps its exact bounds after PDF's Y-axis transform");
            assert!(value_after_key(annot, "QuadPoints").is_none(), "fragments must not be merged or synthesized");
            let objr = objrs.iter().find(|part| compact(value_after_key(part, "Obj").unwrap())
                .starts_with(&compact(&reference(annot)))).unwrap();
            assert!(compact(value_after_key(objr, "Pg").unwrap()).starts_with(&compact(&reference(page))));
        }
        owner_counts.sort_unstable();
        assert_eq!(owner_counts, vec![1, 2], "three painted runs, no annotation-only MCIDs");
        assert_ne!(page_keys[0], page_keys[1]);
        assert_ne!(annotation_keys[0], annotation_keys[1]);
        assert!(annotation_keys.iter().all(|key| !page_keys.contains(key)));
        assert!(compact(children.split(">>").nth(2).unwrap()).starts_with("10<<"),
            "logical A then B retains MCIDs 1 then 0 after both OBJRs");
        assert!(has_name(children, "Type", "OBJR"));
        assert!(children.contains("/MCR"), "cross-page C requires an explicit marked-content reference");
    }

    #[test]
    fn ua2_section_link_image_uses_figure_alt_as_annotation_contents() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 2);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255,0,0, 0,255,0, 0,0,255, 255,255,0]).unwrap();
            writer.finish().unwrap();
        }
        let scene = DocumentScene::new(Page { size: Size { width: 100., height: 100. }, operations: vec![
            Operation::Image { bounds: crate::Rect { x: 8., y: 8., width: 8., height: 16. },
                resource: "linked-figure".into(), meta: OperationMeta::default() }, link_operation(8.)] });
        let semantics = DocumentSemantics {
            title: "Authored image link".into(), language: "en-US".into(), artifacts: vec![],
            nodes: vec![
                node(0, None, SemanticRole::Section, vec![SemanticItem::Child(1)]),
                node(1, Some(0), SemanticRole::Paragraph, vec![SemanticItem::Child(2)]),
                node(2, Some(1), SemanticRole::Link { target: "https://example.test/report".into() },
                    vec![annotation(0, 1), SemanticItem::Child(3)]),
                node(3, Some(2), SemanticRole::Figure { alt: "Four colored squares".into() }, vec![content(0, 0)]),
            ],
        };
        let bytes = render_document_pdf_ua2_with_semantics(&scene, |_| None, |_| Some(png.as_slice()), &semantics).unwrap();
        output_extended_fixture("link-image-alt.pdf", &bytes);
        let pdf = String::from_utf8_lossy(&bytes);
        let link = element(&pdf, "Link");
        let figure = element(&pdf, "Figure");
        let annot = pdf.split("endobj").find(|object| has_name(object, "Subtype", "Link")).unwrap();
        assert!(value_after_key(annot, "Contents").unwrap().starts_with("(Four colored squares)"));
        assert!(value_after_key(figure, "Alt").unwrap().starts_with("(Four colored squares)"));
        assert!(compact(value_after_key(figure, "P").unwrap()).starts_with(&compact(&reference(link))));
        assert_eq!(parent_tree_direct_ref(&pdf, integer_after_key(annot, "StructParent")), reference(link));
        let page = pdf.split("endobj").find(|object| has_name(object, "Type", "Page")).unwrap();
        assert_eq!(parent_tree_refs(&pdf, integer_after_key(page, "StructParents")), vec![reference(figure)],
            "the image owns one MCID and its link rectangle owns only an OBJR");
        let children = value_after_key(link, "K").unwrap();
        assert!(has_name(children.split(">>").next().unwrap(), "Type", "OBJR"));
        assert!(compact(children).contains(&format!(">>{}]", compact(&reference(figure)))));
    }

    #[test]
    fn ua2_figure_alt_and_explicit_decorative_image_keep_one_structural_owner() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 2);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255,0,0, 0,255,0, 0,0,255, 255,255,0]).unwrap();
            writer.finish().unwrap();
        }
        let image = |x| Operation::Image { bounds: crate::Rect { x, y: 8., width: 8., height: 8. },
            resource: "figure".into(), meta: OperationMeta::default() };
        let scene = DocumentScene::new(Page { size: Size { width: 100., height: 100. },
            operations: vec![image(8.), image(32.)] });
        let semantics = DocumentSemantics { title: "Authored image alternatives".into(), language: "en-US".into(),
            nodes: vec![node(0, None, SemanticRole::Figure { alt: "Four colored squares".into() }, vec![content(0,0)])],
            artifacts: vec![SemanticArtifact { reference: SemanticContentRef { page_index: 0, operation_index: 1 },
                kind: SemanticArtifactKind::DecorativeImage }] };
        let bytes = render_document_pdf_ua2_with_semantics(&scene, |_| None, |_| Some(png.as_slice()), &semantics).unwrap();
        output_extended_fixture("figure-decorative.pdf", &bytes);
        let pdf = String::from_utf8_lossy(&bytes);
        let figure = element(&pdf, "Figure");
        assert!(value_after_key(figure, "Alt").unwrap().starts_with("(Four colored squares)"));
        assert_eq!(pdf.split("endobj").filter(|object| has_name(object, "S", "Figure")).count(), 1);
        assert_eq!(parent_tree_refs(&pdf,0),vec![reference(figure)]);
        assert!(pdf.contains("http://iso.org/pdf2/ssn"));
    }

    #[test]
    fn ua2_nested_list_preserves_labels_bodies_and_mixed_source_order() {
        use skrifa::MetadataProvider;
        let bullet = skrifa::FontRef::from_index(FONT,0).unwrap().charmap().map('•').unwrap().to_u32();
        let scene = DocumentScene::new(Page { size: Size { width: 100., height: 100. }, operations: vec![
            text_operation("1",20), text_operation("A",36), text_operation("C",38),
            text_operation("•",bullet), text_operation("B",37)] });
        let semantics = DocumentSemantics { title: "Authored nested list".into(), language: "en-US".into(), artifacts: vec![],
            nodes: vec![
                node(0,None,SemanticRole::List { numbering: SemanticListNumbering::Decimal },vec![SemanticItem::Child(1)]),
                node(1,Some(0),SemanticRole::ListItem,vec![SemanticItem::Child(2),SemanticItem::Child(3)]),
                node(2,Some(1),SemanticRole::ListLabel,vec![content(0,0)]),
                node(3,Some(1),SemanticRole::ListBody,vec![content(0,1),SemanticItem::Child(4),content(0,2)]),
                node(4,Some(3),SemanticRole::List { numbering: SemanticListNumbering::Unordered },vec![SemanticItem::Child(5)]),
                node(5,Some(4),SemanticRole::ListItem,vec![SemanticItem::Child(6),SemanticItem::Child(7)]),
                node(6,Some(5),SemanticRole::ListLabel,vec![content(0,3)]),
                node(7,Some(5),SemanticRole::ListBody,vec![content(0,4)]),
            ] };
        let bytes = render_document_pdf_ua2_with_semantics(&scene, font, |_| None, &semantics).unwrap();
        output_extended_fixture("nested-list.pdf", &bytes);
        let pdf = String::from_utf8_lossy(&bytes);
        let lists = pdf.split("endobj").filter(|object| has_name(object,"S","L")).collect::<Vec<_>>();
        assert_eq!(lists.len(),2);
        let nested = lists.iter().find(|object| has_name(object,"ListNumbering","Disc")).unwrap();
        assert!(lists.iter().any(|object| has_name(object,"ListNumbering","Decimal")));
        let body = pdf.split("endobj").find(|object| has_name(object,"S","LBody")
            && compact(value_after_key(object,"K").unwrap()).starts_with(&format!("[1{}2]",compact(&reference(nested))))).unwrap();
        let bodies = pdf.split("endobj").filter(|object| has_name(object,"S","LBody")).collect::<Vec<_>>();
        let inner_body = bodies.iter().find(|object| reference(object)!=reference(body)).unwrap();
        let labels = pdf.split("endobj").filter(|object| has_name(object,"S","Lbl")).collect::<Vec<_>>();
        let outer_label = labels.iter().find(|object| value_after_key(object,"K").unwrap().starts_with("[0]")).unwrap();
        let inner_label = labels.iter().find(|object| value_after_key(object,"K").unwrap().starts_with("[3]")).unwrap();
        assert_eq!(parent_tree_refs(&pdf,0),vec![reference(outer_label),reference(body),reference(body),
            reference(inner_label),reference(inner_body)]);
    }

    #[test]
    fn ua2_table_preserves_typed_headers_spans_and_cross_page_cell_ownership() {
        let first = Page { size: Size { width: 100., height: 100. }, operations: vec![
            text_operation("A",36),text_operation("B",37),text_operation("C",38)] };
        let mut scene = DocumentScene::new(first);
        scene.pages.push(Page { size: Size { width: 100., height: 100. }, operations: vec![
            text_operation("A",36),text_operation("D",39)] });
        let semantics = DocumentSemantics { title: "Authored paginated table".into(), language: "en-US".into(),
            nodes: vec![
                node(0,None,SemanticRole::Table,vec![SemanticItem::Child(1),SemanticItem::Child(3),SemanticItem::Child(6)]),
                node(1,Some(0),SemanticRole::TableRow { group: 0 },vec![SemanticItem::Child(2)]),
                node(2,Some(1),SemanticRole::TableHeader { scope: SemanticTableScope::Column,headers:vec![],row_span:1,col_span:2 },vec![content(0,0)]),
                node(3,Some(0),SemanticRole::TableRow { group: 0 },vec![SemanticItem::Child(4),SemanticItem::Child(5)]),
                node(4,Some(3),SemanticRole::TableHeader { scope: SemanticTableScope::Row,headers:vec![2],row_span:2,col_span:1 },vec![content(0,1)]),
                node(5,Some(3),SemanticRole::TableData { headers:vec![2,4],row_span:1,col_span:1 },vec![content(0,2)]),
                node(6,Some(0),SemanticRole::TableRow { group: 0 },vec![SemanticItem::Child(7)]),
                node(7,Some(6),SemanticRole::TableData { headers:vec![2,4],row_span:1,col_span:1 },vec![content(1,1)]),
            ], artifacts:vec![SemanticArtifact { reference: SemanticContentRef {page_index:1,operation_index:0},
                kind:SemanticArtifactKind::RepeatedTableHeader {
                    original:SemanticContentRef { page_index:0,operation_index:0 }, header:2 } }] };
        let bytes = render_document_pdf_ua2_with_semantics(&scene, font, |_| None, &semantics).unwrap();
        output_extended_fixture("table-spans-pages.pdf", &bytes);
        let pdf = String::from_utf8_lossy(&bytes);
        let headers = pdf.split("endobj").filter(|object| has_name(object,"S","TH")).collect::<Vec<_>>();
        assert_eq!(headers.len(),2,"the repeated header paint has no duplicate TH");
        let column = headers.iter().find(|object| has_name(object,"Scope","Column")).unwrap();
        let row = headers.iter().find(|object| has_name(object,"Scope","Row")).unwrap();
        let id = |value| format!("({})",String::from_utf8(semantic_header_id(value).as_bytes().to_vec()).unwrap());
        assert!(value_after_key(column,"ID").unwrap().starts_with(&id(2)));
        assert!(value_after_key(row,"ID").unwrap().starts_with(&id(4)));
        assert!(value_after_key(column,"ColSpan").unwrap().starts_with('2'));
        assert!(value_after_key(row,"RowSpan").unwrap().starts_with('2'));
        assert!(compact(value_after_key(row,"Headers").unwrap()).starts_with(&format!("[{}]",id(2))));
        let data = pdf.split("endobj").filter(|object| has_name(object,"S","TD")).collect::<Vec<_>>();
        assert_eq!(data.len(),2);
        for cell in &data { assert!(compact(value_after_key(cell,"Headers").unwrap()).starts_with(&format!("[{}{}]",id(2),id(4)))); }
        let first = data.iter().find(|object| value_after_key(object,"K").unwrap().starts_with("[2]")).unwrap();
        let second = data.iter().find(|object| value_after_key(object,"K").unwrap().starts_with("[0]")).unwrap();
        assert_ne!(value_after_key(first,"Pg").unwrap().split_whitespace().next(),
            value_after_key(second,"Pg").unwrap().split_whitespace().next());
        assert_eq!(parent_tree_refs(&pdf,0),vec![reference(column),reference(row),reference(first)]);
        assert_eq!(parent_tree_refs(&pdf,1),vec![reference(second)]);
    }

    #[test]
    fn ua2_long_statement_keeps_three_logical_headers_and_merged_footer_associations() {
        // This supplies actual ASCII glyph IDs and advances from the pinned
        // fixture font. DOM capture and pagination are exercised separately.
        let face=ttf_parser::Face::parse(FONT,0).unwrap();
        let (scene,semantics)=crate::semantics::long_statement_table_fixture(|value,x,y| {
            let mut cursor=x;
            let glyphs=value.char_indices().map(|(start,character)| {
                let glyph=face.glyph_index(character).unwrap();
                let advance=f64::from(face.glyph_hor_advance(glyph).unwrap())*11.0/f64::from(face.units_per_em());
                let item=Glyph { id:u32::from(glyph.0),x:cursor,y,advance,
                    text_range:Some(Utf8Range { start:start as u32,end:(start+character.len_utf8()) as u32 }) };
                cursor+=advance; item
            }).collect();
            Operation::Text { text:value.into(),font:"fixture-font".into(),font_size:11.0,
                color:Color::default(),glyphs,meta:OperationMeta::default() }
        });
        let bytes=render_document_pdf_ua2_with_semantics(&scene,font,|_|None,&semantics).unwrap();
        output_extended_fixture("long-statement-structure.pdf",&bytes);
        let pdf=String::from_utf8_lossy(&bytes);
        let objects=pdf.split("endobj").collect::<Vec<_>>();
        assert_eq!(objects.iter().filter(|object| has_name(object,"S","Table")).count(),1);
        assert_eq!(objects.iter().filter(|object| has_name(object,"S","TR")).count(),98);
        let headers=objects.iter().filter(|object| has_name(object,"S","TH")).collect::<Vec<_>>();
        assert_eq!(headers.len(),3,"paint repeats do not duplicate logical TH nodes");
        assert!(headers.iter().all(|object| has_name(object,"Scope","Column")));
        let data=objects.iter().filter(|object| has_name(object,"S","TD")).collect::<Vec<_>>();
        assert_eq!(data.len(),290);
        // TagId::from prefixes user IDs with U; assert its serialized bytes,
        // as in the existing cross-page table test, rather than an unencoded ID.
        let id=|value| format!("({})",String::from_utf8(semantic_header_id(value).as_bytes().to_vec()).unwrap());
        for value in [2,3,4] {
            assert!(headers.iter().any(|object| value_after_key(object,"ID").is_some_and(|value_bytes| value_bytes.starts_with(&id(value)))));
        }
        let expected_footer=format!("[{}{}]",id(2),id(3));
        let merged=data.iter().filter(|object| value_after_key(object,"ColSpan").is_some_and(|value| value.starts_with('2'))).collect::<Vec<_>>();
        assert_eq!(merged.len(),1);
        assert!(compact(value_after_key(merged[0],"Headers").unwrap()).starts_with(&expected_footer));
        for (page,expected) in [75,72,72,74].into_iter().enumerate() {
            assert_eq!(parent_tree_refs(&pdf,page).len(),expected,"repeated header artifacts own no MCIDs");
        }
        let ordinary=render_document_pdf(&scene,font,|_|None).unwrap();
        assert!(ordinary.starts_with(b"%PDF-1.7"));
        assert!(!String::from_utf8_lossy(&ordinary).contains("/StructTreeRoot"));
        let mut invalid=semantics.clone();
        let footer=invalid.nodes.len()-2;
        if let SemanticRole::TableData { headers,.. }=&mut invalid.nodes[footer].role { headers.pop(); }
        assert!(matches!(render_document_pdf_ua2_with_semantics(&scene,font,|_|None,&invalid),
            Err(PdfError::InvalidSemantics(_))),"export rejects incomplete merged-footer header associations");
    }
}

/// Coalesce per-character shaping ranges into PDF extraction units. Positioned marks inside an
/// extended grapheme must share one `ActualText` span or PDF readers can infer word boundaries from
/// their positioning adjustments.
fn pdf_text_ranges(
    text: &str,
    glyphs: &[crate::Glyph],
    operation: usize,
) -> Result<Vec<std::ops::Range<usize>>, PdfError> {
    let graphemes = text
        .grapheme_indices(true)
        .map(|(start, grapheme)| start..start + grapheme.len())
        .collect::<Vec<_>>();
    let expanded = glyphs
        .iter()
        .enumerate()
        .map(|(glyph, value)| {
            let range = value
                .text_range
                .ok_or(PdfError::MissingTextMapping { operation, glyph })?;
            let range = usize::try_from(range.start)
                .map_err(|_| PdfError::InvalidTextMapping { operation, glyph })?
                ..usize::try_from(range.end)
                    .map_err(|_| PdfError::InvalidTextMapping { operation, glyph })?;
            let start = graphemes
                .iter()
                .find(|item| item.end > range.start)
                .ok_or(PdfError::InvalidTextMapping { operation, glyph })?
                .start;
            let end = graphemes
                .iter()
                .rev()
                .find(|item| item.start < range.end)
                .ok_or(PdfError::InvalidTextMapping { operation, glyph })?
                .end;
            Ok(start..end)
        })
        .collect::<Result<Vec<_>, PdfError>>()?;
    // Poppler ignores ReversedChars, so a visual-order RTL run needs one logical ActualText span.
    if let (Some(first), Some(last)) = (expanded.first(), expanded.last())
        && expanded.len() > 1
        && expanded
            .windows(2)
            .all(|ranges| ranges[0].start >= ranges[1].start)
        && first.start > last.start
    {
        return Ok(vec![0..text.len(); expanded.len()]);
    }

    let mut sorted = expanded.clone();
    sorted.sort_by_key(|range| range.start);
    let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
    for range in sorted {
        if let Some(group) = groups.last_mut()
            && range.start < group.end
        {
            group.end = group.end.max(range.end);
        } else {
            groups.push(range);
        }
    }
    expanded
        .into_iter()
        .enumerate()
        .map(|(glyph, range)| {
            groups
                .iter()
                .find(|group| group.start <= range.start && group.end >= range.end)
                .cloned()
                .ok_or(PdfError::InvalidTextMapping { operation, glyph })
        })
        .collect()
}

fn validate_text_mappings(scene: &DocumentScene) -> Result<(), PdfError> {
    for page in &scene.pages {
        for (operation_index, operation) in page.operations.iter().enumerate() {
            let Operation::Text { text, glyphs, .. } = operation else {
                continue;
            };
            for (glyph_index, glyph) in glyphs.iter().enumerate() {
                let Some(range) = glyph.text_range else {
                    return Err(PdfError::MissingTextMapping {
                        operation: operation_index,
                        glyph: glyph_index,
                    });
                };
                let (Ok(start), Ok(end)) =
                    (usize::try_from(range.start), usize::try_from(range.end))
                else {
                    return Err(PdfError::InvalidTextMapping {
                        operation: operation_index,
                        glyph: glyph_index,
                    });
                };
                if start >= end
                    || end > text.len()
                    || !text.is_char_boundary(start)
                    || !text.is_char_boundary(end)
                {
                    return Err(PdfError::InvalidTextMapping {
                        operation: operation_index,
                        glyph: glyph_index,
                    });
                }
            }
        }
    }
    Ok(())
}

/// Additional fail-closed requirements for the explicit PDF/UA-2 route only.
fn validate_ua2_text_resources<'font>(
    scene: &DocumentScene,
    resolve_font: &mut impl FnMut(&str) -> Option<PdfFontResource<'font>>,
) -> Result<HashMap<String, (Font, bool)>, PdfError> {
    use skrifa::{FontRef, MetadataProvider};
    use skrifa::raw::{TableProvider, types::NameId};

    let mut fonts = HashMap::new();
    let mut glyph_counts = HashMap::new();
    for page in &scene.pages {
        for (operation_index, operation) in page.operations.iter().enumerate() {
            let Operation::Text { text, font, glyphs, .. } = operation else { continue; };
            if text.chars().any(|c| matches!(c, '\0' | '\u{FEFF}' | '\u{FFFE}')) {
                return Err(PdfError::InvalidUa2Text(format!("operation {operation_index} contains a prohibited Unicode mapping")));
            }
            if glyphs.iter().any(|glyph| glyph.id == 0) {
                return Err(PdfError::InvalidUa2Text(format!("operation {operation_index} renders .notdef")));
            }
            if !fonts.contains_key(font) {
                let resource = resolve_font(font).ok_or_else(|| PdfError::MissingFont(font.clone()))?;
                let loaded = load_font(font, resource)?;
                let font_ref = FontRef::from_index(resource.bytes, resource.face_index)
                    .map_err(|_| PdfError::InvalidFont(font.clone()))?;
                let last_resort = font_ref.head().ok().is_some_and(|head| head.flags().bits() & 0x4000 != 0)
                    || font_ref.name().ok().is_some_and(|names| {
                    names.name_record().iter().any(|record| record.name_id.get() == NameId::POSTSCRIPT_NAME
                        && record.string(names.string_data()).is_ok_and(|name| name.to_string() == "LastResort"))
                });
                if last_resort {
                    return Err(PdfError::InvalidUa2Text(format!("font {font} is LastResort")));
                }
                glyph_counts.insert(font.clone(), font_ref.glyph_names().num_glyphs());
                fonts.insert(font.clone(), (loaded, resource.synthetic_bold));
            }
            for (glyph_index, glyph) in glyphs.iter().enumerate() {
                if glyph.id >= glyph_counts[font] {
                    return Err(PdfError::InvalidGlyph { operation: operation_index, glyph: glyph_index });
                }
            }
        }
    }
    Ok(fonts)
}

fn load_font(resource_id: &str, resource: PdfFontResource<'_>) -> Result<Font, PdfError> {
    ensure_resource_size(resource_id, resource.bytes)?;
    if resource
        .variations
        .iter()
        .any(|variation| !variation.value.is_finite())
    {
        return Err(PdfError::InvalidFontVariation(resource_id.into()));
    }
    if let Some(restriction) = embedding_restriction(resource.bytes, resource.face_index)
        .map_err(|()| PdfError::InvalidFont(resource_id.into()))?
    {
        return Err(PdfError::RestrictedFontEmbedding {
            resource: resource_id.into(),
            restriction,
        });
    }

    let variations = resource
        .variations
        .iter()
        .map(|variation| (Tag::new(&variation.tag.to_be_bytes()), variation.value))
        .collect::<Vec<_>>();
    Font::new_variable(
        Data::from(resource.bytes.to_vec()),
        resource.face_index,
        &variations,
    )
    .ok_or_else(|| PdfError::InvalidFont(resource_id.into()))
}

fn load_image(
    resource_id: &str,
    bytes: &[u8],
    image_budget: &mut ImageBudget,
) -> Result<(Image, image::metadata::Orientation), PdfError> {
    check_encoded_bytes(bytes.len()).map_err(|error| image_limit_error(resource_id, error))?;
    let png = bytes.starts_with(b"\x89PNG\r\n\x1a\n");
    let jpeg = bytes.starts_with(b"\xff\xd8\xff");
    let gif = bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a");
    let webp = bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    let decompressed_bytes_per_pixel = if png {
        // Krilla expands supported PNGs to at most RGBA at their declared bit depth.
        if bytes.get(24) == Some(&16) { 8 } else { 4 }
    } else if gif || webp {
        4
    } else if jpeg {
        // Krilla retains JPEG data and only reads its headers in this path.
        0
    } else {
        return Err(PdfError::InvalidImage {
            resource: resource_id.into(),
            message: "unsupported image format".into(),
        });
    };
    let dimensions = imagesize::blob_size(bytes).map_err(|error| PdfError::InvalidImage {
        resource: resource_id.into(),
        message: error.to_string(),
    })?;
    let charge = image_budget
        .check(
            u64::try_from(dimensions.width).unwrap_or(u64::MAX),
            u64::try_from(dimensions.height).unwrap_or(u64::MAX),
            decompressed_bytes_per_pixel,
        )
        .map_err(|error| image_limit_error(resource_id, error))?;

    let orientation = if jpeg {
        jpeg_orientation(bytes).map_err(|message| PdfError::InvalidImage {
            resource: resource_id.into(),
            message,
        })?
    } else {
        image::metadata::Orientation::NoTransforms
    };
    let data = Data::from(bytes.to_vec());
    let result = if png {
        Image::from_png(data, false)
    } else if jpeg {
        Image::from_jpeg(data, false)
    } else if gif {
        Image::from_gif(data, false)
    } else if webp {
        Image::from_webp(data, false)
    } else {
        return Err(PdfError::InvalidImage {
            resource: resource_id.into(),
            message: "unsupported image format".into(),
        });
    };
    let image = result.map_err(|message| PdfError::InvalidImage {
        resource: resource_id.into(),
        message,
    })?;
    image_budget.commit(charge);
    Ok((image, orientation))
}

fn image_limit_error(resource: &str, error: ImageLimitExceeded) -> PdfError {
    PdfError::ImageLimitExceeded {
        resource: resource.into(),
        limit: error.limit,
        configured: error.configured,
        observed: error.observed,
    }
}

fn ensure_resource_size(resource_id: &str, bytes: &[u8]) -> Result<(), PdfError> {
    if bytes.len() > MAX_RESOURCE_BYTES {
        Err(PdfError::ResourceTooLarge {
            resource: resource_id.into(),
            bytes: bytes.len(),
        })
    } else {
        Ok(())
    }
}

fn pdf_path(data: &str, operation: usize) -> Result<krilla::geom::Path, PdfError> {
    let source = BezPath::from_svg(data).map_err(|error| PdfError::InvalidPath {
        operation,
        message: error.to_string(),
    })?;
    let mut target = PathBuilder::new();
    for element in source.elements() {
        match element {
            PathEl::MoveTo(point) => target.move_to(
                pdf_length(point.x, "path.x")?,
                pdf_length(point.y, "path.y")?,
            ),
            PathEl::LineTo(point) => target.line_to(
                pdf_length(point.x, "path.x")?,
                pdf_length(point.y, "path.y")?,
            ),
            PathEl::QuadTo(control, point) => target.quad_to(
                pdf_length(control.x, "path.control_x")?,
                pdf_length(control.y, "path.control_y")?,
                pdf_length(point.x, "path.x")?,
                pdf_length(point.y, "path.y")?,
            ),
            PathEl::CurveTo(first, second, point) => target.cubic_to(
                pdf_length(first.x, "path.control_x")?,
                pdf_length(first.y, "path.control_y")?,
                pdf_length(second.x, "path.control_x")?,
                pdf_length(second.y, "path.control_y")?,
                pdf_length(point.x, "path.x")?,
                pdf_length(point.y, "path.y")?,
            ),
            PathEl::ClosePath => target.close(),
        }
    }
    target.finish().ok_or_else(|| PdfError::InvalidPath {
        operation,
        message: "path is empty".into(),
    })
}

fn pdf_fill(color: &Color, rule: FillRule) -> Result<Fill, PdfError> {
    Ok(Fill {
        paint: pdf_color(color).into(),
        opacity: pdf_opacity(color.a)?,
        rule: match rule {
            FillRule::NonZero => PdfFillRule::NonZero,
            FillRule::EvenOdd => PdfFillRule::EvenOdd,
        },
    })
}

fn pdf_color(color: &Color) -> rgb::Color {
    let channel = |value: f64| (value * 255.0).round() as u8;
    rgb::Color::new(channel(color.r), channel(color.g), channel(color.b))
}

fn pdf_opacity(value: f64) -> Result<NormalizedF32, PdfError> {
    NormalizedF32::new(value as f32).ok_or(PdfError::ValueOutOfRange {
        field: "color.alpha",
        value,
    })
}

fn safe_link_target(target: &str, operation: usize) -> Result<String, PdfError> {
    if target.len() > MAX_LINK_BYTES || target.chars().any(char::is_control) {
        return Err(PdfError::UnsafeLink {
            operation,
            target: target.into(),
        });
    }
    let url = Url::parse(target).map_err(|_| PdfError::UnsafeLink {
        operation,
        target: target.into(),
    })?;
    if !matches!(url.scheme(), "http" | "https" | "mailto") {
        return Err(PdfError::UnsafeLink {
            operation,
            target: target.into(),
        });
    }
    Ok(url.to_string())
}

fn pdf_number(value: f64, field: &'static str) -> Result<f32, PdfError> {
    if value.is_finite() && value >= f64::from(f32::MIN) && value <= f64::from(f32::MAX) {
        Ok(value as f32)
    } else {
        Err(PdfError::ValueOutOfRange { field, value })
    }
}

fn pdf_length(value: f64, field: &'static str) -> Result<f32, PdfError> {
    pdf_number(value * CSS_PX_TO_PDF_PT, field)
}

fn embedding_restriction(
    bytes: &[u8],
    face_index: u32,
) -> Result<Option<FontEmbeddingRestriction>, ()> {
    let face_offset = if bytes.starts_with(b"ttcf") {
        let count = read_u32(bytes, 8).ok_or(())?;
        if face_index >= count {
            return Err(());
        }
        usize::try_from(
            read_u32(
                bytes,
                12usize
                    .checked_add(
                        usize::try_from(face_index)
                            .map_err(|_| ())?
                            .checked_mul(4)
                            .ok_or(())?,
                    )
                    .ok_or(())?,
            )
            .ok_or(())?,
        )
        .map_err(|_| ())?
    } else if face_index == 0 {
        0
    } else {
        return Err(());
    };
    let table_count =
        usize::from(read_u16(bytes, face_offset.checked_add(4).ok_or(())?).ok_or(())?);
    let table_start = face_offset.checked_add(12).ok_or(())?;
    for index in 0..table_count {
        let record = table_start
            .checked_add(index.checked_mul(16).ok_or(())?)
            .ok_or(())?;
        if bytes.get(record..record.checked_add(4).ok_or(())?) == Some(b"OS/2") {
            let offset =
                usize::try_from(read_u32(bytes, record.checked_add(8).ok_or(())?).ok_or(())?)
                    .map_err(|_| ())?;
            let fs_type = read_u16(bytes, offset.checked_add(8).ok_or(())?).ok_or(())?;
            return Ok(if fs_type & 0x0002 != 0 {
                Some(FontEmbeddingRestriction::RestrictedLicense)
            } else if fs_type & 0x0100 != 0 {
                Some(FontEmbeddingRestriction::NoSubsetting)
            } else if fs_type & 0x0200 != 0 {
                Some(FontEmbeddingRestriction::BitmapOnly)
            } else {
                None
            });
        }
    }
    Ok(None)
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tiny_png_grid_pdf_tests {
    use super::*;
    use crate::{OperationMeta, Page, Rect, Size};

    fn multicolor_png() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0])
                .unwrap();
            writer.finish().unwrap();
        }
        bytes
    }

    fn image_scene(origins: impl IntoIterator<Item = f64>) -> DocumentScene {
        DocumentScene::new(Page {
            size: Size {
                width: 100.0,
                height: 100.0,
            },
            operations: origins
                .into_iter()
                .map(|x| Operation::Image {
                    bounds: Rect {
                        x,
                        y: 8.0,
                        width: 6.0,
                        height: 10.0,
                    },
                    resource: "grid".into(),
                    meta: OperationMeta::default(),
                })
                .collect(),
        })
    }

    fn image_object_count(pdf: &[u8]) -> usize {
        [b"/Subtype/Image".as_slice(), b"/Subtype /Image".as_slice()]
            .iter()
            .map(|marker| {
                pdf.windows(marker.len())
                    .filter(|window| window == marker)
                    .count()
            })
            .sum()
    }

    #[test]
    fn tiny_png_grid_pdf_encoding_preserves_scene_and_cached_fallback() {
        let bytes = multicolor_png();
        let scene = image_scene([4.0, 24.0]);
        let original = scene.clone();
        let mut resolutions = 0;
        let grid_pdf = render_document_pdf(
            &scene,
            |_| None,
            |_| {
                resolutions += 1;
                Some(bytes.as_slice())
            },
        )
        .unwrap();
        assert_eq!(scene, original);
        assert_eq!(resolutions, 1);
        assert_eq!(
            image_object_count(&grid_pdf),
            0,
            "eligible grids use exact color cells"
        );

        // The same cached resource needs its ordinary image representation at a
        // fractional placement; cache eligibility must not force every placement.
        let mixed = image_scene([4.0, 24.25, 44.0]);
        let original = mixed.clone();
        let mut resolutions = 0;
        let mixed_pdf = render_document_pdf(
            &mixed,
            |_| None,
            |_| {
                resolutions += 1;
                Some(bytes.as_slice())
            },
        )
        .unwrap();
        assert_eq!(mixed, original);
        assert_eq!(resolutions, 1);
        assert_eq!(
            image_object_count(&mixed_pdf),
            1,
            "fractional fallback retains cached image"
        );
    }

    #[test]
    fn tiny_png_grid_pdf_document_cap_counts_repeated_placements() {
        let bytes = multicolor_png();
        let scene = image_scene(std::iter::repeat_n(4.0, PDF_GRID_CELL_BUDGET / 4 + 1));
        let mut resolutions = 0;
        let pdf = render_document_pdf(
            &scene,
            |_| None,
            |_| {
                resolutions += 1;
                Some(bytes.as_slice())
            },
        )
        .unwrap();
        assert_eq!(resolutions, 1);
        assert_eq!(
            image_object_count(&pdf),
            1,
            "exhaustion uses the ordinary cached image"
        );
    }

    #[test]
    fn tiny_png_grid_cache_work_and_storage_exhaustion_are_fallbacks() {
        let bytes = multicolor_png();
        let mut inspected = PDF_GRID_INSPECTION_BYTES - bytes.len() + 1;
        let mut cached = 0;
        let before = inspected;
        assert!(cache_tiny_png_grid(&bytes, &mut inspected, &mut cached).is_none());
        assert_eq!((inspected, cached), (before, 0));

        inspected = 0;
        cached = PDF_GRID_CELL_BUDGET - 3;
        assert!(cache_tiny_png_grid(&bytes, &mut inspected, &mut cached).is_none());
        assert_eq!((inspected, cached), (bytes.len(), PDF_GRID_CELL_BUDGET - 3));

        inspected = 0;
        cached = 0;
        assert!(cache_tiny_png_grid(&bytes, &mut inspected, &mut cached).is_some());
        assert_eq!((inspected, cached), (bytes.len(), 4));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TinyRgbGrid {
    width: u32,
    height: u32,
    colors: Vec<[u8; 3]>,
}

fn tiny_png_grid(bytes: &[u8]) -> Option<TinyRgbGrid> {
    if bytes.len() > 4096 || bytes.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut cursor = 8usize;
    let mut state = 0u8; // 0: IHDR required,1: first IDAT required,2: IDATs,3: ended.
    let mut dimensions = None;
    while cursor < bytes.len() {
        let header = bytes.get(cursor..cursor.checked_add(8)?)?;
        let length = usize::try_from(u32::from_be_bytes(header[..4].try_into().ok()?)).ok()?;
        let end = cursor.checked_add(12)?.checked_add(length)?;
        let chunk = bytes.get(cursor..end)?;
        match &header[4..8] {
            b"IHDR" if state == 0 && cursor == 8 && length == 13 => {
                let data = &chunk[8..21];
                let width = u32::from_be_bytes(data[..4].try_into().ok()?);
                let height = u32::from_be_bytes(data[4..8].try_into().ok()?);
                let cells = width.checked_mul(height)?;
                if !(2..=16).contains(&cells)
                    || width == 0
                    || height == 0
                    || data[8] != 8
                    || !matches!(data[9], 2 | 6)
                    || data[10] != 0
                    || data[11] != 0
                    || data[12] != 0
                {
                    return None;
                }
                dimensions = Some((width, height, data[9]));
                state = 1;
            },
            b"IDAT" if state == 1 || state == 2 => state = 2,
            b"IEND" if state == 2 && length == 0 && end == bytes.len() => state = 3,
            _ => return None, // No metadata, palettes, transparency chunks or APNG.
        }
        cursor = end;
    }
    if state != 3 {
        return None;
    }
    let (width, height, color_code) = dimensions?;
    let channels = if color_code == 2 { 3usize } else { 4usize };
    let cells = usize::try_from(width.checked_mul(height)?).ok()?;
    let output_bytes = cells.checked_mul(channels)?;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 128 * 1024 });
    decoder.set_transformations(png::Transformations::IDENTITY);
    decoder.ignore_checksums(false);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let wanted_color = if color_code == 2 {
        png::ColorType::Rgb
    } else {
        png::ColorType::Rgba
    };
    if info.width != width
        || info.height != height
        || info.interlaced
        || info.bit_depth != png::BitDepth::Eight
        || info.color_type != wanted_color
        || info.animation_control.is_some()
        || info.frame_control.is_some()
        || reader.output_buffer_size()? != output_bytes
    {
        return None;
    }
    let mut pixels = [0u8; 64];
    let frame = reader.next_frame(pixels.get_mut(..output_bytes)?).ok()?;
    if frame.width != width
        || frame.height != height
        || frame.bit_depth != png::BitDepth::Eight
        || frame.color_type != wanted_color
        || frame.line_size != usize::try_from(width).ok()?.checked_mul(channels)?
        || frame.buffer_size() != output_bytes
    {
        return None;
    }
    // next_frame validates image data; finish also consumes/validates IEND CRC.
    reader.finish().ok()?;
    let mut colors = Vec::with_capacity(cells);
    for pixel in pixels[..output_bytes].chunks_exact(channels) {
        if channels == 4 && pixel[3] != 255 {
            return None;
        }
        colors.push([pixel[0], pixel[1], pixel[2]]);
    }
    if colors.iter().all(|color| *color == colors[0]) {
        return None;
    }
    Some(TinyRgbGrid {
        width,
        height,
        colors,
    })
}

// Error-free sum/product fences also reject loss hidden by a later f32 cast.
fn grid_exact_sum(a: f64, b: f64) -> Option<f64> {
    let sum = a + b;
    let recovered_b = sum - a;
    let error = (a - (sum - recovered_b)) + (b - recovered_b);
    (sum.is_finite() && error == 0.0).then_some(sum)
}

fn grid_exact_product(a: f64, b: f64) -> Option<f64> {
    let product = a * b;
    (product.is_finite() && a.mul_add(b, -product) == 0.0).then_some(product)
}

fn grid_pdf_number(css: f64) -> Option<f32> {
    let points = grid_exact_product(css, 0.75)?;
    let value = points as f32;
    (value.is_finite() && f64::from(value) == points).then_some(value)
}

fn grid_axis(origin: f64, step: f64, count: u32) -> Option<[f32; 17]> {
    if count == 0 || count > 16 {
        return None;
    }
    let mut edges = [0.0f32; 17];
    for index in 0..=count {
        let edge = grid_exact_sum(origin, grid_exact_product(step, f64::from(index))?)?;
        edges[usize::try_from(index).ok()?] = grid_pdf_number(edge)?;
    }
    Some(edges)
}

fn grid_rectangles(
    grid: &TinyRgbGrid,
    bounds: &crate::Rect,
    page: &crate::Size,
    remaining_cells: &mut usize,
) -> Option<Vec<([f32; 4], [u8; 3])>> {
    let cells = usize::try_from(grid.width.checked_mul(grid.height)?).ok()?;
    if !(2..=16).contains(&cells)
        || grid.width == 0
        || grid.height == 0
        || grid.colors.len() != cells
        || grid.colors.iter().all(|color| *color == grid.colors[0])
        || *remaining_cells > 4096
        || *remaining_cells < cells
        || ![
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            page.width,
            page.height,
        ]
        .into_iter()
        .all(f64::is_finite)
        || bounds.x < 0.0
        || bounds.y < 0.0
        || bounds.x.fract() != 0.0
        || bounds.y.fract() != 0.0
        || bounds.width <= 0.0
        || bounds.height <= 0.0
        || page.width <= 0.0
        || page.height <= 0.0
    {
        return None;
    }
    let cell_width = bounds.width / f64::from(grid.width);
    let cell_height = bounds.height / f64::from(grid.height);
    if !cell_width.is_finite()
        || !cell_height.is_finite()
        || cell_width <= 0.0
        || cell_height <= 0.0
        || cell_width.fract() != 0.0
        || cell_height.fract() != 0.0
        || grid_exact_product(cell_width, f64::from(grid.width))? != bounds.width
        || grid_exact_product(cell_height, f64::from(grid.height))? != bounds.height
        || grid_exact_sum(bounds.x, bounds.width)? > page.width
        || grid_exact_sum(bounds.y, bounds.height)? > page.height
    {
        return None;
    }
    let xs = grid_axis(bounds.x, cell_width, grid.width)?;
    let ys = grid_axis(bounds.y, cell_height, grid.height)?;
    let width = grid_pdf_number(cell_width)?;
    let height = grid_pdf_number(cell_height)?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let mut rectangles = Vec::with_capacity(cells);
    for row in 0..usize::try_from(grid.height).ok()? {
        for column in 0..usize::try_from(grid.width).ok()? {
            if grid_exact_sum(f64::from(xs[column]), f64::from(width))? != f64::from(xs[column + 1])
                || grid_exact_sum(f64::from(ys[row]), f64::from(height))? != f64::from(ys[row + 1])
            {
                return None;
            }
            let index = row
                .checked_mul(usize::try_from(grid.width).ok()?)?
                .checked_add(column)?;
            // Krilla surface coordinates use top-left x/y, matching the image path.
            rectangles.push(([xs[column], ys[row], width, height], grid.colors[index]));
        }
    }
    *remaining_cells -= cells; // Only a fully checked successful placement consumes.
    Some(rectangles)
}

#[cfg(test)]
mod integer_grid_candidate_tests {
    use super::*;

    fn png_bytes(
        width: u32,
        height: u32,
        color: png::ColorType,
        depth: png::BitDepth,
        pixels: &[u8],
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        bytes
    }

    fn rgb() -> Vec<u8> {
        png_bytes(
            2,
            1,
            png::ColorType::Rgb,
            png::BitDepth::Eight,
            &[255, 0, 0, 0, 0, 255],
        )
    }

    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut result = (data.len() as u32).to_be_bytes().to_vec();
        result.extend_from_slice(kind);
        result.extend_from_slice(data);
        let mut crc = u32::MAX;
        for byte in &result[4..] {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
            }
        }
        result.extend_from_slice(&(!crc).to_be_bytes());
        result
    }

    fn replace_ihdr(bytes: &[u8], mutate: impl FnOnce(&mut [u8])) -> Vec<u8> {
        let mut header = bytes[16..29].to_vec();
        mutate(&mut header);
        let mut result = bytes[..8].to_vec();
        result.extend(chunk(b"IHDR", &header));
        result.extend_from_slice(&bytes[33..]);
        result
    }

    #[test]
    fn tiny_grid_accepts_only_distinct_opaque_rgb_or_rgba() {
        let expected = TinyRgbGrid {
            width: 2,
            height: 1,
            colors: vec![[255, 0, 0], [0, 0, 255]],
        };
        assert_eq!(tiny_png_grid(&rgb()), Some(expected.clone()));
        let rgba = png_bytes(
            2,
            1,
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            &[255, 0, 0, 255, 0, 0, 255, 255],
        );
        assert_eq!(tiny_png_grid(&rgba), Some(expected));
        let translucent = png_bytes(
            2,
            1,
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            &[255, 0, 0, 255, 0, 0, 255, 254],
        );
        assert!(tiny_png_grid(&translucent).is_none());
        assert!(
            tiny_png_grid(&png_bytes(
                1,
                1,
                png::ColorType::Rgb,
                png::BitDepth::Eight,
                &[1, 2, 3]
            ))
            .is_none()
        );
        assert!(
            tiny_png_grid(&png_bytes(
                2,
                1,
                png::ColorType::Rgb,
                png::BitDepth::Eight,
                &[1, 2, 3, 1, 2, 3]
            ))
            .is_none()
        );
    }

    #[test]
    fn tiny_grid_rejects_other_depth_color_interlace_and_size() {
        assert!(
            tiny_png_grid(&png_bytes(
                2,
                1,
                png::ColorType::Grayscale,
                png::BitDepth::Eight,
                &[0, 255]
            ))
            .is_none()
        );
        assert!(
            tiny_png_grid(&png_bytes(
                2,
                1,
                png::ColorType::Rgb,
                png::BitDepth::Sixteen,
                &[0; 12]
            ))
            .is_none()
        );
        let base = rgb();
        assert!(tiny_png_grid(&replace_ihdr(&base, |header| header[12] = 1)).is_none());
        assert!(
            tiny_png_grid(&replace_ihdr(&base, |header| header[..4]
                .copy_from_slice(&17u32.to_be_bytes())))
            .is_none()
        );
        assert!(tiny_png_grid(&replace_ihdr(&base, |header| header[..4].fill(0))).is_none());
        let mut oversized = base.clone();
        oversized.resize(4097, 0);
        assert!(tiny_png_grid(&oversized).is_none());
    }

    #[test]
    fn tiny_grid_rejects_metadata_animation_and_bad_framing() {
        let base = rgb();
        for kind in [b"tEXt", b"gAMA", b"sRGB", b"acTL", b"tRNS", b"PLTE"] {
            let mut candidate = base[..33].to_vec();
            candidate.extend(chunk(kind, &[0]));
            candidate.extend_from_slice(&base[33..]);
            assert!(tiny_png_grid(&candidate).is_none());
        }
        let mut duplicate_header = base[..33].to_vec();
        duplicate_header.extend_from_slice(&base[8..]);
        assert!(tiny_png_grid(&duplicate_header).is_none());
        let mut trailing = base.clone();
        trailing.push(0);
        assert!(tiny_png_grid(&trailing).is_none());
        assert!(tiny_png_grid(&base[..base.len() - 1]).is_none());
        let mut nonzero_end = base[..base.len() - 12].to_vec();
        nonzero_end.extend(chunk(b"IEND", &[0]));
        assert!(tiny_png_grid(&nonzero_end).is_none());
    }

    #[test]
    fn tiny_grid_decoder_checks_crc_and_deflate_data() {
        let base = rgb();
        let mut bad_iend_crc = base.clone();
        *bad_iend_crc.last_mut().unwrap() ^= 1;
        assert!(tiny_png_grid(&bad_iend_crc).is_none());
        let mut bad_ihdr_crc = base.clone();
        bad_ihdr_crc[32] ^= 1;
        assert!(tiny_png_grid(&bad_ihdr_crc).is_none());
        let mut bad_data = base[..33].to_vec();
        bad_data.extend(chunk(b"IDAT", &[1, 2, 3]));
        bad_data.extend(chunk(b"IEND", &[]));
        assert!(tiny_png_grid(&bad_data).is_none());

        // Keep valid deflate pixels and PNG framing/CRC, damaging only Adler-32.
        // The PNG crate's default ignores Adler; optional grid eligibility must not.
        assert_eq!(&base[37..41], b"IDAT");
        let length = u32::from_be_bytes(base[33..37].try_into().unwrap()) as usize;
        let mut compressed = base[41..41 + length].to_vec();
        *compressed.last_mut().unwrap() ^= 1;
        let mut bad_adler = base[..33].to_vec();
        bad_adler.extend(chunk(b"IDAT", &compressed));
        bad_adler.extend_from_slice(&base[45 + length..]);
        assert!(tiny_png_grid(&bad_adler).is_none());
    }

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> crate::Rect {
        crate::Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn grid_geometry_is_row_major_exact_pdf_and_page_contained() {
        let grid = TinyRgbGrid {
            width: 2,
            height: 2,
            colors: vec![[1, 0, 0], [0, 2, 0], [0, 0, 3], [4, 4, 4]],
        };
        let page = crate::Size {
            width: 100.5,
            height: 100.5,
        };
        let mut remaining = 4096;
        let rectangles =
            grid_rectangles(&grid, &bounds(4.0, 8.0, 6.0, 4.0), &page, &mut remaining).unwrap();
        assert_eq!(
            rectangles,
            vec![
                ([3.0, 6.0, 2.25, 1.5], [1, 0, 0]),
                ([5.25, 6.0, 2.25, 1.5], [0, 2, 0]),
                ([3.0, 7.5, 2.25, 1.5], [0, 0, 3]),
                ([5.25, 7.5, 2.25, 1.5], [4, 4, 4])
            ]
        );
        assert_eq!(remaining, 4092);
        let mut edge_remaining = 4;
        assert!(
            grid_rectangles(
                &grid,
                &bounds(94.0, 96.0, 6.0, 4.0),
                &page,
                &mut edge_remaining
            )
            .is_some()
        );
    }

    #[test]
    fn rejected_grid_geometry_never_consumes_cells() {
        let grid = tiny_png_grid(&rgb()).unwrap();
        let page = crate::Size {
            width: 100.0,
            height: 100.0,
        };
        for rectangle in [
            bounds(0.25, 0.0, 4.0, 2.0),
            bounds(0.0, 0.5, 4.0, 2.0),
            bounds(0.0, 0.0, 3.0, 2.0),
            bounds(-1.0, 0.0, 4.0, 2.0),
            bounds(98.0, 0.0, 4.0, 2.0),
            bounds(0.0, 99.0, 4.0, 2.0),
            bounds(f64::NAN, 0.0, 4.0, 2.0),
            bounds(0.0, 0.0, f64::INFINITY, 2.0),
            bounds(0.0, 0.0, 0.0, 2.0),
        ] {
            let mut remaining = 4096;
            assert!(grid_rectangles(&grid, &rectangle, &page, &mut remaining).is_none());
            assert_eq!(remaining, 4096);
        }
        let huge_page = crate::Size {
            width: 20_000_000.0,
            height: 100.0,
        };
        let mut remaining = 4096;
        assert!(
            grid_rectangles(
                &grid,
                &bounds(16_777_217.0, 0.0, 4.0, 2.0),
                &huge_page,
                &mut remaining
            )
            .is_none()
        );
        assert_eq!(remaining, 4096);
        let bad_page = crate::Size {
            width: f64::NAN,
            height: 100.0,
        };
        assert!(
            grid_rectangles(
                &grid,
                &bounds(0.0, 0.0, 4.0, 2.0),
                &bad_page,
                &mut remaining
            )
            .is_none()
        );
        assert_eq!(remaining, 4096);
    }

    #[test]
    fn repeated_placements_obey_one_document_cell_budget() {
        let grid = tiny_png_grid(&rgb()).unwrap();
        let page = crate::Size {
            width: 10.0,
            height: 10.0,
        };
        let rectangle = bounds(0.0, 0.0, 4.0, 2.0);
        let mut remaining = 4096;
        for _ in 0..2048 {
            assert!(grid_rectangles(&grid, &rectangle, &page, &mut remaining).is_some());
        }
        assert_eq!(remaining, 0);
        assert!(grid_rectangles(&grid, &rectangle, &page, &mut remaining).is_none());
        assert_eq!(remaining, 0);
        let mut not_a_document_budget = 4097;
        assert!(grid_rectangles(&grid, &rectangle, &page, &mut not_a_document_budget).is_none());
        assert_eq!(not_a_document_budget, 4097);
    }
}
