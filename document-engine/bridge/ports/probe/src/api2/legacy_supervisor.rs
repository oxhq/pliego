// SPDX-License-Identifier: MPL-2.0
//! An API 1 document worker returns only a bounded receipt from private
//! staging. Neither a crash nor untrusted input can publish the partial PDF.
//! This is process separation for application-owned documents, not a sandbox.
use super::{Failure, Options, Result, available, publish};
use crate::session::{
    BoundDirectory, create_private_directory, path_metadata_is_alias, private_file_options,
    promote_staged_artifacts, remove_empty_private_container, validate_staged_artifacts,
};
use crate::sha;
use serde_json::Value;
use std::{
    borrow::Cow,
    ffi::OsStr,
    fs, io,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) const WORKER: &str = "__pliego_document_worker_v1";
const MARKER: &str = "PLIEGO_OBSCURA_WORKER_OWNER_V1";
const BASE: &str = ".pliego-supervised-";
const MAX_RECEIPT: u64 = 1_048_576;
const MAX_PDF: u64 = 134_217_728;
const MAX_SCENE: u64 = 33_554_432;

fn rejected() -> Failure {
    Failure::new(
        "WORKER_REJECTED",
        "the document worker did not return a valid artifact receipt",
    )
}

fn open_frame(dir: &BoundDirectory, name: &str, max: u64) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(dir.current_path()?.join(name))?;
    if !metadata.is_file() || path_metadata_is_alias(&metadata) || metadata.len() > max {
        return Err(rejected());
    }
    dir.read_single_link_child(OsStr::new(name), metadata.len())
        .map_err(Into::into)
}

fn json_file(dir: &BoundDirectory, name: &str, max: u64) -> Result<Value> {
    serde_json::from_slice(&open_frame(dir, name, max)?).map_err(|_| rejected())
}

fn staged_child(root: &BoundDirectory, relative: &str, max: u64) -> Result<Vec<u8>> {
    crate::api2::portable_path(relative, "legacy bundle entry").map_err(|_| rejected())?;
    let mut dir = BoundDirectory::open_private(root.current_path()?)?;
    let mut parts = relative.split('/').peekable();
    while let Some(name) = parts.next() {
        if parts.peek().is_none() {
            return open_frame(&dir, name, max);
        }
        dir = dir.open_child(OsStr::new(name))?;
    }
    Err(rejected())
}

// Win32 reports a normal DOS cwd to the child even if the parent bound the
// same private stage using a canonical verbatim drive path. Normalize only
// that prefix for receipt spelling; actual file operations keep bound paths.
fn receipt_spelling(path: &Path) -> Cow<'_, OsStr> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use std::path::{Component, Prefix};

        if path.is_absolute()
            && matches!(path.components().next(),
                Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_)))
        {
            let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            return Cow::Owned(std::ffi::OsString::from_wide(&wide[4..]));
        }
    }
    Cow::Borrowed(path.as_os_str())
}

fn receipt_matches(actual: Option<&str>, expected: &Path) -> bool {
    actual
        .is_some_and(|spelling| receipt_spelling(Path::new(spelling)) == receipt_spelling(expected))
}

