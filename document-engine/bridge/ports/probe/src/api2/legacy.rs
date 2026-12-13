// SPDX-License-Identifier: MPL-2.0
//! Legacy offline CLI/SDK facade. Keep resource authority, the document
//! session, the retained scene and PDF encoder identical to the API 2 path.
//! Accept a local document or a PHP bundle; never walk arbitrary siblings.
#[path = "legacy_supervisor.rs"]
mod supervisor;
pub(crate) const WORKER_COMMAND: &str = supervisor::WORKER;

use super::{ResourceStore, capture_document};
use crate::api2::{self, INPUT_CONTENT_MAX_BYTES, INPUT_MANIFEST_MAX_BYTES};
use crate::session::{BoundDirectory, create_private_directory, private_file_options};
use crate::sha;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[path = "legacy_diagnostics.rs"]
mod diagnostics;

#[derive(Debug)]
pub(in crate::api2) struct Failure {
    pub(in crate::api2) code: String,
    pub(in crate::api2) message: String,
}
impl Failure {
    fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
    fn denied() -> Self {
        Self::new("RESOURCE_DENIED", "invalid or unavailable input closure")
    }
    fn invalid() -> Self {
        Self::new(
            "INVALID_REQUEST",
            "invalid or unsupported offline render arguments",
        )
    }
}
impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Failure::new("OUTPUT_FAILED", "cannot safely publish render artifacts")
    }
}
pub(in crate::api2) type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug)]
pub(crate) struct Options {
    pub(crate) input: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) artifacts: PathBuf,
    // Only the shorthand CLI may choose this producer-owned destination.
    pub(in crate::api2) artifact_owned: bool,
    locale: String,
    timezone: String,
    page_size: String,
    page_margins: String,
    page: Value,
}

fn dimensions<const N: usize>(value: &str, separator: char) -> Result<[u32; N]> {
    let mut parts = value.split(separator);
    let mut units = [0; N];
    for unit in &mut units {
        let px = parts
            .next()
            .and_then(|n| n.parse::<f32>().ok())
            .filter(|n| (0.0..=133_333.0).contains(n))
            .ok_or_else(Failure::invalid)?;
        *unit = (px * 60.).round() as u32;
    }
    if parts.next().is_some() {
        return Err(Failure::invalid());
    }
    Ok(units)
}

