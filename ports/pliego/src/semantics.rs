/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Internal author-semantic model for the PDF/UA-2 implementation. This is not
//! an advertised public profile or conformance result.
use std::collections::HashSet;
use std::fmt;

use crate::{DocumentScene, Operation};

pub const MAX_SEMANTIC_NODES: usize = 16_384;
pub const MAX_SEMANTIC_REFERENCES: usize = 262_144;
pub const MAX_SEMANTIC_STRING_BYTES: usize = 8_192;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SemanticContentRef {
    pub page_index: usize,
    pub operation_index: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SemanticRole {
    Heading { level: u8 },
    Paragraph,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SemanticNode {
    pub id: u32,
    pub parent: Option<u32>,
    pub role: SemanticRole,
    pub content: Vec<SemanticContentRef>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocumentSemantics {
    pub title: String,
    pub language: String,
    /// Logical DOM order, independently of paint order and pagination.
    pub nodes: Vec<SemanticNode>,
    /// Explicitly classified artifacts; never inferred from visual appearance.
    pub artifacts: Vec<SemanticContentRef>,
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
    /// Validate complete, unambiguous ownership before emitting tagged content.
    /// The first vertical slice admits heading/paragraph text and explicitly
    /// classified path/image artifacts. Links and richer semantic roles remain
    /// unimplemented, not silently converted to paragraphs or artifacts.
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
        let mut count = self.artifacts.len();
        for node in &self.nodes {
            count = count
                .checked_add(node.content.len())
                .ok_or(SemanticError("semantic reference budget"))?;
        }
        if count > MAX_SEMANTIC_REFERENCES {
            return Err(SemanticError("semantic reference budget"));
        }
        let mut owners = HashSet::with_capacity(count);
        let mut parents = HashSet::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if node.id as usize != index {
                return Err(SemanticError("semantic IDs must be dense logical ordinals"));
            }
            if let Some(parent) = node.parent {
                if parent >= node.id {
                    return Err(SemanticError("semantic parent must precede child"));
                }
                parents.insert(parent);
            }
            if matches!(node.role, SemanticRole::Heading { level } if !(1..=6).contains(&level)) {
                return Err(SemanticError("unsupported heading level"));
            }
            if node.content.is_empty() {
                return Err(SemanticError("semantic text node has no content"));
            }
            for reference in &node.content {
                let operation = scene
                    .pages
                    .get(reference.page_index)
                    .and_then(|page| page.operations.get(reference.operation_index))
                    .ok_or(SemanticError("semantic reference outside scene"))?;
                if !owners.insert(*reference) {
                    return Err(SemanticError("semantic content has multiple owners"));
                }
                if !matches!(operation, Operation::Text { text, glyphs, .. } if !text.is_empty() && !glyphs.is_empty())
                {
                    return Err(SemanticError(
                        "semantic text reference is not nonempty text",
                    ));
                }
            }
        }
        if !parents.is_empty() {
            // Every role in the initial vocabulary owns text. Do not invent an
            // interleaving between a parent's own content and its child nodes.
            return Err(SemanticError(
                "mixed parent content and children is not implemented",
            ));
        }
        for reference in &self.artifacts {
            let operation = scene
                .pages
                .get(reference.page_index)
                .and_then(|page| page.operations.get(reference.operation_index))
                .ok_or(SemanticError("artifact reference outside scene"))?;
            if !owners.insert(*reference) {
                return Err(SemanticError("semantic content has multiple owners"));
            }
            if !matches!(operation, Operation::Path { .. } | Operation::Image { .. }) {
                return Err(SemanticError("unsupported explicit artifact operation"));
            }
        }
        let actual = scene
            .pages
            .iter()
            .try_fold(0usize, |n, p| n.checked_add(p.operations.len()))
            .ok_or(SemanticError("scene operation count overflow"))?;
        if owners.len() != actual {
            return Err(SemanticError("scene content has no semantic owner"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, Glyph, OperationMeta, Page, Size, Utf8Range};

    fn text() -> Operation {
        Operation::Text {
            text: "A".into(),
            font: "test".into(),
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
    fn fixture() -> (DocumentScene, DocumentSemantics) {
        let scene = DocumentScene::new(Page {
            size: Size {
                width: 100.0,
                height: 100.0,
            },
            operations: vec![text(), text()],
        });
        let semantics = DocumentSemantics {
            title: "Authored title".into(),
            language: "en-US".into(),
            nodes: vec![
                SemanticNode {
                    id: 0,
                    parent: None,
                    role: SemanticRole::Heading { level: 1 },
                    content: vec![SemanticContentRef {
                        page_index: 0,
                        operation_index: 1,
                    }],
                },
                SemanticNode {
                    id: 1,
                    parent: None,
                    role: SemanticRole::Paragraph,
                    content: vec![SemanticContentRef {
                        page_index: 0,
                        operation_index: 0,
                    }],
                },
            ],
            artifacts: vec![],
        };
        (scene, semantics)
    }
    #[test]
    fn semantic_logical_order_does_not_require_paint_order() {
        let (scene, semantics) = fixture();
        assert!(semantics.validate(&scene).is_ok());
        assert_eq!(semantics.nodes[0].content[0].operation_index, 1);
    }
    #[test]
    fn semantic_duplicate_or_missing_owner_is_rejected() {
        let (scene, mut semantics) = fixture();
        semantics.nodes[1].content = semantics.nodes[0].content.clone();
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError("semantic content has multiple owners"))
        );
        let (_, mut semantics) = fixture();
        semantics.nodes.pop();
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError("scene content has no semantic owner"))
        );
    }
    #[test]
    fn semantic_invalid_reference_and_empty_glyphs_are_rejected() {
        let (mut scene, mut semantics) = fixture();
        semantics.nodes[0].content[0].page_index = 1;
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError("semantic reference outside scene"))
        );
        let (_, semantics) = fixture();
        if let Operation::Text { glyphs, .. } = &mut scene.pages[0].operations[1] {
            glyphs.clear();
        }
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError(
                "semantic text reference is not nonempty text"
            ))
        );
    }
    #[test]
    fn semantic_metadata_is_required_and_not_guessed() {
        let (scene, mut semantics) = fixture();
        semantics.title.clear();
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError("missing or oversized document title"))
        );
        let (_, mut semantics) = fixture();
        semantics.language = "en US".into();
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError(
                "missing, invalid, or unsupported document language"
            ))
        );
    }

    #[test]
    fn semantic_language_accepts_only_the_documented_well_formed_subset() {
        for language in [
            "en",
            "es-ES",
            "zh-Hant-TW",
            "de-1996",
            "sl-rozaj-biske",
            "es-419",
        ] {
            assert!(supported_language(language), "{language}");
        }
        for language in [
            "",
            "a",
            "en-a",
            "en-a-u",
            "en--US",
            "en-1234a-1234A",
            "en-US-US",
            "x-private",
            "i-klingon",
            "en-u-ca-gregory",
        ] {
            assert!(!supported_language(language), "{language}");
        }
    }
    #[test]
    fn semantic_hierarchy_and_heading_level_fail_closed() {
        let (scene, mut semantics) = fixture();
        semantics.nodes[1].parent = Some(0);
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError(
                "mixed parent content and children is not implemented"
            ))
        );
        semantics.nodes[1].parent = Some(1);
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError("semantic parent must precede child"))
        );
        semantics.nodes[1].parent = None;
        semantics.nodes[0].role = SemanticRole::Heading { level: 0 };
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError("unsupported heading level"))
        );
    }
    #[test]
    fn semantic_text_cannot_be_silently_reclassified_as_artifact() {
        let (scene, mut semantics) = fixture();
        semantics.artifacts = semantics.nodes.pop().unwrap().content;
        assert_eq!(
            semantics.validate(&scene),
            Err(SemanticError("unsupported explicit artifact operation"))
        );
    }
}
