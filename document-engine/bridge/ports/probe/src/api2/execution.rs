/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! One-shot API 2 execution and atomic job-root publication.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rand::random;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::artifacts::{EncodedProfileNullScene, EncodedResource, encode_profile_scene,
    profile_semantic_resource, render_profile_null_pdf, render_profile_pdf};
use super::input_job::load_input_job;
use std::collections::BTreeMap;
use super::ua2_validator::{ValidationEvidence, ValidatorConfig};
use super::{
    EngineIdentity, InvocationError, current_engine_identity, decode_render_request,
    encode_profile_null_scene, hex_lower,
};
use pliego::capture::SceneCapture;
use crate::session::{
    BoundDirectory, create_private_directory, promote_staged_artifacts_into,
    remove_empty_private_container,
};

#[path = "legacy.rs"]
pub(crate) mod legacy;

/// A frozen, descriptor-checked closure. No fallback file paths or network.
#[derive(Default)]
struct ResourceStore {
    content_index: BTreeMap<String, String>,
    blobs: BTreeMap<String, Vec<u8>>,
}
impl ResourceStore {
    fn resolve_content(&self, address: &str) -> Option<&[u8]> {
        self.blobs.get(self.content_index.get(address)?).map(Vec::as_slice)
    }
}

struct DocumentCaptureOutcome {
    capture: SceneCapture,
    resource_store: ResourceStore,
    readiness: Value,
    legacy: Option<crate::document_canvas::LegacyTrace>,
}

struct SessionError {
    code: String,
    message: String,
}

