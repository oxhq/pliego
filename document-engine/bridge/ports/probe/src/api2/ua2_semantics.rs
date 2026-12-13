/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Canonical resource envelope around the retained author-semantic model.
//! Resource replay proves model/scene consistency, not independent DOM provenance
//! or PDF/UA conformance. Publication supplies its separate validator evidence.

use pliego::DocumentScene;
use pliego::semantics::DocumentSemantics;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ArtifactError;

pub(super) const MEDIA_TYPE: &str = "application/vnd.pliego.document-semantics+json";
const MAX_RESOURCE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum ProfileSchema {
    #[serde(rename = "pliego.profile.pdfua2-2024")]
    PdfUa2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum SemanticSchema {
    #[serde(rename = "pliego.document-semantics.pdfua2-2024")]
    PdfUa2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum SemanticMediaType {
    #[serde(rename = "application/vnd.pliego.document-semantics+json")]
    DocumentSemantics,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    schema: ProfileSchema,
    version: u32,
}

impl Profile {
    fn supported() -> Self {
        Self { schema: ProfileSchema::PdfUa2, version: 1 }
    }

    pub(super) fn from_request(value: &Value) -> Result<Self, ArtifactError> {
        let profile: Self = serde_json::from_value(value.clone()).map_err(|error| {
            ArtifactError::new(format!("unsupported semantic profile: {error}"))
        })?;
        profile.validate()?;
        Ok(profile)
    }

    fn validate(&self) -> Result<(), ArtifactError> {
        if self != &Self::supported() {
            return Err(ArtifactError::new("unsupported semantic profile version"));
        }
        Ok(())
    }
}

/// Exactly the extension reference already reserved by DocumentScene v2.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SemanticLayerRef {
    schema: SemanticSchema,
    version: u32,
    profile: Profile,
    pub(super) resource: String,
    media_type: SemanticMediaType,
}

impl SemanticLayerRef {
    pub(super) fn new(resource: String) -> Self {
        Self {
            schema: SemanticSchema::PdfUa2,
            version: 1,
            profile: Profile::supported(),
            resource,
            media_type: SemanticMediaType::DocumentSemantics,
        }
    }

    pub(super) fn validate(&self) -> Result<(), ArtifactError> {
        self.profile.validate()?;
        if self.version != 1 {
            return Err(ArtifactError::new("unsupported semantic layer version"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SemanticResource {
    schema: SemanticSchema,
    version: u32,
    profile: Profile,
    document: DocumentSemantics,
}

fn canonical_bytes(resource: &SemanticResource) -> Result<Vec<u8>, ArtifactError> {
    let mut bytes = serde_json::to_vec(resource).map_err(|error| {
        ArtifactError::new(format!("cannot encode semantic resource: {error}"))
    })?;
    bytes.push(b'\n');
    if bytes.len() > MAX_RESOURCE_BYTES {
        return Err(ArtifactError::new("semantic resource byte budget exceeded"));
    }
    Ok(bytes)
}

pub(super) fn encode(
    document: &DocumentSemantics,
    scene: &DocumentScene,
) -> Result<Vec<u8>, ArtifactError> {
    document.validate(scene).map_err(|error| {
        ArtifactError::new(format!("semantic document does not match canonical scene: {error}"))
    })?;
    canonical_bytes(&SemanticResource {
        schema: SemanticSchema::PdfUa2,
        version: 1,
        profile: Profile::supported(),
        document: document.clone(),
    })
}

pub(super) fn decode(
    layer: &SemanticLayerRef,
    bytes: &[u8],
    scene: &DocumentScene,
) -> Result<DocumentSemantics, ArtifactError> {
    layer.validate()?;
    if bytes.len() > MAX_RESOURCE_BYTES {
        return Err(ArtifactError::new("semantic resource byte budget exceeded"));
    }
    let resource: SemanticResource = serde_json::from_slice(bytes).map_err(|error| {
        ArtifactError::new(format!("cannot decode semantic resource: {error}"))
    })?;
    resource.profile.validate()?;
    if resource.version != layer.version || resource.profile != layer.profile {
        return Err(ArtifactError::new("semantic resource and layer profile/version differ"));
    }
    if canonical_bytes(&resource)? != bytes {
        return Err(ArtifactError::new("semantic resource bytes are not canonical"));
    }
    resource.document.validate(scene).map_err(|error| {
        ArtifactError::new(format!("semantic document does not match canonical scene: {error}"))
    })?;
    Ok(resource.document)
}
