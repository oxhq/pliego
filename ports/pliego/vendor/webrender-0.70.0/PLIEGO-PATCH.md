# Local WebRender 0.70.0 patch

This directory retains the complete crates.io package pinned by the candidate's
lockfile. `PLIEGO-PATCH.json` records the archive checksum, upstream commit, every
original file hash and the single modified source file. The MPL-2.0 license is
included from the repository's identical license text. This local change uses
that same license; it is not an upstream release or a dependency version upgrade.

`Renderer::bind_textures` binds WebRender's existing complete white dummy when
`BatchTextures::clip_mask` is `Invalid`. That value denotes no clip mask. The
opaque-task shader branch returns full coverage without sampling, but macOS GL
still diagnoses the active, unbound `sClipMask` sampler as unloadable. Real clip
mask sources are unchanged. Other invalid texture slots are unchanged. Selecting
the fallback at binding preserves `Invalid`'s wildcard role in batch merging.

On Apple M3 Pro/macOS 26.6, tracing the first glyph draw showed `sClipMask` on GL
unit 8 bound to texture 0; all other active samplers had complete textures. The
driver's diagnostic called this "unit 1"; no `sColor1` sampler was active. Binding
a complete white texture only at that optional sampler eliminated the warning.
The original draws reported `GL_NO_ERROR`, so this does not reclassify arbitrary
stderr as a GL error, filter stderr, or weaken API 2's transport checks.

Regression entry point: the unchanged native `check_api2_contract.py` render and
public PHP SDK Doctor both exercise unclipped text and reject any stderr. Also
check actual clipped content and the native PDF corpus when changing this patch.
Replace the vendored copy only after the same regressions pass with an upstream
release. The modification does not establish PDF/UA, AT, or release readiness.
