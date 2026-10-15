# Restricted variable-font rectangle oracle

This is a pinned-fixture checker, not a general font engine. Python 3, NumPy and
Pillow are required for checking; preparation uses only the standard library. The
scripts install nothing. Run without `-O`; optimized Python is explicitly rejected.

From the repository root, prepare a fresh directory:

```text
python ports/pliego/tests/variable_fonts/prepare_fixture.py --font tests/wpt/tests/css/css-fonts/matching/resources/variabletest_matching.ttf --output NEW_FIXTURE
```

The generator copies the hash-pinned original font, emits authored `document.html`
and recomputes unhinted rectangles from the restricted parsed font geometry. It does
not render, measure candidate pixels or read a prior proof. There are 13 authored
rows and 52 positioned glyphs, including CSS font-weight selection and explicit axes.
The existing WPT license remains authoritative for the font; no font is duplicated here.

Render the document once through the application/native API 2 workflow, retain its
delivery and replay it natively. Export `PROOF/generation.json` with these existing
SDK workflow fields:

- `oracle.sha256`: digest of the exact supplied `oracle.json`.
- `generation.metadata`: successful API 2 result metadata; `generation.delivery`:
  retained delivery path.
- `preview.receipt`: verified preview receipt; `preview.served_page.path`: native PNG.
- `checks`: successful workflow checks, including integer `native_render_count = 1`.

Also retain `frozen-export.pdf`, `frozen-scene.json` and `assets/variabletest_matching.ttf`
in PROOF. They must match the delivery descriptors; this checker does not create or
repair workflow evidence. The fixed sanitized font descriptor is intentionally distinct
from the original WPT input. Relevant table and glyph facts must remain equivalent.

Check in a fresh output directory, identifying the reader explicitly:

```text
python ports/pliego/tests/variable_fonts/check_generation.py PROOF ORACLE_JSON NEW_CHECK --cairo CAIRO_EXE --cairo-sha256 sha256:EXPECTED_EXECUTABLE_DIGEST
```

For relocated evidence, `--delivery`, `--native-page` and `--source-font` override paths
while retaining descriptor verification. The recorded development reference was Poppler
26.07.0 Cairo at 96 DPI, executable SHA-256
`d4cea967d1d5063951e9a4077f05e061b74c896777db47950e733da949a943b4`.
A different executable is a separately identified result, not the same reference binding
or an extension of ADR 0020. No executable is downloaded by these tools.

Both full-page native and Cairo RGB must differ by at most one byte per channel from
exact fractional rectangle coverage on white. All eleven nondefault analytic
wrong-default mutations must change pixels by more than one byte while the actual
baseline passes. These are analytic mutations, not native rerenders. The result records
source/checker/parser/oracle/reader identities and canonical facts; it is not a release
qualification receipt. See [the scope summary](../../../../docs/pliego/variable-font-replay.md).

Focused native tests run separately:

```text
cargo test -p pliego --no-default-features --test scene_variable_fonts
```
