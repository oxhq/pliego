// SPDX-License-Identifier: MPL-2.0
//! Strict API 2 command framing. Rendering and previews never accept user-supplied paths.
use crate::api2;
use std::{ffi::OsString, io::Write, path::PathBuf, process::ExitCode};

// API 2 v1 requires a historical servo_base field. This revision is the Pliego
// source lineage, not the active renderer. --version identifies the Obscura pin.
const LINEAGE: &str = "313b6d5ecc113b08010ce434140db3ca5abcc71c";
const OBSCURA_BASE: &str = "96b49561f5682443c560bd602829360d81b7b25f";

pub(crate) fn run() -> ExitCode {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == api2::legacy::WORKER_COMMAND) {
        return api2::legacy::run_worker(args.into_iter().skip(1).collect());
    }
    if args.first().is_some_and(|arg| arg == "render") {
        return api2::legacy::run(args.into_iter().skip(1).collect());
    }
    if args.first().is_some_and(|first| {
        !first.to_string_lossy().starts_with('-')
            && std::path::Path::new(first)
                .extension()
                .and_then(|suffix| suffix.to_str())
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case("html") || suffix.eq_ignore_ascii_case("htm"))
    }) {
        return api2::legacy::run_shorthand(args);
    }
    let validator = take_validator_config_prefix(&mut args)
        .unwrap_or_else(|error| api2_invocation_error(&api2::InvocationError::new(error)))
        .map(|path| {
            api2::ua2_validator::ValidatorConfig::load(&path).unwrap_or_else(|error| {
                api2_invocation_error(&api2::InvocationError::new(error.to_string()))
            })
        });
    if args.is_empty() {
        args.push("--help".into());
    }
    let [command] = args.as_slice() else {
        api2_invocation_error(&api2::InvocationError::new(match args[0].to_str() {
            Some("render-api2") => "`pliego render-api2` accepts no command-line options or paths",
            Some("--contract-probe") => {
                "`pliego --contract-probe` accepts no command-line options or paths"
            }
            Some(
                "preview-api2"
                | "preview-resolution-api2"
                | "--preview-contract-probe"
                | "--preview-resolution-contract-probe",
            ) => "preview capability commands accept no command-line options or paths",
            _ => "expected exactly one API 2 command",
        }));
    };
    let mut output = std::io::stdout().lock();
    let command = command.to_str().unwrap_or_default();
    let preview = match command {
        "--version" | "-V" | "--verbose-version" => {
            println!(
                "pliego {} (Obscura {OBSCURA_BASE}; API 2)",
                env!("CARGO_PKG_VERSION")
            );
            return ExitCode::SUCCESS;
        }
        "--help" | "-h" => {
            println!(
                "pliego [--pdfua2-validator-config ABSOLUTE_CONFIG] COMMAND\nCommands: --engine-provenance, --contract-probe, render-api2, --preview-contract-probe, preview-api2, --preview-resolution-contract-probe, preview-resolution-api2\nOne JSON frame on stdin; the current directory must be a private cwd-v1 job root.\nLegacy shorthand: pliego INPUT.html [--locale LOCALE] [--timezone UTC] [--page-size WxH] [--page-margins T,R,B,L]\nLegacy offline route: render INPUT --output PDF --artifacts DIR [--locale en-US|es-MX] [--timezone UTC|PST8PDT] [--page-size WxH] [--page-margins T,R,B,L]"
            );
            return ExitCode::SUCCESS;
        }
        "--engine-provenance" => {
            let engine = api2::current_engine_identity(LINEAGE)
                .unwrap_or_else(|e| api2_invocation_error(&e));
            // The v1 runtime identity is closed. Bind renderer provenance
            // independently to the same measured executable digest.
            let manifest = serde_json::json!({
                "schema":"pliego.engine-provenance",
                "version":1,
                "engine":engine,
                "renderer":{"name":"obscura","upstream_commit":OBSCURA_BASE},
                "pliego_base":"2fa0fcecf418ac188f7a078109b4a5e7b7ff096b",
                "servo_base_role":"source-lineage-only",
                "servo_runtime":false,
            });
            writeln!(&mut output, "{manifest}")
                .and_then(|_| output.flush())
                .unwrap_or_else(|e| api2_transport_error(&e.to_string()));
            return ExitCode::SUCCESS;
        }
        "--contract-probe" => {
            api2::write_contract_probe_with_profile(&mut output, LINEAGE, validator.is_some())
                .unwrap_or_else(|error| api2_invocation_error(&error));
            return ExitCode::SUCCESS;
        }
        "render-api2" => {
            let result = api2::execute_render_with_validator(
                &mut std::io::stdin().lock(),
                LINEAGE,
                validator.as_ref(),
            )
            .unwrap_or_else(|error| api2_invocation_error(&error));
            return match result {
                api2::Api2CommandOutcome::Result { stdout, success } => {
                    emit_api2_result(&mut output, &stdout, success)
                        .unwrap_or_else(|e| api2_transport_error(&e))
                }
                api2::Api2CommandOutcome::TransportFailure { diagnostic } => {
                    api2_transport_error(&diagnostic)
                }
            };
        }
        "--preview-contract-probe" => api2::write_preview_contract_probe(&mut output, LINEAGE),
        "--preview-resolution-contract-probe" => {
            api2::write_preview_resolution_contract_probe(&mut output, LINEAGE)
        }
        "preview-api2" | "preview-resolution-api2" => {
            let mut input = std::io::stdin().lock();
            let result = if command == "preview-api2" {
                api2::execute_preview(&mut input, LINEAGE)
            } else {
                api2::execute_preview_resolution(&mut input, LINEAGE)
            };
            result.and_then(|bytes| {
                output
                    .write_all(&bytes)
                    .and_then(|_| output.flush())
                    .map_err(|e| e.to_string())
            })
        }
        _ => api2_invocation_error(&api2::InvocationError::new("unsupported command")),
    };
    match preview {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "pliego: PREVIEW_ERROR: {}",
                error.replace(['\r', '\n'], " ")
            );
            ExitCode::FAILURE
        }
    }
}
/// Host-only configuration prefix, shared by negotiation, rendering and frozen previews.
/// No executable, validator path or command argument is accepted from a render request.
fn take_validator_config_prefix(args: &mut Vec<OsString>) -> Result<Option<PathBuf>, String> {
    if args
        .first()
        .is_none_or(|arg| arg != "--pdfua2-validator-config")
    {
        return Ok(None);
    }
    if args.len() != 3 {
        return Err(
            "--pdfua2-validator-config requires an absolute config path and one API 2 command"
                .into(),
        );
    }
    let path = PathBuf::from(&args[1]);
    if !path.is_absolute() {
        return Err("the PDF/UA-2 validator configuration path must be absolute".into());
    }
    if !matches!(
        args[2].to_str(),
        Some(
            "--contract-probe"
                | "render-api2"
                | "--preview-contract-probe"
                | "preview-api2"
                | "--preview-resolution-contract-probe"
                | "preview-resolution-api2"
        )
    ) {
        return Err("the PDF/UA-2 validator prefix is supported only by API 2 commands".into());
    }
    args.drain(..2);
    Ok(Some(path))
}

