//! Page planning for retained, horizontal print layouts, before vector paint.
//! The DOM and the Taffy grid are laid out once. Fragment records refer to
//! native owners and already-shaped items, never a list of PDF operations.
use crate::{DomLayout, GeneratedContentItem, LayoutStyle, inline};
use obscura_dom::tree::{DomTree, NodeId};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug)]
pub struct Fragment {
    pub owner: NodeId,
    /// Vertical translation in 1/60px relative to the page content origin.
    pub shift: i32,
    pub fixed: bool,
    /// Index of the final shaped generated counter, replacing its placeholder.
    pub generated: Option<usize>,
    /// Half-open visual-line range in the original shaped block. This is
    /// deliberately not a UTF-8 byte range or a range of final operations.
    pub lines: Option<(usize, usize)>,
}

pub struct Plan {
    pub pages: Vec<Vec<Fragment>>,
    pub counter_hosts: Vec<NodeId>,
}

fn units(px: f32) -> Result<i32, String> {
    if !px.is_finite() || px.abs() >= 1_000_000.0 {
        return Err("invalid print coordinate".into());
    }
    Ok((px * 60.).round() as i32)
}

fn counter_text(style: &LayoutStyle, number: i32, total: i32) -> Result<Option<String>, String> {
    use GeneratedContentItem::*;
    let mut generated = None;
    for pseudo in [&style.before_pseudo, &style.after_pseudo]
        .into_iter()
        .flatten()
    {
        let Some(list) = &pseudo.generated_content else {
            continue;
        };
        if !list.iter().any(
            |v| matches!(v,Counter{name,..} | Counters{name,..} if name=="page" || name=="pages"),
        ) {
            continue;
        }
        if generated.is_some() {
            return Err("paged-fixed-content: multiple page counter hosts on one element".into());
        }
        let mut content = String::new();
        for part in list {
            match part {
                Text(s) => content.push_str(s),
                Counter { name, style }
                    if (name == "page" || name == "pages")
                        && *style == crate::GeneratedCounterStyle::Decimal =>
                {
                    let value = if name == "page" { number } else { total };
                    content.push_str(&crate::css::format_counter_value(value, *style));
                }
                _ => return Err("paged-fixed-content: unsupported page counter expression".into()),
            }
        }
        generated = Some(content);
    }
    Ok(generated)
}

fn owns_text(l: &DomLayout, id: NodeId) -> bool {
    l.ifc_items.contains_key(&id)
        || l.run_ifc_items.contains_key(&id)
        || l.word_ifc_items.contains_key(&id)
}

fn next_page(pages: &mut Vec<Vec<Fragment>>) -> Result<(), String> {
    if pages.len() >= 10_000 {
        return Err("page budget exceeded".into());
    }
    pages.push(vec![]);
    Ok(())
}

const SPAN_ERROR: &str = "unsupported-table-rowspan-pagination: ";

/// A fitting span lives entirely on its starting page. The grid, not
/// sibling indices or a scan of emitted text, determines the final row.
fn group_bottom(l: &DomLayout, id: NodeId, bottom: i32) -> Result<i32, String> {
    let Some(end) = l.table_tracks.run_end(id) else {
        return Ok(bottom);
    };
    let rect = l
        .rects
        .get(&end)
        .ok_or_else(|| format!("{SPAN_ERROR}missing ending row"))?;
    Ok(bottom.max(units(rect.y + rect.height)?))
}