impl Options {
    pub(in crate::api2) fn parse(args: Vec<OsString>, shorthand: bool) -> Result<Self> {
        let mut input = None;
        let mut flags = BTreeMap::new();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg.is_empty() {
                return Err(Failure::invalid());
            }
            if arg.to_string_lossy().starts_with('-') {
                let name = arg.into_string().map_err(|_| Failure::invalid())?;
                if !matches!(
                    name.as_str(),
                    "--output"
                        | "--artifacts"
                        | "--locale"
                        | "--timezone"
                        | "--page-size"
                        | "--page-margins"
                ) {
                    return Err(Failure::invalid());
                }
                let value = args
                    .next()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(Failure::invalid)?;
                if flags.insert(name, value).is_some() {
                    return Err(Failure::invalid());
                }
            } else if input.replace(PathBuf::from(arg)).is_some() {
                return Err(Failure::invalid());
            }
        }
        let (output, artifacts, artifact_owned) =
            match (flags.remove("--output"), flags.remove("--artifacts")) {
                (Some(out), Some(artifacts)) => (out.into(), artifacts.into(), false),
                (None, None) if shorthand => {
                    let parent = BoundDirectory::open(fs::canonicalize(std::env::temp_dir())?)?;
                    let artifacts = parent
                        .current_path()?
                        .join(format!("pliego-render-{:032x}", rand::random::<u128>()));
                    (artifacts.join("document.pdf"), artifacts, true)
                }
                _ => return Err(Failure::invalid()),
            };
        let mut option = |name: &str, default: &str| {
            flags
                .remove(name)
                .unwrap_or_else(|| default.into())
                .into_string()
                .map_err(|_| Failure::invalid())
        };
        let locale = option("--locale", "en-US")?;
        let timezone = option("--timezone", "UTC")?;
        if !matches!(locale.as_str(), "en-US" | "es-MX")
            || !matches!(timezone.as_str(), "UTC" | "PST8PDT")
        {
            return Err(Failure::invalid());
        }
        let page_size = option("--page-size", "793.7008x1122.5197")?;
        let page_margins = option("--page-margins", "45.3543,60.4724,45.3543,60.4724")?;
        let [width, height] = dimensions(&page_size, 'x')?;
        let [top, right, bottom, left] = dimensions(&page_margins, ',')?;
        if top + bottom >= height || left + right >= width {
            return Err(Failure::invalid());
        }
        let page = json!({
            "size":{"width_app_units":width,"height_app_units":height},
            "margins_app_units":{"top":top,"right":right,"bottom":bottom,"left":left},
            "geometry_authority":"request-only-v1"
        });
        Ok(Self {
            input: input.ok_or_else(Failure::invalid)?,
            output,
            artifacts,
            artifact_owned,
            locale,
            timezone,
            page_size,
            page_margins,
            page,
        })
    }

    fn request(&self, entry: &str, manifest: &[u8]) -> Value {
        // This private API 2 envelope supplies the strict manifest/geometry
        // validators and stateless scene encoder only. The engine receives
        // the actual API 1 timezone (including legacy-only PST8PDT) below.
        json!({
            "schema":"pliego.render-request","version":1,"api":2,"profile":null,
            "input":{"entrypoint":entry,"manifest":{
                "path":"input-manifest.json","media_type":"application/vnd.pliego.input-manifest+json",
                "sha256":sha(manifest),"bytes":manifest.len()}},
            "environment":{"locale":self.locale,"timezone":"UTC"},
            "page":self.page,
            "resources":{"network":"deny","host_fonts":"deny"},
            "time":{"policy_version":1,"epoch_unix_ms":946684800000_i64,"initial_offset_ns":0},
            "settlement":{"policy_version":1,"infinite_source_policy":"fail","empty_checkpoints":2,
                "limits":{"virtual_span_ms":86400000,"ordinary_tasks":100000,"microtasks":1000000,
                    "rendering_opportunities":10000,"mutations":1000000,"host_wall_ms":60000}},
            "diagnostics":{"retention":"always"}
        })
    }
}

fn checked_read(root: &BoundDirectory, path: &str, limit: u64) -> Result<Vec<u8>> {
    api2::portable_path(path, "path").map_err(|_| Failure::denied())?;
    let load = || -> io::Result<Vec<u8>> {
        let mut child = None;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let parent = child.as_ref().unwrap_or(root);
            if parts.peek().is_some() {
                child = Some(parent.open_child(OsStr::new(part))?);
                continue;
            }
            let len = fs::symlink_metadata(parent.current_path()?.join(part))?.len();
            if len > limit {
                break;
            }
            return parent.read_single_link_child(OsStr::new(part), len);
        }
        Err(io::Error::other("invalid or oversized input"))
    };
    load().map_err(|_| Failure::denied())
}
fn media(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "js" => "text/javascript;charset=utf-8",
        "css" => "text/css;charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "application/octet-stream",
    }
}

