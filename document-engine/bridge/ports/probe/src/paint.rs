//! Pair native order and DOM provenance with each operation at emission, before
//! translating a page into the public fixed-point scene. No glyph matching.
use super::{au, px};
use obscura_dom::tree::{DomTree, NodeId};
use obscura_render::{
    DocumentPaint, DocumentPaintError, DomLayout, document_paint_with_page_counters,
};
use pliego::{
    Color, FillRule, Operation, Rect,
    capture::{CapturedOperationAuthority, CapturedRectAppUnits, SceneCapture},
};
use std::collections::{HashMap, HashSet};

type Key = (usize, NodeId);
#[derive(Clone)]
enum Ink {
    Solid([u8; 4]),
    UnqualifiedTrack([u8; 4]),
    Image(String),
}
type Fill = (usize, obscura_render::Rect, Ink);

pub struct Order {
    canvas: Option<(Key, [u8; 4])>,
    fills: HashMap<NodeId, Vec<Fill>>,
    items: HashMap<(NodeId, usize), usize>,
    placed: HashSet<NodeId>,
    keys: Vec<Vec<Key>>,
}

// Never expose the document, node IDs, styles or geometry in diagnostics.
// API 2 maps these static failure reasons to its existing capture failure.
#[derive(Debug, PartialEq, Eq)]
pub enum PaintError {
    Unsupported(&'static str),
    Native(DocumentPaintError),
    Geometry,
    MissingAuthority,
}

impl From<PaintError> for String {
    fn from(value: PaintError) -> Self {
        match value {
            PaintError::Native(reason) => match reason {
                DocumentPaintError::Capture(reason) => {
                    format!("unsupported document paint: {reason}")
                }
                DocumentPaintError::BackgroundAttachment => {
                    "unsupported document paint: non-scroll background attachment".into()
                }
                DocumentPaintError::Box => {
                    "capture is incomplete: unsupported paint kinds: box".into()
                }
                DocumentPaintError::CollapsedTableBorders => {
                    "capture is incomplete: unsupported paint kinds: collapsed-table-borders".into()
                }
                DocumentPaintError::TextEffects => {
                    "capture is incomplete: unsupported paint kinds: text-effects".into()
                }
            },
            PaintError::Unsupported(reason) => format!("unsupported document paint: {reason}"),
            PaintError::Geometry => "unsupported document paint: invalid geometry".into(),
            PaintError::MissingAuthority => "missing document paint authority".into(),
        }
    }
}

impl From<PaintError> for pliego_runtime::Failure {
    fn from(error: PaintError) -> Self {
        let code = match error {
            PaintError::Native(
                DocumentPaintError::Box
                | DocumentPaintError::CollapsedTableBorders
                | DocumentPaintError::TextEffects,
            ) => "SCENE_ENCODING_FAILED",
            PaintError::Native(DocumentPaintError::BackgroundAttachment) => "SCENE_CAPTURE_FAILED",
            _ => "CAPTURE_FAILED",
        };
        Self {
            code: code.into(),
            message: String::from(error),
        }
    }
}

type PaintResult<T> = Result<T, PaintError>;
use PaintError::{Geometry, MissingAuthority, Unsupported};

fn offset(origin: i32, value: f32) -> PaintResult<i32> {
    if !value.is_finite() || value.abs() >= 1_000_000. {
        return Err(Geometry);
    }
    origin.checked_add(au(value)).ok_or(Geometry)
}

fn fragment_bounds(
    r: obscura_render::Rect,
    left: i32,
    shift: i32,
    width: i32,
    top: i32,
    height: i32,
) -> PaintResult<CapturedRectAppUnits> {
    let x = offset(left, r.x)?;
    let y = offset(shift, r.y)?;
    let right = offset(left, r.x + r.width)?;
    let bottom = offset(shift, r.y + r.height)?;
    let x_end = left.checked_add(width).ok_or(Geometry)?;
    let y_end = top.checked_add(height).ok_or(Geometry)?;
    if x < left.saturating_sub(60)
        || y < top.saturating_sub(60)
        || right > x_end.saturating_add(60)
        || bottom > y_end.saturating_add(60)
    {
        return Err(Unsupported("box exceeds fragment"));
    }
    let (x, y) = (x.max(left), y.max(top));
    let width = right.min(x_end).checked_sub(x).ok_or(Geometry)?;
    let height = bottom.min(y_end).checked_sub(y).ok_or(Geometry)?;
    if width <= 0 || height <= 0 {
        return Err(Unsupported("degenerate box"));
    }
    Ok(CapturedRectAppUnits {
        x,
        y,
        width,
        height,
    })
}

impl Order {
    pub fn with_page_counters(
        tree: &DomTree,
        l: &DomLayout,
        hosts: &[NodeId],
        images: &super::document::ImageRefs,
    ) -> PaintResult<Self> {
        let mut this = Self {
            canvas: None,
            fills: HashMap::new(),
            items: HashMap::new(),
            placed: HashSet::new(),
            keys: vec![],
        };
        let commands =
            document_paint_with_page_counters(tree, l, hosts).map_err(PaintError::Native)?;
        let mut vector_budget = 100_000usize;
        for (rank, command) in commands.into_iter().enumerate() {
            match command {
                DocumentPaint::Canvas { node, rgba } => this.canvas = Some(((rank, node), rgba)),
                DocumentPaint::Solid { node, bounds, rgba } => this
                    .fills
                    .entry(node)
                    .or_default()
                    .push((rank, bounds, Ink::Solid(rgba))),
                DocumentPaint::UnqualifiedTrack { node, bounds, rgba } => this
                    .fills
                    .entry(node)
                    .or_default()
                    .push((rank, bounds, Ink::UnqualifiedTrack(rgba))),
                DocumentPaint::Image { node, bounds } => {
                    use super::document::ImageSource;
                    let fills = this.fills.entry(node).or_default();
                    match images.get(&node).ok_or(MissingAuthority)? {
                        ImageSource::Raster(resource) => {
                            fills.push((rank, bounds, Ink::Image(resource.clone())));
                        }
                        ImageSource::Vector(vector) => {
                            let rects = vector.project(bounds).ok_or(Unsupported("SVG viewport"))?;
                            vector_budget = vector_budget
                                .checked_sub(rects.len())
                                .ok_or(Unsupported("SVG vector budget"))?;
                            for (bounds, rgba) in rects {
                                fills.push((rank, bounds, Ink::Solid(rgba)));
                            }
                        }
                    }
                }
                DocumentPaint::Glyphs { node, item } => {
                    if this.items.insert((node, item), rank).is_some() {
                        return Err(MissingAuthority);
                    }
                }
            }
        }
        Ok(this)
    }
    pub fn glyph_item(
        &mut self,
        c: &SceneCapture,
        id: NodeId,
        item: usize,
        inline_owner: Option<NodeId>,
    ) -> PaintResult<()> {
        let rank = self
            .items
            .get(&(id, item))
            .copied()
            .ok_or(MissingAuthority)?;
        self.tag(c, (rank, inline_owner.unwrap_or(id)))?;
        Ok(())
    }
    fn tag(&mut self, c: &SceneCapture, key: Key) -> PaintResult<usize> {
        let len = c.scene.pages.len();
        let page = c.scene.pages.last().ok_or(MissingAuthority)?;
        if len < self.keys.len() {
            return Err(MissingAuthority);
        }
        self.keys.resize_with(len, Vec::new);
        let keys = self.keys.last_mut().ok_or(MissingAuthority)?;
        if keys.len() != page.operations.len() {
            return Err(MissingAuthority);
        }
        keys.push(key);
        Ok(len - 1)
    }