fn validate_rowspans(tree: &DomTree, l: &DomLayout, pages: &[Vec<Fragment>]) -> Result<(), String> {
    let cells = tree
        .query_selector_all("td[rowspan], th[rowspan]")
        .map_err(|_| "invalid rowspan selector")?;
    if cells.is_empty() {
        return Ok(());
    }
    let mut placements = HashMap::new();
    for (page, fragments) in pages.iter().enumerate() {
        for f in fragments {
            placements
                .entry(f.owner)
                .and_modify(|location| *location = None)
                .or_insert(Some((page, f.shift)));
        }
    }
    for cell in cells {
        let mut tables = tree
            .ancestors(cell)
            .into_iter()
            .filter(|&node| tree.matches_selector(node, "table").unwrap_or(false));
        let table = tables
            .next()
            .ok_or_else(|| format!("{SPAN_ERROR}cell outside a table"))?;
        if l.styles
            .get(&table)
            .is_some_and(|style| style.border_collapse == Some(true))
        {
            return Err("collapsed-table-borders: rowspans unsupported".into());
        }
        let Some((first, last)) = l.table_tracks.span_rows(cell) else {
            if tree
                .get_node(cell)
                .is_some_and(|n| n.get_attribute("rowspan").is_some_and(|v| v.trim() == "1"))
            {
                continue;
            }
            return Err(format!("{SPAN_ERROR}missing native cell span"));
        };
        if tables.next().is_some() || !tree.matches_selector(first, "tbody > tr").unwrap_or(false) {
            return Err(format!(
                "{SPAN_ERROR}requires a body row in a non-nested table"
            ));
        }
        let owner = placements.get(&cell).copied().flatten();
        if owner.is_none()
            || [first, last]
                .iter()
                .any(|row| placements.get(row).copied().flatten() != owner)
        {
            return Err(format!("{SPAN_ERROR}cross-page or repeated span"));
        }
        let (Some(r), Some(a), Some(z)) =
            (l.rects.get(&cell), l.rects.get(&first), l.rects.get(&last))
        else {
            return Err(format!("{SPAN_ERROR}missing row geometry"));
        };
        if (units(r.y)? - units(a.y)?).abs() > 1
            || (units(r.y + r.height)? - units(z.y + z.height)?).abs() > 1
        {
            return Err(format!("{SPAN_ERROR}span geometry disagrees with grid"));
        }
    }
    Ok(())
}

/// Keep the first following row with its original header when possible.
/// Otherwise the last thing on a page can be an orphaned table header,
/// immediately repeated without any body rows.
fn first_group_bottom(
    tree: &DomTree,
    l: &DomLayout,
    table: NodeId,
    head: NodeId,
    bottom: i32,
) -> Result<i32, String> {
    for row in tree.descendants(table) {
        if !tree
            .get_node(row)
            .is_some_and(|n| n.as_element().is_some_and(|e| e.local.as_ref() == "tr"))
            || tree.is_descendant(head, row)
        {
            continue;
        }
        if let Some(r) = l.rects.get(&row) {
            let top = units(r.y)?;
            if top >= bottom {
                return group_bottom(l, row, units(r.y + r.height)?);
            }
        }
    }
    Ok(bottom)
}

/// Only a single, undecorated, ordinary block IFC is divisible by line.
/// Parallel tracks, explicit dimensions, and painted slices need fragment
/// geometry of their own: keep them atomic or fail rather than crop.
fn plain_flow(tree: &DomTree, l: &DomLayout, id: NodeId, oversized: bool) -> bool {
    std::iter::once(id).chain(tree.ancestors(id)).all(|owner| {
        l.styles.get(&owner).is_none_or(|s| {
            s.display == crate::Display::Block
                && s.position != Some(taffy::Position::Absolute)
                && !s.position_sticky
                && s.float.is_none()
                // A single oversized paragraph cannot fit even an empty page.
                // Relax only its own avoid, not an enclosing group constraint.
                && (!s.break_inside_avoid || (owner == id && oversized))
                && s.column_count.is_none()
                && !s.overflow_hidden
                && s.height == crate::Dimension::Auto
                && (owner != id
                    || (s.background_color.is_none_or(|c| c[3] == 0)
                        && s.padding.top == 0.
                        && s.padding.bottom == 0.
                        && s.border == crate::Edges::default()))
        })
    })
}

