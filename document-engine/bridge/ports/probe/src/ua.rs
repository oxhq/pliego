// SPDX-License-Identifier: MPL-2.0
//! Bind author structure to the *final*, page-local paint order. DOM ownership
//! travels with the operation through pagination; coordinates and labels are
//! never searched for a likely owner. This is not a conformance decision.
use obscura_dom::tree::{DomTree, NodeId};
use pliego::{DocumentScene, Operation, semantics::*};
use std::collections::{BTreeMap, HashMap};

type Result<T> = std::result::Result<T, SemanticError>;
type Ref = SemanticContentRef;

pub(crate) fn retain(
    tree: &DomTree,
    scene: &DocumentScene,
    owners: &[Vec<NodeId>],
) -> Result<DocumentSemantics> {
    let root = tree
        .query_selector("html")
        .ok()
        .flatten()
        .ok_or(SemanticError("missing html element"))?;
    let html = tree
        .get_node(root)
        .ok_or(SemanticError("missing document root"))?;
    let language = html
        .get_attribute("lang")
        .ok_or(SemanticError("missing html language"))?
        .to_owned();
    let title = tree
        .query_selector("head > title")
        .ok()
        .flatten()
        .ok_or(SemanticError("missing head title"))?;
    let title = tree.text_content(title).trim().to_owned();
    let body = tree
        .query_selector("body")
        .ok()
        .flatten()
        .ok_or(SemanticError("missing body"))?;
    let mut binder = Binder {
        tree,
        scene,
        semantics: DocumentSemantics {
            language,
            title,
            nodes: Vec::new(),
            artifacts: Vec::new(),
        },
        references: HashMap::new(),
        ids: HashMap::new(),
        headers: vec![],
        group: 0,
        visited: 0,
    };
    if owners.len() != scene.pages.len() {
        return Err(SemanticError("semantic page ownership mismatch"));
    }
    let mut count = 0;
    for (page_index, (page, ledger)) in scene.pages.iter().zip(owners).enumerate() {
        if ledger.len() != page.operations.len() {
            return Err(SemanticError("semantic operation ownership mismatch"));
        }
        for (operation_index, (&owner, op)) in ledger.iter().zip(&page.operations).enumerate() {
            count += 1;
            if count > MAX_SEMANTIC_REFERENCES {
                return Err(SemanticError("semantic reference budget"));
            }
            let reference = Ref {
                page_index,
                operation_index,
            };
            if matches!(op, Operation::Path { .. }) {
                // The document renderer emits paths only for CSS decoration.
                // Do not quietly mark arbitrary SVG or canvas content as such.
                let node = tree
                    .get_node(owner)
                    .ok_or(SemanticError("unknown decoration owner"))?;
                let tag = node
                    .as_element()
                    .ok_or(SemanticError("decoration needs a DOM owner"))?;
                if matches!(
                    tag.local.as_ref(),
                    "svg" | "canvas" | "img" | "path" | "object"
                ) {
                    return Err(SemanticError("unsupported non-decoration path"));
                }
                binder.semantics.artifacts.push(SemanticArtifact {
                    reference,
                    kind: SemanticArtifactKind::Decoration,
                });
            } else {
                binder.references.entry(owner).or_default().push(reference);
            }
        }
    }
    binder.visit(body, None, 0, false)?;
    if !binder.references.is_empty() {
        return Err(SemanticError("paint outside retained DOM structure"));
    }
    for (index, labels) in binder.headers {
        let headers = match &mut binder.semantics.nodes[index].role {
            SemanticRole::TableData { headers, .. } | SemanticRole::TableHeader { headers, .. } => {
                headers
            }
            _ => return Err(SemanticError("headers attribute requires table cell")),
        };
        for label in labels {
            headers.push(
                *binder
                    .ids
                    .get(&label)
                    .ok_or(SemanticError("unknown author header ID"))?,
            );
        }
    }
    binder.semantics.validate(scene)?;
    Ok(binder.semantics)
}

struct Binder<'a> {
    tree: &'a DomTree,
    scene: &'a DocumentScene,
    semantics: DocumentSemantics,
    references: HashMap<NodeId, Vec<Ref>>,
    ids: HashMap<String, u32>,
    headers: Vec<(usize, Vec<String>)>,
    group: u32,
    visited: usize,
}