// Bare HTML grants access only to its directly declared, plain sibling
// classic JS input. No directory discovery, deferred URL lookup, or fallback
// when a PHP manifest exists. Apply the same bound no-alias byte read before
// inserting the asset into the existing manifest and hashing its contents.
fn standalone_scripts(
    root: &BoundDirectory,
    entry: &str,
    html: &[u8],
    store: &mut ResourceStore,
    remaining: u64,
) -> Result<()> {
    let tree = obscura_dom::tree_sink::parse_html(
        std::str::from_utf8(html).map_err(|_| Failure::denied())?,
    );
    let mut budget = remaining.min(8 * 1024 * 1024);
    for id in tree.query_selector_all("script[src]").map_err(|_| Failure::denied())? {
        let node = tree.get_node(id).ok_or_else(Failure::denied)?;
        let script_type = node.get_attribute("type").unwrap_or_default().trim().to_ascii_lowercase();
        if !matches!(script_type.as_str(), "" | "application/javascript" | "text/javascript")
            || ["async", "defer", "integrity", "nomodule", "crossorigin"]
                .iter().any(|key| node.get_attribute(key).is_some())
        {
            continue;
        }
        let src = node.get_attribute("src").ok_or_else(Failure::denied)?.trim();
        let name = src.strip_prefix("./").unwrap_or(src);
        if name.contains('/')
            || !name.get(name.len().saturating_sub(3)..).is_some_and(|ext| ext.eq_ignore_ascii_case(".js"))
            || api2::portable_path(name, "sibling script").is_err()
            || name.eq_ignore_ascii_case(entry)
            || store.blobs.contains_key(name)
        {
            continue;
        }
        if store.blobs.len() >= 256 {
            return Err(Failure::denied());
        }
        let data = checked_read(root, name, budget)?;
        budget -= data.len() as u64;
        store.blobs.insert(name.into(), data);
    }
    Ok(())
}

fn load(options: &Options) -> Result<(Value, Value, ResourceStore)> {
    let path = std::path::absolute(&options.input).map_err(|_| Failure::denied())?;
    let root = BoundDirectory::open(path.parent().ok_or_else(Failure::denied)?.to_owned())
        .map_err(|_| Failure::denied())?;
    let entry = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(Failure::denied)?;
    let bytes = checked_read(&root, entry, INPUT_CONTENT_MAX_BYTES)?;
    let mut remaining = INPUT_CONTENT_MAX_BYTES - bytes.len() as u64;
    let mut store = ResourceStore::default();
    let manifest_present =
        match fs::symlink_metadata(root.current_path()?.join("input-bundle.json")) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(_) => return Err(Failure::denied()),
        };
    if manifest_present {
        let frame = checked_read(&root, "input-bundle.json", INPUT_MANIFEST_MAX_BYTES as u64)?;
        let bundle = api2::decode_strict_json(&frame, "PHP input bundle", "missing bundle")
            .map_err(|_| Failure::denied())?;
        let env = &bundle["environment"];
        if bundle["schema"] != "pliego.php-input-bundle"
            || bundle["version"] != 1
            || bundle["document"] != entry
            || bundle["document_sha256"] != sha(&bytes)
            || env["network"]["policy"] != "deny"
            || env["locale"] != options.locale
            || env["timezone"] != options.timezone
            || env["page_size"] != options.page_size
            || env["page_margins"] != options.page_margins
        {
            return Err(Failure::denied());
        }
        match &bundle["assets"] {
            Value::Array(assets) if assets.is_empty() => (),
            Value::Object(assets) if assets.len() < api2::INPUT_MANIFEST_MAX_ENTRIES => {
                for (name, meta) in assets {
                    if name.eq_ignore_ascii_case(entry)
                        || name.eq_ignore_ascii_case("input-bundle.json")
                    {
                        return Err(Failure::denied());
                    }
                    let len = meta["bytes"]
                        .as_u64()
                        .filter(|n| *n <= remaining)
                        .ok_or_else(Failure::denied)?;
                    let data = checked_read(&root, name, len)?;
                    if data.len() as u64 != len || meta["sha256"] != sha(&data) {
                        return Err(Failure::denied());
                    }
                    remaining -= len;
                    store.blobs.insert(name.clone(), data);
                }
            }
            _ => return Err(Failure::denied()),
        }
    } else {
        standalone_scripts(&root, entry, &bytes, &mut store, remaining)?;
    }
    store.blobs.insert(entry.to_owned(), bytes);
    let mut entries = Vec::with_capacity(store.blobs.len());
    for (path, data) in &store.blobs {
        let ty = if path == entry {
            api2::INPUT_ENTRYPOINT_MEDIA_TYPE
        } else {
            media(path)
        };
        let digest = sha(data);
        store.content_index.insert(digest.clone(), path.clone());
        entries.push(json!({"path":path,"media_type":ty,"sha256":digest,"bytes":data.len()}));
    }
    let mut frame=serde_json::to_vec(&json!({"schema":"pliego.input-manifest","version":1,"url_root":"pliego-input:///","entries":entries})).unwrap();
    frame.push(b'\n');
    let req = options.request(entry, &frame);
    let manifest = api2::decode_input_manifest(&req, &frame).map_err(|_| Failure::denied())?;
    Ok((req, manifest, store))
}

fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = private_file_options()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_json(directory: &BoundDirectory, name: &str, value: &Value) -> Result<()> {
    let mut frame = serde_json::to_vec(value)
        .map_err(|_| Failure::new("ARTIFACT_WRITE_FAILED", "invalid diagnostic"))?;
    frame.push(b'\n');
    write_file(&directory.current_path()?.join(name), &frame)?;
    Ok(())
}
fn available(path: &Path) -> Result<(BoundDirectory, PathBuf)> {
    let path = std::path::absolute(path)?;
    let directory = BoundDirectory::open(path.parent().ok_or_else(Failure::invalid)?.to_owned())?;
    let path = directory
        .current_path()?
        .join(path.file_name().ok_or_else(Failure::invalid)?);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((directory, path)),
        _ => Err(Failure::new(
            "OUTPUT_EXISTS",
            "requested publication path must be fresh",
        )),
    }
}

// A partial PDF must never be visible at the requested path. Hard-linking the
// fully synced sibling publishes atomically with no replacement on collision.
fn publish(parent: &BoundDirectory, output: &Path, pdf: &[u8]) -> Result<()> {
    let staged = parent
        .current_path()?
        .join(format!(".pliego-pdf-{:032x}.tmp", rand::random::<u128>()));
    let mut file = private_file_options()
        .write(true)
        .create_new(true)
        .open(&staged)?;
    let result = (|| -> io::Result<()> {
        file.write_all(pdf)?;
        file.sync_all()?;
        drop(file);
        parent.current_path()?;
        fs::hard_link(&staged, output)
    })();
    if parent.current_path().is_ok() {
        let _ = fs::remove_file(&staged);
    }
    result?;
    Ok(())
}

