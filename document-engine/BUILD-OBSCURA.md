# Pliego 0.4 Obscura development candidate

This local candidate replaces the Servo rendering path in this executable with
a document-only Obscura fork and a bounded V8 document runtime. The 0.4.0-rc.1 build is scoped to Linux and Windows x86_64. It is not a
published release. The matching PHP and Laravel package versions are not on
Packagist, and managed installs remain disabled until the exact rebuilt
archives have been verified and pinned.

## Source and build

- Pliego reference: 2fa0fcecf418ac188f7a078109b4a5e7b7ff096b (MPL-2.0 engine,
  original PHP and Laravel source SDKs with their own licenses).
- Obscura reference: 96b49561f5682443c560bd602829360d81b7b25f (Apache-2.0).
- Main crate: bridge/ports/probe. Build from the source Git revision to retain
  identity. If building from an archive, supply PLIEGO_SOURCE_COMMIT from the
  archive's manifest, not the upstream Servo revision.
- Rust 1.100.1: cargo build --release --locked from bridge/ports/probe.
  The exact pinned V8 158.1.0 artifact must be cached for a fully offline build.
- Run pliego --engine-provenance and pliego --contract-probe on the actual
  binary; compare its SHA-256 with the receipt. The closed API 2 v1 field
  servo_base is source lineage only and is not the active rendering engine.
- Native output is one-shot, stdin JSON and cwd-v1; no background server.
  Preview replay requires the retained scene/resource bundle, not a fresh page
  render. In Laravel, explicit PLIEGO_BINARY can point to a verified local
  binary instead of the unreleased managed runtime.

## Qualification boundary

Only supported application-owned documents, with a frozen local input manifest.
Never pass a PDF whose text or paint was silently dropped; unsupported conditions
fail or are explicitly outside the candidate support profile. The separate
PDF/UA-2 path requires configured, pinned official validation and retained
author semantics. Machine validation does not replace reader or assistive-
technology acceptance. An exact local build, release archive, public consumer
installation and external distribution are separate milestones.