    // The pagination owner chooses a destination once for each node and each
    // repeated header. Allow only the sub-pixel snapping at the layout edge;
    // a real multi-page background needs fragment geometry, not truncation.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self,
        c: &mut SceneCapture,
        id: NodeId,
        left: i32,
        shift: i32,
        width: i32,
        top: i32,
        height: i32,
    ) -> PaintResult<()> {
        let Some(fills) = self.fills.get(&id).cloned() else {
            return Ok(());
        };
        self.placed.insert(id);
        for (rank, r, ink) in fills {
            let exact = fragment_bounds(r, left, shift, width, top, height)?;
            let index = self.tag(c, (rank, id))?;
            push_ink(c, index, exact, ink)?;
        }
        Ok(())
    }

    /// The same permutation is applied to operations, exact bounds and DOM owners.
    /// Stable ordering retains the shaping engine's run sequence within one item.
    pub fn finish(mut self, c: &mut SceneCapture) -> PaintResult<Vec<Vec<NodeId>>> {
        if self.placed.len() != self.fills.len() {
            return Err(Unsupported("missing box placement"));
        }
        let a = &c.fixed_point_authority;
        if self.keys.len() != c.scene.pages.len()
            || a.pages.len() != self.keys.len()
            || a.page_operations.len() != self.keys.len()
        {
            return Err(MissingAuthority);
        }
        for (index, keys) in self.keys.iter().enumerate() {
            let ops = &c.scene.pages[index].operations;
            if ops.len() != keys.len()
                || ops.len() != a.page_operations[index].len()
                || a.page_operations[index]
                    .iter()
                    .zip(keys)
                    .any(|(entry, &(rank, node))| {
                        entry.is_none()
                            && !self.fills.get(&node).is_some_and(|fills| {
                                fills.iter().any(|(source, _, ink)| {
                                    *source == rank && matches!(ink, Ink::UnqualifiedTrack(_))
                                })
                            })
                    })
            {
                return Err(MissingAuthority);
            }
            if ops
                .iter()
                .any(|op| matches!(op, Operation::Text {color,..} if color.a != 1.))
            {
                return Err(Unsupported("non-opaque text"));
            }
        }
        let mut owners = Vec::new();
        for (index, mut keys) in self.keys.drain(..).enumerate() {
            if let Some((key, rgba)) = self.canvas {
                let page = c.fixed_point_authority.pages[index]
                    .app_units
                    .ok_or(MissingAuthority)?;
                let bounds = CapturedRectAppUnits {
                    x: page.margin_left,
                    y: page.margin_top,
                    width: page.available_inline_size,
                    height: page.available_block_size,
                };
                keys.push(key);
                push_ink(c, index, bounds, Ink::Solid(rgba))?;
            }
            let ops = &mut c.scene.pages[index].operations;
            let exact = &mut c.fixed_point_authority.page_operations[index];
            let mut tagged: Vec<_> = keys
                .into_iter()
                .zip(ops.drain(..))
                .zip(exact.drain(..))
                .collect();
            tagged.sort_by_key(|&(((rank, _), _), _)| rank);
            let mut nodes = Vec::with_capacity(tagged.len());
            for (((_, node), op), authority) in tagged {
                ops.push(op);
                exact.push(authority);
                nodes.push(node);
            }
            owners.push(nodes);
        }
        Ok(owners)
    }
}