fn capture_document(request:&Value, manifest:&Value, resource_store: ResourceStore)
    -> Result<DocumentCaptureOutcome,SessionError>
{
    // Keep a renderer panic in the accepted-request failure channel. The
    // one-shot CLI cannot expose private document bytes from the panic hook.
    let original_hook=std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    // Give the actual document execution thread an observable identity for local
    // cancellation diagnostics. Publication remains on the one-shot caller.
    let result = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("Script#document".into())
            .spawn_scoped(scope, || crate::capture(request, manifest, &resource_store.blobs))
            .map(|worker| worker.join())
    });
    let result = match result {
        Ok(outcome) => outcome,
        Err(_) => {
            std::panic::set_hook(original_hook);
            return Err(SessionError {
                code: "CAPTURE_FAILED".into(),
                message: "could not start the document capture thread".into(),
            });
        }
    };
    std::panic::set_hook(original_hook);
    let (capture,readiness,legacy) = result.map_err(|_|SessionError {
        code:"CAPTURE_FAILED".into(),
        message:"renderer rejected the document during capture".into(),
    })?.map_err(|failure| SessionError {
        code: failure.code,
        message: failure.message,
    })?;
    Ok(DocumentCaptureOutcome {capture, resource_store, readiness, legacy})
}
const PDF_MEDIA_TYPE: &str = "application/pdf";
const BUNDLE_MEDIA_TYPE: &str = "application/vnd.pliego.bundle-manifest+json";
const JSON_MEDIA_TYPE: &str = "application/json";
const UA2_PROFILE_SCHEMA: &str = "pliego.profile.pdfua2-2024";
const CONFORMANCE_EVIDENCE_SCHEMA: &str = "pliego.conformance-evidence.pdfua2-2024";
const CONFORMANCE_EVIDENCE_MEDIA_TYPE: &str = "application/vnd.pliego.conformance-evidence+json";
const UA2_VALIDATOR_JAR_SHA256: &str = "19f6edd5c92841a38d9b3b018a555b7ba173b13e4e0d29edecc232e5ba6c1d70";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RequestedProfile {
    None,
    Ua2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiagnosticRetention {
    None,
    OnFailure,
    Always,
}

pub(crate) enum Api2CommandOutcome {
    Result { stdout: Vec<u8>, success: bool },
    TransportFailure { diagnostic: String },
}

impl Api2CommandOutcome {
    fn transport(diagnostic: impl Into<String>) -> Self {
        Self::TransportFailure {
            diagnostic: diagnostic.into(),
        }
    }
}

pub(crate) fn execute_render(
    reader: &mut impl Read,
    servo_base: &str,
) -> Result<Api2CommandOutcome, InvocationError> {
    execute_render_with_validator(reader, servo_base, None)
}

pub(crate) fn execute_render_with_validator(
    reader: &mut impl Read,
    servo_base: &str,
    validator: Option<&ValidatorConfig>,
) -> Result<Api2CommandOutcome, InvocationError> {
    // Reject malformed request frames before performing the comparatively expensive executable
    // identity hash. Establish identity before pairing the decoded request with its input job: once
    // that job is accepted, every remaining failure is either a terminal RenderResult or a
    // transport failure and must never be mislabeled as an invocation error.
    let request = decode_render_request(reader)?;
    let profile = requested_profile(&request, validator.is_some())?;
    if profile == RequestedProfile::Ua2 {
        validator.expect("profile admission requires a configured validator")
            .ensure_available().map_err(|error| InvocationError::new(error.to_string()))?;
    }
    let engine = current_engine_identity(servo_base)?;
    let job_root_path = std::env::current_dir().map_err(|error| {
        InvocationError::new(format!("cannot resolve the cwd-v1 job root: {error}"))
    })?;
    let loaded = load_input_job(&job_root_path, &request)?;
    let (job_root, input) = loaded.into_parts();
    input.require_request_binding(&request)?;
    let manifest = input.manifest(&request)?;
    let (_, loaded) = input.into_session_parts();
    let mut resources = ResourceStore::default();
    for (path, resource) in loaded {
        let (_, address, _, bytes) = resource.into_session_parts();
        resources.content_index.insert(address, path.clone());
        resources.blobs.insert(path, bytes);
    }
    let retention = diagnostic_retention(&request);
    // UA2 does not receive a fresh validator budget after capture and PDF
    // encoding. The existing ordinary capture timing path remains unchanged.
    let validation_deadline = (profile == RequestedProfile::Ua2).then(|| {
        Instant::now() + Duration::from_millis(request["settlement"]["limits"]["host_wall_ms"]
            .as_u64().expect("validated host-wall limit"))
    });

    let capture = capture_document(&request, &manifest, resources);
    match capture {
        Ok(capture) => Ok(finish_success(
            &job_root, request, engine, retention, capture, profile, validator, validation_deadline,
        )),
        Err(error) => Ok(finish_failure(
            &job_root,
            request,
            engine,
            retention,
            None,
            classify_session_error(&error),
            error.code,
            error.message,
        )),
    }
}

/// This gate precedes loading/accepting the input job. Unknown profiles and a
/// missing host validator cannot become an accepted request with ordinary output.
fn requested_profile(request: &Value, validator_configured: bool) -> Result<RequestedProfile, InvocationError> {
    let profile = request.get("profile").ok_or_else(|| InvocationError::new("render request is missing profile"))?;
    if profile.is_null() { return Ok(RequestedProfile::None); }
    let exact = profile.as_object().is_some_and(|object| object.len() == 2
        && object.get("schema").and_then(Value::as_str) == Some(UA2_PROFILE_SCHEMA)
        && object.get("version").and_then(Value::as_u64) == Some(1));
    if !exact { return Err(InvocationError::new("unsupported render profile")); }
    if !validator_configured {
        return Err(InvocationError::new("PDF/UA-2 requires an explicitly configured official validator"));
    }
    Ok(RequestedProfile::Ua2)
}

fn finish_success(
    job_root: &BoundDirectory,
    request: Value,
    engine: EngineIdentity,
    retention: DiagnosticRetention,
    capture: DocumentCaptureOutcome,
    profile: RequestedProfile,
    validator: Option<&ValidatorConfig>,
    validation_deadline: Option<Instant>,
) -> Api2CommandOutcome {
    let encoded = match profile {
        RequestedProfile::None => encode_profile_null_scene(&request, &capture.capture, |resource| {
            capture.resource_store.resolve_content(resource)
        }),
        RequestedProfile::Ua2 => {
            let semantics = match capture.capture.document_semantics.as_ref() {
                Some(Ok(semantics)) => semantics,
                unsupported => {
                    let message = match unsupported {
                        Some(Err(error)) => error.to_string(),
                        _ => "capture has no retained author semantics".into(),
                    };
                    return finish_failure(job_root, request, engine, retention, None,
                        StableErrorKind::Artifact, "DOCUMENT_SEMANTICS_UNSUPPORTED".into(), message);
                },
            };
            encode_profile_scene(&request, &capture.capture, semantics, |resource| {
                capture.resource_store.resolve_content(resource)
            })
        },
    };
    let mut scene = match encoded {
        Ok(scene) => scene,
        Err(error) => {
            return finish_failure(
                job_root,
                request,
                engine,
                retention,
                None,
                StableErrorKind::Artifact,
                "SCENE_ENCODING_FAILED".into(),
                error.to_string(),
            );
        },
    };
    let rendered = match profile {
        RequestedProfile::None => render_profile_null_pdf(&scene),
        RequestedProfile::Ua2 => render_profile_pdf(&scene),
    };
    let pdf = match rendered {
        Ok(pdf) if !pdf.is_empty() && pdf.starts_with(b"%PDF-") => pdf,
        Ok(_) => {
            return finish_failure(
                job_root,
                request,
                engine,
                retention,
                None,
                StableErrorKind::Artifact,
                "DOCUMENT_PDF_INVALID".into(),
                "generated PDF is empty or has no PDF header".into(),
            );
        },
        Err(error) => {
            return finish_failure(
                job_root,
                request,
                engine,
                retention,
                None,
                StableErrorKind::Artifact,
                "DOCUMENT_PDF_RENDER_FAILED".into(),
                error.to_string(),
            );
        },
    };

    let conformance = if profile == RequestedProfile::Ua2 {
        let Some(validator) = validator else {
            return finish_failure(job_root, request, engine, retention, None,
                StableErrorKind::Artifact, "CONFORMANCE_VALIDATOR_UNAVAILABLE".into(),
                "configured validator was unavailable after request admission".into());
        };
        let stage_root = match job_root.current_path() {
            Ok(path) => path,
            Err(error) => return Api2CommandOutcome::transport(format!("bound job root changed before validation: {error}")),
        };
        let Some(remaining_ms) = validation_deadline.and_then(remaining_validation_ms) else {
            return finish_failure(job_root, request, engine, retention, None,
                StableErrorKind::Artifact, "CONFORMANCE_DEADLINE_EXCEEDED".into(),
                "request host-wall budget was exhausted before official validation".into());
        };
        let validation = validator.validate_pdf_with_timeout(&stage_root, &pdf, remaining_ms);
        // Do not publish through a replaced job-root path after the subprocess.
        if let Err(error) = job_root.current_path() {
            return Api2CommandOutcome::transport(format!("bound job root changed during validation: {error}"));
        }
        if validation_deadline.and_then(remaining_validation_ms).is_none() {
            return finish_failure(job_root, request, engine, retention, None,
                StableErrorKind::Artifact, "CONFORMANCE_DEADLINE_EXCEEDED".into(),
                "request host-wall budget was exhausted during official validation".into());
        }
        let validation = match validation {
            Ok(validation) => validation,
            Err(error) => {
                let conformance = Conformance::failed(&request);
                return finish_failure_with_conformance(job_root, request, engine, retention, None,
                    StableErrorKind::Artifact, "CONFORMANCE_VALIDATION_FAILED".into(), error.to_string(), conformance);
            },
        };
        let evidence = match attach_conformance_evidence(&mut scene, &pdf, &engine, validation) {
            Ok(reference) => reference,
            Err(message) => {
                let conformance = Conformance::failed(&request);
                return finish_failure_with_conformance(job_root, request, engine, retention, None,
                    StableErrorKind::Artifact, "CONFORMANCE_EVIDENCE_INVALID".into(), message, conformance);
            },
        };
        Conformance { requested: Some(request["profile"].clone()), status: "satisfied", evidence: Some(evidence) }
    } else {
        Conformance::not_requested()
    };

    // Retained success diagnostics are committed before delivery. If they cannot be retained, no
    // deterministic delivery is exposed and the accepted request terminates as a transport failure.
    let diagnostics = if retention == DiagnosticRetention::Always {
        let bytes = match canonical_json(&SuccessDiagnostics {
            environment: &request["environment"],
            readiness: &capture.readiness,
        }) {
            Ok(bytes) => bytes,
            Err(error) => return Api2CommandOutcome::transport(error.to_string()),
        };
        match publish_diagnostics(job_root, "environment.json", &bytes) {
            Ok(diagnostics) => diagnostics,
            Err(error) => {
                return Api2CommandOutcome::transport(format!(
                    "cannot retain required API 2 diagnostics: {error}"
                ));
            },
        }
    } else {
        DiagnosticInventory::empty()
    };

    if profile == RequestedProfile::Ua2 && validation_deadline.and_then(remaining_validation_ms).is_none() {
        return finish_failure(job_root, request, engine, retention,
            (retention == DiagnosticRetention::Always).then_some(diagnostics),
            StableErrorKind::Artifact, "CONFORMANCE_DEADLINE_EXCEEDED".into(),
            "request host-wall budget was exhausted before delivery publication".into());
    }

    let delivery = match publish_delivery(job_root, pdf, scene) {
        Ok(delivery) => delivery,
        Err(error) => {
            return finish_failure(
                job_root,
                request,
                engine,
                retention,
                (retention == DiagnosticRetention::Always).then_some(diagnostics),
                StableErrorKind::Artifact,
                "DELIVERY_PUBLICATION_FAILED".into(),
                error.to_string(),
            );
        },
    };

    let result = SuccessResult {
        schema: "pliego.render-result",
        version: 1,
        api: super::API_VERSION,
        status: "success",
        request: &request,
        engine,
        delivery,
        conformance,
        diagnostics,
        error: None,
    };
    match canonical_json(&result) {
        Ok(stdout) => Api2CommandOutcome::Result {
            stdout,
            success: true,
        },
        Err(error) => Api2CommandOutcome::transport(error.to_string()),
    }
}

fn remaining_validation_ms(deadline: Instant) -> Option<u64> {
    deadline.checked_duration_since(Instant::now())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok()).filter(|remaining| *remaining != 0)
}