impl Binder<'_> {
    fn node(&mut self, parent: Option<u32>, role: SemanticRole) -> Result<u32> {
        if self.semantics.nodes.len() >= MAX_SEMANTIC_NODES {
            return Err(SemanticError("semantic node budget"));
        }
        let id = self.semantics.nodes.len() as u32;
        self.semantics.nodes.push(SemanticNode {
            id,
            parent,
            role,
            items: vec![],
        });
        if let Some(p) = parent {
            self.semantics.nodes[p as usize]
                .items
                .push(SemanticItem::Child(id));
        }
        Ok(id)
    }

    fn visit(
        &mut self,
        owner: NodeId,
        parent: Option<u32>,
        depth: usize,
        mut in_header: bool,
    ) -> Result<()> {
        self.visited += 1;
        if depth > MAX_SEMANTIC_DEPTH || self.visited > MAX_SEMANTIC_REFERENCES {
            return Err(SemanticError("DOM semantic traversal budget"));
        }
        let node = self
            .tree
            .get_node(owner)
            .ok_or(SemanticError("missing semantic DOM owner"))?;
        let Some(el) = node.as_element() else {
            return Ok(());
        };
        let tag = el.local.as_ref();
        if matches!(tag, "script" | "style" | "template" | "noscript") {
            return Ok(());
        }
        if node
            .get_attribute("lang")
            .is_some_and(|l| l != self.semantics.language)
            || node.get_attribute("role").is_some()
            || node
                .attrs()
                .unwrap_or_default()
                .iter()
                .any(|a| a.name.local.as_ref().starts_with("aria-"))
        {
            return Err(SemanticError(
                "unsupported author role, language change, or ARIA metadata",
            ));
        }
        let children = self.tree.children(owner);
        let mut text = String::new();
        let mut elements = Vec::new();
        let mut refs = self.references.remove(&owner).unwrap_or_default();
        for child in children {
            let n = self
                .tree
                .get_node(child)
                .ok_or(SemanticError("missing child"))?;
            if let Some(value) = n.text_content_of_text_node() {
                text.push_str(value);
                if let Some(extra) = self.references.remove(&child) {
                    refs.extend(extra);
                }
            } else if n.as_element().is_some() {
                elements.push(child);
            }
        }
        // A block-level paint owner cannot prove which inline item it
        // represented. Fail closed rather than flattening emphasized text.
        if !text.trim().is_empty() && !elements.is_empty() {
            return Err(SemanticError("mixed text requires inline source ranges"));
        }
        let span = |key| {
            node.get_attribute(key)
                .unwrap_or("1")
                .parse::<u32>()
                .map_err(|_| SemanticError("invalid span"))
        };
        let mut role = match tag {
            "body" if text.trim().is_empty() => None,
            "body" | "div" | "header" | "footer" | "main" | "address" | "aside" => {
                Some(SemanticRole::Division)
            }
            "section" | "article" => Some(SemanticRole::Section),
            "span" | "br" | "wbr" => None,
            "p" => Some(SemanticRole::Paragraph),
            "strong" => Some(SemanticRole::Strong),
            "em" => Some(SemanticRole::Emphasis),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some(SemanticRole::Heading {
                level: tag.as_bytes()[1] - b'0',
            }),
            "table" => Some(SemanticRole::Table),
            "thead" | "tbody" | "tfoot" => {
                in_header = tag == "thead";
                self.group += 1;
                None
            }
            "tr" => Some(SemanticRole::TableRow { group: self.group }),
            "th" => {
                let scope = match node.get_attribute("scope") {
                    Some("col") => SemanticTableScope::Column,
                    Some("row") => SemanticTableScope::Row,
                    _ => return Err(SemanticError("explicit row/column header scope required")),
                };
                Some(SemanticRole::TableHeader {
                    scope,
                    headers: vec![],
                    row_span: span("rowspan")?,
                    col_span: span("colspan")?,
                })
            }
            "td" => Some(SemanticRole::TableData {
                headers: vec![],
                row_span: span("rowspan")?,
                col_span: span("colspan")?,
            }),
            "img" => match node.get_attribute("alt") {
                Some("") => {
                    if refs.len() != 1 {
                        return Err(SemanticError(
                            "decorative image requires exactly one paint operation",
                        ));
                    }
                    self.semantics.artifacts.push(SemanticArtifact {
                        reference: refs[0],
                        kind: SemanticArtifactKind::DecorativeImage,
                    });
                    return Ok(());
                }
                Some(alt) => Some(SemanticRole::Figure {
                    alt: alt.to_owned(),
                }),
                None => return Err(SemanticError("image missing alt text")),
            },
            "a" => Some(SemanticRole::Link {
                target: node
                    .get_attribute("href")
                    .ok_or(SemanticError("link needs target"))?
                    .to_owned(),
            }),
            "ul" => Some(SemanticRole::List {
                numbering: SemanticListNumbering::Unordered,
            }),
            "ol" if ["type", "start", "reversed"]
                .iter()
                .all(|k| node.get_attribute(k).is_none()) =>
            {
                Some(SemanticRole::List {
                    numbering: SemanticListNumbering::Decimal,
                })
            }
            "li" if node.get_attribute("value").is_none() => Some(SemanticRole::ListItem),
            _ => {
                return Err(SemanticError(
                    "unsupported DOM element in explicit semantics",
                ));
            }
        };
        let mut id = match role.take() {
            Some(role) => Some(self.node(parent, role)?),
            None => parent,
        };
        if tag == "li" {
            id = Some(self.node(id, SemanticRole::ListBody)?);
        }
        if let Some(author_id) = node.get_attribute("id")
            && (author_id.is_empty()
                || author_id.len() > MAX_SEMANTIC_STRING_BYTES
                || self
                    .ids
                    .insert(
                        author_id.to_owned(),
                        if tag == "th" {
                            id.unwrap_or(u32::MAX)
                        } else {
                            u32::MAX
                        },
                    )
                    .is_some())
        {
            return Err(SemanticError("ambiguous semantic author ID"));
        }
        if let Some(names) = node.get_attribute("headers") {
            if !matches!(tag, "td" | "th") || names.len() > MAX_SEMANTIC_STRING_BYTES {
                return Err(SemanticError("unsupported headers attribute"));
            }
            self.headers.push((
                id.ok_or(SemanticError("orphan cell"))? as usize,
                names.split_ascii_whitespace().map(str::to_owned).collect(),
            ));
        }
        if !text.trim().is_empty() && refs.is_empty() {
            return Err(SemanticError("author text lacks retained paint"));
        }
        if !refs.is_empty() {
            let id = id.ok_or(SemanticError("unowned body paint"))?;
            let mut per_page = BTreeMap::<usize, Vec<Ref>>::new();
            for r in refs {
                per_page.entry(r.page_index).or_default().push(r);
            }
            let mut painted = String::new();
            let mut original: Vec<Ref> = vec![];
            for (index, (_, page)) in per_page.into_iter().enumerate() {
                if in_header && index > 0 {
                    if original.len() != page.len() {
                        return Err(SemanticError("repeat width mismatch"));
                    }
                    let mut header = Some(id);
                    while let Some(h) = header {
                        let n = &self.semantics.nodes[h as usize];
                        if matches!(n.role, SemanticRole::TableHeader { .. }) {
                            break;
                        }
                        header = n.parent;
                    }
                    let header =
                        header.ok_or(SemanticError("repeated source lacks header owner"))?;
                    for (reference, original) in page.into_iter().zip(original.iter().copied()) {
                        self.semantics.artifacts.push(SemanticArtifact {
                            reference,
                            kind: SemanticArtifactKind::RepeatedTableHeader { original, header },
                        });
                    }
                    continue;
                }
                for &reference in &page {
                    let op = &self.scene.pages[reference.page_index].operations
                        [reference.operation_index];
                    let item = match op {
                        Operation::Text { text, .. } => {
                            painted.push_str(text);
                            SemanticItem::Content(reference)
                        }
                        Operation::Image { .. } => SemanticItem::Content(reference),
                        Operation::Link { .. } => SemanticItem::Annotation(reference),
                        Operation::Path { .. } => {
                            return Err(SemanticError("path is not semantic content"));
                        }
                    };
                    self.semantics.nodes[id as usize].items.push(item);
                }
                if in_header {
                    original = page;
                }
            }
            if !text.split_whitespace().eq(painted.split_whitespace()) {
                return Err(SemanticError(
                    "painted text differs from retained author content",
                ));
            }
        }
        for child in elements {
            self.visit(child, id, depth + 1, in_header)?;
        }
        Ok(())
    }
}