pub(in crate::api2) fn render(options: &Options, render_id: &mut String) -> Result<Value> {
    let (output, artifacts) = (
        std::path::absolute(&options.output)?,
        std::path::absolute(&options.artifacts)?,
    );
    if output.starts_with(&artifacts) || artifacts.starts_with(&output) {
        return Err(Failure::new(
            "OUTPUT_ARTIFACTS_OVERLAP",
            "requested output must be outside the artifact directory",
        ));
    }
    let (parent, output) = available(&output)?;
    let (artifact_parent, artifacts) = available(&artifacts)?;
    if output.starts_with(&artifacts) || artifacts.starts_with(&output) {
        return Err(Failure::new(
            "OUTPUT_ARTIFACTS_OVERLAP",
            "requested output must be outside the artifact directory",
        ));
    }
    let (request, manifest, store) = load(options)?;
    let mut capture_request = request.clone();
    capture_request["legacy_wait_for_fonts"] = json!(true);
    capture_request["environment"]["timezone"] = json!(options.timezone);
    *render_id = sha(&serde_json::to_vec(&capture_request).unwrap());
    artifact_parent.current_path()?;
    create_private_directory(&artifacts)?;
    let evidence = BoundDirectory::open_private(artifacts.clone())?;
    let environment = json!({
        "render_id":render_id,
        "locale":{"requested":options.locale,"resolved":options.locale},
        "timezone":{"requested":options.timezone,"resolved":options.timezone},
        "page": {
            "size_css_px":{
                "width":options.page["size"]["width_app_units"].as_u64().unwrap() as f64/60.,
                "height":options.page["size"]["height_app_units"].as_u64().unwrap() as f64/60.,
            },
            "margins_css_px": (["top","right","bottom","left"].into_iter().map(|side| (
                side.to_owned(),json!(options.page["margins_app_units"][side].as_u64().unwrap() as f64 / 60.),
            )).collect::<serde_json::Map<String,Value>>()),
        },
        "runtime":{"adapter":"document-session","engine":"obscura"},
        "resource_policy":{"network":"deny","host_fonts":"deny"}
    });
    write_json(&evidence, "environment.json", &environment)?;
    write_json(&evidence, "input-manifest.json", &manifest)?;
    let outcome = match capture_document(&capture_request, &manifest, store) {
        Ok(result) => result,
        Err(error) => {
            let failed = json!({
                "status":"failed","render_id":render_id,
                "error":{"code":error.code,"message":error.message}
            });
            write_json(&evidence, "failure.json", &failed)?;
            write_json(&evidence, "readiness.json", &failed)?;
            return Err(Failure {
                code: error.code,
                message: error.message,
            });
        }
    };
    let mut readiness = outcome.readiness;
    readiness["render_id"] = json!(render_id);
    write_json(&evidence, "readiness.json", &readiness)?;
    let publish_result: Result<Value> = (|| {
        let encoded = api2::encode_profile_null_scene(&request, &outcome.capture, |address| {
            outcome.resource_store.resolve_content(address)
        })
        .map_err(|error| Failure::new("SCENE_ENCODING_FAILED", &error.to_string()))?;
        let scene_hash = encoded.sha256.clone();
        let pdf = api2::artifacts::render_profile_null_pdf(&encoded).map_err(|_| {
            Failure::new("PDF_ENCODING_FAILED", "document PDF could not be encoded")
        })?;
        let trace = outcome
            .legacy
            .ok_or_else(|| Failure::new("CAPTURE_FAILED", "missing retained print evidence"))?;
        let prepared = diagnostics::prepare(
            render_id,
            &environment,
            &manifest,
            &readiness,
            encoded,
            &outcome.capture,
            trace,
            &pdf,
            &output,
        )?;
        let mut subfolders = BTreeMap::<String, BoundDirectory>::new();
        let resources = evidence.current_path()?.join("resources");
        create_private_directory(&resources)?;
        subfolders.insert("resources".into(), BoundDirectory::open_private(resources)?);
        for (name, bytes) in &prepared.evidence {
            if name == "bundle.json" {
                continue;
            }
            if let Some((folder, leaf)) = name.split_once('/') {
                if !subfolders.contains_key(folder) {
                    let path = evidence.current_path()?.join(folder);
                    create_private_directory(&path)?;
                    subfolders.insert(folder.to_owned(), BoundDirectory::open_private(path)?);
                }
                write_file(&subfolders[folder].current_path()?.join(leaf), bytes)?;
            } else {
                write_file(&evidence.current_path()?.join(name), bytes)?;
            }
        }
        write_file(&evidence.current_path()?.join("document.pdf"), prepared.pdf)?;
        write_file(
            &evidence.current_path()?.join("bundle.json"),
            &prepared.evidence["bundle.json"],
        )?;
        artifact_parent.current_path()?;
        evidence.current_path()?;
        publish(&parent, &output, prepared.pdf)?;
        let previews = prepared
            .preview_names
            .iter()
            .map(|path| artifacts.join(path))
            .collect::<Vec<_>>();
        Ok(json!({
            "status":"rendered","engine":"pliego","render_id":render_id,
            "document_pdf":output,"artifacts":artifacts,"bundle":artifacts.join("bundle.json"),
            "environment":environment,"readiness":readiness["payload"],
            "environment_artifact":artifacts.join("environment.json"),
            "layout_debug":artifacts.join("layout-debug.json"),
            "pages_artifact":artifacts.join("pages.json"),
            "fonts_artifact":artifacts.join("fonts.json"),
            "rendered_image":artifacts.join("render.png"),
            "scene_artifact":artifacts.join("scene.json"),
            "scene_report":artifacts.join("scene-report.json"),
            "scene_preview":previews.first(),
            "scene_previews":previews,
            "document_pdf_status":"rendered",
            "pdf_structure":artifacts.join("pdf-structure.json"),
            "pdf_structure_status":"rendered",
            "scene":{"capture_status":"complete","capture_code":null,
                "preview_status":"rendered","validation":"valid",
                "sha256":scene_hash,"hash":scene_hash,
                "schema":"pliego.document-scene","version":2,"pages":outcome.capture.scene.pages.len(),
                "unsupported_event_count":outcome.capture.unsupported_events.len(),
                "text_mapping_gap_count":outcome.capture.text_mapping_gaps.len()}
        }))
    })();
    if let Err(error) = &publish_result {
        let failed = json!({"status":"failed","render_id":render_id,"error":{
            "code":error.code,"message":error.message
        }});
        write_json(&evidence, "failure.json", &failed)?;
    }
    publish_result
}

