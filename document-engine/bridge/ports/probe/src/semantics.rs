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
pub const MAX_SEMANTIC_ANNOTATION_DESCRIPTION_BYTES: usize = 8 * 1024 * 1024;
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
    Section,
    Division,
    Link {
        target: String,
    },
    Heading {
        level: u8,
    },
    Paragraph,
    Strong,
    Emphasis,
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
    Annotation(SemanticContentRef),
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
    /// Derive a Link's accessible name from its retained visible logical
    /// content. Annotation rectangles never contribute text or reading order.
    pub fn link_label(&self, scene: &DocumentScene, node_id: u32) -> Result<String, SemanticError> {
        let link = self
            .nodes
            .get(node_id as usize)
            .filter(|node| node.id == node_id)
            .ok_or(SemanticError("link outside semantic graph"))?;
        if !matches!(link.role, SemanticRole::Link { .. }) {
            return Err(SemanticError("label requested for non-Link node"));
        }
        let mut pending = link
            .items
            .iter()
            .rev()
            .map(|item| (Some(*item), 0usize))
            .collect::<Vec<_>>();
        let mut seen = HashSet::new();
        let mut text = String::new();
        let mut inspected = 0usize;
        let mut separate = false;
        while let Some((item, depth)) = pending.pop() {
            inspected += 1;
            if inspected > MAX_SEMANTIC_REFERENCES || depth > MAX_SEMANTIC_DEPTH {
                return Err(SemanticError("link label traversal budget"));
            }
            let Some(item) = item else {
                separate = true;
                continue;
            };
            let part = match item {
                SemanticItem::Annotation(_) => continue,
                SemanticItem::Content(reference) => match operation_at(scene, reference)? {
                    Operation::Text { text, glyphs, .. }
                        if !text.is_empty() && !glyphs.is_empty() =>
                    {
                        text.as_str()
                    },
                    _ => return Err(SemanticError("link label content is not visible text")),
                },
                SemanticItem::Child(id) => {
                    if !seen.insert(id) {
                        return Err(SemanticError("cyclic or duplicate link label child"));
                    }
                    let child = self
                        .nodes
                        .get(id as usize)
                        .filter(|node| node.id == id)
                        .ok_or(SemanticError("link label child outside graph"))?;
                    match &child.role {
                        SemanticRole::Link { .. } => {
                            return Err(SemanticError("nested Link is not supported"));
                        },
                        SemanticRole::Figure { alt } => {
                            separate = true;
                            pending.push((None, depth));
                            alt.as_str()
                        },
                        SemanticRole::Heading { .. }
                        | SemanticRole::Paragraph
                        | SemanticRole::Division => {
                            separate = true;
                            pending.push((None, depth));
                            pending.extend(
                                child
                                    .items
                                    .iter()
                                    .rev()
                                    .map(|item| (Some(*item), depth + 1)),
                            );
                            continue;
                        },
                        SemanticRole::Strong | SemanticRole::Emphasis => {
                            pending.extend(
                                child
                                    .items
                                    .iter()
                                    .rev()
                                    .map(|item| (Some(*item), depth + 1)),
                            );
                            continue;
                        },
                        _ => return Err(SemanticError("unsupported Link label child role")),
                    }
                },
            };
            let separator = usize::from(
                separate
                    && !text.is_empty()
                    && !text.chars().next_back().is_some_and(char::is_whitespace)
                    && !part.chars().next().is_some_and(char::is_whitespace),
            );
            if text
                .len()
                .checked_add(part.len())
                .and_then(|len| len.checked_add(separator))
                .is_none_or(|len| len > MAX_SEMANTIC_STRING_BYTES)
            {
                return Err(SemanticError("link label string budget"));
            }
            if separator != 0 {
                text.push(' ');
            }
            text.push_str(part);
            separate = false;
        }
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() {
            return Err(SemanticError("Link requires a visible nonempty label"));
        }
        Ok(normalized)
    }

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
        let mut emphasis_context = Vec::with_capacity(self.nodes.len());
        let mut annotation_description_bytes = 0usize;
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
            let ancestor_emphasis = node.parent.is_some_and(|id| emphasis_context[id as usize]);
            if ancestor_emphasis
                && !matches!(
                    node.role,
                    SemanticRole::Strong
                        | SemanticRole::Emphasis
                        | SemanticRole::Link { .. }
                        | SemanticRole::Figure { .. }
                )
            {
                return Err(SemanticError(
                    "block content inside emphasis is not supported",
                ));
            }
            emphasis_context.push(
                ancestor_emphasis
                    || matches!(node.role, SemanticRole::Strong | SemanticRole::Emphasis),
            );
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
            if let SemanticRole::Link { target } = &node.role {
                if !canonical_link_target(target) {
                    return Err(SemanticError("unsupported canonical Link target"));
                }
                let mut ancestor = node.parent;
                while let Some(id) = ancestor {
                    if matches!(self.nodes[id as usize].role, SemanticRole::Link { .. }) {
                        return Err(SemanticError("nested Link is not supported"));
                    }
                    ancestor = self.nodes[id as usize].parent;
                }
                if !node
                    .items
                    .iter()
                    .any(|item| matches!(item, SemanticItem::Annotation(_)))
                {
                    return Err(SemanticError("Link requires an annotation"));
                }
                let label = self.link_label(scene, node.id)?;
                let count = node
                    .items
                    .iter()
                    .filter(|item| matches!(item, SemanticItem::Annotation(_)))
                    .count();
                annotation_description_bytes = label
                    .len()
                    .checked_mul(count)
                    .and_then(|bytes| annotation_description_bytes.checked_add(bytes))
                    .filter(|bytes| *bytes <= MAX_SEMANTIC_ANNOTATION_DESCRIPTION_BYTES)
                    .ok_or(SemanticError("Link annotation description budget"))?;
            }
            // Div is transparent in the PDF logical hierarchy: it cannot make
            // orphan text or inline roles valid under Document or Section.
            let mut effective_parent = node.parent;
            while let Some(id) = effective_parent {
                if self.nodes[id as usize].role != SemanticRole::Division { break; }
                effective_parent = self.nodes[id as usize].parent;
            }
            if node.role != SemanticRole::Division && node.parent != effective_parent {
                if let Some(id) = effective_parent {
                    if !allowed_child(&self.nodes[id as usize].role, &node.role) {
                        return Err(SemanticError("invalid role through transparent division"));
                    }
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
                        if node.role == SemanticRole::Division && effective_parent.is_none_or(|id|
                            !matches!(self.nodes[id as usize].role, SemanticRole::Heading { .. }
                                | SemanticRole::Paragraph | SemanticRole::Strong | SemanticRole::Emphasis
                                | SemanticRole::Link { .. } | SemanticRole::ListLabel | SemanticRole::ListBody
                                | SemanticRole::TableHeader { .. } | SemanticRole::TableData { .. })) {
                            return Err(SemanticError("unowned text through transparent division"));
                        }
                        let allowed = match &node.role {
                            SemanticRole::Figure { .. } => {
                                matches!(operation, Operation::Image { .. })
                            },
                            SemanticRole::Heading { .. }
                            | SemanticRole::Paragraph
                            | SemanticRole::Division
                            | SemanticRole::Strong
                            | SemanticRole::Emphasis
                            | SemanticRole::Link { .. }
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
                    SemanticItem::Annotation(reference) => {
                        if !owned.insert(reference) {
                            return Err(SemanticError("semantic content has multiple owners"));
                        }
                        let SemanticRole::Link { target } = &node.role else {
                            return Err(SemanticError("annotation requires Link owner"));
                        };
                        if !matches!(operation_at(scene,reference)?,Operation::Link { target: actual,.. } if actual == target)
                        {
                            return Err(SemanticError(
                                "Link annotation operation or target mismatch",
                            ));
                        }
                    },
                }
            }
            if effective_parent.is_none()
                && matches!(
                    node.role,
                    SemanticRole::ListItem
                        | SemanticRole::Strong
                        | SemanticRole::Emphasis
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
            if matches!(node.role, SemanticRole::Section) && node.items.is_empty() {
                return Err(SemanticError("Section requires supported child groups"));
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
        // A nonempty wrapper can still contain only empty wrappers or white
        // space. Compute visible descendant content once in reverse preorder,
        // rather than repeatedly walking an arbitrarily nested inline tree.
        let mut visible = vec![false; self.nodes.len()];
        for node in self.nodes.iter().rev() {
            let mut has_content =
                matches!(&node.role,SemanticRole::Figure { alt } if !alt.trim().is_empty());
            for item in &node.items {
                has_content |= match item {
                    SemanticItem::Child(id) => visible[*id as usize],
                    SemanticItem::Content(reference) => matches!(operation_at(scene,*reference)?,
                        Operation::Text { text,.. } if text.chars().any(|character| !character.is_whitespace())),
                    SemanticItem::Annotation(_) => false,
                };
            }
            if matches!(node.role, SemanticRole::Strong | SemanticRole::Emphasis) && !has_content {
                return Err(SemanticError(
                    "Strong and Emphasis require visible inline content",
                ));
            }
            visible[node.id as usize] = has_content;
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
        SemanticRole::Section => matches!(
            child,
            SemanticRole::Section
                | SemanticRole::Division
                | SemanticRole::Link { .. }
                | SemanticRole::Heading { .. }
                | SemanticRole::Paragraph
                | SemanticRole::Figure { .. }
                | SemanticRole::List { .. }
                | SemanticRole::Table
        ),
        SemanticRole::Link { .. } => matches!(
            child,
            SemanticRole::Figure { .. }
                | SemanticRole::Division
                | SemanticRole::Heading { .. }
                | SemanticRole::Paragraph
                | SemanticRole::Strong
                | SemanticRole::Emphasis
        ),
        SemanticRole::Heading { .. }
        | SemanticRole::Paragraph
        | SemanticRole::Strong
        | SemanticRole::Emphasis => {
            matches!(
                child,
                SemanticRole::Figure { .. }
                    | SemanticRole::Link { .. }
                    | SemanticRole::Strong
                    | SemanticRole::Emphasis
            )
        },
        SemanticRole::Figure { .. } | SemanticRole::ListLabel => false,
        SemanticRole::List { .. } => matches!(child, SemanticRole::ListItem),
        SemanticRole::ListItem => matches!(child, SemanticRole::ListLabel | SemanticRole::ListBody),
        SemanticRole::Table => matches!(child, SemanticRole::TableRow { .. }),
        SemanticRole::TableRow { .. } => matches!(
            child,
            SemanticRole::TableHeader { .. } | SemanticRole::TableData { .. }
        ),
        SemanticRole::Division
        | SemanticRole::ListBody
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

/// Structural regression fixture, not a DOM capture or a pagination oracle.
/// Keep one logical header row across four pages, two body groups, and a
/// two-column footer data cell. The caller supplies real text/glyph shaping.
#[cfg(test)]
pub(crate) fn long_statement_table_fixture(
    mut text: impl FnMut(&str, f64, f64) -> Operation,
) -> (DocumentScene, DocumentSemantics) {
    let columns = [6.0, 102.0, 382.0];
    let headings = ["REFERENCE", "SERVICE", "AMOUNT"];
    let pages = (0..4)
        .map(|_| crate::Page {
            size: crate::Size {
                width: 600.0,
                height: 800.0,
            },
            operations: headings
                .iter()
                .enumerate()
                .map(|(column, heading)| text(heading, columns[column], 24.0))
                .collect(),
        })
        .collect::<Vec<_>>();
    let mut scene = DocumentScene::new(pages[0].clone());
    scene.pages = pages;
    let child = SemanticItem::Child;
    let content = |page_index, operation_index| {
        SemanticItem::Content(SemanticContentRef {
            page_index,
            operation_index,
        })
    };
    let mut nodes = vec![
        SemanticNode {
            id: 0,
            parent: None,
            role: SemanticRole::Table,
            items: vec![child(1)],
        },
        SemanticNode {
            id: 1,
            parent: Some(0),
            role: SemanticRole::TableRow { group: 0 },
            items: vec![child(2), child(3), child(4)],
        },
    ];
    for column in 0..3 {
        nodes.push(SemanticNode {
            id: (column + 2) as u32,
            parent: Some(1),
            role: SemanticRole::TableHeader {
                scope: SemanticTableScope::Column,
                headers: vec![],
                row_span: 1,
                col_span: 1,
            },
            items: vec![content(0, column)],
        });
    }
    for row in 0..96 {
        let page = row / 24;
        let y = 48.0 + (row % 24) as f64 * 24.0;
        let id = nodes.len() as u32;
        nodes[0].items.push(child(id));
        nodes.push(SemanticNode {
            id,
            parent: Some(0),
            role: SemanticRole::TableRow {
                group: if row < 48 { 1 } else { 2 },
            },
            items: vec![child(id + 1), child(id + 2), child(id + 3)],
        });
        let values = [
            format!("TXN-{:04}", row + 1),
            format!("Service batch {:04}", row + 1),
            format!("${}.{:02}", (row + 1) * 125 / 100, (row + 1) * 125 % 100),
        ];
        for (column, value) in values.iter().enumerate() {
            let operation = scene.pages[page].operations.len();
            scene.pages[page]
                .operations
                .push(text(value, columns[column], y));
            nodes.push(SemanticNode {
                id: id + column as u32 + 1,
                parent: Some(id),
                role: SemanticRole::TableData {
                    headers: vec![column as u32 + 2],
                    row_span: 1,
                    col_span: 1,
                },
                items: vec![content(page, operation)],
            });
        }
    }
    let footer = nodes.len() as u32;
    nodes[0].items.push(child(footer));
    nodes.push(SemanticNode {
        id: footer,
        parent: Some(0),
        role: SemanticRole::TableRow { group: 3 },
        items: vec![child(footer + 1), child(footer + 2)],
    });
    for (column, value, headers, span) in [
        (0, "PERIOD TOTAL", vec![2, 3], 2),
        (2, "$5820.00", vec![4], 1),
    ] {
        let operation = scene.pages[3].operations.len();
        scene.pages[3]
            .operations
            .push(text(value, columns[column], 648.0));
        nodes.push(SemanticNode {
            id: nodes.len() as u32,
            parent: Some(footer),
            role: SemanticRole::TableData {
                headers,
                row_span: 1,
                col_span: span,
            },
            items: vec![content(3, operation)],
        });
    }
    let artifacts = (1..4)
        .flat_map(|page_index| {
            (0..3).map(move |column| SemanticArtifact {
                reference: SemanticContentRef {
                    page_index,
                    operation_index: column,
                },
                kind: SemanticArtifactKind::RepeatedTableHeader {
                    original: SemanticContentRef {
                        page_index: 0,
                        operation_index: column,
                    },
                    header: column as u32 + 2,
                },
            })
        })
        .collect();
    (
        scene,
        DocumentSemantics {
            title: "Account statement structural regression".into(),
            language: "en-US".into(),
            nodes,
            artifacts,
        },
    )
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
    fn annotation(op: usize) -> SemanticItem {
        SemanticItem::Annotation(SemanticContentRef {
            page_index: 0,
            operation_index: op,
        })
    }
    fn link_operation(target: &str) -> Operation {
        Operation::Link {
            bounds: crate::Rect {
                x: 0.0,
                y: 0.0,
                width: 20.0,
                height: 10.0,
            },
            target: target.into(),
            meta: OperationMeta::default(),
        }
    }
    fn link_fixture() -> (DocumentScene, DocumentSemantics) {
        let target = "https://example.test/details";
        let mut first = text();
        let mut second = text();
        if let Operation::Text { text, .. } = &mut first {
            *text = "Hel".into();
        }
        if let Operation::Text { text, .. } = &mut second {
            *text = "lo \n world".into();
        }
        (
            scene(vec![first, second, link_operation(target)]),
            document(vec![node(
                0,
                None,
                SemanticRole::Link {
                    target: target.into(),
                },
                vec![content(0), annotation(2), content(1)],
            )]),
        )
    }
    #[test]
    fn link_label_joins_logical_runs_without_inventing_spaces() {
        let (s, d) = link_fixture();
        assert!(d.validate(&s).is_ok());
        assert_eq!(d.link_label(&s, 0).unwrap(), "Hello world");
        let encoded = serde_json::to_value(&d).unwrap();
        assert!(encoded["nodes"][0]["role"].get("label").is_none());
        assert!(
            serde_json::from_value::<SemanticRole>(serde_json::json!({
                "type":"link","target":"https://example.test/","label":"invented"
            }))
            .is_err()
        );
    }
    #[test]
    fn mixed_nested_strong_emphasis_preserves_logical_text_order() {
        let s = scene((0..5).map(|_| text()).collect());
        let mut d = document(vec![
            node(
                0,
                None,
                SemanticRole::Paragraph,
                vec![content(4), SemanticItem::Child(1), content(0)],
            ),
            node(
                1,
                Some(0),
                SemanticRole::Strong,
                vec![content(3), SemanticItem::Child(2), content(1)],
            ),
            node(2, Some(1), SemanticRole::Emphasis, vec![content(2)]),
        ]);
        assert!(d.validate(&s).is_ok());
        assert_eq!(
            d.nodes[0].items,
            vec![content(4), SemanticItem::Child(1), content(0)]
        );
        assert_eq!(
            d.nodes[1].items,
            vec![content(3), SemanticItem::Child(2), content(1)]
        );
        d.nodes[1].role = SemanticRole::Emphasis;
        d.nodes[2].role = SemanticRole::Strong;
        assert!(
            d.validate(&s).is_ok(),
            "nesting both inline directions is valid"
        );
        assert_eq!(
            serde_json::to_value(SemanticRole::Strong).unwrap(),
            serde_json::json!({"type":"strong"})
        );
        assert_eq!(
            serde_json::to_value(SemanticRole::Emphasis).unwrap(),
            serde_json::json!({"type":"emphasis"})
        );
    }
    #[test]
    fn emphasis_link_labels_preserve_split_words_and_link_ownership() {
        let mut operations = ["Hel", "l", "o", " world"]
            .into_iter()
            .map(|value| {
                let mut operation = text();
                if let Operation::Text { text, .. } = &mut operation {
                    *text = value.into();
                }
                operation
            })
            .collect::<Vec<_>>();
        operations.push(link_operation("https://example.test/details"));
        let s = scene(operations);
        let d = document(vec![
            node(
                0,
                None,
                SemanticRole::Link {
                    target: "https://example.test/details".into(),
                },
                vec![
                    content(0),
                    SemanticItem::Child(1),
                    content(3),
                    annotation(4),
                ],
            ),
            node(
                1,
                Some(0),
                SemanticRole::Strong,
                vec![content(1), SemanticItem::Child(2)],
            ),
            node(2, Some(1), SemanticRole::Emphasis, vec![content(2)]),
        ]);
        assert!(d.validate(&s).is_ok());
        assert_eq!(d.link_label(&s, 0).unwrap(), "Hello world");
        let nested_outside_link = document(vec![
            node(
                0,
                None,
                SemanticRole::Paragraph,
                vec![SemanticItem::Child(1)],
            ),
            node(
                1,
                Some(0),
                SemanticRole::Strong,
                vec![content(0), SemanticItem::Child(2)],
            ),
            node(
                2,
                Some(1),
                SemanticRole::Emphasis,
                vec![content(1), SemanticItem::Child(3)],
            ),
            node(
                3,
                Some(2),
                SemanticRole::Link {
                    target: "https://example.test/details".into(),
                },
                vec![content(2), content(3), annotation(4)],
            ),
        ]);
        assert!(
            nested_outside_link.validate(&s).is_ok(),
            "inline emphasis can contain a Link"
        );
        let mut nested = d.clone();
        nested.nodes[2].role = SemanticRole::Link {
            target: "https://example.test/details".into(),
        };
        nested.nodes[2].items.push(annotation(4));
        assert!(
            nested.validate(&s).is_err(),
            "emphasis cannot hide a nested Link"
        );
    }
    #[test]
    fn emphasis_requires_inline_parent_children_and_visible_content() {
        let s = scene(vec![text()]);
        let mut d = document(vec![
            node(
                0,
                None,
                SemanticRole::Paragraph,
                vec![SemanticItem::Child(1)],
            ),
            node(
                1,
                Some(0),
                SemanticRole::Strong,
                vec![SemanticItem::Child(2)],
            ),
            node(2, Some(1), SemanticRole::Emphasis, vec![content(0)]),
        ]);
        assert!(d.validate(&s).is_ok());
        d.nodes[0].role = SemanticRole::Section;
        assert!(
            d.validate(&s).is_err(),
            "Section cannot own inline emphasis directly"
        );
        d.nodes[0].role = SemanticRole::Paragraph;
        d.nodes[2].role = SemanticRole::Paragraph;
        assert!(
            d.validate(&s).is_err(),
            "inline emphasis cannot contain a block paragraph"
        );
        let orphan = document(vec![node(0, None, SemanticRole::Strong, vec![content(0)])]);
        assert!(
            orphan.validate(&s).is_err(),
            "no synthesized paragraph for orphan inline roles"
        );
        d.nodes[2].role = SemanticRole::Emphasis;
        let mut whitespace = s.clone();
        if let Operation::Text { text, .. } = &mut whitespace.pages[0].operations[0] {
            *text = " \t\n".into();
        }
        assert!(
            d.validate(&whitespace).is_err(),
            "whitespace-only nested wrappers have no visible content"
        );
        d.nodes[2].items.clear();
        assert!(
            d.validate(&scene(vec![])).is_err(),
            "empty nested wrappers do not constitute content"
        );
    }
    #[test]
    fn emphasis_cannot_hide_block_descendants_inside_links() {
        let target = "https://example.test/details";
        let s = scene(vec![text(), link_operation(target)]);
        for emphasis in [SemanticRole::Strong, SemanticRole::Emphasis] {
            for block in [
                SemanticRole::Paragraph,
                SemanticRole::Heading { level: 1 },
                SemanticRole::Division,
            ] {
                let d = document(vec![
                    node(
                        0,
                        None,
                        SemanticRole::Paragraph,
                        vec![SemanticItem::Child(1)],
                    ),
                    node(1, Some(0), emphasis.clone(), vec![SemanticItem::Child(2)]),
                    node(
                        2,
                        Some(1),
                        SemanticRole::Link {
                            target: target.into(),
                        },
                        vec![SemanticItem::Child(3), annotation(1)],
                    ),
                    node(3, Some(2), block.clone(), vec![content(0)]),
                ]);
                assert!(
                    d.validate(&s).is_err(),
                    "Link cannot bypass inline emphasis context"
                );
                let existing = document(vec![
                    node(
                        0,
                        None,
                        SemanticRole::Link {
                            target: target.into(),
                        },
                        vec![SemanticItem::Child(1), annotation(1)],
                    ),
                    node(1, Some(0), block, vec![content(0)]),
                ]);
                assert!(
                    existing.validate(&s).is_ok(),
                    "existing block Link outside emphasis is preserved"
                );
            }
        }
    }
    #[test]
    fn section_and_paragraph_own_link_groups_without_owning_annotations() {
        let (s, mut d) = link_fixture();
        let mut link = d.nodes.remove(0);
        link.id = 2;
        link.parent = Some(1);
        d.nodes = vec![
            node(0, None, SemanticRole::Section, vec![SemanticItem::Child(1)]),
            node(
                1,
                Some(0),
                SemanticRole::Paragraph,
                vec![SemanticItem::Child(2)],
            ),
            link,
        ];
        assert!(d.validate(&s).is_ok());
        assert_eq!(d.link_label(&s, 2).unwrap(), "Hello world");
        d.nodes[0].items.push(content(0));
        assert!(d.validate(&s).is_err(), "Section cannot own raw paint");
        d.nodes[0].items.clear();
        assert!(d.validate(&s).is_err(), "Section cannot be empty");
    }
    #[test]
    fn image_link_name_comes_from_figure_alternative() {
        let target = "mailto:reader@example.test";
        let s = scene(vec![
            Operation::Image {
                bounds: crate::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                resource: "image".into(),
                meta: OperationMeta::default(),
            },
            link_operation(target),
        ]);
        let d = document(vec![
            node(
                0,
                None,
                SemanticRole::Link {
                    target: target.into(),
                },
                vec![SemanticItem::Child(1), annotation(1)],
            ),
            node(
                1,
                Some(0),
                SemanticRole::Figure {
                    alt: "Revenue chart".into(),
                },
                vec![content(0)],
            ),
        ]);
        assert!(d.validate(&s).is_ok());
        assert_eq!(d.link_label(&s, 0).unwrap(), "Revenue chart");
        let mut s = s;
        for value in ["Open", "details"] {
            let mut operation = text();
            if let Operation::Text { text, .. } = &mut operation {
                *text = value.into();
            }
            s.pages[0].operations.push(operation);
        }
        let mut d = d;
        d.nodes[0].items = vec![
            content(2),
            SemanticItem::Child(1),
            content(3),
            annotation(1),
        ];
        assert!(d.validate(&s).is_ok());
        assert_eq!(d.link_label(&s, 0).unwrap(), "Open Revenue chart details");
    }
    #[test]
    fn block_link_name_boundaries_are_separated_without_changing_paint_text() {
        let (s, mut d) = link_fixture();
        let role = d.nodes[0].role.clone();
        d.nodes = vec![
            node(
                0,
                None,
                role,
                vec![
                    SemanticItem::Child(1),
                    SemanticItem::Child(2),
                    annotation(2),
                ],
            ),
            node(
                1,
                Some(0),
                SemanticRole::Heading { level: 1 },
                vec![content(0)],
            ),
            node(2, Some(0), SemanticRole::Paragraph, vec![content(1)]),
        ];
        assert!(d.validate(&s).is_ok());
        assert_eq!(d.link_label(&s, 0).unwrap(), "Hel lo world");
        assert!(matches!(&s.pages[0].operations[0],Operation::Text { text,.. } if text=="Hel"));
    }
    #[test]
    fn link_annotation_missing_duplicate_wrong_target_or_kind_are_rejected() {
        let (s, d) = link_fixture();
        let mut missing = d.clone();
        missing.nodes[0]
            .items
            .retain(|item| !matches!(item, SemanticItem::Annotation(_)));
        assert!(missing.validate(&s).is_err());
        let mut duplicate = d.clone();
        duplicate.nodes[0].items.push(annotation(2));
        assert!(duplicate.validate(&s).is_err());
        let mut wrong = d.clone();
        wrong.nodes[0].role = SemanticRole::Link {
            target: "https://example.test/other".into(),
        };
        assert!(wrong.validate(&s).is_err());
        wrong.nodes[0].role = SemanticRole::Paragraph;
        assert!(wrong.validate(&s).is_err(), "annotation cannot belong to P");
        wrong = d.clone();
        wrong.nodes[0].items.push(annotation(0));
        assert!(wrong.validate(&s).is_err(), "text cannot be annotation");
        let mut orphan_scene = s.clone();
        orphan_scene.pages[0]
            .operations
            .push(link_operation("https://example.test/details"));
        assert!(
            d.validate(&orphan_scene).is_err(),
            "all visual annotations require ownership"
        );
        let mut unsafe_target = d.clone();
        unsafe_target.nodes[0].role = SemanticRole::Link {
            target: "javascript:alert(1)".into(),
        };
        assert!(unsafe_target.validate(&s).is_err());
        let mut artifact = d.clone();
        artifact.artifacts.push(SemanticArtifact {
            reference: SemanticContentRef {
                page_index: 0,
                operation_index: 2,
            },
            kind: SemanticArtifactKind::Decoration,
        });
        assert!(artifact.validate(&s).is_err());
        let mut bypass = document(vec![node(
            0,
            None,
            SemanticRole::Paragraph,
            vec![content(0), content(1)],
        )]);
        bypass.artifacts.push(SemanticArtifact {
            reference: SemanticContentRef {
                page_index: 0,
                operation_index: 2,
            },
            kind: SemanticArtifactKind::Decoration,
        });
        assert!(
            bypass.validate(&s).is_err(),
            "unowned Link cannot be hidden as decoration"
        );
    }
    #[test]
    fn nested_links_and_empty_or_oversized_names_are_rejected() {
        let (s, mut d) = link_fixture();
        let target = "https://example.test/details";
        d.nodes = vec![
            node(
                0,
                None,
                SemanticRole::Link {
                    target: target.into(),
                },
                vec![SemanticItem::Child(1), annotation(2)],
            ),
            node(
                1,
                Some(0),
                SemanticRole::Paragraph,
                vec![content(0), SemanticItem::Child(2)],
            ),
            node(
                2,
                Some(1),
                SemanticRole::Link {
                    target: target.into(),
                },
                vec![content(1)],
            ),
        ];
        assert!(d.validate(&s).is_err(), "nested Link cannot hide below P");
        let (mut s, d) = link_fixture();
        for operation in s.pages[0].operations.iter_mut().take(2) {
            if let Operation::Text { text, .. } = operation {
                *text = " \n\t".into();
            }
        }
        assert!(d.validate(&s).is_err(), "whitespace is not a Link name");
        if let Operation::Text { text, .. } = &mut s.pages[0].operations[0] {
            *text = "x".repeat(MAX_SEMANTIC_STRING_BYTES + 1);
        }
        assert!(d.validate(&s).is_err());
    }
    #[test]
    fn repeated_annotation_descriptions_have_a_document_budget() {
        let target = "https://example.test/details";
        let mut visible = text();
        if let Operation::Text { text, .. } = &mut visible {
            *text = "a".repeat(4096);
        }
        let mut operations = vec![visible];
        let mut items = vec![content(0)];
        for index in 1..=2049 {
            operations.push(link_operation(target));
            items.push(annotation(index));
        }
        let mut s = scene(operations);
        let mut d = document(vec![node(
            0,
            None,
            SemanticRole::Link {
                target: target.into(),
            },
            items,
        )]);
        assert!(matches!(
            d.validate(&s),
            Err(SemanticError("Link annotation description budget"))
        ));
        s.pages[0].operations.pop();
        d.nodes[0].items.pop();
        assert!(
            d.validate(&s).is_ok(),
            "exact 8 MiB description budget is admitted"
        );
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
    fn neutral_division_preserves_authored_paragraphs_and_empty_groups() {
        let s = scene((0..4).map(|_| text()).collect());
        let d = document(vec![
            node(0,None,SemanticRole::Division,vec![SemanticItem::Child(1),SemanticItem::Child(2),SemanticItem::Child(3)]),
            node(1,Some(0),SemanticRole::Paragraph,vec![content(3),content(2)]),
            node(2,Some(0),SemanticRole::Division,vec![]),
            node(3,Some(0),SemanticRole::Paragraph,vec![SemanticItem::Child(4),content(0)]),
            node(4,Some(3),SemanticRole::Strong,vec![content(1)]),
        ]);
        assert!(d.validate(&s).is_ok());
        assert!(d.nodes[2].items.is_empty());
        assert!(d.artifacts.is_empty());
        let mut duplicate = d.clone(); duplicate.nodes[1].items.push(content(3));
        assert!(duplicate.validate(&s).is_err());
    }
    #[test]
    fn transparent_divisions_cannot_launder_orphan_text_or_emphasis() {
        let s = scene(vec![text()]);
        for root in [SemanticRole::Division, SemanticRole::Section] {
            let mut d = document(vec![
                node(0,None,root,vec![SemanticItem::Child(1)]),
                node(1,Some(0),SemanticRole::Division,vec![content(0)]),
            ]);
            assert_eq!(d.validate(&s),Err(SemanticError("unowned text through transparent division")));
            d.nodes[1].items=vec![SemanticItem::Child(2)];
            for role in [SemanticRole::Strong,SemanticRole::Emphasis] {
                d.nodes.truncate(2);d.nodes.push(node(2,Some(1),role,vec![content(0)]));
                assert!(d.validate(&s).is_err());
            }
        }
    }
    #[test]
    fn neutral_division_does_not_remove_nested_data_table_structure() {
        let mut d = table();
        for node in &mut d.nodes {
            node.id += 1;
            node.parent = Some(node.parent.map_or(0, |id| id + 1));
            for item in &mut node.items {
                if let SemanticItem::Child(id) = item {
                    *id += 1;
                }
            }
            match &mut node.role {
                SemanticRole::TableHeader { headers, .. }
                | SemanticRole::TableData { headers, .. } => {
                    for id in headers {
                        *id += 1;
                    }
                },
                _ => {},
            }
        }
        d.nodes.insert(
            0,
            node(
                0,
                None,
                SemanticRole::Division,
                vec![SemanticItem::Child(1)],
            ),
        );
        let s = scene(vec![]);
        assert!(d.validate(&s).is_ok());
        assert_eq!(
            d.nodes
                .iter()
                .filter(|node| matches!(node.role, SemanticRole::Table))
                .count(),
            1
        );
        assert!(
            matches!(&d.nodes[6].role,SemanticRole::TableData { headers,.. } if headers==&vec![3])
        );
        let mut invalid = d.clone();
        if let SemanticRole::TableData { headers, .. } = &mut invalid.nodes[6].role {
            headers.clear();
        }
        assert!(
            invalid.validate(&s).is_err(),
            "nested table still requires complete scoped associations"
        );
        let mut invalid = d;
        invalid.nodes[1].role = SemanticRole::Division;
        assert!(
            invalid.validate(&s).is_err(),
            "data rows cannot silently become generic division children"
        );
    }
    #[test]
    fn link_division_keeps_block_boundaries_and_rejects_new_structural_roles() {
        let target = "https://example.test/details";
        let s = scene(vec![text(), text(), text(), link_operation(target)]);
        let mut d = document(vec![
            node(
                0,
                None,
                SemanticRole::Link {
                    target: target.into(),
                },
                vec![
                    content(0),
                    SemanticItem::Child(1),
                    content(2),
                    annotation(3),
                ],
            ),
            node(1, Some(0), SemanticRole::Division, vec![content(1)]),
        ]);
        assert!(d.validate(&s).is_ok());
        assert_eq!(d.link_label(&s, 0).unwrap(), "A A A");
        for role in [
            SemanticRole::Table,
            SemanticRole::List {
                numbering: SemanticListNumbering::None,
            },
            SemanticRole::Section,
        ] {
            d.nodes[1].items = vec![SemanticItem::Child(2)];
            d.nodes.truncate(2);
            d.nodes.push(node(2, Some(1), role, vec![content(1)]));
            assert!(
                matches!(
                    d.validate(&s),
                    Err(SemanticError("unsupported Link label child role"))
                ),
                "neutral wrapper cannot expand Link's supported descendant roles"
            );
        }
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
    fn long_statement_groups_merged_footer_and_repeated_headers_are_complete() {
        let (s, d) = long_statement_table_fixture(|value, x, y| {
            let mut operation = text();
            if let Operation::Text { text, glyphs, .. } = &mut operation {
                *text = value.into();
                glyphs[0].x = x;
                glyphs[0].y = y;
                glyphs[0].text_range = Some(Utf8Range {
                    start: 0,
                    end: value.len() as u32,
                });
            }
            operation
        });
        assert!(d.validate(&s).is_ok());
        assert_eq!(
            d.nodes
                .iter()
                .filter(|node| matches!(node.role, SemanticRole::TableHeader { .. }))
                .count(),
            3
        );
        assert_eq!(
            d.nodes
                .iter()
                .filter(|node| matches!(node.role, SemanticRole::TableData { .. }))
                .count(),
            290
        );
        for (group, expected) in [(0, 1), (1, 48), (2, 48), (3, 1)] {
            assert_eq!(d.nodes.iter().filter(|node| matches!(node.role,SemanticRole::TableRow { group:actual } if actual==group)).count(),expected);
        }
        assert_eq!(d.artifacts.len(), 9);
        let footer = d.nodes.len() - 2;
        assert!(
            matches!(&d.nodes[footer].role,SemanticRole::TableData { headers,col_span:2,.. } if headers==&vec![2,3])
        );
        for bad_headers in [vec![2], vec![3], vec![2, 4], vec![2, 3, 4]] {
            let mut invalid = d.clone();
            if let SemanticRole::TableData { headers, .. } = &mut invalid.nodes[footer].role {
                *headers = bad_headers;
            }
            assert!(
                invalid.validate(&s).is_err(),
                "merged footer must include exactly both overlapped column headers"
            );
        }
        let mut invalid = d.clone();
        let last_first_body = 5 + 47 * 4 + 1;
        if let SemanticRole::TableData { row_span, .. } = &mut invalid.nodes[last_first_body].role {
            *row_span = 2;
        }
        assert!(
            invalid.validate(&s).is_err(),
            "span cannot cross the two tbody groups"
        );
        let mut invalid = d.clone();
        if let SemanticArtifactKind::RepeatedTableHeader { header, .. } =
            &mut invalid.artifacts[0].kind
        {
            *header = 3;
        }
        assert!(
            invalid.validate(&s).is_err(),
            "repeat must point to the original logical TH"
        );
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

pub fn canonical_link_target(target: &str) -> bool {
    if target.len() > 8_192
        || !target.is_ascii()
        || target.ends_with(['?', '#'])
        || !canonical_percent_encoding(target)
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(target) else {
        return false;
    };
    if parsed.as_str() != target {
        return false;
    }
    match parsed.scheme() {
        "http" | "https" => {
            parsed.host_str().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.path().starts_with('/')
                && decoded_path_has_no_dot_segments(parsed.path())
        },
        "mailto" => {
            if parsed.host_str().is_some() || parsed.fragment().is_some() {
                return false;
            }
            let Some((local, domain)) = parsed.path().rsplit_once('@') else {
                return false;
            };
            !local.is_empty() && !domain.is_empty() && domain == domain.to_ascii_lowercase()
        },
        _ => false,
    }
}

fn decoded_path_has_no_dot_segments(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut segment = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let decoded = if bytes[index] == b'%' {
            let Some(high) = bytes.get(index + 1).and_then(|byte| hex_nibble(*byte)) else {
                return false;
            };
            let Some(low) = bytes.get(index + 2).and_then(|byte| hex_nibble(*byte)) else {
                return false;
            };
            index += 3;
            high * 16 + low
        } else {
            let decoded = bytes[index];
            index += 1;
            decoded
        };
        if decoded == b'/' {
            if segment == b"." || segment == b".." {
                return false;
            }
            segment.clear();
        } else {
            segment.push(decoded);
        }
    }
    segment != b"." && segment != b".."
}

fn canonical_percent_encoding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        let Some((&high, rest)) = bytes.get(index + 1).zip(bytes.get(index + 2..)) else {
            return false;
        };
        let Some(&low) = rest.first() else {
            return false;
        };
        let Some(decoded) = hex_nibble(high).and_then(|high| {
            hex_nibble(low).map(|low| high.saturating_mul(16).saturating_add(low))
        }) else {
            return false;
        };
        if decoded.is_ascii_alphanumeric() || b"-._~".contains(&decoded) {
            return false;
        }
        index += 3;
    }
    true
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}