fn rebind_bundle(
    staged: &Path,
    output_stage: &Path,
    output: &Path,
    artifacts: &Path,
    pdf: &[u8],
    frame: &mut Value,
) -> Result<()> {
    let dir = BoundDirectory::open_private(staged.to_owned())?;
    let path = dir.current_path()?.join("bundle.json");
    if fs::symlink_metadata(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Ok(());
    }
    let mut bundle = json_file(&dir, "bundle.json", MAX_RECEIPT * 16)?;
    let original = bundle["output"]["path"].as_str().ok_or_else(rejected)?;
    if bundle["schema"] != "pliego.bundle"
        || bundle["version"] != 1
        || bundle["render_id"] != frame["render_id"]
        || !receipt_matches(Some(original), output_stage)
        || bundle["output"]["sha256"] != sha(pdf)
        || bundle["output"]["bytes"].as_u64() != Some(pdf.len() as u64)
    {
        return Err(rejected());
    }
    let mut prior = "";
    let mut budget = crate::session::MAX_PROMOTION_TREE_BYTES;
    let entries = bundle["entries"].as_array().ok_or_else(rejected)?;
    if entries.len() > 16_383 {
        return Err(rejected());
    }
    for entry in entries {
        let name = entry["path"].as_str().ok_or_else(rejected)?;
        if name <= prior || name == "bundle.json" {
            return Err(rejected());
        }
        let size = entry["bytes"].as_u64().ok_or_else(rejected)?;
        budget = budget.checked_sub(size).ok_or_else(rejected)?;
        let data = staged_child(&dir, name, size)?;
        if data.len() as u64 != size || entry["sha256"] != sha(&data) {
            return Err(rejected());
        }
        prior = name;
    }
    if staged_child(&dir, "document.pdf", MAX_PDF)? != pdf {
        return Err(rejected());
    }
    let declared: std::collections::BTreeSet<_> = entries
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .map(str::to_owned)
        .collect();
    let mut observed = std::collections::BTreeSet::new();
    let mut pending = vec![(
        BoundDirectory::open_private(dir.current_path()?)?,
        String::new(),
        0usize,
    )];
    while let Some((parent, prefix, depth)) = pending.pop() {
        if depth > 8 {
            return Err(rejected());
        }
        for candidate in fs::read_dir(parent.current_path()?)? {
            let candidate = candidate?;
            let name = candidate.file_name();
            let leaf = name.to_str().ok_or_else(rejected)?;
            let relative = if prefix.is_empty() {
                leaf.to_owned()
            } else {
                format!("{prefix}/{leaf}")
            };
            let typ = candidate.file_type()?;
            if typ.is_dir() {
                pending.push((parent.open_child(&name)?, relative, depth + 1));
            } else if typ.is_file() && relative != "bundle.json" {
                observed.insert(relative);
                if observed.len() > declared.len() {
                    return Err(rejected());
                }
            } else if relative != "bundle.json" {
                return Err(rejected());
            }
        }
    }
    if observed != declared || !declared.contains("document.pdf") {
        return Err(rejected());
    }
    // All receipt paths are facts about the caller-visible location, not paths
    // that authorize writing before the stage is validated and promoted.
    let comparable_stage = receipt_spelling(staged);
    let rebind = |value: &mut Value| -> Result<()> {
        let p = value.as_str().ok_or_else(rejected)?;
        let comparable = receipt_spelling(Path::new(p));
        let relative = Path::new(&comparable)
            .strip_prefix(Path::new(&comparable_stage))
            .map_err(|_| rejected())?;
        if relative.as_os_str().is_empty() {
            return Err(rejected());
        }
        let rel = relative.to_str().ok_or_else(rejected)?.replace('\\', "/");
        if rel != "bundle.json" && !declared.contains(&rel) {
            return Err(rejected());
        }
        *value = serde_json::json!(artifacts.join(relative));
        Ok(())
    };
    for field in [
        "bundle",
        "environment_artifact",
        "layout_debug",
        "pages_artifact",
        "fonts_artifact",
        "rendered_image",
        "scene_artifact",
        "scene_report",
        "scene_preview",
        "pdf_structure",
    ] {
        if let Some(value) = frame.get_mut(field) {
            if !value.is_null() {
                rebind(value)?;
            }
        }
    }
    if let Some(array) = frame
        .get_mut("scene_previews")
        .and_then(Value::as_array_mut)
    {
        for value in array {
            rebind(value)?;
        }
    }
    bundle["output"]["path"] = serde_json::json!(output);
    let tmp = dir.current_path()?.join(".bundle-publication.tmp");
    let data = serde_json::to_vec(&bundle).map_err(|_| rejected())?;
    let mut file = private_file_options()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    {
        use io::Write;
        file.write_all(&data)?;
        file.sync_all()?;
    }
    drop(file);
    dir.current_path()?;
    fs::rename(tmp, path)?;
    Ok(())
}

fn process_failed() -> Failure {
    Failure::new(
        "WORKER_FAILED",
        "the document worker exited without a complete render",
    )
}

fn completed(status: ExitStatus, stage: &BoundDirectory, frame: &Value) -> Result<()> {
    if status.success() {
        if frame["status"] == "rendered" {
            return Ok(());
        }
        return Err(rejected());
    }
    // Never forward an arbitrary child diagnostic or stage pathname. A
    // recognized typed refusal retains the existing client contract.
    if status.code() == Some(1) && frame["status"] == "failed" {
        let code = frame["error"]["code"].as_str().ok_or_else(rejected)?;
        // Typed document terminal events can carry an author-supplied code.
        // Accept them only when the two closed failure records agree with
        // the frame, rather than trusting arbitrary worker stderr.
        if let Ok(dir) = BoundDirectory::open_private(stage.current_path()?.join("artifacts"))
            && let Ok(failure) = json_file(&dir, "failure.json", MAX_RECEIPT)
            && let Ok(readiness) = json_file(&dir, "readiness.json", MAX_RECEIPT)
            && failure == readiness
            && failure["status"] == "failed"
            && failure["render_id"] == frame["render_id"]
            && failure["error"] == frame["error"]
            && let Some(message) = failure["error"]["message"].as_str()
            && (1..=80).contains(&code.len())
            && code.as_bytes()[0].is_ascii_uppercase()
            && code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && message.len() <= 4096
            && !message.chars().any(char::is_control)
        {
            return Err(Failure::new(code, message));
        }
        let error = match code {
            "RESOURCE_DENIED" => Failure::denied(),
            "SCENE_ENCODING_FAILED" => Failure::new(code, "the document scene is unsupported"),
            "PDF_ENCODING_FAILED" => Failure::new(code, "the document PDF could not be encoded"),
            "CAPTURE_FAILED" | "SCENE_CAPTURE_FAILED" => {
                Failure::new(code, "the renderer rejected the document")
            }
            "SETTLEMENT_FAILED" => Failure::new(code, "document settlement did not complete"),
            _ => return Err(process_failed()),
        };
        stage.current_path()?;
        Err(error)
    } else {
        Err(process_failed())
    }
}

