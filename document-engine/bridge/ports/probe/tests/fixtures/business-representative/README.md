# Representative business fixtures

These two newly authored, synthetic documents extend the existing small table
regressions and Ahem invoice/100-page statement. They are not copies of an external
provider template, an original-provider benchmark, or a general compatibility
profile. HTML, CSS, amounts and business identifiers are static committed inputs.

`manifest.json` pins every authored input and copied asset. `provenance.json`
identifies the original repository files and exact byte copies. DejaVu's complete
license and the WPT image license accompany the fonts and PNG. The JPEG is the
existing locally authored 32-by-16 quadrant fixture, with its original provenance.
The images represent synthetic inspection evidence, not customer branding or
a photograph. No asset is fetched from a remote location.

## Coverage and independent expectations

* `long-statement`: 96 unique transaction rows, real DejaVu Sans regular/bold,
  natural table continuation, a forced break before the second 48-row group,
  one repeated table header on each table page, one **terminal** footer, and a
  forced certification appendix. A repeated `tfoot` is not claimed.
* `operations-report`: two forced pages, real regular/bold/italic font files,
  local PNG and JPEG paints, and an HTTPS/mailto link on the corresponding page.
  Absolute panel image/link boxes have authored integer app-unit expectations.

Both request a 600-by-800 CSS-pixel page and 36-pixel margins, giving a 528-by-728
content area. In the statement, the lead occupies 48 pixels, each header 24, and
each table row exactly 24. The first page fits `floor((728-48-24)/24)=27` rows;
the remaining 21 finish the first group on page two. The forced second group
fits `floor((728-24)/24)=29` rows on page three and 19 on page four. Its 24-pixel
terminal footer fits there, before the forced appendix on page five. Cells have
no vertical padding or border; horizontal padding cannot increase this row height.
The row/page expectation `[27,21,29,19,0]` is derived before any render and must
not be replaced by observed output. Amounts independently use Decimal arithmetic:
row `n` is `n*1.25`, and the 96-row total is `$5820.00`.

The checker binds the public API 2 request, exact native identity, complete
DocumentScene v2/PDF/resource bundle and diagnostics. It checks each row's page,
order, amount and real-font ink containment in its authored cell band. It reads
retained TrueType glyph bounds rather than applying Ahem square neighborhoods to
ordinary fonts. Original input font SHA and sanitized retained font SHA are
recorded separately; byte equivalence between them is not claimed.

PDF checks require selectable business facts, embedded Unicode-mapped fonts,
matching page/link boxes and actual PNG/JPEG draw geometry. Retained image pixels
must equal the pinned input pixels. PDF image checks cover painted rectangles and
encoded sample dimensions; they do not compare final PDF image samples,
orientation or composited reader pixels. These assertions do not establish reader
raster parity, visual equivalence, PDF/UA, arbitrary HTML support or a release
gate. Existing 0.51 geometry and .03 raster criteria, preview samplers and Cairo
tolerances are unchanged. A source-only addition is not a passing runtime proof.

## Owner-run commands

Use the existing Python environment with **pypdf and Pillow already installed**;
the checker never installs dependencies. Its bounded SFNT reader uses only the
standard library, so fontTools, a PDF reader executable and a rasterizer are not
required. The self-test uses the pinned fonts and synthetic negative controls;
it does not invoke a renderer or qualify the business documents.

```sh
python -B ports/pliego/tests/check_business_representative.py --self-test
python -B ports/pliego/tests/check_business_representative.py \
  --binary /absolute/path/to/qualified/native89/pliego \
  --binary-sha256 sha256:544a928b6cd57e5b12632c28a7ee2f7d24a22b5daa015a66fb7c4610d397a7a1 \
  --source-commit 89da116aa794d3c0ff9b444cbcc5ed1f040c8a84 \
  --proof-directory /fresh/existing-parent/business-representative-001
```

Add `--case long-statement` or `--case operations-report` for a bounded first-case
run with its own fresh output. The report explicitly names the selected cases;
a single-case pass does not qualify both fixtures.

The default second command performs one contract probe and exactly two API 2 captures,
with closed inputs and denied network/host fonts. Each call has the existing
60-second engine settlement budget and a 65-second caller default (configurable
up to 180 seconds for an explicitly bounded debug execution). The integrator owns
process/container supervision and resource accounting. Jobs, raw process outputs,
requests, PDF text and per-case failures remain in the fresh proof directory.

The fixture can inform the ROADMAP's representative-document review after actual
native/PDF checks and human visual review. It does not replace the original
Invobook/Aureus corpus or import its provider/pagination claims.
