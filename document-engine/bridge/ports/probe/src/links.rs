// SPDX-License-Identifier: MPL-2.0
//! Page-local URL annotations. Use the anchor's own retained boxes, not its
//! text labels, descendants, or a union of lines which would activate gaps.
//! URI policy belongs to the canonical API 2 serializer. No URL is fetched.
use super::{Geometry, px};
use obscura_dom::tree::{DomTree, NodeId};
use obscura_render::{DomLayout, document_pages::Plan};
use pliego::{
    Operation, Rect,
    capture::{CapturedOperationAuthority, CapturedRectAppUnits, SceneCapture},
};

fn unit(value: f32) -> Result<i32, String> {
    if value.is_finite() && value.abs() < 1_000_000. {
        Ok((value * 60.).round() as i32)
    } else {
        Err("link coordinate outside supported bounds".into())
    }
}

/// Add non-painting annotations after the native paint-order permutation.
/// All three ledgers use the same page and operation offset.
pub(crate) fn append(
    tree: &DomTree,
    l: &DomLayout,
    plan: &Plan,
    geo: Geometry,
    c: &mut SceneCapture,
    owners: &mut [Vec<NodeId>],
) -> Result<(), String> {
    if plan.pages.len() != c.scene.pages.len()
        || plan.pages.len() != owners.len()
        || plan.pages.len() != c.fixed_point_authority.page_operations.len()
    {
        return Err("link placement page ownership mismatch".into());
    }
    let mut uri_bytes = 0usize;
    for (p, fragments) in plan.pages.iter().enumerate() {
        for fragment in fragments {
            let id = fragment.owner;
            let node = tree.get_node(id).ok_or("missing link owner")?;
            if !node
                .as_element()
                .is_some_and(|tag| tag.local.as_ref() == "a")
            {
                continue;
            }
            let Some(target) = node.get_attribute("href") else {
                continue;
            };
            let style = l.styles.get(&id).ok_or("missing anchor style")?;
            if style.effectively_invisible || style.pointer_events_none == Some(true) {
                continue;
            }
            let inline = l.inline_fragments.get(&id).filter(|v| !v.is_empty());
            let boxes = if let Some(rects) = inline {
                rects.as_slice()
            } else {
                std::slice::from_ref(l.rects.get(&id).ok_or("missing anchor box")?)
            };
            for r in boxes {
                let x = geo.left + unit(r.x)?;
                let y = geo.top + fragment.shift + unit(r.y)?;
                let right = geo.left + unit(r.x + r.width)?;
                let bottom = geo.top + fragment.shift + unit(r.y + r.height)?;
                if x >= right || y >= bottom {
                    continue;
                }
                if x < 0 || y < 0 || right > geo.width || bottom > geo.height {
                    return Err("link crosses unsupported page boundary".into());
                }
                uri_bytes = uri_bytes.saturating_add(target.len());
                if uri_bytes > 16 * 1024 * 1024 {
                    return Err("link target budget exceeded".into());
                }
                let exact = CapturedRectAppUnits {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                };
                c.scene.pages[p].operations.push(Operation::Link {
                    bounds: Rect {
                        x: px(x),
                        y: px(y),
                        width: px(exact.width),
                        height: px(exact.height),
                    },
                    target: target.to_owned(),
                    meta: Default::default(),
                });
                c.fixed_point_authority.page_operations[p]
                    .push(Some(CapturedOperationAuthority::Bounds(exact)));
                owners[p].push(id);
            }
        }
    }
    Ok(())
}
