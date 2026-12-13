//! Track paint belongs to a *cell* in the document display list. Keep the
//! column selected by grid placement, not its DOM sibling index: an earlier
//! rowspan, colspan or display:none cell changes that index.
use super::{DomTree, HashMap, HashSet, NodeId, rendered_parent};

#[derive(Default)]
pub(crate) struct TableTracks {
    by_cell: HashMap<NodeId, [Option<NodeId>; 4]>,
    sources: HashSet<NodeId>,
    // Grid-resolved first and last row, keyed by the native spanning cell.
    // A span of zero and an overlong span have already been clipped to their
    // row group by the time these reach the pagination boundary.
    spans: HashMap<NodeId, (NodeId, NodeId)>,
    // Only the first row of each transitively overlapping run is a break site.
    run_ends: HashMap<NodeId, NodeId>,
    // Forced row boundaries may not fracture the run. These flags are for
    // the interior seam, independent of whether earlier rows have ink.
    blocked_breaks: HashMap<NodeId, (bool, bool)>,
}

impl TableTracks {
    pub(super) fn retain(
        &mut self,
        tree: &DomTree,
        table: NodeId,
        rows: &[(NodeId, usize)],
        columns: &[NodeId],
        cells: &[(NodeId, usize, usize, usize, usize)],
        ncols: usize,
    ) {
        let mut tracks = Vec::with_capacity(ncols);
        for &column in columns {
            if tracks.len() == ncols {
                break;
            }
            let parent = rendered_parent(tree, column).filter(|&id| id != table);
            let span = tree
                .borrow_node(column)
                .and_then(|node| node.get_attribute("span")?.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 1000);
            let pair = if tree.with_node(column, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_ref() == "colgroup")
            }) == Some(true)
            {
                (Some(column), None)
            } else {
                (parent, Some(column))
            };
            tracks.resize((tracks.len() + span).min(ncols), pair);
        }
        // Placement visits cells in row order, so a sweep unites overlapping
        // rowspans in O(cells) without a second occupancy grid or DOM scan.
        let mut run: Option<(usize, usize)> = None;
        for &(cell, row, col, span, _) in cells {
            if span > 1 {
                let end = row + span - 1;
                self.spans.insert(cell, (rows[row].0, rows[end].0));
                run = Some(match run {
                    Some((start, last)) if row <= last => (start, last.max(end)),
                    Some((start, last)) => {
                        self.retain_run(rows, start, last);
                        (row, end)
                    }
                    None => (row, end),
                });
            }
            let row = rows[row].0;
            let group = rendered_parent(tree, row).filter(|&id| id != table);
            let (colgroup, column) = tracks.get(col).copied().unwrap_or_default();
            let sources = [colgroup, column, group, Some(row)];
            self.sources.extend(sources.into_iter().flatten());
            self.by_cell.insert(cell, sources);
        }
        if let Some((start, last)) = run {
            self.retain_run(rows, start, last);
        }
    }

    fn retain_run(&mut self, rows: &[(NodeId, usize)], start: usize, last: usize) {
        self.run_ends.insert(rows[start].0, rows[last].0);
        for (offset, &(row, _)) in rows[start..=last].iter().enumerate() {
            self.blocked_breaks
                .insert(row, (offset > 0, offset < last - start));
        }
    }

    pub(crate) fn blocks_break(&self, row: NodeId, before: bool, after: bool) -> bool {
        self.blocked_breaks
            .get(&row)
            .is_some_and(|&(interior_before, interior_after)| {
                (before && interior_before) || (after && interior_after)
            })
    }

    pub(crate) fn span_rows(&self, cell: NodeId) -> Option<(NodeId, NodeId)> {
        self.spans.get(&cell).copied()
    }

    pub(crate) fn run_end(&self, row: NodeId) -> Option<NodeId> {
        self.run_ends.get(&row).copied()
    }

    pub(crate) fn is_source(&self, node: NodeId) -> bool {
        self.sources.contains(&node)
    }

    pub(crate) fn layers(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.by_cell
            .get(&node)
            .into_iter()
            .flatten()
            .copied()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use crate::{DocumentPaint, document_paint, layout_dom};
    use obscura_dom::tree_sink::parse_html;

    #[test]
    fn backgrounds_follow_logical_tracks_not_sibling_position() {
        let tree = parse_html(
            r#"<style>
          table { width:180px; table-layout:fixed; border-spacing:2px }
          colgroup { background-color:#111 } col { background-color:#222 }
          col:last-child { background-color:#333 } tbody { background-color:#444 }
          tr { background-color:#555 } td { background-color:#666; height:30px }
          </style><table><colgroup><col span=2><col></colgroup><tbody>
          <tr><td colspan=2 rowspan=2>A</td><td>B</td></tr>
          <tr><td style="display:none">Z</td><td id="last">C</td></tr></tbody></table>"#,
        );
        let laid = layout_dom(&tree, (640., 480.));
        let last = tree.get_element_by_id("last").unwrap();
        let fills: Vec<_> = document_paint(&tree, &laid)
            .unwrap()
            .into_iter()
            .filter_map(|item| match item {
                DocumentPaint::Solid { node, bounds, rgba } if node == last => {
                    let r = laid.rects[&last];
                    assert_eq!(
                        (bounds.x, bounds.y, bounds.width, bounds.height),
                        (r.x, r.y, r.width, r.height)
                    );
                    Some(rgba[0])
                }
                _ => None,
            })
            .collect();
        assert_eq!(fills, [0x11, 0x33, 0x44, 0x55, 0x66]);
    }
}