fn verify_artifacts(container: &Path, artifacts: &Path, frame: &Value) -> Result<()> {
    // Both paths are bounded by the same private directory; retain actual
    // sender paths only in the final frame, never include the temp paths.
    validate_staged_artifacts(artifacts, &[container])?;
    let dir = BoundDirectory::open_private(artifacts.to_owned())?;
    let environment = json_file(&dir, "environment.json", MAX_RECEIPT)?;
    let readiness = json_file(&dir, "readiness.json", MAX_RECEIPT)?;
    let scene_raw = open_frame(&dir, "scene.json", MAX_SCENE)?;
    let scene: Value = serde_json::from_slice(&scene_raw).map_err(|_| rejected())?;
    let id = frame["render_id"].as_str().ok_or_else(rejected)?;
    if environment != frame["environment"]
        || environment["render_id"].as_str() != Some(id)
        || readiness["render_id"].as_str() != Some(id)
        || frame["scene"]["sha256"] != sha(&scene_raw)
        || frame["scene"]["pages"].as_u64() != scene["pages"].as_array().map(|p| p.len() as u64)
        || !frame["scene"]["pages"].as_u64().is_some_and(|n| n != 0)
    {
        return Err(rejected());
    }
    json_file(
        &dir,
        "input-manifest.json",
        crate::api2::INPUT_MANIFEST_MAX_BYTES as u64,
    )?;
    let resources = dir.open_child(OsStr::new("resources"))?;
    let mut bytes = 0;
    for entry in fs::read_dir(resources.current_path()?)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(rejected)?;
        if name.len() != 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(rejected());
        }
        let max = 256 * 1024 * 1024 - bytes;
        let raw = open_frame(&resources, name, max)?;
        bytes += raw.len() as u64;
        if sha(&raw).strip_prefix("sha256:") != Some(name) {
            return Err(rejected());
        }
    }
    Ok(())
}

