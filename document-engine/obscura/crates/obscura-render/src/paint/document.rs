//! Document sink for the native display-list walk. No surface, glyph mask,
//! viewport culling, raster fallback or network access. Geometry is CSS px
//! until pagination adopts the commands into a page's fixed-point ledger.
use super::{
    CanvasBackground, DomTree, HashSet, NodeId, background_geometry, canvas_background_source,
    effective_border_styles, has_authored_transform, is_effective_float, paint_batches,
    shaped_items, solid_background, stacking_z_index,
};
use crate::{BorderStyle, DomLayout, Edges, LayoutStyle, Rect};

#[derive(Debug, Copy, Clone)]
pub enum DocumentPaint {
    /// CSS canvas transfers once per physical page, not per body fragment.
    Canvas { node: NodeId, rgba: [u8; 4] },
    Solid {
        node: NodeId,
        bounds: Rect,
        rgba: [u8; 4],
    },
    /// A non-default clip or fixed attachment changes the reference space.
    /// The cell bounds are retained for diagnostics, not exact scene encoding.
    UnqualifiedTrack {
        node: NodeId,
        bounds: Rect,
        rgba: [u8; 4],
    },
    /// The embedding document owner binds the selected manifest bytes by node.
    Image { node: NodeId, bounds: Rect },
    /// Already shaped. The output sink owns the exact retained font/glyph bytes.
    Glyphs { node: NodeId, item: usize },
}

/// Distinguish incomplete scene content from capture/placement failures.
/// No DOM text or arbitrary values cross the diagnostic boundary.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum DocumentPaintError {
    Capture(&'static str),
    BackgroundAttachment,
    Box,
    CollapsedTableBorders,
    TextEffects,
}
type PaintResult<T> = Result<T, DocumentPaintError>;

pub fn document_paint(tree: &DomTree, laid: &DomLayout) -> PaintResult<Vec<DocumentPaint>> {
    document_paint_with_page_counters(tree, laid, &[])
}

/// Only the pagination owner can opt in to updating an already-shaped,
/// text-only ::after page counter; an ordinary document cannot claim it.
pub fn document_paint_with_page_counters(
    tree: &DomTree,
    laid: &DomLayout,
    hosts: &[NodeId],
) -> PaintResult<Vec<DocumentPaint>> {
    if !laid.generated_boxes.is_empty() {
        return Err(DocumentPaintError::Capture("generated box"));
    }
    for (owner, words) in &laid.text_runs {
        if words.iter().any(|(_, text)| !text.trim().is_empty())
            && laid.word_ifc_items.get(owner).map(Vec::len) != Some(words.len())
        {
            return Err(DocumentPaintError::Capture("unretained word"));
        }
    }
    let canvas = canvas_background_source(tree, laid);
    let mut out = Vec::new();
    if let Some(source) = canvas {
        if let Some(rgba) = laid.styles[&source.source]
            .background_color
            .filter(|c| c[3] != 0)
        {
            opaque(rgba)?;
            out.push(DocumentPaint::Canvas {
                node: source.source,
                rgba,
            });
        }
    }
    walk(tree, laid, None, canvas, 0, hosts, &mut out)?;
    Ok(out)
}

fn opaque(rgba: [u8; 4]) -> PaintResult<()> {
    if rgba[3] != 255 {
        return Err(DocumentPaintError::Capture("non-opaque fill"));
    }
    Ok(())
}

fn omitted_effects(style: &LayoutStyle, deferred: u32) -> bool {
    style.unretained_paint & !deferred != 0
        || style.containing_block_triggers
            & (crate::CB_TRIGGER_FILTER
                | crate::CB_TRIGGER_BACKDROP_FILTER
                | crate::CB_TRIGGER_PERSPECTIVE)
            != 0
        || style.containment & crate::CONTAIN_PAINT != 0
}

fn text_counter(pseudo: &LayoutStyle) -> bool {
    use crate::{GeneratedContentItem::*, GeneratedCounterStyle};
    let Some(content) = pseudo.generated_content.as_ref() else {
        return false;
    };
    let mut numeric = false;
    for token in content {
        match token {
            Text(_) => {}
            Counter {
                name,
                style: GeneratedCounterStyle::Decimal,
            } if name == "page" || name == "pages" => numeric = true,
            _ => return false,
        }
    }
    numeric
        && !omitted_effects(pseudo, 0)
        && !super::style_has_canvas_background(pseudo)
        && pseudo.border == Edges::default()
        && pseudo.outline.used_width() == 0.
        && pseudo.box_shadow.is_none()
        && pseudo.mask_image.is_none()
        && pseudo.clip_path.is_none()
        && !pseudo.effectively_invisible
        && !has_authored_transform(pseudo)
        && pseudo.opacity.unwrap_or(1.) == 1.
        && pseudo.position.is_none()
}