fn push_ink(
    c: &mut SceneCapture,
    index: usize,
    exact: CapturedRectAppUnits,
    ink: Ink,
) -> PaintResult<()> {
    let (x, y, w, h) = (px(exact.x), px(exact.y), px(exact.width), px(exact.height));
    let bounds = Rect {
        x,
        y,
        width: w,
        height: h,
    };
    // Keep unavailable authority explicit through the final paint permutation.
    // The API 2 serializer rejects None at its actual page/operation position;
    // manufacturing an exact rectangle here would admit the wrong reference box.
    let authority = (!matches!(ink, Ink::UnqualifiedTrack(_)))
        .then_some(CapturedOperationAuthority::Bounds(exact));
    let op = match ink {
        Ink::Image(resource) => Operation::Image {
            bounds,
            resource,
            meta: Default::default(),
        },
        Ink::Solid(rgba) | Ink::UnqualifiedTrack(rgba) => {
            let [r, g, b, a] = rgba.map(|v| f64::from(v) / 255.);
            Operation::Path {
                bounds,
                data: format!("M {x} {y} h {w} v {h} h -{w} Z"),
                fill: Some(Color { r, g, b, a }),
                fill_rule: FillRule::NonZero,
                stroke: None,
                meta: Default::default(),
            }
        }
    };
    let page = c.scene.pages.get_mut(index).ok_or(MissingAuthority)?;
    let ledger = c
        .fixed_point_authority
        .page_operations
        .get_mut(index)
        .ok_or(MissingAuthority)?;
    page.operations.push(op);
    ledger.push(authority);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use obscura_render::Rect as Native;
    #[test]
    fn unsupported_box_geometry_fails_without_unwinding() {
        let r = Native {
            x: 1.5,
            y: 10.,
            width: 1.5,
            height: 7.5,
        };
        assert_eq!(
            fragment_bounds(r, 600, 60, 1200, 60, 1200).unwrap(),
            CapturedRectAppUnits {
                x: 690,
                y: 660,
                width: 90,
                height: 450
            }
        );
        assert_eq!(
            fragment_bounds(r, 600, 60, 1200, 60, 900),
            Err(Unsupported("box exceeds fragment"))
        );
        assert_eq!(
            fragment_bounds(Native { width: 0., ..r }, 600, 60, 1200, 60, 1200),
            Err(Unsupported("degenerate box"))
        );
        for x in [f32::NAN, f32::INFINITY, 1_000_000., -1_000_000.] {
            assert_eq!(
                fragment_bounds(Native { x, ..r }, 600, 60, 1200, 60, 1200),
                Err(Geometry)
            );
        }
        assert_eq!(
            fragment_bounds(r, i32::MAX, 60, 1200, 60, 1200),
            Err(Geometry)
        );
    }
}
