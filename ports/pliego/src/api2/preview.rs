/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Offline, bounded native replay of an immutable API 2 delivery.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;

use rand::random;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::artifacts::{
    EncodedProfileNullScene, EncodedResource, render_profile_null_preview,
    render_profile_null_preview_resolution,
};
use super::{current_engine_identity, hex_lower};
use crate::session::{
    BoundDirectory, create_private_directory, promote_staged_artifacts_into,
    remove_empty_private_container,
};

const REQUEST_MAX: u64 = 1024 * 1024;
const INPUT_MAX: u64 = 128 * 1024 * 1024;
const MANIFEST_MAX: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const SCENE_MEDIA: &str = "application/vnd.pliego.document-scene+json";
const BUNDLE_MEDIA: &str = "application/vnd.pliego.bundle-manifest+json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewRequest {
    schema: String,
    version: u32,
    bundle_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewResolutionRequest {
    schema: String,
    version: u32,
    bundle_sha256: String,
    page: u32,
    scale: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    path: String,
    media_type: String,
    sha256: String,
    bytes: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    version: u32,
    entries: Vec<Descriptor>,
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex_lower(&Sha256::digest(bytes)))
}
fn valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn canonical<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    // Workspace feature unification can enable serde_json's preserve_order.
    // Preview wire order must not depend on that build feature or insertion order.
    fn sort_objects(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for child in map.values_mut() {
                    sort_objects(child);
                }
                map.sort_keys();
            },
            serde_json::Value::Array(values) => values.iter_mut().for_each(sort_objects),
            _ => {},
        }
    }
    let mut value = serde_json::to_value(value).map_err(|e| e.to_string())?;
    sort_objects(&mut value);
    serde_json::to_vec(&value).map_err(|e| e.to_string())
}
fn parse_request(reader: &mut impl Read) -> Result<PreviewRequest, String> {
    let mut bytes = Vec::new();
    reader
        .take(REQUEST_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > REQUEST_MAX {
        return Err("preview request exceeds byte budget".into());
    }
    let request: PreviewRequest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if request.schema != "pliego.preview-request"
        || request.version != 1
        || !valid_digest(&request.bundle_sha256)
        || canonical(&request)? != bytes
    {
        return Err("preview request is not canonical version 1".into());
    }
    Ok(request)
}

fn parse_resolution_request(reader: &mut impl Read) -> Result<PreviewResolutionRequest, String> {
    let mut bytes = Vec::new();
    reader
        .take(REQUEST_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > REQUEST_MAX {
        return Err("preview resolution request exceeds byte budget".into());
    }
    let request: PreviewResolutionRequest =
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if request.schema != "pliego.preview-resolution-request"
        || request.version != 1
        || !valid_digest(&request.bundle_sha256)
        || request.page == 0
        || !(1..=4).contains(&request.scale)
        || canonical(&request)? != bytes
    {
        return Err("preview resolution request is not canonical version 1".into());
    }
    Ok(request)
}

pub(crate) fn write_preview_contract_probe(
    writer: &mut impl Write,
    servo_base: &str,
) -> Result<(), String> {
    let engine = current_engine_identity(servo_base).map_err(|e| e.to_string())?;
    let mut bytes = canonical(&serde_json::json!({
        "schema":"pliego.preview-contract", "version":1, "engine":engine,
        "request_version":1,"result_version":1,"renderer":"vello-cpu","scale":1,"dpi":96,
        "job_root_transport":"cwd-preview-v1","request_max_bytes":REQUEST_MAX,
        "input_max_bytes":INPUT_MAX,"page_max_count":100,"page_max_pixels":4_000_000,
        "total_max_pixels":100_000_000,"output_max_bytes":67_108_864
    }))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).map_err(|e| e.to_string())
}

pub(crate) fn execute_preview(reader: &mut impl Read, servo_base: &str) -> Result<Vec<u8>, String> {
    let request = parse_request(reader)?;
    let engine = current_engine_identity(servo_base).map_err(|e| e.to_string())?;
    let root = BoundDirectory::open_private(std::env::current_dir().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    execute_bound(&root, &request, engine)
}

pub(crate) fn write_preview_resolution_contract_probe(
    writer: &mut impl Write,
    servo_base: &str,
) -> Result<(), String> {
    let engine = current_engine_identity(servo_base).map_err(|e| e.to_string())?;
    let mut bytes = canonical(&serde_json::json!({
        "schema":"pliego.preview-resolution-contract", "version":1, "engine":engine,
        "request_version":1, "result_version":1, "renderer":"vello-cpu",
        "scale_min":1, "scale_max":4, "dpi_per_scale":96,
        "job_root_transport":"cwd-preview-resolution-v1", "request_max_bytes":REQUEST_MAX,
        "input_max_bytes":INPUT_MAX, "page_max_count":100,
        "page_max_pixels":pliego::raster::RESOLUTION_MAX_PAGE_PIXELS,
        "output_max_bytes":pliego::raster::RESOLUTION_MAX_OUTPUT_BYTES,
        "raster_estimate_max_bytes":pliego::raster::RESOLUTION_MAX_RASTER_ESTIMATE_BYTES
    }))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).map_err(|e| e.to_string())
}

pub(crate) fn execute_preview_resolution(
    reader: &mut impl Read,
    servo_base: &str,
) -> Result<Vec<u8>, String> {
    let request = parse_resolution_request(reader)?;
    let engine = current_engine_identity(servo_base).map_err(|e| e.to_string())?;
    let root = BoundDirectory::open_private(std::env::current_dir().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    execute_resolution_bound(&root, &request, engine)
}

fn execute_resolution_bound(
    root: &BoundDirectory,
    request: &PreviewResolutionRequest,
    engine: super::EngineIdentity,
) -> Result<Vec<u8>, String> {
    let names = root.child_names(1).map_err(|e| e.to_string())?;
    if names != vec![OsStr::new("input").to_owned()] {
        return Err("preview job must contain only input".into());
    }
    let input = root
        .open_child(OsStr::new("input"))
        .map_err(|e| e.to_string())?;
    let (scene, source) = load_bundle(&input, &request.bundle_sha256)?;
    let rendered = render_profile_null_preview_resolution(&scene, request.page, request.scale)
        .map_err(|e| e.to_string())?;
    let output = Descriptor {
        path: format!("output/page-{:04}.png", request.page),
        media_type: "image/png".into(),
        sha256: digest(&rendered.png),
        bytes: rendered.png.len() as u64,
    };
    let mut receipt = canonical(&serde_json::json!({
        "schema":"pliego.preview-resolution-result", "version":1,
        "engine":engine, "source":source, "renderer":"vello-cpu",
        "page":request.page, "scale":request.scale, "dpi":96 * request.scale,
        "width":rendered.width, "height":rendered.height, "output":output
    }))?;
    receipt.push(b'\n');
    publish(
        root,
        std::slice::from_ref(&rendered.png),
        request.page as usize,
    )?;
    Ok(receipt)
}

fn execute_bound(
    root: &BoundDirectory,
    request: &PreviewRequest,
    engine: super::EngineIdentity,
) -> Result<Vec<u8>, String> {
    let names = root.child_names(1).map_err(|e| e.to_string())?;
    if names != vec![OsStr::new("input").to_owned()] {
        return Err("preview job must contain only input".into());
    }
    let input = root
        .open_child(OsStr::new("input"))
        .map_err(|e| e.to_string())?;
    let (scene, source) = load_bundle(&input, &request.bundle_sha256)?;
    let pages = render_profile_null_preview(&scene).map_err(|e| e.to_string())?;
    let descriptors: Vec<_> = pages
        .iter()
        .enumerate()
        .map(|(index, bytes)| Descriptor {
            path: format!("output/page-{:04}.png", index + 1),
            media_type: "image/png".into(),
            sha256: digest(bytes),
            bytes: bytes.len() as u64,
        })
        .collect();
    let mut receipt = canonical(
        &serde_json::json!({"schema":"pliego.preview-result","version":1,
        "engine":engine,"source":source,"renderer":"vello-cpu","scale":1,"dpi":96,"pages":descriptors}),
    )?;
    // Serialize the full success frame before making any public output visible.
    receipt.push(b'\n');
    publish(root, &pages, 1)?;
    Ok(receipt)
}

#[cfg(test)]
pub(super) fn load_bundle_for_diagnostic(
    input: &BoundDirectory,
    expected_hash: &str,
) -> Result<(EncodedProfileNullScene, serde_json::Value), String> {
    load_bundle(input, expected_hash)
}

fn load_bundle(
    input: &BoundDirectory,
    expected_hash: &str,
) -> Result<(EncodedProfileNullScene, serde_json::Value), String> {
    // Path metadata is only a size hint; the bound reader checks the opened handle,
    // single-link identity, alias status, exact length and directory authority.
    let size = fs::symlink_metadata(
        input
            .current_path()
            .map_err(|e| e.to_string())?
            .join("bundle.json"),
    )
    .map_err(|e| e.to_string())?
    .len();
    if size > MANIFEST_MAX {
        return Err("bundle manifest exceeds byte budget".into());
    }
    let bytes = input
        .read_single_link_child(OsStr::new("bundle.json"), size)
        .map_err(|e| e.to_string())?;
    if digest(&bytes) != expected_hash {
        return Err("bundle digest mismatch".into());
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    // API 2 bundles use typed field order and exactly one trailing LF.
    let mut manifest_frame = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
    manifest_frame.push(b'\n');
    if manifest.schema != "pliego.bundle-manifest"
        || manifest.version != 1
        || manifest_frame != bytes
    {
        return Err("bundle manifest is not canonical version 1".into());
    }
    validate_manifest(&manifest, size)?;
    let expected: BTreeMap<_, _> = manifest
        .entries
        .iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect();
    let mut loaded = BTreeMap::new();
    let mut expected_root = BTreeSet::from([
        "bundle.json".to_owned(),
        "document.pdf".to_owned(),
        "scene.json".to_owned(),
    ]);
    if manifest.entries.len() > 2 {
        expected_root.insert("resources".into());
    }
    let before = input
        .child_names(MAX_ENTRIES + 1)
        .map_err(|e| e.to_string())?;
    let actual: BTreeSet<_> = before
        .iter()
        .map(|n| n.to_str().map(str::to_owned).ok_or("non UTF-8 input node"))
        .collect::<Result<_, _>>()?;
    if actual != expected_root {
        return Err("input closure differs from bundle".into());
    }
    for name in ["document.pdf", "scene.json"] {
        let entry = expected[name];
        let content = input
            .read_single_link_child(OsStr::new(name), entry.bytes)
            .map_err(|e| e.to_string())?;
        if digest(&content) != entry.sha256 {
            return Err(format!("{name} digest mismatch"));
        }
        loaded.insert(name.to_owned(), content);
    }
    let mut resources = BTreeMap::new();
    if manifest.entries.len() > 2 {
        let directory = input
            .open_child(OsStr::new("resources"))
            .map_err(|e| e.to_string())?;
        let names = directory
            .child_names(MAX_ENTRIES)
            .map_err(|e| e.to_string())?;
        let expected_names: BTreeSet<_> = manifest
            .entries
            .iter()
            .filter_map(|e| e.path.strip_prefix("resources/").map(str::to_owned))
            .collect();
        let actual: BTreeSet<_> = names
            .iter()
            .map(|n| {
                n.to_str()
                    .map(str::to_owned)
                    .ok_or("non UTF-8 resource node")
            })
            .collect::<Result<_, _>>()?;
        if actual != expected_names {
            return Err("resource closure differs from bundle".into());
        }
        for name in &names {
            let name_str = name.to_str().ok_or("non UTF-8 resource node")?;
            let entry = expected[&format!("resources/{name_str}")];
            let content = directory
                .read_single_link_child(name, entry.bytes)
                .map_err(|e| e.to_string())?;
            if digest(&content) != entry.sha256 {
                return Err("resource digest mismatch".into());
            }
            let media_type = match entry.media_type.as_str() {
                "application/octet-stream" => "application/octet-stream",
                "image/png" => "image/png",
                "image/jpeg" => "image/jpeg",
                _ => return Err("unsupported resource media type".into()),
            };
            resources.insert(
                entry.sha256.clone(),
                EncodedResource {
                    media_type,
                    bytes: content,
                },
            );
        }
        if names
            != directory
                .child_names(names.len())
                .map_err(|e| e.to_string())?
        {
            return Err("resource closure changed".into());
        }
    }
    if before != input.child_names(before.len()).map_err(|e| e.to_string())? {
        return Err("input closure changed".into());
    }
    let scene_entry = expected["scene.json"];
    let source = serde_json::json!({"bundle":Descriptor {path:"bundle.json".into(),media_type:BUNDLE_MEDIA.into(),sha256:expected_hash.into(),bytes:size},
        "scene":scene_entry,"pdf":expected["document.pdf"]});
    Ok((
        EncodedProfileNullScene {
            bytes: loaded.remove("scene.json").ok_or("missing scene")?,
            sha256: scene_entry.sha256.clone(),
            media_type: SCENE_MEDIA,
            resources,
        },
        source,
    ))
}

fn validate_manifest(manifest: &Manifest, manifest_bytes: u64) -> Result<(), String> {
    if !(2..=MAX_ENTRIES).contains(&manifest.entries.len()) {
        return Err("invalid bundle entry count".into());
    }
    let mut total = manifest_bytes;
    let mut previous: Option<&str> = None;
    let mut pdf = false;
    let mut scene = false;
    for entry in &manifest.entries {
        if previous.is_some_and(|p| p.as_bytes() >= entry.path.as_bytes())
            || !valid_digest(&entry.sha256)
        {
            return Err("bundle entries must be ordered, unique and addressed".into());
        }
        previous = Some(&entry.path);
        total = total
            .checked_add(entry.bytes)
            .filter(|n| *n <= INPUT_MAX)
            .ok_or("bundle exceeds input byte budget")?;
        match entry.path.as_str() {
            "document.pdf" if entry.media_type == "application/pdf" => pdf = true,
            "scene.json" if entry.media_type == SCENE_MEDIA => scene = true,
            path if path
                .strip_prefix("resources/")
                .is_some_and(|name| entry.sha256 == format!("sha256:{name}")) =>
            {
                if !matches!(
                    entry.media_type.as_str(),
                    "application/octet-stream" | "image/png" | "image/jpeg"
                ) {
                    return Err("unsupported resource media type".into());
                }
            },
            _ => return Err("invalid bundle entry path or media type".into()),
        }
    }
    if !pdf || !scene {
        return Err("bundle must contain PDF and scene".into());
    }
    Ok(())
}

fn publish(root: &BoundDirectory, pages: &[Vec<u8>], first_page: usize) -> Result<(), String> {
    let root_path = root.current_path().map_err(|e| e.to_string())?;
    let parent = root_path.parent().ok_or("preview job has no parent")?;
    let mut container: Option<PathBuf> = None;
    for _ in 0..16 {
        let nonce: [u8; 16] = random();
        let candidate = parent.join(format!(".pliego-preview-stage-{}", hex_lower(&nonce)));
        match create_private_directory(&candidate) {
            Ok(()) => {
                container = Some(candidate);
                break;
            },
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {},
            Err(e) => return Err(e.to_string()),
        }
    }
    let container = container.ok_or("cannot reserve preview staging")?;
    let staged = container.join("output");
    let result = (|| {
        create_private_directory(&staged).map_err(|e| e.to_string())?;
        for (index, bytes) in pages.iter().enumerate() {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(staged.join(format!("page-{:04}.png", index + first_page)))
                .map_err(|e| e.to_string())?;
            file.write_all(bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
        }
        BoundDirectory::open_private(staged.clone())
            .map_err(|e| e.to_string())?
            .sync_all()
            .map_err(|e| e.to_string())?;
        promote_staged_artifacts_into(&container, &staged, root, OsStr::new("output"))
            .map_err(|e| e.to_string())
    })();
    // Retain nonempty private failures; never recursively remove caller-replaceable paths.
    let _ = remove_empty_private_container(&container);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_request_requires_exact_canonical_integer_page_and_scale() {
        let request = PreviewResolutionRequest {
            schema: "pliego.preview-resolution-request".into(),
            version: 1,
            bundle_sha256: digest(b"bundle"),
            page: 2,
            scale: 3,
        };
        let bytes = canonical(&request).unwrap();
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            format!(
                "{{\"bundle_sha256\":\"{}\",\"page\":2,\"scale\":3,\"schema\":\"pliego.preview-resolution-request\",\"version\":1}}",
                request.bundle_sha256
            )
        );
        assert!(parse_resolution_request(&mut bytes.as_slice()).is_ok());
        for (key, value) in [
            ("page", serde_json::json!(0)),
            ("page", serde_json::json!(-1)),
            ("page", serde_json::json!(1.5)),
            ("page", serde_json::json!(true)),
            ("scale", serde_json::json!(0)),
            ("scale", serde_json::json!(5)),
            ("scale", serde_json::json!(2.0)),
            ("scale", serde_json::json!(false)),
            ("extra", serde_json::json!(1)),
        ] {
            let mut changed = serde_json::to_value(&request).unwrap();
            changed[key] = value;
            let bytes = canonical(&changed).unwrap();
            assert!(parse_resolution_request(&mut bytes.as_slice()).is_err());
        }
        let mut framed = bytes.clone();
        framed.push(b'\n');
        assert!(parse_resolution_request(&mut framed.as_slice()).is_err());
        assert!(
            parse_resolution_request(&mut vec![b' '; REQUEST_MAX as usize + 1].as_slice()).is_err()
        );
        let wrong_order = serde_json::to_vec(&request).unwrap();
        assert!(parse_resolution_request(&mut wrong_order.as_slice()).is_err());
        let duplicate =
            String::from_utf8(bytes)
                .unwrap()
                .replacen("\"page\":2", "\"page\":2,\"page\":2", 1);
        assert!(parse_resolution_request(&mut duplicate.as_bytes()).is_err());
    }

    fn manifest() -> Manifest {
        Manifest {
            schema: "pliego.bundle-manifest".into(),
            version: 1,
            entries: vec![
                Descriptor {
                    path: "document.pdf".into(),
                    media_type: "application/pdf".into(),
                    sha256: digest(b"pdf"),
                    bytes: 3,
                },
                Descriptor {
                    path: "scene.json".into(),
                    media_type: SCENE_MEDIA.into(),
                    sha256: digest(b"scene"),
                    bytes: 5,
                },
            ],
        }
    }
    #[test]
    fn request_rejects_unknown_noncanonical_and_oversized() {
        for bytes in [
            b"{}".to_vec(),
            b"{\"schema\":\"pliego.preview-request\",\"version\":1,\"bundle_sha256\":\"bad\"}"
                .to_vec(),
            vec![b' '; REQUEST_MAX as usize + 1],
        ] {
            assert!(parse_request(&mut bytes.as_slice()).is_err());
        }
        let request = PreviewRequest {
            schema: "pliego.preview-request".into(),
            version: 1,
            bundle_sha256: digest(b"bundle"),
        };
        let bytes = canonical(&request).unwrap();
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            format!(
                "{{\"bundle_sha256\":\"{}\",\"schema\":\"pliego.preview-request\",\"version\":1}}",
                request.bundle_sha256
            )
        );
        assert!(parse_request(&mut bytes.as_slice()).is_ok());
        let mut trailing = bytes;
        trailing.push(b'\n');
        assert!(parse_request(&mut trailing.as_slice()).is_err());
    }
    #[test]
    fn manifest_rejects_budget_order_and_resource_identity() {
        let mut m = manifest();
        assert!(validate_manifest(&m, 100).is_ok());
        m.entries[0].bytes = INPUT_MAX;
        assert!(validate_manifest(&m, 100).is_err());
        let mut m = manifest();
        m.entries.swap(0, 1);
        assert!(validate_manifest(&m, 100).is_err());
        let mut m = manifest();
        m.entries.insert(
            1,
            Descriptor {
                path: "resources/../../escape".into(),
                media_type: "image/png".into(),
                sha256: digest(b"image"),
                bytes: 5,
            },
        );
        assert!(validate_manifest(&m, 100).is_err());
    }
    #[test]
    fn bundle_reader_rejects_tamper_and_unlisted_nodes() {
        let nonce: [u8; 16] = random();
        let path = std::env::temp_dir().join(format!("pliego-preview-test-{}", hex_lower(&nonce)));
        create_private_directory(&path).unwrap();
        let directory = BoundDirectory::open_private(path.clone()).unwrap();
        let m = manifest();
        let mut bundle = serde_json::to_vec(&m).unwrap();
        bundle.push(b'\n');
        fs::write(path.join("bundle.json"), &bundle).unwrap();
        fs::write(path.join("document.pdf"), b"pdf").unwrap();
        fs::write(path.join("scene.json"), b"scene").unwrap();
        let address = digest(&bundle);
        assert!(load_bundle(&directory, &address).is_ok());
        fs::write(path.join("scene.json"), b"xxxxx").unwrap();
        assert!(load_bundle(&directory, &address).is_err());
        fs::write(path.join("scene.json"), b"scene").unwrap();
        fs::write(path.join("extra"), b"extra").unwrap();
        assert!(load_bundle(&directory, &address).is_err());
        // Remove only the exact files this test created, never a recursive pathname.
        for name in ["bundle.json", "document.pdf", "scene.json", "extra"] {
            fs::remove_file(path.join(name)).unwrap();
        }
        drop(directory);
        fs::remove_dir(path).unwrap();
    }
}
