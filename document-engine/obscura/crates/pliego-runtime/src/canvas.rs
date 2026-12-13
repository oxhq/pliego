//! Document-owned, bounded RGBA8 surfaces. Only integer, opaque source-over
//! rectangles are admitted. Readback makes a copy, never a view of live ink.
use super::{Failure, NodeId, Output, State};
use std::collections::HashMap;

const MAX_PIXELS: usize = 4 * 1024 * 1024;
const MAX_READ_PIXELS: usize = MAX_PIXELS * 2;
const MAX_PAINT_PIXELS: usize = MAX_PIXELS * 32;

#[derive(Debug)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}
pub type Canvases = HashMap<NodeId, Canvas>;

fn unsupported() -> Failure {
    Failure::terminal("UnsupportedSource")
}

fn literal_color(value: &str) -> Result<[u8; 4], Failure> {
    let v = value.trim();
    if v.len() > 128
        || v.to_ascii_lowercase().contains("url(")
        || v.contains([';', '{', '}', '\\', '!'])
    {
        return Err(Failure::denied());
    }
    if v.contains('(') && !(v.to_ascii_lowercase().starts_with("rgb(") && v.ends_with(')')) {
        return Err(unsupported());
    }
    if !obscura_render::style::supports_declaration("color", v) {
        return Err(unsupported());
    }
    obscura_render::style::parse_color(v)
        .filter(|c| c[3] == 255)
        .ok_or_else(unsupported)
}

pub(super) fn write_style(
    state: &mut State,
    id: NodeId,
    prop: &str,
    value: &str,
) -> Result<Output, Failure> {
    if !matches!(prop, "background" | "background-color" | "color") {
        return Err(unsupported());
    }
    let [r, g, b, _] = literal_color(value)?;
    let old = state
        .tree
        .with_node(id, |n| {
            n.as_element()
                .map(|_| n.get_attribute("style").unwrap_or("").to_owned())
        })
        .flatten()
        .ok_or_else(unsupported)?;
    if old.len() > 65_536 {
        return Err(unsupported());
    }
    state.charge("mutation")?;
    state.tree.with_node_mut(id, |node| {
        node.set_attribute("style", format!("{old};{prop}:rgb({r},{g},{b})"));
    });
    Ok(Output::Null)
}

impl Canvas {
    fn dimensions(state: &State, id: NodeId) -> Result<(u32, u32), Failure> {
        state
            .tree
            .with_node(id, |n| {
                let tag = n.as_element().ok_or_else(unsupported)?;
                if tag.local.as_ref() != "canvas" {
                    return Err(unsupported());
                }
                let parse = |name, default| {
                    n.get_attribute(name)
                        .map_or(Some(default), |v| v.trim().parse::<u32>().ok())
                        .filter(|v| (1..=4096).contains(v))
                        .ok_or_else(unsupported)
                };
                Ok((parse("width", 300)?, parse("height", 150)?))
            })
            .ok_or_else(unsupported)?
    }
}

pub(super) fn command(
    state: &mut State,
    id: NodeId,
    op: &str,
    rect: &str,
    color: &str,
) -> Result<Output, Failure> {
    if op == "surface" {
        let (w, h) = Canvas::dimensions(state, id)?;
        if !state.canvases.contains_key(&id) {
            let size = w as usize * h as usize;
            state.surface_pixels = state
                .surface_pixels
                .checked_add(size)
                .filter(|s| *s <= MAX_PIXELS)
                .ok_or_else(unsupported)?;
            state.canvases.insert(
                id,
                Canvas {
                    width: w,
                    height: h,
                    rgba: vec![0; size * 4],
                },
            );
        }
        return Ok(Output::Text(format!("{w},{h}")));
    }

    let mut nums = rect.split(',');
    let mut next = || {
        nums.next()
            .and_then(|v| v.parse::<i32>().ok())
            .map(i64::from)
            .ok_or_else(unsupported)
    };
    let (x, y, w, h) = (next()?, next()?, next()?, next()?);
    let read = op == "read";
    if read && (w == 0 || h == 0) {
        return Err(unsupported());
    }
    let rgba = if read {
        None
    } else {
        state.charge("mutation")?;
        Some(literal_color(color)?)
    };
    let canvas = state.canvases.get_mut(&id).ok_or_else(unsupported)?;
    let (x0, y0, x1, y1) = (x.min(x + w), y.min(y + h), x.max(x + w), y.max(y + h));
    let (left, right) = (
        x0.clamp(0, canvas.width as i64),
        x1.clamp(0, canvas.width as i64),
    );
    let (top, bottom) = (
        y0.clamp(0, canvas.height as i64),
        y1.clamp(0, canvas.height as i64),
    );
    let mut output = if read {
        let area = usize::try_from(w.abs() * h.abs()).map_err(|_| unsupported())?;
        state.read_pixels = state
            .read_pixels
            .checked_add(area)
            .filter(|n| *n <= MAX_READ_PIXELS)
            .ok_or_else(unsupported)?;
        vec![0; area * 4]
    } else {
        state.paint_pixels += ((right - left) * (bottom - top)) as usize;
        if state.paint_pixels > MAX_PAINT_PIXELS {
            return Err(unsupported());
        }
        Vec::new()
    };
    if left < right {
        for row in top..bottom {
            let begin = 4 * (row * canvas.width as i64 + left) as usize;
            let len = 4 * (right - left) as usize;
            let line = &mut canvas.rgba[begin..begin + len];
            if let Some(rgba) = rgba {
                for pixel in line.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&rgba);
                }
            } else {
                let off = 4 * ((row - y0) * w.abs() + left - x0) as usize;
                output[off..off + len].copy_from_slice(line);
            }
        }
    }
    Ok(if read {
        Output::Bytes(output)
    } else {
        Output::Null
    })
}
