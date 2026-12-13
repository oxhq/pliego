//! Print-only collapsed-border subsets. Resolve shared width *before*
//! intrinsic sizing and shaping. Draw a winning edge once, after cell fills,
//! with the original cell as its fragment / repeated-header owner.
use super::{DomTree, HashMap, NodeId, collect_table_rows, rendered_children};
use crate::{BorderStyle, Display, Edges, LayoutStyle};

type Styles = HashMap<NodeId, LayoutStyle>;

#[derive(Clone, Debug)]
pub(crate) enum Borders {
    Invalid,
    IntactGrid,
    Cell,
    Draw(Vec<Stroke>),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stroke {
    pub first: NodeId,
    pub last: NodeId,
    pub thickness: f32,
    pub rgba: [u8; 4],
    pub grid: bool,
    pub top: bool,
}

#[derive(Clone, Copy)]
struct Cell {
    id: NodeId,
    span: usize,
    width: f32,
    color: [u8; 4],
    grid: bool,
    above: (f32, [u8; 4]),
}
fn cell(tree: &DomTree, style: &LayoutStyle, id: NodeId) -> Result<Cell, ()> {
    let n = tree.get_node(id).ok_or(())?;
    if n.get_attribute("rowspan").is_some() {
        return Err(());
    }
    let span = n
        .get_attribute("colspan")
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|_| ())?
        .unwrap_or(1);
    if !(1..=1000).contains(&span) {
        return Err(());
    }
    let b = style.border;
    let grid = b.left > 0. || b.right > 0.;
    if grid && (span != 1 || b.top != b.bottom || b.left != b.bottom || b.right != b.bottom) {
        return Err(());
    }
    let colors = style.border_model.colors.map(|c| {
        c.or(style.border_color)
            .or(style.color)
            .unwrap_or([0, 0, 0, 255])
    });
    let kinds = style.border_model.styles;
    if b.top > 0. && (kinds.top != BorderStyle::Solid || !matches!(colors.top[3], 0 | 255)) {
        return Err(());
    }
    if b.bottom > 0. && (kinds.bottom != BorderStyle::Solid || !matches!(colors.bottom[3], 0 | 255))
    {
        return Err(());
    }
    if grid
        && ([kinds.left, kinds.right, kinds.top]
            .iter()
            .any(|k| *k != BorderStyle::Solid)
            || [colors.left, colors.right, colors.top]
                .iter()
                .any(|c| *c != colors.bottom))
    {
        return Err(());
    }
    Ok(Cell {
        id,
        span,
        above: (b.top, colors.top),
        width: b.bottom,
        color: colors.bottom,
        grid,
    })
}

pub(crate) fn resolve(tree: &DomTree, styles: &mut Styles) {
    let tables: Vec<_> = styles
        .iter()
        .filter_map(|(&id, s)| {
            (s.border_collapse == Some(true)
                && s.display != Display::None
                && tree
                    .get_node(id)
                    .is_some_and(|n| n.as_element().is_some_and(|e| e.local.as_ref() == "table")))
            .then_some(id)
        })
        .collect();
    for table in tables {
        if resolve_table(tree, styles, table).is_err() {
            styles.get_mut(&table).unwrap().print_edges = Some(Box::new(Borders::Invalid));
        }
    }
}

