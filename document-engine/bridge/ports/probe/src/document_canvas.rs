//! Capture canvas pixels once, as resources in the same paint order and
//! geometry authority as other replaced images. No browser or network path.
use crate::{DomTree, NodeId, document::ImageRefs, ob, sha};
use pliego::hybrid_canvas::CanvasResource;
use pliego_runtime::Canvases;

struct Surfaces<'a>(&'a Canvases);
impl ob::CanvasSurfaceSource for Surfaces<'_> {
    fn surface(&self, id: NodeId) -> Option<ob::CanvasSurface<'_>> {
        let c = self.0.get(&id)?;
        ob::CanvasSurface::from_rgba8(c.width, c.height, &c.rgba)
    }
}

/// A readiness event requires an actual renderer paint plus a visible
/// contentful command; a background alone is not a contentful paint.
/// Only the initial paint is observed by this document profile.
pub(super) fn contentful(
    tree: &DomTree,
    prepared: &mut ob::PreparedRender,
    cache: &mut ob::RenderResourceCache,
    canvases: &Canvases,
    viewport: (f32, f32),
) -> Result<bool, String> {
    let layout = prepared.layout();
    let intersects = |r: &ob::Rect| {
        r.width > 0.
            && r.height > 0.
            && r.x < viewport.0
            && r.y < viewport.1
            && r.x + r.width > 0.
            && r.y + r.height > 0.
    };
    let commands = ob::document_paint(tree, layout).map_err(|_| "unsupported observed paint")?;
    let content = commands.iter().any(|command| match command {
        ob::DocumentPaint::Glyphs { node, .. } => layout.text_runs.get(node).is_some_and(|words| {
            words
                .iter()
                .any(|(r, text)| !text.trim().is_empty() && intersects(r))
        }),
        ob::DocumentPaint::Image { node, bounds } => {
            intersects(bounds)
                && (prepared.selected_image(*node).is_some()
                    || canvases
                        .get(node)
                        .is_some_and(|c| c.rgba.chunks_exact(4).any(|px| px[3] != 0)))
        }
        _ => false,
    });
    if !content {
        return Ok(false);
    }
    let scroll = prepared.resolve_scroll_state(tree, (0., 0.), &Default::default());
    let frame = ob::paint_prepared_with_scroll_and_surface_color_and_canvas_surfaces(
        tree,
        prepared,
        cache,
        &scroll,
        [0; 4],
        &Surfaces(canvases),
    )
    .ok_or("paint observation failed")?;
    Ok(frame.data().chunks_exact(4).any(|p| p[3] != 0))
}

pub(super) fn bind(
    tree: &DomTree,
    canvases: &Canvases,
    refs: &mut ImageRefs,
) -> Result<Vec<CanvasResource>, String> {
    let mut resources = Vec::new();
    for id in tree.descendants(tree.document()) {
        let node = tree.get_node(id).ok_or("missing canvas owner")?;
        if !node
            .as_element()
            .is_some_and(|el| el.local.as_ref() == "canvas")
        {
            continue;
        }
        let canvas = canvases.get(&id).ok_or("unavailable canvas surface")?;
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, canvas.width, canvas.height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().map_err(|_| "encoding canvas header")?;
            writer
                .write_image_data(&canvas.rgba)
                .map_err(|_| "encoding canvas surface")?;
            writer.finish().map_err(|_| "finalizing canvas surface")?;
        }
        let resource = sha(&png);
        if refs
            .insert(id, crate::document::ImageSource::Raster(resource.clone()))
            .is_some()
        {
            return Err("duplicate image owner".to_string());
        }
        resources.push(CanvasResource { resource, png });
    }
    Ok(resources)
}
/// Captured only on the deprecated offline render route, not on API 2.
/// The stable frame comes directly from the final native layout. It is not a
/// copy of the separately rasterized DocumentScene preview.
pub(crate) struct LegacyTrace {
    pub frame: Vec<u8>,
    pub layout: serde_json::Value,
    pub canvases: Vec<serde_json::Value>,
    pub console: Vec<serde_json::Value>,
}

pub(crate) fn observe_legacy(
    tree: &DomTree,
    prepared: &mut ob::PreparedRender,
    cache: &mut ob::RenderResourceCache,
    canvases: &Canvases,
    images: &ImageRefs,
    console: &[serde_json::Value],
) -> Result<LegacyTrace, String> {
    use serde_json::json;
    let (w, h) = prepared.viewport();
    if w.ceil() * h.ceil() > 16_777_216.0 || w > 16_384.0 || h > 16_384.0 {
        return Err("stable document frame exceeds the raster budget".into());
    }
    let scroll = prepared.resolve_scroll_state(tree, (0., 0.), &Default::default());
    let frame = ob::paint_prepared_with_scroll_and_surface_color_and_canvas_surfaces(
        tree,
        prepared,
        cache,
        &scroll,
        [0; 4],
        &Surfaces(canvases),
    )
    .ok_or("cannot observe the stable print frame")?;
    let bounds = |r: &ob::Rect| json!({"x":r.x,"y":r.y,"width":r.width,"height":r.height});
    let mut fragments = Vec::new();
    let mut canvas_info = Vec::new();
    // Use actual native text items: text_runs omits whole shaped inline
    // contexts (including text in the aligned marker). Read the final
    // layout and its glyph shaping ledger before paginating/encoding it.
    let layout = prepared.layout();
    let mut seen_items = std::collections::BTreeSet::new();
    for command in ob::document_paint(tree, layout).map_err(|_| "unsupported stable frame paint")? {
        if let ob::DocumentPaint::Glyphs { node, item } = command {
            if !seen_items.insert(item) {
                continue;
            }
            for run in layout.text_engine.proof_runs(item, None, false) {
                fragments.push(json!({
                    "node":node.raw(),"bounds":layout.rects.get(&node).map(bounds),
                    "text_run":{"text":run.text,"font_size":run.size}
                }));
            }
        }
    }
    // Native generation keys are current in the same settled tree that
    // supplied pixels; stable DOM order avoids HashMap iteration order.
    for node in tree.descendants(tree.document()) {
        if let (Some(canvas), Some(crate::document::ImageSource::Raster(resource))) =
            (canvases.get(&node), images.get(&node))
        {
            let key = json!({"node":node.raw(),"allocation":tree.node_allocation_generation(node)
                .ok_or("missing canvas allocation")?});
            fragments
                .push(json!({"canvas_image_key":key,"bounds":layout.rects.get(&node).map(bounds)}));
            canvas_info.push(json!({"canvas_image_key":key,"diagnostics":{
                "rasterized_area_px": u64::from(canvas.width)*u64::from(canvas.height),
                "fallbacks":[{"resource":resource,"width":canvas.width,"height":canvas.height}]
            }}));
        }
    }
    let layout = json!({"renderer":"obscura","viewport_css_px":{"width":w,"height":h},"fragments":fragments});
    Ok(LegacyTrace {
        frame: frame
            .encode_png()
            .map_err(|_| "cannot encode the stable print frame")?,
        layout,
        canvases: canvas_info,
        console: console.to_vec(),
    })
}