fn fragment_lines(
    pages: &mut Vec<Vec<Fragment>>,
    l: &DomLayout,
    id: NodeId,
    block: i32,
    mut shift: i32,
    mut occupied: bool,
) -> Result<i32, String> {
    let rect = l.rects[&id];
    let ix = l.ifc_items[&id];
    let lines: Vec<(i32, i32)> = l
        .text_engine
        .line_boxes(ix)
        .map(|(a, b)| Ok::<_, String>((units(a)?, units(b)?)))
        .collect::<Result<_, _>>()?;
    if lines.len() < 2
        || (lines[0].0 - units(rect.y)?).abs() > 1
        || (lines.last().unwrap().1 - units(rect.y + rect.height)?).abs() > 1
        || lines.windows(2).any(|p| p[1].0 < p[0].1 - 1)
        || lines.iter().any(|&(a, b)| a >= b || b - a > block)
    {
        return Err("unsupported fragmented line geometry".into());
    }
    let mut first = 0;
    let mut count = 0usize;
    while first < lines.len() {
        if lines[first].0 + shift < 0 {
            return Err("out-of-page line box".into());
        }
        let mut last = first;
        while last < lines.len() && lines[last].1 + shift <= block {
            last += 1;
        }
        if last < lines.len() {
            // Only prefer balanced 2/2 fragments if a split can satisfy both.
            // Unlike break-inside:avoid, a short ordinary IFC can use the
            // last available line of a partially occupied page.
            if occupied && (last == first || (last - first < 2 && lines.len() - first >= 4)) {
                next_page(pages)?;
                shift = -lines[first].0;
                occupied = false;
                continue;
            }
            if last == first {
                return Err("line cannot fit page".into());
            }
            if lines.len() - last == 1 && last - first >= 3 {
                last -= 1;
            }
        }
        count += 1;
        if count.saturating_mul(lines.len()) > 16_000_000 {
            return Err("line fragmentation budget exceeded".into());
        }
        pages.last_mut().unwrap().push(Fragment {
            owner: id,
            shift,
            fixed: false,
            generated: None,
            lines: Some((first, last)),
        });
        first = last;
        if first < lines.len() {
            next_page(pages)?;
            shift = -lines[first].0;
            occupied = false;
        }
    }
    Ok(shift)
}