pub(crate) fn run(args: Vec<OsString>) -> ExitCode {
    run_mode(args, false, false)
}

pub(crate) fn run_shorthand(args: Vec<OsString>) -> ExitCode {
    run_mode(args, false, true)
}

pub(crate) fn run_worker(args: Vec<OsString>) -> ExitCode {
    if supervisor::validate_worker_root().is_err() {
        return ExitCode::from(2);
    }
    run_mode(args, true, false)
}

fn run_mode(args: Vec<OsString>, worker: bool, shorthand: bool) -> ExitCode {
    let options = match Options::parse(args, shorthand) {
        Ok(options) => options,
        Err(error) => {
            let frame =
                json!({"status":"failed","error":{"code":error.code,"message":error.message}});
            eprintln!("pliego: {}: {}", error.code, error.message);
            if writeln!(io::stdout().lock(), "{frame}").is_err() {
                return ExitCode::from(74);
            }
            return ExitCode::from(2);
        }
    };
    // Pure preflight identity. A rendered state later replaces this digest
    // with its actual document identity; this digest never closes a bundle.
    let preflight = json!(["legacy-preflight-v1", options.input.to_string_lossy(),
        options.output.to_string_lossy(), options.artifacts.to_string_lossy(),
        options.locale, options.timezone, options.page]);
    let mut render_id = sha(&serde_json::to_vec(&preflight).unwrap());
    if !worker
        && let Ok(requested) = std::path::absolute(&options.input)
        && let (Some(parent), Some(name)) = (requested.parent(), requested.file_name())
        && let Ok(bound) = BoundDirectory::open(parent.to_owned())
        && let Ok(current) = bound.current_path()
        && fs::symlink_metadata(current.join(name))
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        eprintln!("pliego: document is unavailable: {}", current.join(name).display());
        return ExitCode::from(2);
    }
    if worker && (options.output != Path::new("document.pdf")
        || options.artifacts != Path::new("artifacts"))
    {
        return ExitCode::from(2);
    }
    let result = if worker { render(&options, &mut render_id) }
        else { supervisor::render(&options, &mut render_id) };
    let (frame, exit) = match result {
        Ok(frame) => (frame, ExitCode::SUCCESS),
        Err(failure) => {
            eprintln!(
                "pliego: {}: {}",
                failure.code,
                failure.message.replace(['\r', '\n'], " ")
            );
            (
                json!({
                    "status":"failed","engine":"pliego","render_id":render_id,
                    "document_pdf":options.output,"artifacts":options.artifacts,
                    "error":{"code":failure.code,"message":failure.message}
                }),
                ExitCode::FAILURE,
            )
        }
    };
    if writeln!(io::stdout().lock(), "{frame}").is_err() {
        return ExitCode::from(74);
    }
    exit
}
