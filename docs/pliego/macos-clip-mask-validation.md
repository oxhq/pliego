# macOS optional clip-mask regression

The local WebRender 0.70.0 patch fixes native API 2 text rendering on macOS:
an active `sClipMask` sampler was left unbound for batches without clipping,
which made Apple OpenGL print an unloadable-texture diagnostic. API 2 and the
PHP SDK correctly reject nonempty stderr. Binding the existing complete white
dummy only at the absent optional mask removes the diagnostic; real mask
sources and batch wildcard semantics are unchanged.

## Recorded validation

Validated 2026-11-02 on macOS 26.6 (25G5028f), Apple M3 Pro, arm64, Rust 1.95.0,
with the source tree based on `8df3fdfae0b74249184c8fc58ac7d46b3dd40661` plus
this patch. The pre-commit binary SHA256 was
`8c8f31673d6392251990ec0d69c036a057fd823052ba1444231e27ed1beb2c88`;
its embedded source commit identifies the base, not a later integration commit.

- `cargo build -p pliego --locked --offline --profile checked-release`: passed.
- Unchanged `ports/pliego/tests/check_api2_contract.py` native execution: passed.
- Public PHP SDK `Doctor` with retained offline PDF/scene/bundle: passed.
- Native headerless-table, fixed-content, nonpainting-content, WebCrypto, links
  and table-background checkers: 94 expected acceptance/rejection cases passed.
- `cargo test -p pliego --bin pliego --locked --offline --profile checked-release
  -- session::tests:: api2::artifacts::tests:: render_supervisor::tests::
  --skip document_session::tests::`: 114 passed, one diagnostic test ignored.
- Real intersecting rounded clips: mask binding sequence 1×1 dummy, 2048×2048
  actual mask, then 1×1 dummy observed. Four original/fixed API1/API2 framebuffer
  readbacks were byte-identical. The unsupported PDF scene still failed with
  exit 1, empty API2 stderr and no delivery; this does not expand PDF support.
- Original and corrected Doctor PDFs were byte-identical. All five pages of the
  existing tagged long-statement fixture and a table-layer page were inspected.
  The statement passed the pinned veraPDF 1.30.3 PDF/UA-2 profile; this is machine
  evidence, not assistive-technology acceptance.

Core contract, Doctor and corpus checks ran without diagnostic injection or
stderr filtering. Separate child-only GL instrumentation established the cause
and pixel equivalence; it is not part of the runtime patch. Independent source,
provenance and evidence review found no material correction required.

The original clean candidate failed the strict text-render check. The optional
mask binding changed that same regression to passing. Keep that native check and
Doctor when updating/removing the local dependency patch; its upstream package
and single modified file are recorded in the vendor `PLIEGO-PATCH.json`.

## Limits

Thirty optional `pdftotext` extractions were unavailable and were not counted as
passing extraction checks. macOS x86_64, other platforms with this local patch,
real AT, full timed performance and release/package gates were not completed by
this validation. No release readiness follows from these results. A separately
identified pixel-readback error propagation issue is not fixed by this mask
patch and must be reviewed independently.

Task-local full logs, raw streams, PDFs, traces, pixel comparisons and independent
reviews were retained under `pliego-macos-validation` alongside the checkout.
Their final summary is `FIX-RESULTS.md`; the replayable source handoff has its own
manifest and checksums. They are not committed as portable test fixtures.