fn resolve_table(tree: &DomTree, styles: &mut Styles, table: NodeId) -> Result<(), ()> {
    let mut row_ids = Vec::new();
    collect_table_rows(tree, table, styles, &mut row_ids);
    let mut rows = Vec::new();
    let mut first_rule = None;
    for (row, _) in row_ids {
        let mut cells = Vec::new();
        for id in rendered_children(tree, row) {
            let Some(style) = styles.get(&id) else {
                continue;
            };
            if style.display == Display::None
                || !tree.get_node(id).is_some_and(|n| {
                    n.as_element()
                        .is_some_and(|e| matches!(e.local.as_ref(), "td" | "th"))
                })
            {
                continue;
            }
            let c = cell(tree, style, id)?;
            if c.width > 0. || c.above.0 > 0. {
                first_rule.get_or_insert(c);
            }
            cells.push(c);
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    let Some(rule) = first_rule else {
        return Ok(());
    };
    let mut strokes = Vec::new();
    let mut edges = Vec::new();
    if rule.grid {
        let col_count = rows[0].len();
        for (i, row) in rows.iter().enumerate() {
            if row.len() != col_count {
                return Err(());
            }
            for (j, c) in row.iter().enumerate() {
                if !c.grid || c.width != rule.width || c.color != rule.color {
                    return Err(());
                }
                let w = c.width;
                edges.push((
                    c.id,
                    Edges {
                        top: if i == 0 { w } else { w / 2. },
                        bottom: if i + 1 == rows.len() { w } else { w / 2. },
                        left: if j == 0 { w } else { w / 2. },
                        right: if j + 1 == col_count { w } else { w / 2. },
                    },
                ));
                strokes.push(Stroke {
                    first: c.id,
                    last: c.id,
                    thickness: w,
                    rgba: c.color,
                    grid: true,
                    top: false,
                });
            }
        }
        let has_head = rendered_children(tree, table).into_iter().any(|id| {
            tree.get_node(id)
                .is_some_and(|n| n.as_element().is_some_and(|e| e.local.as_ref() == "thead"))
        });
        if !has_head && rule.color[3] != 0 {
            styles.get_mut(&table).unwrap().print_edges = Some(Box::new(Borders::IntactGrid));
        }
    } else {
        // At a shared rule the thicker edge wins, with equal widths
        // resolved in favour of the upper cell. Both rows consume half the
        // same width; emit once, with the preceding row as fragment owner.
        let mut previous = Vec::new();
        let mut budget = 1_000_000usize;
        for (i, row) in rows.iter().enumerate() {
            let count: usize = row.iter().map(|c| c.span).sum();
            budget = budget.checked_sub(count).ok_or(())?;
            if i == 0 {
                previous = row
                    .iter()
                    .flat_map(|c| std::iter::repeat_n(c.above, c.span))
                    .collect();
                horizontal(row, &previous, true, &mut strokes)?;
            }
            let mut next = Vec::with_capacity(count);
            for c in row {
                if c.grid {
                    return Err(());
                }
                next.extend(std::iter::repeat_n((c.width, c.color), c.span));
            }
            if let Some(below) = rows.get(i + 1) {
                let mut col = 0;
                for lower in below {
                    for _ in 0..lower.span {
                        let active = next.get_mut(col).ok_or(())?;
                        if lower.above.0 > active.0 {
                            *active = lower.above;
                        }
                        col += 1;
                    }
                }
                if col != count {
                    return Err(());
                }
            }
            horizontal(row, &next, false, &mut strokes)?;
            let mut col = 0;
            for c in row {
                let end = col + c.span;
                let before = uniform(&previous[col..end])?;
                let after = uniform(&next[col..end])?;
                edges.push((
                    c.id,
                    Edges {
                        top: if i == 0 { before.0 } else { before.0 / 2. },
                        bottom: after.0 / 2.,
                        left: 0.,
                        right: 0.,
                    },
                ));
                col = end;
            }
            previous = next;
        }
    }
    let end = edges.last().ok_or(())?.0;
    for (id, border) in edges {
        let style = styles.get_mut(&id).ok_or(())?;
        style.border = border;
        style.print_edges = Some(Box::new(Borders::Cell));
    }
    styles.get_mut(&end).unwrap().print_edges = Some(Box::new(Borders::Draw(strokes)));
    Ok(())
}

type Rule = (f32, [u8; 4]);

fn uniform(span: &[Rule]) -> Result<Rule, ()> {
    let &first = span.first().ok_or(())?;
    if span
        .iter()
        .any(|r| r.0 != first.0 || (r.0 > 0. && r.1 != first.1))
    {
        return Err(());
    }
    Ok(first)
}

// Keep partial rules partial, coalesce adjacent cells, and reject a seam
// with mixed winners rather than painting across an invisible segment.
fn horizontal(
    row: &[Cell],
    rules: &[Rule],
    top: bool,
    strokes: &mut Vec<Stroke>,
) -> Result<(), ()> {
    let mut winner = None;
    let mut continuing = false;
    let mut col = 0;
    for c in row {
        let (thickness, rgba) = uniform(&rules[col..col + c.span])?;
        col += c.span;
        if thickness == 0. {
            continuing = false;
            continue;
        }
        if winner
            .replace((thickness, rgba))
            .is_some_and(|old| old != (thickness, rgba))
        {
            return Err(());
        }
        if continuing {
            strokes.last_mut().ok_or(())?.last = c.id;
        } else {
            strokes.push(Stroke {
                first: c.id,
                last: c.id,
                thickness,
                rgba,
                grid: false,
                top,
            });
        }
        continuing = true;
    }
    Ok(())
}