pub(super) fn render(options: &Options, render_id: &mut String) -> Result<Value> {
    // Check the original spelling before resolving the two directory handles.
    let out = std::path::absolute(&options.output)?;
    let artifacts = std::path::absolute(&options.artifacts)?;
    let overlap = || {
        Failure::new(
            "OUTPUT_ARTIFACTS_OVERLAP",
            "requested output must be outside the artifact directory",
        )
    };
    if options.artifact_owned {
        if out != artifacts.join("document.pdf") {
            return Err(overlap());
        }
    } else if out.starts_with(&artifacts) || artifacts.starts_with(&out) {
        return Err(overlap());
    }
    let (artifact_parent, artifacts) = available(&artifacts)?;
    let (out_parent, out) = if options.artifact_owned {
        (None, artifacts.join("document.pdf"))
    } else {
        let (parent, out) = available(&out).map_err(|error| match error.code.as_str() {
            "OUTPUT_EXISTS" => Failure::new(
                "OUTPUT_ALREADY_EXISTS",
                &format!("requested output already exists: {}", out.display()),
            ),
            "OUTPUT_FAILED" => Failure::new(
                "PUBLICATION_TRANSACTION_FAILED",
                "cannot begin publication transaction: output parent is unavailable",
            ),
            _ => error,
        })?;
        if out.starts_with(&artifacts) || artifacts.starts_with(&out) {
            return Err(overlap());
        }
        (Some(parent), out)
    };
    let caller_output = if options.artifact_owned {
        out.as_path()
    } else {
        options.output.as_path()
    };
    let name = format!("{BASE}{:032x}", rand::random::<u128>());
    let stage_path = artifact_parent.current_path()?.join(&name);
    create_private_directory(&stage_path)?;
    let stage = BoundDirectory::open_private(stage_path.clone())?;
    let proof = stage_path.join("receipt.json");
    let receipt = private_file_options()
        .create_new(true)
        .write(true)
        .open(&proof)?;
    let input = std::path::absolute(&options.input)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg(WORKER)
        .arg(input)
        .args(["--output", "document.pdf", "--artifacts", "artifacts"])
        .args(["--locale", &options.locale, "--timezone", &options.timezone])
        .args([
            "--page-size",
            &options.page_size,
            "--page-margins",
            &options.page_margins,
        ])
        .env(MARKER, &name)
        .current_dir(stage.current_path()?)
        .stdin(Stdio::null())
        .stdout(Stdio::from(receipt))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| process_failed())?;
    let limit = Instant::now() + Duration::from_secs(65);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < limit => thread::sleep(Duration::from_millis(10)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match other {
                    Ok(None) => Failure::new(
                        "WORKER_TIMEOUT",
                        "the document worker exceeded its deadline",
                    ),
                    _ => process_failed(),
                });
            }
        }
    };
    let mut frame = json_file(&stage, "receipt.json", MAX_RECEIPT).map_err(|_| process_failed())?;
    let staged_pdf = stage_path.join("document.pdf");
    let staged_artifacts = stage_path.join("artifacts");
    if let Err(error) = completed(status, &stage, &frame) {
        if status.code() == Some(1)
            && error.code != "WORKER_FAILED"
            && error.code != "WORKER_REJECTED"
            && frame["document_pdf"] == "document.pdf"
            && frame["artifacts"] == "artifacts"
            && fs::symlink_metadata(&staged_pdf).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && let Ok(dir) = BoundDirectory::open_private(staged_artifacts.clone())
        {
            let environment = json_file(&dir, "environment.json", MAX_RECEIPT)?;
            if environment["render_id"].as_str() != frame["render_id"].as_str() {
                return Err(rejected());
            }
            json_file(
                &dir,
                "input-manifest.json",
                crate::api2::INPUT_MANIFEST_MAX_BYTES as u64,
            )?;
            for entry in fs::read_dir(dir.current_path()?)? {
                let name = entry?.file_name();
                if !matches!(
                    name.to_str(),
                    Some(
                        "environment.json"
                            | "input-manifest.json"
                            | "failure.json"
                            | "readiness.json"
                    )
                ) {
                    return Err(rejected());
                }
            }
            drop(dir);
            validate_staged_artifacts(&staged_artifacts, &[&stage_path])?;
            artifact_parent.current_path()?;
            promote_staged_artifacts(&stage_path, &staged_artifacts, &artifacts)?;
            *render_id = frame["render_id"].as_str().ok_or_else(rejected)?.to_owned();
            if let Ok(actual) = stage.current_path() {
                let _ = fs::remove_file(actual.join("receipt.json"));
                drop(stage);
                let _ = remove_empty_private_container(&actual);
            }
        }
        return Err(error);
    }
    if !receipt_matches(frame["document_pdf"].as_str(), &staged_pdf)
        || !receipt_matches(frame["artifacts"].as_str(), &staged_artifacts)
    {
        return Err(rejected());
    }
    let pdf = open_frame(&stage, "document.pdf", MAX_PDF)?;
    if !pdf.starts_with(b"%PDF-") || !pdf.strip_suffix(b"\n").unwrap_or(&pdf).ends_with(b"%%EOF") {
        return Err(rejected());
    }
    rebind_bundle(
        &staged_artifacts,
        &staged_pdf,
        caller_output,
        &artifacts,
        &pdf,
        &mut frame,
    )?;
    verify_artifacts(&stage_path, &staged_artifacts, &frame)?;
    // The directory is a single complete unit and the independently requested
    // PDF is published last. If the last link fails, return an error and retain
    // the staged PDF and receipt. Do not replace a competing output.
    if !artifact_parent
        .current_path()?
        .join(artifacts.file_name().ok_or_else(rejected)?)
        .eq(&artifacts)
    {
        return Err(rejected());
    }
    promote_staged_artifacts(&stage_path, &staged_artifacts, &artifacts)?;
    if let Some(out_parent) = out_parent {
        publish(&out_parent, &out, &pdf)?;
    }
    *render_id = frame["render_id"].as_str().ok_or_else(rejected)?.to_owned();
    frame["document_pdf"] = serde_json::json!(caller_output);
    frame["artifacts"] = serde_json::json!(artifacts);
    // Cleanup cannot retroactively make a durable success fail.
    if let Ok(actual) = stage.current_path() {
        let _ = fs::remove_file(actual.join("document.pdf"));
        let _ = fs::remove_file(actual.join("receipt.json"));
        drop(stage);
        let _ = remove_empty_private_container(&actual);
    }
    Ok(frame)
}

pub(super) fn validate_worker_root() -> io::Result<()> {
    let cwd = std::env::current_dir()?;
    let bound = BoundDirectory::open_private(cwd)?;
    let path = bound.current_path()?;
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or("");
    if name
        .strip_prefix(BASE)
        .is_some_and(|n| n.len() == 32 && n.bytes().all(|x| x.is_ascii_hexdigit()))
        && std::env::var(MARKER).as_deref() == Ok(name)
    {
        Ok(())
    } else {
        Err(io::Error::other("missing private document worker root"))
    }
}
