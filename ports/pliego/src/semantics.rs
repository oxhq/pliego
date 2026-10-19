/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
//! Internal author semantics; admitting this model is not a conformance result.
use crate::{DocumentScene, Operation};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
pub const MAX_SEMANTIC_DEPTH: usize = 64;
pub const MAX_SEMANTIC_NODES: usize = 16_384;
pub const MAX_SEMANTIC_REFERENCES: usize = 262_144;
pub const MAX_SEMANTIC_STRING_BYTES: usize = 8_192;
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SemanticContentRef {
    pub page_index: usize,
    pub operation_index: usize,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticListNumbering {
    None,
    Unordered,
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticTableScope {
    Row,
    Column,
    Both,
}
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SemanticRole {
    Heading {
        level: u8,
    },
    Paragraph,
    Figure {
        alt: String,
    },
    List {
        numbering: SemanticListNumbering,
    },
    ListItem,
    ListLabel,
    ListBody,
    Table,
    TableRow {
        group: u32,
    },
    TableHeader {
        scope: SemanticTableScope,
        headers: Vec<u32>,
        row_span: u32,
        col_span: u32,
    },
    TableData {
        headers: Vec<u32>,
        row_span: u32,
        col_span: u32,
    },
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum SemanticItem {
    Child(u32),
    Content(SemanticContentRef),
}
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SemanticNode {
    pub id: u32,
    pub parent: Option<u32>,
    pub role: SemanticRole,
    pub items: Vec<SemanticItem>,
}
impl SemanticNode {
    pub fn content(&self) -> impl Iterator<Item = SemanticContentRef> + '_ {
        self.items.iter().filter_map(|item| match item {
            SemanticItem::Content(reference) => Some(*reference),
            _ => None,
        })
    }
    pub fn children(&self) -> impl Iterator<Item = u32> + '_ {
        self.items.iter().filter_map(|item| match item {
            SemanticItem::Child(id) => Some(*id),
            _ => None,
        })
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum SemanticArtifactKind {
    DecorativeImage,
    RepeatedTableHeader {
        original: SemanticContentRef,
        header: u32,
    },
    Decoration,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SemanticArtifact {
    pub reference: SemanticContentRef,
    pub kind: SemanticArtifactKind,
}
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentSemantics {
    pub title: String,
    pub language: String,
    pub nodes: Vec<SemanticNode>,
    pub artifacts: Vec<SemanticArtifact>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SemanticError(pub &'static str);
impl fmt::Display for SemanticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for SemanticError {}
/// Deliberately narrow, well-formed BCP47 subset: primary language, optional
/// script/region, and variants. Extlangs, extensions, private-use and grandfathered
/// tags are unimplemented rather than accepted by an incomplete grammar.
fn supported_language(value: &str) -> bool {
    let mut parts = value.split('-').peekable();
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(2..=8).contains(&primary.len()) || !primary.bytes().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    if parts
        .peek()
        .is_some_and(|part| part.len() == 4 && part.bytes().all(|c| c.is_ascii_alphabetic()))
    {
        parts.next();
    }
    if parts.peek().is_some_and(|part| {
        (part.len() == 2 && part.bytes().all(|c| c.is_ascii_alphabetic()))
            || (part.len() == 3 && part.bytes().all(|c| c.is_ascii_digit()))
    }) {
        parts.next();
    }
    let mut variants = HashSet::new();
    parts.all(|part| {
        ((5..=8).contains(&part.len()) || (part.len() == 4 && part.as_bytes()[0].is_ascii_digit()))
            && part.bytes().all(|c| c.is_ascii_alphanumeric())
            && variants.insert(part.to_ascii_lowercase())
    })
}

impl DocumentSemantics {
    pub fn validate(&self, scene: &DocumentScene) -> Result<(), SemanticError> {
        if self.title.trim().is_empty() || self.title.len() > MAX_SEMANTIC_STRING_BYTES {
            return Err(SemanticError("missing or oversized document title"));
        }
        if self.language.len() > 63 || !supported_language(&self.language) {
            return Err(SemanticError(
                "missing, invalid, or unsupported document language",
            ));
        }
        if self.nodes.is_empty() || self.nodes.len() > MAX_SEMANTIC_NODES {
            return Err(SemanticError("semantic node budget or empty document"));
        }
        let references = self
            .nodes
            .iter()
            .try_fold(self.artifacts.len(), |count, node| {
                count.checked_add(node.items.len())
            })
            .ok_or(SemanticError("semantic reference budget"))?;
        if references > MAX_SEMANTIC_REFERENCES {
            return Err(SemanticError("semantic reference budget"));
        }
        let mut content_owner = HashMap::new();
        let mut owned = HashSet::new();
        let mut children = HashSet::new();
        let mut table_for = HashMap::new();
        let mut depths = Vec::with_capacity(self.nodes.len());
        for (index, node) in self.nodes.iter().enumerate() {
            if node.id as usize != index {
                return Err(SemanticError("semantic IDs must be dense logical ordinals"));
            }
            if node.parent.is_some_and(|id| id >= node.id) {
                return Err(SemanticError("semantic parent must precede child"));
            }
            let depth = node.parent.map_or(1usize, |id| depths[id as usize] + 1);
            if depth > MAX_SEMANTIC_DEPTH {
                return Err(SemanticError("semantic depth budget"));
            }
            depths.push(depth);
            if let SemanticRole::Heading { level } = &node.role {
                if !(1..=6).contains(level) {
                    return Err(SemanticError("unsupported heading level"));
                }
            }
            if let SemanticRole::Figure { alt } = &node.role {
                if alt.trim().is_empty() || alt.len() > MAX_SEMANTIC_STRING_BYTES {
                    return Err(SemanticError(
                        "figure requires authored nonempty bounded alternative",
                    ));
                }
            }
            let mut last_child = None;
            for item in &node.items {
                match *item {
                    SemanticItem::Child(id) => {
                        let child = self
                            .nodes
                            .get(id as usize)
                            .ok_or(SemanticError("child outside semantic graph"))?;
                        if id <= node.id
                            || child.parent != Some(node.id)
                            || !children.insert(id)
                            || last_child.is_some_and(|previous| previous >= id)
                        {
                            return Err(SemanticError(
                                "invalid or unordered semantic child ownership",
                            ));
                        }
                        last_child = Some(id);
                        if !allowed_child(&node.role, &child.role) {
                            return Err(SemanticError("invalid semantic role hierarchy"));
                        }
                    },
                    SemanticItem::Content(reference) => {
                        if !owned.insert(reference) {
                            return Err(SemanticError("semantic content has multiple owners"));
                        }
                        content_owner.insert(reference, node.id);
                        let operation = operation_at(scene, reference)?;
                        let allowed = match &node.role {
                            SemanticRole::Figure { .. } => {
                                matches!(operation, Operation::Image { .. })
                            },
                            SemanticRole::Heading { .. }
                            | SemanticRole::Paragraph
                            | SemanticRole::ListLabel
                            | SemanticRole::ListBody
                            | SemanticRole::TableHeader { .. }
                            | SemanticRole::TableData { .. } => {
                                matches!(operation,Operation::Text{text,glyphs,..} if !text.is_empty() && !glyphs.is_empty())
                            },
                            _ => false,
                        };
                        if !allowed {
                            return Err(SemanticError(
                                "semantic content incompatible with author role",
                            ));
                        }
                    },
                }
            }
            if node.parent.is_none()
                && matches!(
                    node.role,
                    SemanticRole::ListItem
                        | SemanticRole::ListLabel
                        | SemanticRole::ListBody
                        | SemanticRole::TableRow { .. }
                        | SemanticRole::TableHeader { .. }
                        | SemanticRole::TableData { .. }
                )
            {
                return Err(SemanticError("orphan structural semantic role"));
            }
            if node.parent.is_some() && !children.contains(&node.id) {
                return Err(SemanticError("semantic parent does not own child"));
            }
            if matches!(
                node.role,
                SemanticRole::Heading { .. }
                    | SemanticRole::Paragraph
                    | SemanticRole::Figure { .. }
                    | SemanticRole::ListLabel
            ) && node.items.is_empty()
            {
                return Err(SemanticError("semantic leaf has no content"));
            }
            if let SemanticRole::List { numbering } = node.role {
                if node.items.is_empty() {
                    return Err(SemanticError("empty list is not implemented"));
                }
                for id in node.children() {
                    let li = &self.nodes[id as usize];
                    let roles = li
                        .children()
                        .map(|id| &self.nodes[id as usize].role)
                        .collect::<Vec<_>>();
                    if !matches!(
                        roles.as_slice(),
                        [SemanticRole::ListBody]
                            | [SemanticRole::ListLabel, SemanticRole::ListBody]
                    ) {
                        return Err(SemanticError("list item must order label then body"));
                    }
                    if numbering == SemanticListNumbering::None && roles.len() == 2 {
                        return Err(SemanticError("labeled list requires numbering"));
                    }
                }
            }
        }
        let mut preorder = self
            .nodes
            .iter()
            .rev()
            .filter_map(|node| node.parent.is_none().then_some(node.id))
            .collect::<Vec<_>>();
        let mut expected = 0usize;
        while let Some(id) = preorder.pop() {
            if id as usize != expected {
                return Err(SemanticError("semantic graph is not logical preorder"));
            }
            expected += 1;
            let child_ids = self.nodes[id as usize].children().collect::<Vec<_>>();
            preorder.extend(child_ids.into_iter().rev());
        }
        if expected != self.nodes.len() {
            return Err(SemanticError("semantic graph is disconnected"));
        }
        for node in &self.nodes {
            if matches!(node.role, SemanticRole::Table) {
                self.validate_table(node, &mut table_for)?;
            }
        }
        // Header references must target actual TH nodes in the same table. IDs
        // are semantic ordinals, never author strings or paint coordinates.
        let mut edges = HashMap::<u32, Vec<u32>>::new();
        let mut header_count = 0usize;
        for node in &self.nodes {
            let headers = match &node.role {
                SemanticRole::TableHeader { headers, .. }
                | SemanticRole::TableData { headers, .. } => headers,
                _ => continue,
            };
            header_count = header_count
                .checked_add(headers.len())
                .ok_or(SemanticError("table header reference budget"))?;
            if header_count > MAX_SEMANTIC_REFERENCES {
                return Err(SemanticError("table header reference budget"));
            }
            let mut unique = HashSet::new();
            for &id in headers {
                if id == node.id
                    || !unique.insert(id)
                    || !matches!(
                        self.nodes.get(id as usize).map(|n| &n.role),
                        Some(SemanticRole::TableHeader { .. })
                    )
                    || table_for.get(&id) != table_for.get(&node.id)
                {
                    return Err(SemanticError("invalid table header association"));
                }
            }
            if matches!(node.role, SemanticRole::TableHeader { .. }) {
                edges.insert(node.id, headers.clone());
            }
        }
        let mut incoming = edges
            .keys()
            .map(|&id| (id, 0usize))
            .collect::<HashMap<_, _>>();
        for references in edges.values() {
            for id in references {
                *incoming
                    .get_mut(id)
                    .ok_or(SemanticError("missing header graph node"))? += 1;
            }
        }
        let mut ready = incoming
            .iter()
            .filter_map(|(&id, &count)| (count == 0).then_some(id))
            .collect::<Vec<_>>();
        let mut visited = 0usize;
        while let Some(id) = ready.pop() {
            visited += 1;
            for target in &edges[&id] {
                let count = incoming.get_mut(target).unwrap();
                *count -= 1;
                if *count == 0 {
                    ready.push(*target);
                }
            }
        }
        if visited != edges.len() {
            return Err(SemanticError("cyclic table header association"));
        }
        for artifact in &self.artifacts {
            if !owned.insert(artifact.reference) {
                return Err(SemanticError("semantic content has multiple owners"));
            }
            let operation = operation_at(scene, artifact.reference)?;
            let allowed = match artifact.kind {
                SemanticArtifactKind::DecorativeImage => {
                    matches!(operation, Operation::Image { .. })
                },
                SemanticArtifactKind::RepeatedTableHeader { original, header } => {
                    let mut owner = content_owner.get(&original).copied();
                    let mut belongs = false;
                    while let Some(id) = owner {
                        if id == header {
                            belongs = true;
                            break;
                        }
                        owner = self.nodes[id as usize].parent;
                    }
                    if !belongs
                        || !matches!(
                            self.nodes.get(header as usize).map(|n| &n.role),
                            Some(SemanticRole::TableHeader { .. })
                        )
                        || original == artifact.reference
                        || artifact.reference.page_index <= original.page_index
                    {
                        false
                    } else {
                        same_repeated_header(operation, operation_at(scene, original)?)
                    }
                },
                SemanticArtifactKind::Decoration => matches!(operation, Operation::Path { .. }),
            };
            if !allowed {
                return Err(SemanticError("artifact kind does not match operation"));
            }
        }
        let count = scene
            .pages
            .iter()
            .try_fold(0usize, |n, page| n.checked_add(page.operations.len()))
            .ok_or(SemanticError("scene operation count overflow"))?;
        if count != owned.len() {
            return Err(SemanticError("scene content has no semantic owner"));
        }
        Ok(())
    }
    fn validate_table(
        &self,
        table: &SemanticNode,
        table_for: &mut HashMap<u32, u32>,
    ) -> Result<(), SemanticError> {
        let rows = table
            .children()
            .map(|id| &self.nodes[id as usize])
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return Err(SemanticError("empty table is not implemented"));
        }
        let groups = rows
            .iter()
            .map(|row| match row.role {
                SemanticRole::TableRow { group } => group,
                _ => unreachable!(),
            })
            .collect::<Vec<_>>();
        if groups.windows(2).any(|pair| pair[1] < pair[0]) {
            return Err(SemanticError("unordered table row groups"));
        }
        let mut locations = Vec::new();
        let mut occupied = HashSet::new();
        let mut widths = vec![0usize; rows.len()];
        let mut width = None;
        let mut slots = 0usize;
        for (row_index, row) in rows.iter().enumerate() {
            let mut col = 0usize;
            for id in row.children() {
                let cell = &self.nodes[id as usize];
                table_for.insert(id, table.id);
                let (rs, cs) = match cell.role {
                    SemanticRole::TableHeader {
                        row_span, col_span, ..
                    }
                    | SemanticRole::TableData {
                        row_span, col_span, ..
                    } => (row_span as usize, col_span as usize),
                    _ => unreachable!(),
                };
                if rs == 0 || cs == 0 || rs > rows.len() - row_index || cs > 1024 {
                    return Err(SemanticError("invalid table cell span"));
                }
                if groups[row_index..row_index + rs]
                    .iter()
                    .any(|group| *group != groups[row_index])
                {
                    return Err(SemanticError("table span crosses row group"));
                }
                while occupied.contains(&(row_index, col)) {
                    col += 1;
                }
                locations.push((id, row_index, col, rs, cs));
                slots = slots
                    .checked_add(
                        rs.checked_mul(cs)
                            .ok_or(SemanticError("table grid budget"))?,
                    )
                    .ok_or(SemanticError("table grid budget"))?;
                if slots > MAX_SEMANTIC_REFERENCES || col + cs > 1024 {
                    return Err(SemanticError("table grid budget"));
                }
                for r in row_index..row_index + rs {
                    for c in col..col + cs {
                        if !occupied.insert((r, c)) {
                            return Err(SemanticError("overlapping table cells"));
                        }
                        widths[r] = widths[r].max(c + 1);
                    }
                }
                col += cs;
            }
            let end = widths[row_index];
            if end == 0
                || (0..end).any(|c| !occupied.contains(&(row_index, c)))
                || width.is_some_and(|w| w != end)
            {
                return Err(SemanticError("irregular table grid"));
            }
            width = Some(end);
        }
        let explicit = locations
            .iter()
            .any(|(id, ..)| match &self.nodes[*id as usize].role {
                SemanticRole::TableHeader { headers, .. }
                | SemanticRole::TableData { headers, .. } => !headers.is_empty(),
                _ => false,
            });
        if explicit {
            if locations
                .len()
                .checked_mul(locations.len())
                .is_none_or(|work| work > MAX_SEMANTIC_REFERENCES)
            {
                return Err(SemanticError("table association work budget"));
            }
            for &(id, r, c, rs, cs) in &locations {
                let actual = match &self.nodes[id as usize].role {
                    SemanticRole::TableHeader { headers, .. }
                    | SemanticRole::TableData { headers, .. } => {
                        headers.iter().copied().collect::<HashSet<_>>()
                    },
                    _ => unreachable!(),
                };
                let expected = locations
                    .iter()
                    .filter_map(|&(header, hr, hc, hrs, hcs)| {
                        if header == id {
                            return None;
                        }
                        let scope = match &self.nodes[header as usize].role {
                            SemanticRole::TableHeader { scope, .. } => scope,
                            _ => return None,
                        };
                        let row = hr < r + rs && r < hr + hrs && hc <= c;
                        let col = hc < c + cs && c < hc + hcs && hr <= r;
                        (match scope {
                            SemanticTableScope::Row => row,
                            SemanticTableScope::Column => col,
                            SemanticTableScope::Both => row || col,
                        })
                        .then_some(header)
                    })
                    .collect::<HashSet<_>>();
                if actual != expected {
                    return Err(SemanticError(
                        "explicit table headers do not cover scoped associations",
                    ));
                }
            }
        }
        Ok(())
    }
}
fn operation_at(
    scene: &DocumentScene,
    reference: SemanticContentRef,
) -> Result<&Operation, SemanticError> {
    scene
        .pages
        .get(reference.page_index)
        .and_then(|page| page.operations.get(reference.operation_index))
        .ok_or(SemanticError("semantic reference outside scene"))
}
fn allowed_child(parent: &SemanticRole, child: &SemanticRole) -> bool {
    match parent {
        SemanticRole::Heading { .. } | SemanticRole::Paragraph => {
            matches!(child, SemanticRole::Figure { .. })
        },
        SemanticRole::Figure { .. } | SemanticRole::ListLabel => false,
        SemanticRole::List { .. } => matches!(child, SemanticRole::ListItem),
        SemanticRole::ListItem => matches!(child, SemanticRole::ListLabel | SemanticRole::ListBody),
        SemanticRole::Table => matches!(child, SemanticRole::TableRow { .. }),
        SemanticRole::TableRow { .. } => matches!(
            child,
            SemanticRole::TableHeader { .. } | SemanticRole::TableData { .. }
        ),
        SemanticRole::ListBody
        | SemanticRole::TableHeader { .. }
        | SemanticRole::TableData { .. } => !matches!(
            child,
            SemanticRole::ListItem
                | SemanticRole::ListLabel
                | SemanticRole::ListBody
                | SemanticRole::TableRow { .. }
                | SemanticRole::TableHeader { .. }
                | SemanticRole::TableData { .. }
        ),
    }
}

fn same_repeated_header(a: &Operation, b: &Operation) -> bool {
    match (a, b) {
        (
            Operation::Text {
                text: a,
                font: af,
                font_size: asz,
                color: ac,
                glyphs: ag,
                ..
            },
            Operation::Text {
                text: b,
                font: bf,
                font_size: bsz,
                color: bc,
                glyphs: bg,
                ..
            },
        ) => {
            a == b
                && af == bf
                && asz == bsz
                && ac == bc
                && ag.len() == bg.len()
                && ag.iter().zip(bg).all(|(a, b)| {
                    let delta = ag
                        .first()
                        .zip(bg.first())
                        .map(|(a, b)| a.y - b.y)
                        .unwrap_or(0.0);
                    let error = ((a.y - b.y) - delta).abs();
                    let roundoff = 8.0 * f64::EPSILON * (a.y.abs() + b.y.abs() + delta.abs() + 1.0);
                    a.id == b.id
                        && a.advance == b.advance
                        && a.text_range == b.text_range
                        && a.x == b.x
                        && error <= roundoff
                })
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, Glyph, OperationMeta, Page, Size, Utf8Range};
    fn text() -> Operation {
        Operation::Text {
            text: "A".into(),
            font: "font".into(),
            font_size: 12.0,
            color: Color::default(),
            glyphs: vec![Glyph {
                id: 1,
                x: 0.0,
                y: 12.0,
                advance: 8.0,
                text_range: Some(Utf8Range { start: 0, end: 1 }),
            }],
            meta: OperationMeta::default(),
        }
    }
    fn scene(ops: Vec<Operation>) -> DocumentScene {
        DocumentScene::new(Page {
            size: Size {
                width: 100.0,
                height: 100.0,
            },
            operations: ops,
        })
    }
    fn node(
        id: u32,
        parent: Option<u32>,
        role: SemanticRole,
        items: Vec<SemanticItem>,
    ) -> SemanticNode {
        SemanticNode {
            id,
            parent,
            role,
            items,
        }
    }
    fn document(nodes: Vec<SemanticNode>) -> DocumentSemantics {
        DocumentSemantics {
            title: "Author title".into(),
            language: "en".into(),
            nodes,
            artifacts: vec![],
        }
    }
    fn content(op: usize) -> SemanticItem {
        SemanticItem::Content(SemanticContentRef {
            page_index: 0,
            operation_index: op,
        })
    }
    #[test]
    fn logical_items_preserve_authored_order_independent_of_paint() {
        let s = scene(vec![text(), text()]);
        let d = document(vec![node(
            0,
            None,
            SemanticRole::Paragraph,
            vec![content(1), content(0)],
        )]);
        assert!(d.validate(&s).is_ok());
    }
    #[test]
    fn duplicate_missing_and_invalid_content_are_rejected() {
        let s = scene(vec![text(), text()]);
        let mut d = document(vec![node(
            0,
            None,
            SemanticRole::Paragraph,
            vec![content(0), content(0)],
        )]);
        assert!(d.validate(&s).is_err());
        d.nodes[0].items = vec![content(0)];
        assert!(d.validate(&s).is_err());
        d.nodes[0].items = vec![content(0), content(2)];
        assert!(d.validate(&s).is_err());
    }
    #[test]
    fn language_is_supported_bcp47_subset_not_incomplete_grammar() {
        let s = scene(vec![text()]);
        let mut d = document(vec![node(
            0,
            None,
            SemanticRole::Paragraph,
            vec![content(0)],
        )]);
        for language in [
            "en",
            "es-ES",
            "zh-Hant-TW",
            "de-1996",
            "sl-rozaj-biske",
            "es-419",
        ] {
            d.language = language.into();
            assert!(d.validate(&s).is_ok(), "{language}");
        }
        for language in [
            "",
            "a",
            "en-a",
            "en-a-u",
            "en--US",
            "x-private",
            "i-klingon",
            "en-u-ca-gregory",
            "en-1234a-1234A",
        ] {
            d.language = language.into();
            assert!(d.validate(&s).is_err(), "{language}");
        }
    }
    #[test]
    fn nested_list_owns_label_and_body_in_order() {
        let s = scene(vec![text(), text()]);
        let mut d = document(vec![
            node(
                0,
                None,
                SemanticRole::List {
                    numbering: SemanticListNumbering::Decimal,
                },
                vec![SemanticItem::Child(1)],
            ),
            node(
                1,
                Some(0),
                SemanticRole::ListItem,
                vec![SemanticItem::Child(2), SemanticItem::Child(3)],
            ),
            node(2, Some(1), SemanticRole::ListLabel, vec![content(0)]),
            node(3, Some(1), SemanticRole::ListBody, vec![content(1)]),
        ]);
        assert!(d.validate(&s).is_ok());
        d.nodes[1].items.reverse();
        assert!(d.validate(&s).is_err());
        d.nodes[1].items.reverse();
        d.nodes[0].role = SemanticRole::List {
            numbering: SemanticListNumbering::None,
        };
        assert!(d.validate(&s).is_err());
    }
    fn table() -> DocumentSemantics {
        document(vec![
            node(
                0,
                None,
                SemanticRole::Table,
                vec![SemanticItem::Child(1), SemanticItem::Child(4)],
            ),
            node(
                1,
                Some(0),
                SemanticRole::TableRow { group: 0 },
                vec![SemanticItem::Child(2), SemanticItem::Child(3)],
            ),
            node(
                2,
                Some(1),
                SemanticRole::TableHeader {
                    scope: SemanticTableScope::Column,
                    headers: vec![],
                    row_span: 1,
                    col_span: 1,
                },
                vec![],
            ),
            node(
                3,
                Some(1),
                SemanticRole::TableHeader {
                    scope: SemanticTableScope::Column,
                    headers: vec![],
                    row_span: 1,
                    col_span: 1,
                },
                vec![],
            ),
            node(
                4,
                Some(0),
                SemanticRole::TableRow { group: 1 },
                vec![SemanticItem::Child(5), SemanticItem::Child(6)],
            ),
            node(
                5,
                Some(4),
                SemanticRole::TableData {
                    headers: vec![2],
                    row_span: 1,
                    col_span: 1,
                },
                vec![],
            ),
            node(
                6,
                Some(4),
                SemanticRole::TableData {
                    headers: vec![3],
                    row_span: 1,
                    col_span: 1,
                },
                vec![],
            ),
        ])
    }
    #[test]
    fn regular_table_scopes_and_explicit_headers_are_complete() {
        let s = scene(vec![]);
        let mut d = table();
        assert!(d.validate(&s).is_ok());
        if let SemanticRole::TableData { headers, .. } = &mut d.nodes[6].role {
            headers.clear();
        }
        assert!(d.validate(&s).is_err());
    }
    #[test]
    fn spans_cannot_overlap_or_cross_row_groups() {
        let s = scene(vec![]);
        let mut d = table();
        if let SemanticRole::TableHeader { row_span, .. } = &mut d.nodes[2].role {
            *row_span = 2;
        }
        assert!(d.validate(&s).is_err());
    }
    #[test]
    fn false_repeat_cannot_hide_paragraph_or_same_page_content() {
        let s = scene(vec![text(), text()]);
        let mut d = document(vec![node(
            0,
            None,
            SemanticRole::Paragraph,
            vec![content(0)],
        )]);
        d.artifacts.push(SemanticArtifact {
            reference: SemanticContentRef {
                page_index: 0,
                operation_index: 1,
            },
            kind: SemanticArtifactKind::RepeatedTableHeader {
                original: SemanticContentRef {
                    page_index: 0,
                    operation_index: 0,
                },
                header: 0,
            },
        });
        assert!(d.validate(&s).is_err());
    }
    #[test]
    fn serde_is_single_closed_model_with_ordered_items() {
        let d = table();
        let mut value = serde_json::to_value(&d).unwrap();
        let decoded: DocumentSemantics = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(d, decoded);
        value["surprise"] = serde_json::json!(true);
        assert!(serde_json::from_value::<DocumentSemantics>(value).is_err());
    }
}