// Follow the same atomic stacking bands and final IFC pass as pixmap paint.
// Reject unsupported compositing before returning *any* command to the caller.
fn walk(
    tree: &DomTree,
    laid: &DomLayout,
    root: Option<NodeId>,
    canvas: Option<CanvasBackground>,
    depth: usize,
    counter_hosts: &[NodeId],
    out: &mut Vec<DocumentPaint>,
) -> PaintResult<()> {
    if depth > 64 {
        return Err(DocumentPaintError::Capture("stacking depth"));
    }
    let (nodes, boxes) = paint_batches(tree, laid, root, None, root, None);
    let mut atomic = HashSet::new();
    for node in boxes {
        if tree.get_node(node).is_some_and(|n| n.is_text()) {
            // The painter draws individual fallback words in the first pass.
            for &item in laid.word_ifc_items.get(&node).into_iter().flatten() {
                out.push(DocumentPaint::Glyphs { node, item });
            }
            continue;
        }

        let Some(style) = laid.styles.get(&node) else {
            continue;
        };
        // Keep the cause even for zero-area owners: text or shadows may
        // still produce ink, and a missing operation must not mean success.
        if style.underline == Some(true)
            || style.line_through == Some(true)
            || style.overline == Some(true)
            || style.unretained_paint & crate::style::DOCUMENT_TEXT_SHADOW != 0
        {
            return Err(DocumentPaintError::TextEffects);
        }
        let track = laid.table_tracks.is_source(node);
        if !track && style.unretained_paint & crate::style::DOCUMENT_BG_ATTACHMENT != 0 {
            return Err(DocumentPaintError::BackgroundAttachment);
        }
        if style.unretained_paint
            & (crate::style::DOCUMENT_BG_IMAGE | crate::style::DOCUMENT_BOX_SHADOW)
            != 0
            || (style.background_clip == crate::BackgroundClip::PaddingBox
                && style.background_color.is_some_and(|rgba| rgba[3] != 0))
        {
            return Err(DocumentPaintError::Box);
        }
        // Only the attachment of a cell-owned track may defer its
        // diagnostic to the exact-position serializer. Never defer other effects.
        let deferred = if track {
            crate::style::DOCUMENT_BG_ATTACHMENT
        } else {
            0
        };
        if omitted_effects(style, deferred)
            || has_authored_transform(style)
            || style.opacity.is_some_and(|v| v < 1.)
        {
            return Err(DocumentPaintError::Capture("compositing"));
        }
        if root != Some(node)
            && (stacking_z_index(tree, laid, node).is_some()
                || is_effective_float(tree, laid, node))
        {
            atomic.insert(node);
            atomic.extend(crate::dom::rendered_descendants(tree, node));
            walk(
                tree,
                laid,
                Some(node),
                canvas,
                depth + 1,
                counter_hosts,
                out,
            )?;
            continue;
        }
        let Some(&r) = laid.rects.get(&node) else {
            continue;
        };
        if style.effectively_invisible {
            return Err(DocumentPaintError::Capture("hidden content"));
        }
        if style.position_sticky
            || style.clip_path.is_some()
            || style.overflow_clip_x
            || style.overflow_clip_y
            || style.overflow_hidden
            || style.mask_image.is_some()
            || laid.clip_rects.get(&node).is_some_and(Option::is_some)
        {
            return Err(DocumentPaintError::Capture("sticky, clip or mask"));
        }
        if style.background_gradient.is_some()
            || !style.background_gradient_layers.is_empty()
            || style.background_radial_gradient.is_some()
            || style.background_conic_gradient.is_some()
            || style.background_image.is_some()
            || style.background_clip_text
            || style.content_image.is_some()
            || style.box_shadow.is_some()
            || style.outline.used_width() > 0.
        {
            return Err(DocumentPaintError::Box);
        }
        if style.before_pseudo.is_some()
            || style
                .after_pseudo
                .as_deref()
                .is_some_and(|pseudo| !counter_hosts.contains(&node) || !text_counter(pseudo))
        {
            return Err(DocumentPaintError::Capture("pseudo-element"));
        }
        if tree
            .get_node(node)
            .as_ref()
            .and_then(|n| n.as_element())
            .is_some_and(|n| {
                matches!(
                    n.local.as_ref(),
                    "input" | "textarea" | "select" | "li" | "video" | "svg"
                )
            })
        {
            return Err(DocumentPaintError::Capture(
                "replaced element, control or marker",
            ));
        }
        let track_fill = paint_tracks(laid, node, r, out)?;
        let decorated = track_fill
            || style.background_color.is_some_and(|c| c[3] != 0)
            || style.border != Edges::default();
        if decorated && r.width > 0. && r.height > 0. {
            let inline = laid
                .inline_fragments
                .get(&node)
                .filter(|_| style.ignores_used_box_sizes());
            // Split borders require CSS box-decoration-break and edge slicing;
            // a plain solid background instead paints one exact box per line.
            if inline.is_some() && style.border != Edges::default() {
                return Err(DocumentPaintError::Box);
            }
            if !style
                .border_model
                .radii
                .resolve(r.width, r.height)
                .is_zero()
            {
                return Err(DocumentPaintError::Box);
            }
            if !track && !canvas.is_some_and(|c| node == c.root || node == c.source) {
                let fragments = inline
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(&r));
                for fragment in fragments {
                    if let Some((rgba, bounds)) =
                        solid_background(style, background_geometry(fragment, style))
                    {
                        if rgba[3] != 0 && bounds.width > 0. && bounds.height > 0. {
                            opaque(rgba)?;
                            out.push(DocumentPaint::Solid { node, bounds, rgba });
                        }
                    }
                }
            }
            if style.border != Edges::default()
                && !matches!(
                    style.print_edges.as_deref(),
                    Some(
                        crate::dom::print_borders::Borders::Cell
                            | crate::dom::print_borders::Borders::Draw(_)
                    )
                )
            {
                borders(out, node, r, style)?;
            }
        }
        if let Some(crate::dom::print_borders::Borders::Draw(strokes)) =
            style.print_edges.as_deref()
        {
            for &stroke in strokes {
                collapsed_edge(out, laid, stroke)?;
            }
        }
        let kind = tree.with_node(node, |n| n.as_element().and_then(|el| match el.local.as_ref() {
            "img" => Some(false),
            "canvas" => Some(true),
            _ => None,
        })).flatten();
        if let Some(is_canvas) = kind {
            if style.object_fit != crate::ObjectFit::Fill
                || !style
                    .border_model
                    .radii
                    .resolve(r.width, r.height)
                    .is_zero()
                || (!is_canvas && style.replaced_intrinsic.is_none())
            {
                return Err(DocumentPaintError::Capture(
                    "unavailable image, rounded image or unsupported object-fit",
                ));
            }
            // A replaced image occupies the content box, above its own
            // background and border, in ordinary native paint order.
            let x = r.x + style.border.left + style.padding.left;
            let y = r.y + style.border.top + style.padding.top;
            let width = r.x + r.width - style.border.right - style.padding.right - x;
            let height = r.y + r.height - style.border.bottom - style.padding.bottom - y;
            if width <= 0. || height <= 0. {
                return Err(DocumentPaintError::Capture("degenerate image"));
            }
            out.push(DocumentPaint::Image {
                node,
                bounds: Rect {
                    x,
                    y,
                    width,
                    height,
                },
            });
        }
        for &item in laid.word_ifc_items.get(&node).into_iter().flatten() {
            out.push(DocumentPaint::Glyphs { node, item });
        }
    }
    for node in nodes {
        if atomic.contains(&node) {
            continue;
        }
        if let Some((whole, runs)) = shaped_items(laid, node) {
            for item in whole.into_iter().chain(runs.into_iter().flatten()) {
                out.push(DocumentPaint::Glyphs { node, item });
            }
        }
    }
    Ok(())
}

