# Retained variable-font replay fixtures

Pliego enables variable-font styling before shaping and captures the applied platform
instance. Native replay uses the exact retained font, face, design coordinates and
positioned glyphs. Its pinned Skrifa normalization matches PDF export: omitted axes use defaults,
values clamp to axis bounds, and unknown tags have no effect. Nondefault instance
outlines also determine physical-page clipping. Replay does not reshape text or infer
new axes. This capability does not enlarge the static-font fidelity inventory in
[ADR 0020](adr/0020-cairo96-reference-profile.md).

A recorded development run checked 13 cases and 52 glyph operations from the WPT
`variabletest_matching.ttf` fixture: explicit axes, nonlinear `avar` version 1,
clamping, an unknown axis, and CSS `font-weight` 100/900. The native preview and an
independent Cairo rendering of the frozen PDF each agreed with analytic rectangle
coverage within one RGB byte over all 1,638,000 page pixels. Eleven analytic
wrong-default mutations were distinguished from the passing images; these controls
are oracle mutations, not eleven native rerenders. The run retained one generation,
review identity and the same verified PDF. This is development evidence for that
binding, not a packaged release or general variable-font qualification. Adapted
portable tooling must be checked separately against its own source identity.

## Reproduction boundary

The small [fixture tools](../../ports/pliego/tests/variable_fonts/) contain a restricted
stdlib `glyf`/`gvar`/`avar` parser and independent rectangle coverage calculation.
The source font remains in WPT at
`tests/wpt/tests/css/css-fonts/matching/resources/variabletest_matching.ttf`; its exact
SHA-256 is pinned in the fixture specification. The parser accepts only that font's
four four-point rectangular glyphs and supported tuple encoding. It is not a font
engine, arbitrary IUP implementation, CFF oracle or variable-font validator.

Run the commands in the [fixture README](../../ports/pliego/tests/variable_fonts/README.md)
without Python optimization. Fixture preparation does not invoke Pliego or a PDF
reader. The checker requires retained real-generation evidence and an explicitly
identified Cairo executable. It binds input font bytes, sanitized captured bytes,
unchanged relevant font tables, canonical axes/IDs/positions, native PNG and PDF.
It never generates replacement PDF or preview output. Runtime orchestration remains
application-owned; the checker documents the expected proof export.

Focused Rust tests in `ports/pliego/tests/scene_variable_fonts.rs` separately cover
normalization, instance isolation across pages, retained positions, synthetic-bold
opacity and physical clipping. Broader Inter/Roboto smoke fixtures establish only
that instances affect ink. Their presence does not qualify arbitrary fonts, composites,
`avar` version 2, color glyphs, other readers or higher rendering DPI.