fn finish_failure(
    job_root: &BoundDirectory,
    request: Value,
    engine: EngineIdentity,
    retention: DiagnosticRetention,
    retained_diagnostics: Option<DiagnosticInventory>,
    kind: StableErrorKind,
    code: String,
    message: String,
) -> Api2CommandOutcome {
    let conformance = Conformance::not_evaluated(&request);
    finish_failure_with_conformance(job_root, request, engine, retention, retained_diagnostics,
        kind, code, message, conformance)
}

fn finish_failure_with_conformance(
    job_root: &BoundDirectory,
    request: Value,
    engine: EngineIdentity,
    retention: DiagnosticRetention,
    retained_diagnostics: Option<DiagnosticInventory>,
    kind: StableErrorKind,
    code: String,
    message: String,
    conformance: Conformance,
) -> Api2CommandOutcome {
    let diagnostics = if let Some(diagnostics) = retained_diagnostics {
        diagnostics
    } else if retention != DiagnosticRetention::None {
        let bytes = match canonical_json(&FailureDiagnostics {
            code: &code,
            message: &message,
        }) {
            Ok(bytes) => bytes,
            Err(error) => return Api2CommandOutcome::transport(error.to_string()),
        };
        match publish_diagnostics(job_root, "failure.json", &bytes) {
            Ok(diagnostics) => diagnostics,
            Err(error) => {
                return Api2CommandOutcome::transport(format!(
                    "cannot retain required API 2 diagnostics: {error}"
                ));
            },
        }
    } else {
        DiagnosticInventory::empty()
    };
    let result = FailureResult {
        schema: "pliego.render-result",
        version: 1,
        api: super::API_VERSION,
        status: "failed",
        request: &request,
        engine,
        delivery: None,
        conformance,
        diagnostics,
        error: ErrorDescriptor { kind },
    };
    match canonical_json(&result) {
        Ok(stdout) => Api2CommandOutcome::Result {
            stdout,
            success: false,
        },
        Err(error) => Api2CommandOutcome::transport(error.to_string()),
    }
}