pub fn plan(tree: &DomTree, l: &mut DomLayout, block: i32) -> Result<Plan, String> {
    // In-flow items, repeated table headers, and viewport-fixed boxes have
    // different placement semantics. A fixed box never consumes a row.
    let mut pages = vec![Vec::new()];
    let mut fixed = vec![];
    let mut fixed_nodes = HashSet::new();
    let mut headers = HashMap::new();
    let mut counter_hosts = vec![];
    let mut shift = 0;
    let mut occupied = false;
    let mut deferred_break = None;
    let mut visited = HashSet::new();
    for id in tree.descendants(tree.document()) {
        let (Some(rect), Some(style)) = (l.rects.get(&id), l.styles.get(&id)) else {
            continue;
        };
        let node = tree.get_node(id).ok_or("missing DOM owner")?;
        let Some(tag) = node.as_element() else {
            continue;
        };
        visited.insert(id);
        if style.position_fixed {
            if fixed_nodes.contains(&id) {
                return Err("paged-fixed-content: unsupported nested fixed box".into());
            }
            if style.inset[0].is_none() && style.inset[2].is_none() {
                return Err(
                    "paged-fixed-content: unsupported fixed box without vertical anchor".into(),
                );
            }
            fixed_nodes.insert(id);
            fixed_nodes.extend(tree.descendants(id));
        }
        let is_fixed = fixed_nodes.contains(&id);
        if is_fixed {
            if (!style.position_fixed
                && (style.position.is_some() || style.inset.iter().any(Option::is_some)))
                || style.float.is_some()
                || matches!(
                    tag.local.as_ref(),
                    "img" | "video" | "canvas" | "svg" | "object" | "embed" | "table"
                )
                || style.unretained_paint != 0
            {
                return Err("paged-fixed-content: unsupported fixed descendant".into());
            }
            if [&style.before_pseudo, &style.after_pseudo]
                .into_iter()
                .flatten()
                .any(|pseudo| {
                    pseudo.generated_content.as_ref().is_some_and(|parts| {
                        parts.iter().any(|v| match v {
                            GeneratedContentItem::Counter { name, .. } => {
                                name != "page" && name != "pages"
                            }
                            GeneratedContentItem::Counters { .. } => true,
                            _ => false,
                        })
                    })
                })
            {
                return Err("paged-fixed-content: unsupported counter kind".into());
            }
        }
        let counter = counter_text(style, 1, 1)?.is_some();
        if counter {
            if !is_fixed {
                return Err("unresolved-page-counter: counter outside fixed context".into());
            }
            if !tree.children(id).is_empty()
                || l.ifc_items.contains_key(&id)
                || l.run_ifc_items.contains_key(&id)
                || !l.word_ifc_items.contains_key(&id)
                || (style.before_content.is_some() && style.after_content.is_some())
            {
                return Err("paged-fixed-content: page counters require a dedicated fixed generated text host".into());
            }
            counter_hosts.push(id);
        }
        if is_fixed {
            fixed.push((id, counter));
            continue;
        }
        let top = units(rect.y)?;
        let bottom = group_bottom(l, id, units(rect.y + rect.height)?)?;
        let height = bottom - top;
        if l.table_tracks.run_end(id).is_some() && height > block {
            return Err(format!("{SPAN_ERROR}row group exceeds available page"));
        }
        let trailing_break = deferred_break.is_some_and(|root| !tree.is_descendant(root, id));
        if trailing_break {
            deferred_break = None;
        }
        if l.table_tracks.blocks_break(
            id,
            style.break_before_page || trailing_break,
            style.break_after_page,
        ) {
            return Err(format!("{SPAN_ERROR}forced break inside row group"));
        }
        if (style.break_before_page || trailing_break) && occupied {
            next_page(&mut pages)?;
            shift = units(style.margin.top)? - top;
            occupied = false;
        }
        if style.break_after_page {
            deferred_break = Some(id);
        }
        let local = tag.local.as_ref();
        use crate::dom::print_borders::Borders;
        match style.print_edges.as_deref() {
            Some(Borders::Invalid) => {
                return Err("collapsed-table-borders: unresolved border conflict".into());
            }
            Some(Borders::IntactGrid) if bottom + shift > block => {
                if height > block || !occupied {
                    return Err(
                        "collapsed-table-borders: unsupported split grid without header".into(),
                    );
                }
                next_page(&mut pages)?;
                shift = -top;
                occupied = false;
            }
            _ => {}
        }
        // A whole in-flow container can start outside this fragment even when
        // it has no direct text. Move the parent before its borders are painted;
        // waiting for the first descendant would strand its box on the old page.
        // Table rows still own their break so headers stay with their cells.
        let outside_container = occupied
            && top + shift >= block
            && height > 0
            && height <= block
            && style.position != Some(taffy::Position::Absolute)
            && !matches!(local, "tr" | "td" | "th" | "thead" | "tbody" | "tfoot");
        // Relax only the outer keep-together constraint when no empty page
        // can contain the table. Header grouping, indivisible row bounds
        // and unsupported cell guards still apply.
        let keep_together = style.break_inside_avoid && !(local == "table" && height > block);
        if local == "thead" || local == "tr" {
            let table = tree
                .ancestors(id)
                .into_iter()
                .find(|&a| tree.matches_selector(a, "table").unwrap_or(false))
                .ok_or("row outside table")?;
            if local == "thead" {
                if headers.insert(table, id).is_some() {
                    return Err("multiple table headers".into());
                }
                if height > block {
                    return Err("oversize header".into());
                }
                let group_bottom = first_group_bottom(tree, l, table, id, bottom)?;
                if group_bottom - top > block {
                    return Err("oversize header + row".into());
                }
                if group_bottom + shift > block && occupied {
                    next_page(&mut pages)?;
                    shift = -top;
                    occupied = false;
                }
            } else if bottom + shift > block {
                if tree
                    .ancestors(table)
                    .into_iter()
                    .any(|a| tree.matches_selector(a, "table").unwrap_or(false))
                {
                    return Err("nested table would fragment a row".into());
                }
                next_page(&mut pages)?;
                let mut start = 0;
                if let Some(&head) = headers.get(&table) {
                    if tree.is_descendant(head, id) {
                        return Err("oversize header".into());
                    }
                    let hr = l.rects[&head];
                    let origin = units(hr.y)?;
                    start = units(hr.y + hr.height)? - origin;
                    if start + height > block {
                        return Err("oversize header + row".into());
                    }
                    for owner in std::iter::once(head).chain(tree.descendants(head)) {
                        if l.rects.contains_key(&owner) && l.styles.contains_key(&owner) {
                            pages.last_mut().unwrap().push(Fragment {
                                owner,
                                shift: -origin,
                                fixed: false,
                                generated: None,
                                lines: None,
                            });
                        }
                    }
                } else if height > block {
                    return Err("oversize row".into());
                }
                shift = start - top;
                occupied = false;
            }
        } else if bottom + shift > block
            && l.ifc_items.contains_key(&id)
            && !l.run_ifc_items.contains_key(&id)
            && !l.word_ifc_items.contains_key(&id)
            && plain_flow(tree, l, id, height > block)
            && l.text_engine.line_boxes(l.ifc_items[&id]).nth(1).is_some()
        {
            shift = fragment_lines(&mut pages, l, id, block, shift, occupied)?;
            occupied = true;
            continue;
        } else if (outside_container || keep_together || owns_text(l, id) || local == "img")
            && bottom + shift > block
        {
            if height > block
                || !occupied
                || tree
                    .ancestors(id)
                    .into_iter()
                    .any(|a| tree.matches_selector(a, "tr").unwrap_or(false))
            {
                return Err("unsplittable print box".into());
            }
            next_page(&mut pages)?;
            shift = -top;
            occupied = false;
        }
        if owns_text(l, id) || local == "img" {
            if top + shift < 0 || bottom + shift > block {
                return Err("out-of-page text box".into());
            }
            occupied = true;
        }
        pages.last_mut().unwrap().push(Fragment {
            owner: id,
            shift,
            fixed: false,
            generated: None,
            lines: None,
        });
    }
    validate_rowspans(tree, l, &pages)?;
    if l.ifc_items
        .keys()
        .chain(l.run_ifc_items.keys())
        .chain(l.word_ifc_items.keys())
        .any(|id| !visited.contains(id))
    {
        return Err("unplaced shaped item".into());
    }
    let total = pages.len() as i32;
    if fixed.len().saturating_mul(pages.len()) > 1_000_000 {
        return Err("fixed fragment budget exceeded".into());
    }
    for (i, owners) in pages.iter_mut().enumerate() {
        for &(owner, counter) in &fixed {
            let generated = if counter {
                let style = &l.styles[&owner];
                // An inline host's placeholder rect is an ink box, not its
                // available line. For an isolated counter, the containing
                // block owns alignment and the full content-box line width.
                let line_owner = if style.display == crate::Display::Inline {
                    let parent = tree
                        .ancestors(owner)
                        .first()
                        .copied()
                        .filter(|p| {
                            fixed_nodes.contains(p)
                                && l.rects.contains_key(p)
                                && l.styles
                                    .get(p)
                                    .is_some_and(|s| s.display == crate::Display::Block)
                        })
                        .ok_or("paged-fixed-content: no counter line owner")?;
                    if tree.children(parent).into_iter().any(|s| {
                        s != owner
                            && !tree.get_node(s).is_some_and(|n| {
                                n.is_text() && tree.text_content(s).trim().is_empty()
                            })
                    }) || style.padding != crate::Edges::default()
                        || style.border != crate::Edges::default()
                        || style.margin != crate::Edges::default()
                    {
                        return Err(
                            "paged-fixed-content: counter shares or decorates an inline line"
                                .into(),
                        );
                    }
                    parent
                } else {
                    owner
                };
                let rect = &l.rects[&line_owner];
                let line_style = &l.styles[&line_owner];
                let text = counter_text(style, i as i32 + 1, total)?
                    .ok_or("paged-fixed-content: missing page counter")?;
                let ix = l
                    .text_engine
                    .push_generated_text(&text, style)
                    .ok_or("paged-fixed-content: unshapable page counter")?;
                let (width, height) = l.text_engine.measure_word(ix);
                let available = inline::content_width(rect, line_style);
                let content_height = rect.height
                    - line_style.border.top
                    - line_style.border.bottom
                    - line_style.padding.top
                    - line_style.padding.bottom;
                if width > available + 0.02 || height > content_height + 0.02 {
                    return Err("paged-fixed-content: page counter would reflow its box".into());
                }
                l.text_engine.finalize(
                    ix,
                    inline::content_origin(rect, line_style),
                    available,
                    None,
                );
                Some(ix)
            } else {
                None
            };
            owners.push(Fragment {
                owner,
                shift: 0,
                fixed: true,
                generated,
                lines: None,
            });
        }
    }
    Ok(Plan {
        pages,
        counter_hosts,
    })
}
