//! The document serializer retains only opaque axis-aligned rectangles. Admit
//! a whole SVG only when all of its commands can be represented by that model.
//! In particular a path's bounding box alone does not establish representability.
use crate::Rect;
use svgtypes::{Color, PathParser, PathSegment as P, Transform, ViewBox};
use usvg::roxmltree::{Document, Node, ParsingOptions};

type Point = (f64, f64);
type Fill = (Point, Point, [u8; 4]);
const SVG: &str = "http://www.w3.org/2000/svg";

pub struct DocumentSvg {
    width: f64,
    height: f64,
    fills: Vec<Fill>,
}

fn number(s: &str) -> Option<f64> {
    let n = s.trim().parse::<f64>().ok()?;
    n.is_finite().then_some(n)
}

impl DocumentSvg {
    /// Enables no external resolver or active resources. XML's inert public
    /// doctype (common in generated graphics) may name, but never load, a DTD.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > 1_048_576 {
            return None;
        }
        let xml = std::str::from_utf8(bytes).ok()?;
        let doctype = xml.split_once("<!DOCTYPE");
        if let Some((_, tail)) = doctype {
            // No internal subset, SYSTEM declaration, or custom entities.
            let mut tokens = tail.split_whitespace();
            if tokens.next() != Some("svg")
                || tokens.next() != Some("PUBLIC")
                || tail.contains('[')
                || tail.contains("<!ENTITY")
            {
                return None;
            }
        }
        let doc = Document::parse_with_options(
            xml,
            ParsingOptions {
                allow_dtd: doctype.is_some(),
                nodes_limit: 8192,
                ..Default::default()
            },
        )
        .ok()?;
        if doc.descendants().any(|n| n.is_pi()) {
            return None;
        }
        let root = doc.root_element();
        if !root.has_tag_name((SVG, "svg")) {
            return None;
        }
        // ViewBox-only documents do not declare any CSS pixel dimensions.
        // Their viewport is selected by replaced layout, never by this pass.
        let view = root
            .attribute("viewBox")
            .map(str::parse::<ViewBox>)
            .transpose()
            .ok()?;
        let (width, height) = match (root.attribute("width"), root.attribute("height")) {
            (Some(w), Some(h)) => (number(w)?, number(h)?),
            (None, None) => {
                let v = view.as_ref()?;
                (v.w, v.h)
            }
            _ => return None,
        };
        if width <= 0. || height <= 0. || width.max(height) > 16384. {
            return None;
        }
        let mut out = Self {
            width,
            height,
            fills: Vec::new(),
        };
        let mut map = Transform::default();
        if let Some(v) = view {
            if v.w <= 0. || v.h <= 0. || width * v.h != height * v.w {
                return None;
            }
            map.a = width / v.w;
            map.d = height / v.h;
            map.e = -v.x * map.a;
            map.f = -v.y * map.d;
        }
        out.visit(root, 0, map, [0, 0, 0, 255])?;
        (!out.fills.is_empty()).then_some(out)
    }

    fn visit(
        &mut self,
        node: Node<'_, '_>,
        depth: usize,
        mut map: Transform,
        mut color: [u8; 4],
    ) -> Option<()> {
        if depth > 32 || node.tag_name().namespace() != Some(SVG) {
            return None;
        }
        let tag = node.tag_name().name();
        let attrs: &[&str] = match tag {
            "svg" if depth == 0 => &["width", "height", "viewBox", "version", "id", "fill"],
            "g" => &["id", "fill", "transform"],
            "rect" => &["id", "fill", "transform", "x", "y", "width", "height"],
            "path" => &["id", "fill", "transform", "d"],
            "title" | "desc" => &["id"],
            _ => return None,
        };
        if node
            .attributes()
            .any(|a| a.namespace().is_some() || !attrs.contains(&a.name()))
        {
            return None;
        }
        if let Some(fill) = node.attribute("fill") {
            let c = fill.parse::<Color>().ok()?;
            if c.alpha != 255 {
                return None;
            }
            color = [c.red, c.green, c.blue, 255];
        }
        if let Some(transform) = node.attribute("transform") {
            let t = transform.parse::<Transform>().ok()?;
            if t.b != 0. || t.c != 0. || t.a <= 0. || t.d <= 0. {
                return None;
            }
            map.e += map.a * t.e;
            map.f += map.d * t.f;
            map.a *= t.a;
            map.d *= t.d;
        }
        for child in node.children() {
            if child.is_comment()
                || (child.is_text()
                    && (matches!(tag, "title" | "desc") || child.text()?.trim().is_empty()))
            {
                continue;
            }
            if !matches!(tag, "svg" | "g") || !child.is_element() {
                return None;
            }
            self.visit(child, depth + 1, map, color)?;
        }
        let mut emit = |(x0, y0): Point, (x1, y1): Point| {
            let x0 = x0 * map.a + map.e;
            let x1 = x1 * map.a + map.e;
            let y0 = y0 * map.d + map.f;
            let y1 = y1 * map.d + map.f;
            if self.fills.len() >= 4096
                || !(0. <= x0
                    && x0 < x1
                    && x1 <= self.width
                    && 0. <= y0
                    && y0 < y1
                    && y1 <= self.height)
            {
                return None;
            }
            self.fills.push(((x0, y0), (x1, y1), color));
            Some(())
        };
        match tag {
            "rect" => {
                let x = number(node.attribute("x").unwrap_or("0"))?;
                let y = number(node.attribute("y").unwrap_or("0"))?;
                emit(
                    (x, y),
                    (
                        x + number(node.attribute("width")?)?,
                        y + number(node.attribute("height")?)?,
                    ),
                )
            }
            "path" => rectangles(node.attribute("d")?, emit),
            _ => Some(()),
        }
    }

    pub fn project(&self, viewport: Rect) -> Option<Vec<(Rect, [u8; 4])>> {
        let w = f64::from(viewport.width);
        let h = f64::from(viewport.height);
        if w <= 0. || h <= 0. || (w * self.height / self.width - h).abs() > 0.001 {
            return None;
        }
        let sx = w / self.width;
        let sy = h / self.height;
        Some(
            self.fills
                .iter()
                .map(|&((x0, y0), (x1, y1), color)| {
                    (
                        Rect {
                            x: viewport.x + (x0 * sx) as f32,
                            y: viewport.y + (y0 * sy) as f32,
                            width: ((x1 - x0) * sx) as f32,
                            height: ((y1 - y0) * sy) as f32,
                        },
                        color,
                    )
                })
                .collect(),
        )
    }
}