fn ua2_profile() -> Value {
    serde_json::json!({"schema": UA2_PROFILE_SCHEMA, "version": 1})
}

/// Typed owned evidence is also consumed by the frozen-preview verifier. The
/// resource is external to scene.json so none of its digest bindings is cyclic.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConformanceEvidence {
    pub(super) schema: String,
    pub(super) version: u32,
    pub(super) profile: Value,
    pub(super) pdf_sha256: String,
    pub(super) scene_sha256: String,
    pub(super) semantics_sha256: String,
    pub(super) engine: EngineIdentity,
    pub(super) validation: ValidationEvidence,
}

#[derive(Serialize)]
struct ConformanceEvidenceReference {
    schema: &'static str,
    version: u32,
    profile: Value,
    resource: String,
    media_type: &'static str,
}

fn attach_conformance_evidence(
    scene: &mut EncodedProfileNullScene,
    pdf: &[u8],
    engine: &EngineIdentity,
    validation: ValidationEvidence,
) -> Result<ConformanceEvidenceReference, String> {
    let pdf_sha256 = content_address(pdf);
    let bare_pdf_sha256 = pdf_sha256.strip_prefix("sha256:").expect("canonical address");
    if validation.schema != "pliego.ua2-validation" || validation.version != 1
        || validation.validator != "veraPDF" || validation.validator_version != "1.30.3"
        || validation.profile != "ua2" || validation.pdf_sha256 != bare_pdf_sha256
        || validation.pdf_bytes != u64::try_from(pdf.len()).map_err(|_| "PDF size is not representable")?
        || !is_bare_sha256(&validation.java_sha256) || validation.jar_sha256 != UA2_VALIDATOR_JAR_SHA256
        || validation.report.passed_rules == 0 || validation.report.passed_checks == 0 {
        return Err("official validation evidence does not bind this exact PDF and validator contract".into());
    }
    if scene.sha256 != content_address(&scene.bytes) {
        return Err("encoded scene digest does not bind its bytes".into());
    }
    if scene.resources.values().any(|resource| resource.media_type == CONFORMANCE_EVIDENCE_MEDIA_TYPE) {
        return Err("encoded scene already contains conformance evidence".into());
    }
    // This revalidates the canonical scene/resource/model closure before adding
    // the sole permitted result-only evidence resource to that closure.
    let semantics_sha256 = profile_semantic_resource(scene).map_err(|error| error.to_string())?;
    let evidence = ConformanceEvidence {
        schema: CONFORMANCE_EVIDENCE_SCHEMA.into(), version: 1, profile: ua2_profile(),
        pdf_sha256, scene_sha256: scene.sha256.clone(), semantics_sha256,
        engine: engine.clone(), validation,
    };
    let bytes = canonical_json(&evidence).map_err(|error| error.to_string())?;
    let address = content_address(&bytes);
    if scene.resources.contains_key(&address) {
        return Err("conformance evidence resource collides with a scene resource".into());
    }
    scene.resources.insert(address.clone(), EncodedResource { media_type: CONFORMANCE_EVIDENCE_MEDIA_TYPE, bytes });
    Ok(ConformanceEvidenceReference { schema: CONFORMANCE_EVIDENCE_SCHEMA, version: 1,
        profile: ua2_profile(), resource: address, media_type: CONFORMANCE_EVIDENCE_MEDIA_TYPE })
}