// CSS table tracks paint below the cell itself. In the separate border model
// only cell boxes establish a background fragment; spacing stays transparent.
// Reuse final native placement so columns and row groups need no synthetic
// page fragments and repeated headers inherit the same cell layers.
fn paint_tracks(
    laid: &DomLayout,
    node: NodeId,
    bounds: Rect,
    out: &mut Vec<DocumentPaint>,
) -> PaintResult<bool> {
    if bounds.width <= 0. || bounds.height <= 0. {
        return Ok(false);
    }
    let mut painted = false;
    for owner in laid.table_tracks.layers(node) {
        let Some(style) = laid.styles.get(&owner) else {
            continue;
        };
        // Columns may lack a layout rectangle and never reach the box pass.
        // Validate their paint independently rather than dropping effects.
        let fixed = style.unretained_paint & crate::style::DOCUMENT_BG_ATTACHMENT != 0;
        if omitted_effects(style, crate::style::DOCUMENT_BG_ATTACHMENT)
            || style.background_gradient.is_some()
            || !style.background_gradient_layers.is_empty()
            || style.background_radial_gradient.is_some()
            || style.background_conic_gradient.is_some()
            || style.background_image.is_some()
            || style.background_clip_text
            || style.opacity.is_some_and(|v| v < 1.)
            || has_authored_transform(style)
            || style.effectively_invisible
        {
            return Err(DocumentPaintError::Box);
        }
        if let Some(rgba) = style.background_color.filter(|c| c[3] != 0) {
            opaque(rgba)?;
            painted = true;
            out.push(
                if fixed || style.background_clip != crate::BackgroundClip::BorderBox {
                    DocumentPaint::UnqualifiedTrack { node, bounds, rgba }
                } else {
                    DocumentPaint::Solid { node, bounds, rgba }
                },
            );
        }
    }
    Ok(painted)
}

