# Bounded Cairo96 acceptance suite

This suite implements the approved `normal-unhinted-Cairo96-per-paint-AA`
contract for four fixed fixtures: two-page Ahem, 13-page repaired ledger,
one-page manufacturing and one-page invoice. It requires all 17 baselines,
authored PDF facts and anchors, and exactly 76 applicable discriminating controls.

The background model independently area-antialiases each clipped rectangle and
composites paints in source order. Actual static TrueType outlines define the
foreground support mask. Outside that support, the maximum error is one RGB
byte. Original local metric regions and limits remain unchanged: MAE 8 and
changed fraction 20% above channel difference 24. Old whole-page limits remain
reported separately; this contract does not silently turn their failures green.

Scope is static simple `glyf` fonts, axis-aligned filled rectangle paths and
nonpainting links. Composite glyphs, variable/color/CFF fonts, images, arbitrary SVG,
synthetic bold and other paint types fail closed. This is not arbitrary HTML,
other-reader pixel parity, PDF/UA, scanner qualification or a release gate.

## Optional external Cairo bounds patch

[The Cairo 1.18.4 patch](patches/cairo-1.18.4-quarter-phase-bounds.patch) and its
[source/build identity manifest](patches/cairo-1.18.4-quarter-phase-bounds.json)
retain a correction to conservative image-glyph mask bounds in the external reader.
They do not change Pliego's native preview, PDF writer or runtime dependencies,
apply automatically, or replace the reader pinned by `profile.json`.
The source file retains Keith Packard's LGPL-2.1-or-MPL-1.1 notice; the manifest
pins both unmodified license texts copied from the verified upstream archive.

The recorded comparison uses one frozen two-glyph PDF at 96/192/288/384 DPI,
the original one-byte RGB criterion in its stated interior region, and seven
wrong-phase analytic controls. Matched unpatched rebuilds reproduce the original
reader pixels at every DPI; the patched reader also preserves its full-page pixels
at 96 and 288 DPI. The original reader's 192/384-DPI failures remain historical
failures. A patched-reader pass does not qualify arbitrary documents or readers.

For an independent rebuild, verify the official source archive and original file
hashes, apply the patch with `patch -p1`, and verify the patched file hash. Build
both variants with matching dependencies and Cairo's official Meson
`-Ddwrite=enabled` option for the recorded Windows feature set. The manifest records
dependency versions and observed DLL identities; it does not promise reproducible
binary hashes on another toolchain. Keep a custom reader separate from the pinned
oracle and retain both results.

## Reproduction

Use Python with **NumPy 2.3.5 and Pillow 12.3.0**, and the approved Windows
Poppler 26.07.0 binaries. `profile.json` pins Cairo, pdftotext, the unchanged
comparator, fixture scene/PDF identities and supported content inventory.
No tools are downloaded or installed by these scripts.

The frozen PDFs, scenes, font resources and native PNGs are external retained evidence, not files included in this repository. Obtain the successful production-workflow proof directory and the three-document offline-replay proof directory from the evidence owner. Export them without altering their originals:

```text
python ports/pliego/tests/cairo96/export_fixtures.py \
  --ahem-proof AHEM_PROOF --corpus-proof CORPUS_PROOF --output NEW_FIXTURE_PACK
```

The exporter prints the manifest SHA-256. The pack contains only relative paths:
`cases/<id>/scene.json`, `document.pdf`, `resources/<sha256>`, `page-0001.png`
and `receipt.json`, plus `manifest.json`. Preserve this entire pack and its
manifest hash. The receipt retains engine and frozen-source identities without
embedding the original host's evidence paths. The complete pack is bounded to
128 MiB. These synthetic fixture assets remain benchmark/test material; this
suite does not add them to native or SDK release packages.

This is a reduced acceptance pack. It does not retain or revalidate the original
`bundle.json`; its receipt's original bundle descriptor is provenance only.
Each case permits exactly its scene, PDF, receipt, ordered native PNG pages and
the font digest files referenced by that scene. Extra resources or artifacts are
rejected even if listed in a newly generated, otherwise valid pack manifest.

Run from a clean source checkout matching the renderer's embedded source commit:

```text
python ports/pliego/tests/cairo96/accept.py \
  --fixtures NEW_FIXTURE_PACK --manifest-sha256 sha256:MANIFEST_HASH \
  --renderer PLIEGO_EXE --renderer-sha256 sha256:RENDERER_HASH \
  --renderer-source FULL_COMMIT --cairo PDFTOCAIRO_EXE \
  --pdftotext PDFTOTEXT_EXE --output NEW_ACCEPTANCE_OUTPUT \
  --require-original-whole
```

An explicit `--dirty-patch EXACT_GIT_DIFF_HEAD_PATCH` permits a precommit run
only when it equals the complete current binary Git diff. Untracked source is
rejected. Such a result records the dirty source and is not release proof.

The native glyph phase correction additionally requires `--require-original-whole`.
This makes the command fail unless every page also passes the unchanged original
whole-page limits: MAE 1 and changed fraction 1% above channel difference 24.
`all_original_whole_passed` records that result separately from the bounded
17-baseline/76-control contract; `requested_contract_passed` governs the exit code.
Historical receipts remain valid records of their original failures.

Cairo references are generated directly from the hash-bound PDFs at ordinary
96 DPI. No arbitrary reference-image argument, resampling or phase adjustment
is available. Every applicable control must change pixels and fail against a
passing baseline. Missing required categories, incorrect inventory or failed
facts/baselines/controls return a nonzero exit. The result records all suite
module/data hashes, fixture manifest, renderer, reader and Git provenance.

Lightweight mechanism checks, without a native render:

```text
python ports/pliego/tests/cairo96/selfcheck.py
```

These checks validate the oracle mechanism and portable closure. They do not
replace the exact-source 17-page acceptance run or the installed SDK workflow.