fn is_bare_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn publish_delivery(
    job_root: &BoundDirectory,
    pdf: Vec<u8>,
    scene: EncodedProfileNullScene,
) -> Result<Delivery, PublicationError> {
    let mut entries = Vec::with_capacity(scene.resources.len() + 2);
    let pdf_descriptor = descriptor("document.pdf", PDF_MEDIA_TYPE, &pdf)?;
    entries.push(pdf_descriptor.clone());
    for (address, resource) in &scene.resources {
        let digest = address.strip_prefix("sha256:").ok_or_else(|| {
            PublicationError::new("scene resource has no canonical content-address prefix")
        })?;
        let path = format!("resources/{digest}");
        let entry = descriptor(&path, resource.media_type, &resource.bytes)?;
        if entry.sha256 != *address {
            return Err(PublicationError::new(
                "scene resource path and byte digest do not match",
            ));
        }
        entries.push(entry);
    }
    let scene_descriptor = descriptor("scene.json", scene.media_type, &scene.bytes)?;
    if scene_descriptor.sha256 != scene.sha256 {
        return Err(PublicationError::new(
            "scene descriptor does not match encoded scene identity",
        ));
    }
    entries.push(scene_descriptor.clone());
    entries.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));

    let bundle_bytes = canonical_json(&BundleManifest {
        schema: "pliego.bundle-manifest",
        version: 1,
        entries: &entries,
    })?;
    let bundle_descriptor = descriptor("bundle.json", BUNDLE_MEDIA_TYPE, &bundle_bytes)?;

    let staging = PublicationStaging::new(job_root, "delivery")?;
    write_new(&staging.staged.join("document.pdf"), &pdf)?;
    write_new(&staging.staged.join("scene.json"), &scene.bytes)?;
    if !scene.resources.is_empty() {
        let resources = staging.staged.join("resources");
        create_private_directory(&resources)?;
        for (address, resource) in scene.resources {
            let digest = address
                .strip_prefix("sha256:")
                .expect("validated scene resource address");
            write_new(&resources.join(digest), &resource.bytes)?;
        }
        sync_directory(&resources)?;
    }
    write_new(&staging.staged.join("bundle.json"), &bundle_bytes)?;
    sync_directory(&staging.staged)?;
    staging.promote(job_root)?;

    Ok(Delivery {
        pdf: pdf_descriptor,
        scene: scene_descriptor,
        bundle: bundle_descriptor,
    })
}

fn publish_diagnostics(
    job_root: &BoundDirectory,
    name: &str,
    bytes: &[u8],
) -> Result<DiagnosticInventory, PublicationError> {
    let staging = PublicationStaging::new(job_root, "diagnostics")?;
    write_new(&staging.staged.join(name), bytes)?;
    sync_directory(&staging.staged)?;
    staging.promote(job_root)?;
    Ok(DiagnosticInventory {
        retained: true,
        artifacts: vec![ArtifactDescriptor {
            path: format!("diagnostics/{name}"),
            media_type: JSON_MEDIA_TYPE,
            sha256: content_address(bytes),
            bytes: byte_length(bytes)?,
        }],
    })
}

struct PublicationStaging {
    container: PathBuf,
    staged: PathBuf,
    public_name: &'static str,
    promoted: bool,
}

impl PublicationStaging {
    fn new(job_root: &BoundDirectory, public_name: &'static str) -> Result<Self, PublicationError> {
        if !matches!(public_name, "delivery" | "diagnostics") {
            return Err(PublicationError::new("unsupported publication root"));
        }
        let job_root_path = job_root.current_path()?;
        let parent = job_root_path
            .parent()
            .ok_or_else(|| PublicationError::new("cwd-v1 job root has no parent"))?;
        let mut container = None;
        for _ in 0..16 {
            let nonce: [u8; 16] = random();
            let candidate = parent.join(format!(".pliego-api2-stage-{}", hex_lower(&nonce)));
            match create_private_directory(&candidate) {
                Ok(()) => {
                    container = Some(candidate);
                    break;
                },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {},
                Err(error) => return Err(error.into()),
            }
        }
        let container = container.ok_or_else(|| {
            PublicationError::new("cannot reserve a unique private publication container")
        })?;
        let staged = container.join(public_name);
        if let Err(error) = create_private_directory(&staged) {
            let _ = remove_empty_private_container(&container);
            return Err(error.into());
        }
        Ok(Self {
            container,
            staged,
            public_name,
            promoted: false,
        })
    }

    fn promote(mut self, job_root: &BoundDirectory) -> Result<(), PublicationError> {
        promote_staged_artifacts_into(
            &self.container,
            &self.staged,
            job_root,
            OsStr::new(self.public_name),
        )?;
        self.promoted = true;
        let _ = remove_empty_private_container(&self.container);
        Ok(())
    }
}