// Four solid, square sides. Different adjoining colors would need diagonal
// corner joins, which the rectangle-only scene format cannot express.
fn borders(
    out: &mut Vec<DocumentPaint>,
    node: NodeId,
    r: Rect,
    style: &LayoutStyle,
) -> PaintResult<()> {
    let b = style.border;
    if b.top + b.bottom > r.height || b.left + b.right > r.width {
        return Err(DocumentPaintError::Box);
    }
    let colors = style.border_model.colors.map(|c| {
        c.or(style.border_color)
            .or(style.color)
            .unwrap_or([0, 0, 0, 255])
    });
    let styles = effective_border_styles(style);
    // Validate *all* nonzero sides before partitioning the border. A
    // zero-height interior does not erase a transparent/opaque corner join.
    let mut uniform = None;
    for (thickness, rgba, kind) in [
        (b.top, colors.top, styles.top),
        (b.bottom, colors.bottom, styles.bottom),
        (b.left, colors.left, styles.left),
        (b.right, colors.right, styles.right),
    ] {
        if thickness <= 0. {
            continue;
        }
        if uniform.replace(rgba).is_some_and(|old| old != rgba) || kind != BorderStyle::Solid {
            return Err(if style.border_collapse == Some(true) {
                DocumentPaintError::CollapsedTableBorders
            } else {
                DocumentPaintError::Box
            });
        }
    }
    let Some(rgba) = uniform.filter(|c| c[3] != 0) else {
        return Ok(());
    };
    opaque(rgba)?;
    // Top/bottom own the corners. The side strips occupy only the interior,
    // so the scene has no overlapping rectangles and a stable reading order.
    let y = r.y + b.top;
    let height = r.height - b.top - b.bottom;
    for bounds in [
        Rect {
            x: r.x,
            y: r.y,
            width: r.width,
            height: b.top,
        },
        Rect {
            x: r.x,
            y: r.y + r.height - b.bottom,
            width: r.width,
            height: b.bottom,
        },
        Rect {
            x: r.x,
            y,
            width: b.left,
            height,
        },
        Rect {
            x: r.x + r.width - b.right,
            y,
            width: b.right,
            height,
        },
    ] {
        if bounds.width > 0. && bounds.height > 0. {
            out.push(DocumentPaint::Solid { node, bounds, rgba });
        }
    }
    Ok(())
}

// A rule owns an entire shared seam, even though the layout contribution
// on either side is only half. Adjacent edges meet at their common center.
fn collapsed_edge(
    out: &mut Vec<DocumentPaint>,
    laid: &DomLayout,
    stroke: crate::dom::print_borders::Stroke,
) -> PaintResult<()> {
    let crate::dom::print_borders::Stroke {
        first,
        last,
        thickness: w,
        rgba,
        grid,
        top,
    } = stroke;
    if rgba[3] == 0 {
        return Ok(());
    }
    let a = *laid
        .rects
        .get(&first)
        .ok_or(DocumentPaintError::CollapsedTableBorders)?;
    let z = *laid
        .rects
        .get(&last)
        .ok_or(DocumentPaintError::CollapsedTableBorders)?;
    let b = laid.styles[&first].border;
    if a.width <= 0.
        || a.height <= 0.
        || z.x < a.x
        || (a.y + a.height - z.y - z.height).abs() > 0.01
        || b.top + b.bottom > a.height
        || b.left + b.right > a.width
    {
        return Err(DocumentPaintError::CollapsedTableBorders);
    }
    let mut push = |x, y, width, height| {
        out.push(DocumentPaint::Solid {
            node: first,
            bounds: Rect {
                x,
                y,
                width,
                height,
            },
            rgba,
        })
    };
    if grid {
        // Continue through the lower half of this shared seam. A
        // subsequent row might belong to the next physical page.
        let vertical = a.height + w - b.bottom;
        if b.left == w {
            push(a.x, a.y, w, vertical);
        }
        if b.top == w {
            push(a.x, a.y, a.width, w);
        }
        push(a.x + a.width - b.right, a.y, w, vertical);
    }
    push(
        a.x,
        if top { a.y } else { a.y + a.height - b.bottom },
        z.x + z.width - a.x,
        w,
    );
    Ok(())
}
