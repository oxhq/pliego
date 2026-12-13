// Export shaped LTR glyphs before mask rasterization, limited to this proof.
#[derive(Debug)]
pub struct ProofGlyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    pub start: u32,
    pub end: u32,
}
#[derive(Debug)]
pub struct ProofRun {
    /// Exact innermost author owner for retained inline bytes. The IFC
    /// continues to supply the paint rank, which is a different identity.
    pub inline_owner: Option<NodeId>,
    pub text: String,
    pub size: f32,
    pub color: [u8; 4],
    pub glyphs: Vec<ProofGlyph>,
    pub bytes: std::sync::Arc<[u8]>,
    pub face_index: u32,
}
impl TextEngine {
    pub(crate) fn line_boxes(&self, idx: usize) -> impl Iterator<Item = (f32, f32)> + '_ {
        let item = &self.items[idx];
        item.buffer.layout_runs().map(move |r| {
            (
                item.origin.1 + r.line_top,
                item.origin.1 + r.line_top + r.line_height,
            )
        })
    }
    pub fn proof_runs(
        &self,
        idx: usize,
        lines: Option<(usize, usize)>,
        semantic_owners: bool,
    ) -> Vec<ProofRun> {
        let item = &self.items[idx];
        assert!(
            item.marker.is_none()
                && item.clip.is_none()
                && item.clip_fills.is_empty()
                && item.variation_sets.is_empty(),
            "unsupported clipping/ellipsis/variations"
        );
        let starts = item
            .owner_text
            .as_deref()
            .filter(|_| !item.relative_owner_ranges.is_empty() || !item.boundary_events.is_empty())
            .map(|source| source_line_starts(&item.buffer, source))
            .unwrap_or_default();
        let mut runs: Vec<ProofRun> = vec![];
        // A new DOM owner may start a retained semantic run but must not
        // clone a full font file for every span in the same shaped item.
        let mut faces = std::collections::HashMap::new();
        let (from, to) = lines.unwrap_or((0, usize::MAX));
        // Look behind across a page cut without shaping or emitting an extra
        // glyph. A soft wrap may discard a single source space from the ink.
        let mut previous_end = from.checked_sub(1).and_then(|line| {
            let run = item.buffer.layout_runs().nth(line)?;
            let last = run.glyphs.last()?;
            Some((run.line_i, line, last.start, last.end))
        });
        for (line_index, run) in item
            .buffer
            .layout_runs()
            .enumerate()
            .skip(from)
            .take(to - from)
        {
            let line_source_start = starts.get(run.line_i).copied().unwrap_or(0);
            // Collector::record_text appends outer-to-inner ranges for
            // each contiguous piece in byte order. The last range covering
            // a cluster is therefore its innermost native DOM owner. This
            // keeps existing shaping and never searches labels or geometry.
            let source_owner = |from: usize, to: usize| {
                if !semantic_owners || item.owner_ranges.is_empty() {
                    return None;
                }
                let start = line_source_start + from;
                let end = line_source_start + to;
                let ranges = &item.owner_ranges;
                let next = ranges.partition_point(|entry| entry.start <= start);
                let owner = ranges.get(..next)?.last()?;
                (owner.start <= start && start < owner.end && end <= owner.end)
                    .then_some(owner.owner)
            };
            // A visual line can change face, size or color inside a span.
            // Retain those boundaries without shaping a second time.
            for group in run.glyphs.chunk_by(|a, b| {
                a.font_id == b.font_id
                    && a.font_size == b.font_size
                    && a.color_opt == b.color_opt
                    && source_owner(a.start, a.end) == source_owner(b.start, b.end)
            }) {
                let first = &group[0];
                let (bytes, face_index) = faces
                    .entry(first.font_id)
                    .or_insert_with(|| {
                        self.font_system
                            .db()
                            .with_face_data(first.font_id, |bytes, index| {
                                (std::sync::Arc::<[u8]>::from(bytes), index)
                            })
                            .expect("retained face data")
                    })
                    .clone();
                let line_offset = if line_index == 0 {
                    item.first_line_offset
                } else {
                    0.
                };
                let (line_start, line_source_end) =
                    visual_line_source_bounds(item, &run, line_source_start);
                let inline_alignment = line_edge_alignment_shift(item, line_start, line_source_end);
                let mut glyphs = vec![];
                let inline_owner = source_owner(first.start, first.end);
                // Bind a proven soft-wrap separator to the following cluster.
                // Never infer a space across paragraphs, owner boundaries,
                // line gaps, or explicit breaks. Leave all glyph geometry intact.
                let start = match previous_end {
                    Some((paragraph, line, before, end))
                        if paragraph == run.line_i
                            && line + 1 == line_index
                            && run.text.get(end..first.start) == Some(" ")
                            && source_owner(before, end) == inline_owner
                            && source_owner(end, first.start) == inline_owner => end,
                    _ => first.start,
                };
                let mut end = first.start;
                for glyph in group {
                    assert!(
                        !glyph.level.is_rtl()
                            && !glyph.font_is_variable
                            && glyph.font_id == first.font_id
                            && glyph.font_size == first.font_size
                            && glyph.color_opt == first.color_opt
                            && glyph.glyph_id != 0
                            && glyph.cache_key_flags.is_empty()
                            && glyph.metadata & META_DECORATIONS == 0,
                        "unsupported shaping or missing glyph: {:?} {:?}",
                        run.text,
                        glyph
                    );
                    let mut relative = glyph_relative_offset(
                        &item.relative_owner_ranges,
                        line_source_start,
                        glyph.start,
                        glyph.end,
                    );
                    relative.0 += inline_alignment
                        + line_advance_before_text(
                            item,
                            line_source_start + glyph.start,
                            line_start,
                            line_source_end,
                        );
                    // Paint math before physical pixel hinting. No second shaping pass.
                    let x = item.origin.0
                        + line_offset
                        + relative.0
                        + glyph.x
                        + glyph.font_size * glyph.x_offset;
                    let y = item.origin.1 + run.line_y + relative.1 + glyph.y
                        - glyph.font_size * glyph.y_offset;
                    assert!(glyph.start >= start && glyph.end >= end && glyph.start <= end);
                    glyphs.push(ProofGlyph {
                        id: u32::from(glyph.glyph_id),
                        x,
                        y,
                        advance: glyph.w,
                        start: if glyph.start == first.start {
                            0
                        } else {
                            (glyph.start - start) as u32
                        },
                        end: (glyph.end - start) as u32,
                    });
                    end = glyph.end;
                }
                let color = first
                    .color_opt
                    .map(|c| [c.r(), c.g(), c.b(), c.a()])
                    .unwrap_or([0, 0, 0, 255]);
                previous_end = Some((run.line_i, line_index, group.last().unwrap().start, end));
                runs.push(ProofRun {
                    inline_owner,
                    text: run.text[start..end].to_string(),
                    size: first.font_size,
                    color,
                    glyphs,
                    bytes,
                    face_index,
                });
            }
        }
        runs
    }
}