impl Drop for PublicationStaging {
    fn drop(&mut self) {
        if !self.promoted {
            // Never recursively delete through a pathname that a same-principal caller can
            // replace while publication is in flight. Non-empty containers are retained as
            // private failure evidence; an empty post-promotion container is removed explicitly.
            let _ = remove_empty_private_container(&self.container);
        }
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), PublicationError> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn sync_directory(path: &Path) -> Result<(), PublicationError> {
    BoundDirectory::open_private(path.to_owned())?.sync_all()?;
    Ok(())
}

fn descriptor(
    path: &str,
    media_type: &'static str,
    bytes: &[u8],
) -> Result<ArtifactDescriptor, PublicationError> {
    if bytes.is_empty() {
        return Err(PublicationError::new(format!("{path} must not be empty")));
    }
    Ok(ArtifactDescriptor {
        path: path.to_owned(),
        media_type,
        sha256: content_address(bytes),
        bytes: byte_length(bytes)?,
    })
}

fn byte_length(bytes: &[u8]) -> Result<u64, PublicationError> {
    u64::try_from(bytes.len())
        .map_err(|_| PublicationError::new("artifact byte length is not representable"))
}

fn content_address(bytes: &[u8]) -> String {
    format!("sha256:{}", hex_lower(&Sha256::digest(bytes)))
}

fn canonical_json(value: &impl Serialize) -> Result<Vec<u8>, InvocationError> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|error| InvocationError::new(format!("cannot serialize API 2 result: {error}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn diagnostic_retention(request: &Value) -> DiagnosticRetention {
    match request["diagnostics"]["retention"].as_str() {
        Some("none") => DiagnosticRetention::None,
        Some("on-failure") => DiagnosticRetention::OnFailure,
        Some("always") => DiagnosticRetention::Always,
        _ => unreachable!("validated request has an unknown diagnostic retention policy"),
    }
}

fn classify_session_error(error: &SessionError) -> StableErrorKind {
    let code = error.code.as_str();
    if code.starts_with("RESOURCE_") {
        StableErrorKind::Resource
    } else if code.starts_with("READINESS_") {
        StableErrorKind::Readiness
    } else if code.starts_with("SETTLEMENT_") || code.starts_with("CONTROLLED_") {
        StableErrorKind::Settlement
    } else if code == "SCENE_ENCODING_FAILED" {
        StableErrorKind::Artifact
    } else if code.starts_with("SCENE_") || code.starts_with("CAPTURE_") {
        StableErrorKind::Capture
    } else if code.contains("PDF") || code.starts_with("FONT_") {
        StableErrorKind::Artifact
    } else {
        StableErrorKind::Internal
    }
}

#[derive(Debug)]
struct PublicationError(String);

impl PublicationError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for PublicationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PublicationError {}

impl From<std::io::Error> for PublicationError {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<InvocationError> for PublicationError {
    fn from(error: InvocationError) -> Self {
        Self(error.to_string())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct ArtifactDescriptor {
    path: String,
    media_type: &'static str,
    sha256: String,
    bytes: u64,
}

#[derive(Serialize)]
struct BundleManifest<'a> {
    schema: &'static str,
    version: u32,
    entries: &'a [ArtifactDescriptor],
}

#[derive(Serialize)]
struct Delivery {
    pdf: ArtifactDescriptor,
    scene: ArtifactDescriptor,
    bundle: ArtifactDescriptor,
}

#[derive(Serialize)]
struct Conformance {
    requested: Option<Value>,
    status: &'static str,
    evidence: Option<ConformanceEvidenceReference>,
}

impl Conformance {
    const fn not_requested() -> Self {
        Self {
            requested: None,
            status: "not-requested",
            evidence: None,
        }
    }

    fn not_evaluated(request: &Value) -> Self {
        match request.get("profile").filter(|profile| !profile.is_null()) {
            Some(profile) => Self { requested: Some(profile.clone()), status: "not-evaluated", evidence: None },
            None => Self::not_requested(),
        }
    }

    fn failed(request: &Value) -> Self {
        let mut conformance = Self::not_evaluated(request);
        if conformance.requested.is_some() { conformance.status = "failed"; }
        conformance
    }
}

#[derive(Serialize)]
struct DiagnosticInventory {
    retained: bool,
    artifacts: Vec<ArtifactDescriptor>,
}

impl DiagnosticInventory {
    const fn empty() -> Self {
        Self {
            retained: false,
            artifacts: Vec::new(),
        }
    }
}

#[derive(Serialize)]
struct SuccessDiagnostics<'a> {
    environment: &'a Value,
    readiness: &'a Value,
}

#[derive(Serialize)]
struct FailureDiagnostics<'a> {
    code: &'a str,
    message: &'a str,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
enum StableErrorKind {
    Resource,
    Readiness,
    Settlement,
    Capture,
    Artifact,
    Internal,
}

#[derive(Serialize)]
struct ErrorDescriptor {
    kind: StableErrorKind,
}

#[derive(Serialize)]
struct SuccessResult<'a> {
    schema: &'static str,
    version: u32,
    api: u32,
    status: &'static str,
    request: &'a Value,
    engine: EngineIdentity,
    delivery: Delivery,
    conformance: Conformance,
    diagnostics: DiagnosticInventory,
    error: Option<()>,
}

#[derive(Serialize)]
struct FailureResult<'a> {
    schema: &'static str,
    version: u32,
    api: u32,
    status: &'static str,
    request: &'a Value,
    engine: EngineIdentity,
    delivery: Option<()>,
    conformance: Conformance,
    diagnostics: DiagnosticInventory,
    error: ErrorDescriptor,
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SERVO_BASE_SHA: &str = "313b6d5ecc113b08010ce434140db3ca5abcc71c";

    fn test_root(label: &str) -> PathBuf {
        let nonce: [u8; 16] = random();
        std::env::temp_dir().join(format!(
            "pliego-api2-execution-{label}-{}-{}",
            std::process::id(),
            hex_lower(&nonce)
        ))
    }

    #[test]
    fn required_diagnostics_publication_failure_is_a_transport_failure() {
        let engine = current_engine_identity(TEST_SERVO_BASE_SHA).unwrap();
        for retention in [DiagnosticRetention::OnFailure, DiagnosticRetention::Always] {
            let sandbox = test_root(match retention {
                DiagnosticRetention::OnFailure => "on-failure",
                DiagnosticRetention::Always => "always",
                DiagnosticRetention::None => unreachable!(),
            });
            create_private_directory(&sandbox).unwrap();
            let root = sandbox.join("job");
            create_private_directory(&root).unwrap();
            let bound = BoundDirectory::open_private(root.clone()).unwrap();
            create_private_directory(&root.join("diagnostics")).unwrap();

            let outcome = finish_failure(
                &bound,
                serde_json::json!({"diagnostics":{"retention":"always"}}),
                engine.clone(),
                retention,
                None,
                StableErrorKind::Internal,
                "TEST_FAILURE".into(),
                "forced diagnostic collision".into(),
            );
            match outcome {
                Api2CommandOutcome::TransportFailure { diagnostic } => {
                    assert!(
                        diagnostic.contains("cannot retain required API 2 diagnostics"),
                        "{diagnostic}"
                    );
                },
                Api2CommandOutcome::Result { .. } => {
                    panic!("required diagnostic publication failure emitted a RenderResult")
                },
            }
            assert!(!root.join("delivery").exists());
            assert_eq!(fs::read_dir(root.join("diagnostics")).unwrap().count(), 0);
            drop(bound);
            fs::remove_dir_all(sandbox).unwrap();
        }
    }

    #[test]
    fn failed_publication_never_recursively_deletes_a_replacement_container() {
        let sandbox = test_root("replacement-cleanup");
        create_private_directory(&sandbox).unwrap();
        let root = sandbox.join("job");
        create_private_directory(&root).unwrap();
        let bound = BoundDirectory::open_private(root.clone()).unwrap();
        let staging = PublicationStaging::new(&bound, "delivery").unwrap();
        let original_container = sandbox.join("retained-original");
        fs::rename(&staging.container, &original_container).unwrap();
        create_private_directory(&staging.container).unwrap();
        fs::write(staging.container.join("caller-owned"), b"preserve me").unwrap();

        let replacement_container = staging.container.clone();
        drop(staging);

        assert_eq!(
            fs::read(replacement_container.join("caller-owned")).unwrap(),
            b"preserve me"
        );
        assert!(original_container.join("delivery").is_dir());
        drop(bound);
        fs::remove_dir_all(sandbox).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_publication_staging_uses_protected_owner_only_directories() {
        let sandbox = test_root("private-staging");
        create_private_directory(&sandbox).unwrap();
        let root = sandbox.join("job");
        create_private_directory(&root).unwrap();
        let bound = BoundDirectory::open_private(root.clone()).unwrap();
        let staging = PublicationStaging::new(&bound, "delivery").unwrap();
        let container_path = staging.container.clone();

        let container = BoundDirectory::open_private(staging.container.clone()).unwrap();
        let staged = BoundDirectory::open_private(staging.staged.clone()).unwrap();
        drop(staged);
        drop(container);
        drop(staging);
        drop(bound);
        assert!(container_path.exists());
        fs::remove_dir_all(sandbox).unwrap();
    }

    #[test]
    fn bundle_entries_are_ascii_path_ordered_and_self_excluding() {
        let scene = EncodedProfileNullScene {
            bytes: b"{\"schema\":\"pliego.document-scene\",\"version\":2}\n".to_vec(),
            sha256: content_address(b"{\"schema\":\"pliego.document-scene\",\"version\":2}\n"),
            media_type: "application/vnd.pliego.document-scene+json",
            resources: [(
                content_address(b"font"),
                EncodedResource {
                    media_type: "application/octet-stream",
                    bytes: b"font".to_vec(),
                },
            )]
            .into_iter()
            .collect(),
        };
        let mut entries = vec![
            descriptor("scene.json", scene.media_type, &scene.bytes).unwrap(),
            descriptor("document.pdf", PDF_MEDIA_TYPE, b"%PDF-1.7\n").unwrap(),
        ];
        for (address, resource) in scene.resources {
            entries.push(
                descriptor(
                    &format!("resources/{}", address.trim_start_matches("sha256:")),
                    resource.media_type,
                    &resource.bytes,
                )
                .unwrap(),
            );
        }
        entries.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
        assert_eq!(entries[0].path, "document.pdf");
        assert_eq!(
            entries[1].path,
            format!(
                "resources/{}",
                content_address(b"font").strip_prefix("sha256:").unwrap()
            )
        );
        assert_eq!(entries[2].path, "scene.json");
        assert!(entries.iter().all(|entry| entry.path != "bundle.json"));
    }

    fn fixture_engine() -> EngineIdentity {
        EngineIdentity {
            name: "pliego".into(), version: "fixture".into(), api: 2,
            source_commit: "0000000000000000000000000000000000000000".into(),
            runtime: super::super::RuntimeIdentity {
                mode: "fixture".into(), target: "fixture".into(),
                binary_sha256: format!("sha256:{}", "0".repeat(64)),
                servo_base: "0000000000000000000000000000000000000000".into(),
            },
        }
    }

    #[test]
    fn profile_admission_is_exact_and_requires_configured_official_validation() {
        assert_eq!(requested_profile(&serde_json::json!({"profile":null}),false).unwrap(),RequestedProfile::None);
        assert!(requested_profile(&serde_json::json!({"profile":ua2_profile()}),false).is_err());
        assert_eq!(requested_profile(&serde_json::json!({"profile":ua2_profile()}),true).unwrap(),RequestedProfile::Ua2);
        for profile in [
            serde_json::json!({"schema":"pliego.profile.pdfua2-2024","version":2}),
            serde_json::json!({"schema":"pliego.profile.pdfua1","version":1}),
            serde_json::json!({"schema":"pliego.profile.pdfua2-2024","version":1,"extra":true}),
            serde_json::json!("pliego.profile.pdfua2-2024"),
        ] {
            assert!(requested_profile(&serde_json::json!({"profile":profile}),true).is_err());
        }
        assert!(requested_profile(&serde_json::json!({}),true).is_err());
    }

    #[test]
    fn requested_profile_failures_never_publish_delivery_or_report_not_requested() {
        let sandbox = test_root("profile-failure");
        create_private_directory(&sandbox).unwrap();
        let root = sandbox.join("job");
        create_private_directory(&root).unwrap();
        let bound = BoundDirectory::open_private(root.clone()).unwrap();
        for evaluated in [false,true] {
            let request = serde_json::json!({"profile":ua2_profile(),"diagnostics":{"retention":"none"}});
            let outcome = if evaluated {
                let conformance = Conformance::failed(&request);
                finish_failure_with_conformance(&bound,request,fixture_engine(),DiagnosticRetention::None,None,
                    StableErrorKind::Artifact,"CONFORMANCE_VALIDATION_FAILED".into(),"fixture failure".into(),conformance)
            } else {
                finish_failure(&bound,request,fixture_engine(),DiagnosticRetention::None,None,
                    StableErrorKind::Artifact,"DOCUMENT_SEMANTICS_UNSUPPORTED".into(),"fixture unsupported".into())
            };
            let Api2CommandOutcome::Result { stdout, success:false } = outcome else { panic!("expected terminal failure result"); };
            let result: Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(result["conformance"]["requested"],ua2_profile());
            assert_eq!(result["conformance"]["status"],if evaluated {"failed"} else {"not-evaluated"});
            assert!(result["conformance"]["evidence"].is_null());
            assert!(result["delivery"].is_null());
            assert!(!root.join("delivery").exists());
            assert_eq!(fs::read_dir(&root).unwrap().count(),0);
        }
        drop(bound);
        fs::remove_dir_all(sandbox).unwrap();
    }

    #[test]
    fn ordinary_conformance_serialization_keeps_existing_bytes() {
        assert_eq!(canonical_json(&Conformance::not_requested()).unwrap(),
            b"{\"requested\":null,\"status\":\"not-requested\",\"evidence\":null}\n");
    }

    #[test]
    fn validation_budget_has_no_fresh_window_after_expiry() {
        assert!(remaining_validation_ms(Instant::now()-Duration::from_secs(1)).is_none());
        let remaining = remaining_validation_ms(Instant::now()+Duration::from_secs(60)).unwrap();
        assert!(remaining > 0 && remaining <= 60_000);
    }

    #[test]
    fn different_pdf_or_unpinned_jar_evidence_is_rejected_before_resource_replay() {
        let pdf = b"%PDF-2.0\nfixture";
        let mut scene = EncodedProfileNullScene { bytes: b"invalid scene must not be replayed".to_vec(),
            sha256: "fixture".into(), media_type:"application/vnd.pliego.document-scene+json", resources:Default::default() };
        let mut validation = ValidationEvidence { schema:"pliego.ua2-validation".into(),version:1,
            validator:"veraPDF".into(),validator_version:"1.30.3".into(),profile:"ua2".into(),
            java_sha256:"1".repeat(64),jar_sha256:UA2_VALIDATOR_JAR_SHA256.into(),pdf_sha256:"0".repeat(64),pdf_bytes:pdf.len() as u64,
            report:super::super::ua2_validator::ValidationReport {passed_rules:1,passed_checks:1} };
        let error = attach_conformance_evidence(&mut scene,pdf,&fixture_engine(),validation.clone()).err().unwrap();
        assert!(error.contains("this exact PDF"));
        assert!(scene.resources.is_empty());
        validation.pdf_sha256 = hex_lower(&Sha256::digest(pdf));
        validation.jar_sha256 = "2".repeat(64);
        let error = attach_conformance_evidence(&mut scene,pdf,&fixture_engine(),validation).err().unwrap();
        assert!(error.contains("this exact PDF"));
        assert!(scene.resources.is_empty());
    }
}
