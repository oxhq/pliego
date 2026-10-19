/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Host-configured, pinned veraPDF invocation. No executable or arguments come
//! from document input. Machine validation is not an author-content assessment.
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use xml::reader::{EventReader, XmlEvent};

const JAR_SHA256: &str = "19f6edd5c92841a38d9b3b018a555b7ba173b13e4e0d29edecc232e5ba6c1d70";
const REPORT_LIMIT: usize = 8 * 1024 * 1024;
const STDERR_LIMIT: usize = 64 * 1024;
const CONFIG_LIMIT: usize = 16 * 1024;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_SPAWNS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_KILL_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_REAPS_AFTER_KILL: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(crate) struct ValidatorError(pub(crate) String);
impl fmt::Display for ValidatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ValidatorError {}
fn failure(message: impl Into<String>) -> ValidatorError {
    ValidatorError(message.into())
}
fn io(error: std::io::Error) -> ValidatorError {
    failure(format!("UA2 validator I/O: {error}"))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ValidatorConfig {
    schema: String,
    version: u32,
    java_path: PathBuf,
    java_sha256: String,
    jar_path: PathBuf,
    jar_sha256: String,
    timeout_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ValidationReport {
    pub(crate) passed_rules: u64,
    pub(crate) passed_checks: u64,
}

/// Normalized evidence excludes volatile timing, paths and log ordering.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ValidationEvidence {
    pub(crate) schema: String,
    pub(crate) version: u32,
    pub(crate) validator: String,
    pub(crate) validator_version: String,
    pub(crate) profile: String,
    pub(crate) java_sha256: String,
    pub(crate) jar_sha256: String,
    pub(crate) pdf_sha256: String,
    pub(crate) pdf_bytes: u64,
    pub(crate) report: ValidationReport,
}

impl ValidatorConfig {
    pub(crate) fn load(path: &Path) -> Result<Self, ValidatorError> {
        let mut file = File::open(path).map_err(io)?;
        if file.metadata().map_err(io)?.len() > CONFIG_LIMIT as u64 {
            return Err(failure("UA2 validator configuration exceeds budget"));
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take((CONFIG_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() > CONFIG_LIMIT {
            return Err(failure("UA2 validator configuration exceeds budget"));
        }
        let config: Self = serde_json::from_slice(&bytes)
            .map_err(|error| failure(format!("invalid UA2 validator configuration: {error}")))?;
        config.ensure_available()?;
        Ok(config)
    }

    pub(crate) fn ensure_available(&self) -> Result<(), ValidatorError> {
        if self.schema != "pliego.ua2-validator-config"
            || self.version != 1
            || !(1..=60_000).contains(&self.timeout_ms)
            || !self.java_path.is_absolute()
            || !self.jar_path.is_absolute()
            || !is_sha256(&self.java_sha256)
            || self.jar_sha256 != JAR_SHA256
        {
            return Err(failure(
                "unsupported or unpinned UA2 validator configuration",
            ));
        }
        verify_file(&self.java_path, &self.java_sha256)?;
        verify_file(&self.jar_path, &self.jar_sha256)
    }

    pub(crate) fn validate_pdf(
        &self,
        stage_root: &Path,
        pdf: &[u8],
    ) -> Result<ValidationEvidence, ValidatorError> {
        self.validate_pdf_with_timeout(stage_root, pdf, self.timeout_ms)
    }

    /// The caller supplies the remaining accepted host-wall budget, not a new
    /// independent validation window. Staging and identity checks consume it.
    pub(crate) fn validate_pdf_with_timeout(
        &self,
        stage_root: &Path,
        pdf: &[u8],
        remaining_ms: u64,
    ) -> Result<ValidationEvidence, ValidatorError> {
        let start = Instant::now();
        if remaining_ms == 0 {
            return Err(failure("UA2 validator has no remaining host-wall budget"));
        }
        let deadline = start + Duration::from_millis(self.timeout_ms.min(remaining_ms).min(60_000));
        self.ensure_available()?;
        if pdf.is_empty() || !pdf.starts_with(b"%PDF-2.0") {
            return Err(failure("UA2 validator requires the staged PDF 2.0 payload"));
        }
        let temporary = PrivateStage::create(stage_root)?;
        let pdf_path = temporary.path.join("document.pdf");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&pdf_path).map_err(io)?;
        file.write_all(pdf).map_err(io)?;
        file.sync_all().map_err(io)?;
        drop(file);
        let pdf_sha256 = hash_bytes(pdf);
        verify_file(&pdf_path, &pdf_sha256)?;
        if Instant::now() >= deadline {
            return Err(failure("UA2 validator deadline exceeded before spawn"));
        }
        let mut command = Command::new(&self.java_path);
        command
            .arg("-jar")
            .arg(&self.jar_path)
            .args(["--flavour", "ua2", "--format", "xml"])
            .arg(&pdf_path)
            .current_dir(&temporary.path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("JAVA_TOOL_OPTIONS")
            .env_remove("_JAVA_OPTIONS")
            .env_remove("JDK_JAVA_OPTIONS");
        let mut child = command.spawn().map_err(io)?;
        #[cfg(test)]
        TEST_SPAWNS.fetch_add(1, Ordering::Relaxed);
        let stdout = child.stdout.take().expect("validator stdout was piped");
        let stderr = child.stderr.take().expect("validator stderr was piped");
        let (sender, receiver) = mpsc::channel();
        let errors = sender.clone();
        // Never join a blocking drain: a failed tool could leave a descendant
        // holding the pipe open. The parent returns failure at the deadline;
        // veraPDF/Java is the pinned trusted tool, not a process-tree sandbox.
        if let Err(error) = thread::Builder::new()
            .name("ua2-stdout".into())
            .spawn(move || {
                let _ = sender.send((true, drain(stdout, REPORT_LIMIT)));
            })
        {
            kill_and_reap(&mut child)?;
            return Err(io(error));
        }
        if let Err(error) = thread::Builder::new()
            .name("ua2-stderr".into())
            .spawn(move || {
                let _ = errors.send((false, drain(stderr, STDERR_LIMIT)));
            })
        {
            kill_and_reap(&mut child)?;
            return Err(io(error));
        }
        let mut status = None;
        let mut output = None;
        let mut diagnostics = None;
        let outcome = 'observe: loop {
            match child.try_wait() {
                Ok(Some(exit)) => status = Some(exit),
                Ok(None) => {},
                Err(error) => break Err(io(error)),
            }
            while let Ok((is_stdout, result)) = receiver.try_recv() {
                match result {
                    Ok(bytes) => {
                        if is_stdout {
                            output = Some(bytes);
                        } else {
                            diagnostics = Some(bytes);
                        }
                    },
                    Err(error) => break 'observe Err(error),
                }
            }
            if let (Some(exit), Some(output), Some(stderr)) = (&status, &output, &diagnostics) {
                if !exit.success() {
                    break Err(failure("veraPDF exited unsuccessfully"));
                }
                if !stderr.is_empty() {
                    break Err(failure("veraPDF emitted diagnostics"));
                }
                break parse_report(output, &pdf_path, pdf.len() as u64);
            }
            if Instant::now() >= deadline {
                break Err(failure("UA2 validator deadline exceeded"));
            }
            thread::sleep(Duration::from_millis(5));
        };
        if status.is_none() {
            kill_and_reap(&mut child)?;
        }
        // Pin all authoritative inputs again even when the process failed.
        let unchanged = verify_file(&self.java_path, &self.java_sha256)
            .and_then(|_| verify_file(&self.jar_path, &self.jar_sha256))
            .and_then(|_| verify_file(&pdf_path, &pdf_sha256));
        unchanged?;
        temporary.cleanup()?;
        let report = outcome?;
        if Instant::now() >= deadline {
            return Err(failure(
                "UA2 validator deadline exceeded during final verification",
            ));
        }
        Ok(ValidationEvidence {
            schema: "pliego.ua2-validation".into(),
            version: 1,
            validator: "veraPDF".into(),
            validator_version: "1.30.3".into(),
            profile: "ua2".into(),
            java_sha256: self.java_sha256.clone(),
            jar_sha256: self.jar_sha256.clone(),
            pdf_sha256,
            pdf_bytes: pdf.len() as u64,
            report,
        })
    }
}

fn kill_and_reap(child: &mut Child) -> Result<(), ValidatorError> {
    #[cfg(test)]
    TEST_KILL_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if child.try_wait().map_err(io)?.is_some() {
            #[cfg(test)]
            TEST_REAPS_AFTER_KILL.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(failure(
                "UA2 validator could not be reaped within cleanup budget",
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn drain(mut source: impl Read, limit: usize) -> Result<Vec<u8>, ValidatorError> {
    let mut bytes = Vec::new();
    source
        .by_ref()
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() > limit {
        return Err(failure("UA2 validator output exceeds budget"));
    }
    Ok(bytes)
}
fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn hash_bytes(bytes: &[u8]) -> String {
    super::hex_lower(&Sha256::digest(bytes))
}
fn verify_file(path: &Path, expected: &str) -> Result<(), ValidatorError> {
    reject_links(path)?;
    let metadata = fs::symlink_metadata(path).map_err(io)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > 256 * 1024 * 1024
    {
        return Err(failure(
            "UA2 validator input is not a regular non-symlink file",
        ));
    }
    let mut file = File::open(path).map_err(io)?;
    let mut hasher = Sha256::new();
    let mut block = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let count = file.read(&mut block).map_err(io)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > 256 * 1024 * 1024 {
            return Err(failure("UA2 validator input grew beyond hash budget"));
        }
        hasher.update(&block[..count]);
    }
    if super::hex_lower(&hasher.finalize()) != expected {
        return Err(failure("UA2 validator input digest mismatch"));
    }
    Ok(())
}

fn reject_links(path: &Path) -> Result<(), ValidatorError> {
    for component in path.ancestors() {
        let metadata = fs::symlink_metadata(component).map_err(io)?;
        if metadata.file_type().is_symlink() {
            return Err(failure("UA2 validator path contains a symlink"));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err(failure("UA2 validator path contains a reparse point"));
            }
        }
    }
    Ok(())
}

struct PrivateStage {
    path: PathBuf,
}
impl PrivateStage {
    fn cleanup(&self) -> Result<(), ValidatorError> {
        fs::remove_file(self.path.join("document.pdf")).map_err(io)?;
        fs::remove_dir(&self.path).map_err(io)
    }
    fn create(root: &Path) -> Result<Self, ValidatorError> {
        reject_links(root)?;
        if !root.is_absolute()
            || !fs::symlink_metadata(root).map_err(io)?.is_dir()
            || fs::symlink_metadata(root)
                .map_err(io)?
                .file_type()
                .is_symlink()
        {
            return Err(failure(
                "UA2 validator stage root is not an absolute private directory",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(root).map_err(io)?.permissions().mode() & 0o077 != 0 {
                return Err(failure("UA2 validator stage root must be private"));
            }
        }
        for _ in 0..32 {
            let path = root.join(format!(
                ".ua2-validator-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {},
                Err(error) => return Err(io(error)),
            }
        }
        Err(failure("cannot allocate private UA2 validator stage"))
    }
}
impl Drop for PrivateStage {
    fn drop(&mut self) {
        // Remove only the one owned file and then our empty directory. Never
        // recursively follow any entry the child might have created.
        let _ = fs::remove_file(self.path.join("document.pdf"));
        let _ = fs::remove_dir(&self.path);
    }
}

fn parse_report(
    bytes: &[u8],
    pdf_path: &Path,
    pdf_bytes: u64,
) -> Result<ValidationReport, ValidatorError> {
    std::str::from_utf8(bytes).map_err(|_| failure("veraPDF XML must be UTF-8"))?;
    if bytes.len() > REPORT_LIMIT
        || bytes
            .windows(9)
            .any(|w| w.eq_ignore_ascii_case(b"<!DOCTYPE"))
        || bytes
            .windows(8)
            .any(|w| w.eq_ignore_ascii_case(b"<!ENTITY"))
    {
        return Err(failure("unsafe or oversized veraPDF XML"));
    }
    let mut stack = Vec::new();
    let mut jobs = 0;
    let mut validations = 0;
    let mut batches = 0;
    let mut summaries = 0;
    let mut report = None;
    let mut releases = BTreeMap::new();
    let mut occurrences = BTreeMap::new();
    let mut item_name = String::new();
    for event in EventReader::new(bytes) {
        match event.map_err(|error| failure(format!("invalid veraPDF XML: {error}")))? {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                if name.namespace.is_some() || name.prefix.is_some() {
                    return Err(failure("unexpected veraPDF XML namespace"));
                }
                let name = name.local_name;
                let mut attrs = BTreeMap::new();
                for attr in attributes {
                    if attr.name.namespace.is_some()
                        || attrs.insert(attr.name.local_name, attr.value).is_some()
                    {
                        return Err(failure("duplicate or namespaced veraPDF attribute"));
                    }
                }
                let parent = stack.last().map(String::as_str);
                let mut path = stack.join("/");
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(&name);
                if !matches!(
                    path.as_str(),
                    "report"
                        | "report/buildInformation"
                        | "report/buildInformation/releaseDetails"
                        | "report/jobs"
                        | "report/jobs/job"
                        | "report/jobs/job/item"
                        | "report/jobs/job/item/name"
                        | "report/jobs/job/validationReport"
                        | "report/jobs/job/validationReport/details"
                        | "report/jobs/job/duration"
                        | "report/batchSummary"
                        | "report/batchSummary/validationReports"
                        | "report/batchSummary/featureReports"
                        | "report/batchSummary/repairReports"
                        | "report/batchSummary/duration"
                ) {
                    return Err(failure("unexpected veraPDF report structure"));
                }
                let count = occurrences.entry(path.clone()).or_insert(0);
                *count += 1;
                if *count > 1 && path != "report/buildInformation/releaseDetails" {
                    return Err(failure("duplicate veraPDF report section"));
                }
                match name.as_str() {
                    "report" if stack.is_empty() => {},
                    "releaseDetails" if parent == Some("buildInformation") => {
                        let id = required(&attrs, "id")?;
                        if required(&attrs, "version")? != "1.30.3"
                            || releases.insert(id.to_string(), ()).is_some()
                        {
                            return Err(failure("veraPDF release identity mismatch"));
                        }
                    },
                    "job" if parent == Some("jobs") => jobs += 1,
                    "item" if parent == Some("job") => {
                        if number(&attrs, "size")? != pdf_bytes {
                            return Err(failure("veraPDF input size mismatch"));
                        }
                    },
                    "validationReport" if parent == Some("job") => {
                        validations += 1;
                        if required(&attrs, "jobEndStatus")? != "normal"
                            || required(&attrs, "isCompliant")? != "true"
                            || required(&attrs, "profileName")?
                                != "PDF/UA-2 + Tagged PDF validation profile"
                        {
                            return Err(failure("veraPDF did not validate a compliant UA2 job"));
                        }
                    },
                    "details" if parent == Some("validationReport") => {
                        if report.is_some()
                            || number(&attrs, "failedRules")? != 0
                            || number(&attrs, "failedChecks")? != 0
                        {
                            return Err(failure("veraPDF reports failed or duplicate checks"));
                        }
                        let passed_rules = number(&attrs, "passedRules")?;
                        let passed_checks = number(&attrs, "passedChecks")?;
                        if passed_rules == 0 || passed_checks == 0 {
                            return Err(failure("veraPDF executed no checks"));
                        }
                        report = Some(ValidationReport {
                            passed_rules,
                            passed_checks,
                        });
                    },
                    "batchSummary" if parent == Some("report") => {
                        batches += 1;
                        for field in [
                            "failedToParse",
                            "encrypted",
                            "outOfMemory",
                            "veraExceptions",
                        ] {
                            if number(&attrs, field)? != 0 {
                                return Err(failure("veraPDF batch failure"));
                            }
                        }
                        if number(&attrs, "totalJobs")? != 1 {
                            return Err(failure("veraPDF job count mismatch"));
                        }
                    },
                    "validationReports" if parent == Some("batchSummary") => {
                        summaries += 1;
                        if number(&attrs, "compliant")? != 1
                            || number(&attrs, "nonCompliant")? != 0
                            || number(&attrs, "failedJobs")? != 0
                        {
                            return Err(failure("veraPDF validation summary mismatch"));
                        }
                    },
                    "featureReports" | "repairReports" if parent == Some("batchSummary") => {
                        if number(&attrs, "failedJobs")? != 0 {
                            return Err(failure("veraPDF auxiliary job failure"));
                        }
                    },
                    "exception" | "error" | "parseError" => {
                        return Err(failure("veraPDF reports an exception"));
                    },
                    _ => {},
                }
                if stack.len() > 64 {
                    return Err(failure("veraPDF XML depth exceeds budget"));
                }
                stack.push(name);
            },
            XmlEvent::Characters(text) | XmlEvent::CData(text) => {
                if stack.last().is_some_and(|name| name == "name") {
                    item_name.push_str(&text);
                } else if stack.last().is_some_and(|name| name == "validationReports")
                    && text.trim() != "1"
                {
                    return Err(failure("veraPDF validation total mismatch"));
                } else if stack
                    .last()
                    .is_some_and(|name| name == "featureReports" || name == "repairReports")
                    && text.trim() != "0"
                {
                    return Err(failure("veraPDF auxiliary total mismatch"));
                }
            },
            XmlEvent::EndElement { .. } => {
                stack.pop();
            },
            _ => {},
        }
    }
    if jobs != 1
        || validations != 1
        || batches != 1
        || summaries != 1
        || !["core", "validation-model", "apps"]
            .iter()
            .all(|id| releases.contains_key(*id))
    {
        return Err(failure("incomplete or ambiguous veraPDF report"));
    }
    if Path::new(&item_name) != pdf_path
        || !occurrences.contains_key("report/jobs/job/item/name")
        || !occurrences.contains_key("report/batchSummary/featureReports")
        || !occurrences.contains_key("report/batchSummary/repairReports")
    {
        return Err(failure(
            "veraPDF validated a different input or omitted sections",
        ));
    }
    report.ok_or_else(|| failure("missing veraPDF rule summary"))
}
fn required<'a>(attrs: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, ValidatorError> {
    attrs
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| failure(format!("missing veraPDF attribute {key}")))
}
fn number(attrs: &BTreeMap<String, String>, key: &str) -> Result<u64, ValidatorError> {
    let value = required(attrs, key)?;
    if value.is_empty() || !value.bytes().all(|c| c.is_ascii_digit()) {
        return Err(failure("invalid veraPDF count"));
    }
    value
        .parse()
        .map_err(|_| failure("oversized veraPDF count"))
}

#[cfg(test)]
mod tests {
    use super::*;
    const GOOD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<report><buildInformation>
<releaseDetails id="core" version="1.30.3"/>
<releaseDetails id="validation-model" version="1.30.3"/>
<releaseDetails id="apps" version="1.30.3"/>
</buildInformation><jobs><job><item size="42"><name>fixture.pdf</name></item>
<validationReport jobEndStatus="normal" profileName="PDF/UA-2 + Tagged PDF validation profile" isCompliant="true">
<details passedRules="1728" failedRules="0" passedChecks="300" failedChecks="0"/>
</validationReport><duration>00:00:00.264</duration></job></jobs>
<batchSummary totalJobs="1" failedToParse="0" encrypted="0" outOfMemory="0" veraExceptions="0">
<validationReports compliant="1" nonCompliant="0" failedJobs="0">1</validationReports>
<featureReports failedJobs="0">0</featureReports><repairReports failedJobs="0">0</repairReports>
<duration>00:00:00.309</duration></batchSummary></report>"#;

    fn parse(value: &str) -> Result<ValidationReport, ValidatorError> {
        parse_report(value.as_bytes(), Path::new("fixture.pdf"), 42)
    }

    #[test]
    fn official_success_shape_normalizes_only_stable_counts() {
        assert_eq!(
            parse(GOOD).unwrap(),
            ValidationReport {
                passed_rules: 1728,
                passed_checks: 300
            }
        );
        assert_eq!(
            parse(&GOOD.replace("00:00:00.264", "09:00:00.999")).unwrap(),
            parse(GOOD).unwrap()
        );
    }

    #[test]
    fn failed_jobs_wrong_profile_and_wrong_input_fail_closed() {
        for (before, after) in [
            ("isCompliant=\"true\"", "isCompliant=\"false\""),
            ("jobEndStatus=\"normal\"", "jobEndStatus=\"error\""),
            ("PDF/UA-2 + Tagged PDF validation profile", "PDF/UA-1"),
            ("failedRules=\"0\"", "failedRules=\"1\""),
            ("failedChecks=\"0\"", "failedChecks=\"1\""),
            ("failedToParse=\"0\"", "failedToParse=\"1\""),
            ("outOfMemory=\"0\"", "outOfMemory=\"1\""),
            ("veraExceptions=\"0\"", "veraExceptions=\"1\""),
            ("totalJobs=\"1\"", "totalJobs=\"2\""),
            ("size=\"42\"", "size=\"43\""),
            ("fixture.pdf", "different.pdf"),
            ("version=\"1.30.3\"", "version=\"1.30.2\""),
        ] {
            assert!(
                parse(&GOOD.replace(before, after)).is_err(),
                "accepted mutation {before}"
            );
        }
    }

    #[test]
    fn dtd_ambiguous_sections_and_truncated_xml_fail_closed() {
        assert!(parse(&GOOD.replace("<report>", "<!DOCTYPE report><report>")).is_err());
        assert!(parse(&GOOD.replace("</jobs>", "<job/></jobs>")).is_err());
        assert!(parse(&GOOD.replace("</report>", "<batchSummary/></report>")).is_err());
        assert!(parse(&GOOD.replace("</report>", "")).is_err());
        assert!(parse(&GOOD.replace("<details ", "<unknown><details ")).is_err());
    }

    #[test]
    fn output_caps_do_not_accept_a_truncated_success_prefix() {
        assert!(drain(&b"12345"[..], 4).is_err());
        assert_eq!(drain(&b"1234"[..], 4).unwrap(), b"1234");
    }

    /// The coordinator supplies fresh native PDFs after building this test binary.
    #[test]
    #[ignore = "requires pinned official veraPDF and fresh native PDF fixtures"]
    fn real_validator_process_receipts() {
        fn env_path(name: &str) -> PathBuf {
            let path =
                PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("missing {name}")));
            assert!(path.is_absolute(), "{name} must be absolute");
            path
        }
        let config = ValidatorConfig::load(&env_path("PLIEGO_UA2_VALIDATOR_TEST_CONFIG")).unwrap();
        let positive = fs::read(env_path("PLIEGO_UA2_VALIDATOR_TEST_PDF")).unwrap();
        let negative = fs::read(env_path("PLIEGO_UA2_VALIDATOR_TEST_NEGATIVE_PDF")).unwrap();
        assert!(
            negative.starts_with(b"%PDF-2.0"),
            "negative must exercise veraPDF, not the PDF-version guard"
        );
        let output = env_path("PLIEGO_UA2_VALIDATOR_TEST_OUTPUT");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&output).expect("output must be fresh");
        let stage = output.join("stage");
        builder.create(&stage).unwrap();
        for (name, pdf, limit, expected_success) in [
            (
                "positive",
                positive.as_slice(),
                config.timeout_ms,
                Some(true),
            ),
            (
                "negative",
                negative.as_slice(),
                config.timeout_ms,
                Some(false),
            ),
            ("timeout-guard", positive.as_slice(), 50, None),
        ] {
            let spawns = TEST_SPAWNS.load(Ordering::Relaxed);
            let kills = TEST_KILL_ATTEMPTS.load(Ordering::Relaxed);
            let reaps = TEST_REAPS_AFTER_KILL.load(Ordering::Relaxed);
            let started = Instant::now();
            let result = config.validate_pdf_with_timeout(&stage, pdf, limit);
            let process_spawned = TEST_SPAWNS.load(Ordering::Relaxed) > spawns;
            let kill_requested = TEST_KILL_ATTEMPTS.load(Ordering::Relaxed) > kills;
            let child_reaped_after_kill_request =
                TEST_REAPS_AFTER_KILL.load(Ordering::Relaxed) > reaps;
            let stage_clean = fs::read_dir(&stage).unwrap().next().is_none();
            let error = result.as_ref().err().map(ToString::to_string);
            let phase = if result.is_ok() {
                "completed"
            } else if !process_spawned {
                "before-spawn"
            } else if kill_requested {
                "process-observation-with-kill-request"
            } else {
                "after-spawn"
            };
            let receipt = serde_json::json!({
                "schema": "pliego.ua2-validator-process-test", "version": 1,
                "case": name, "accepted": result.is_ok(), "error": error,
                "phase": phase, "process_spawned": process_spawned,
                "kill_requested": kill_requested,
                "child_reaped_after_kill_request": child_reaped_after_kill_request,
                "stage_clean": stage_clean, "budget_ms": limit,
                "elapsed_ms": started.elapsed().as_millis(),
                "java_sha256": config.java_sha256, "jar_sha256": config.jar_sha256,
                "pdf_sha256": hash_bytes(pdf), "pdf_bytes": pdf.len(),
                "evidence": result.as_ref().ok(),
            });
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(output.join(format!("{name}.json")))
                .unwrap();
            file.write_all(&serde_json::to_vec_pretty(&receipt).unwrap())
                .unwrap();
            file.write_all(b"\n").unwrap();
            file.sync_all().unwrap();
            assert!(stage_clean, "owned staging was not cleaned: {name}");
            if let Some(success) = expected_success {
                assert_eq!(result.is_ok(), success, "{name}: {error:?}");
                assert!(process_spawned, "{name} did not exercise the real tool");
            } else if let Some(error) = &error {
                assert!(
                    error.contains("deadline"),
                    "unexpected guard failure: {error}"
                );
            }
            if kill_requested {
                assert!(child_reaped_after_kill_request, "child was not reaped");
            }
        }
        fs::remove_dir(stage).unwrap();
    }

    #[test]
    fn configuration_and_evidence_reject_unknown_fields() {
        let config = format!(
            r#"{{"schema":"pliego.ua2-validator-config","version":1,"java_path":"/java","java_sha256":"{}","jar_path":"/tool.jar","jar_sha256":"{}","timeout_ms":1000,"args":[]}}"#,
            "0".repeat(64),
            JAR_SHA256
        );
        assert!(serde_json::from_str::<ValidatorConfig>(&config).is_err());
        assert!(
            serde_json::from_str::<ValidationReport>(
                r#"{"passed_rules":1,"passed_checks":1,"failed_checks":0}"#
            )
            .is_err()
        );
    }
}