#[cfg(test)]
mod validator_prefix_tests {
    use super::*;

    #[test]
    fn trusted_validator_prefix_is_identical_for_probe_render_and_frozen_preview() {
        let path = std::env::current_dir().unwrap().join("validator.json");
        for command in [
            "--contract-probe",
            "render-api2",
            "preview-api2",
            "preview-resolution-api2",
        ] {
            let mut args = vec![
                "--pdfua2-validator-config".into(),
                path.as_os_str().into(),
                command.into(),
            ];
            assert_eq!(
                take_validator_config_prefix(&mut args).unwrap(),
                Some(path.clone())
            );
            assert_eq!(args, vec![OsString::from(command)]);
        }
    }

    #[test]
    fn validator_prefix_rejects_relative_config_and_ordinary_routes() {
        for command in ["render-api2", "render", "--version"] {
            let mut args = vec![
                "--pdfua2-validator-config".into(),
                "relative.json".into(),
                command.into(),
            ];
            assert!(take_validator_config_prefix(&mut args).is_err());
        }
        let path = std::env::current_dir().unwrap().join("validator.json");
        let mut args = vec![
            "--pdfua2-validator-config".into(),
            path.into_os_string(),
            "render".into(),
        ];
        assert!(take_validator_config_prefix(&mut args).is_err());
    }
}
fn api2_invocation_error(error: &api2::InvocationError) -> ! {
    let mut stderr = std::io::stderr().lock();
    let _ = error.write_stderr_line(&mut stderr);
    std::process::exit(api2::INVOCATION_ERROR_EXIT_CODE)
}

fn emit_api2_result(
    writer: &mut impl std::io::Write,
    stdout: &[u8],
    success: bool,
) -> Result<std::process::ExitCode, String> {
    writer
        .write_all(stdout)
        .map_err(|error| format!("cannot write the accepted API 2 result frame: {error}"))?;
    writer
        .flush()
        .map_err(|error| format!("cannot flush the accepted API 2 result frame: {error}"))?;
    Ok(if success {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::from(1)
    })
}

fn api2_transport_error(message: &str) -> ! {
    let message = message.replace(['\r', '\n'], " ");
    let message = message.trim();
    let message = if message.is_empty() {
        "accepted API 2 request failed at the result transport boundary"
    } else {
        message
    };
    eprintln!("pliego: API2_TRANSPORT_ERROR: {message}");
    std::process::exit(api2::TRANSPORT_ERROR_EXIT_CODE)
}