// A nonzero compound path is a union only when all the closed rings
// wind the same way. Opposite-winding shapes might cut holes.
fn rectangles(data: &str, mut emit: impl FnMut(Point, Point) -> Option<()>) -> Option<()> {
    let mut ring: Vec<Point> = Vec::with_capacity(5);
    let mut position = (0., 0.);
    let mut winding = None;
    let coord = |abs, v, p| if abs { v } else { v + p };
    for command in PathParser::from(data) {
        let (px, py) = position;
        let p = match command.ok()? {
            P::MoveTo { abs, x, y } if ring.is_empty() => (coord(abs, x, px), coord(abs, y, py)),
            P::LineTo { abs, x, y } if !ring.is_empty() => (coord(abs, x, px), coord(abs, y, py)),
            P::HorizontalLineTo { abs, x } if !ring.is_empty() => (coord(abs, x, px), py),
            P::VerticalLineTo { abs, y } if !ring.is_empty() => (px, coord(abs, y, py)),
            P::ClosePath { .. } => {
                if ring.len() == 5 && ring[4] == ring[0] {
                    ring.pop();
                }
                let &[a, b, c, d] = ring.as_slice() else {
                    return None;
                };
                if !((b == (c.0, a.1) && d == (a.0, c.1)) || (b == (a.0, c.1) && d == (c.0, a.1))) {
                    return None;
                }
                let positive = (b.0 - a.0) * (c.1 - b.1) > (b.1 - a.1) * (c.0 - b.0);
                if winding
                    .replace(positive)
                    .is_some_and(|prev| prev != positive)
                {
                    return None;
                }
                emit((a.0.min(c.0), a.1.min(c.1)), (a.0.max(c.0), a.1.max(c.1)))?;
                ring.clear();
                position = a;
                continue;
            }
            _ => return None,
        };
        if ring.len() == 5 || !p.0.is_finite() || !p.1.is_finite() {
            return None;
        }
        ring.push(p);
        position = p;
    }
    (ring.is_empty() && winding.is_some()).then_some(())
}
