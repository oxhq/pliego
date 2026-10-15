# ADR 0020: Bounded Cairo96 reference acceptance

- Status: Accepted contract; each candidate requires fresh qualification
- Date: 2026-10-15

## Decision

Keep native direct DocumentScene preview as specified in [ADR 0019](0019-native-preview-review.md).
Use the separately versioned [Cairo96 acceptance profile](../../../ports/pliego/tests/cairo96/profile.json)
as an independent reference gate. Cairo rasterizes the frozen exported PDF for
qualification; it is not a runtime preview dependency or replacement renderer.
The API 2 tuple and preview wire formats remain unchanged.

The accepted reference is the pinned Poppler 26.07.0 Cairo executable at 96 DPI,
white paper, with the exact command settings and executable digest checked by the
suite. Qualification binds the candidate source and binary, profile and checker,
frozen scene/PDF/resource closure, font faces and ordered native PNG pages.
A passing result applies to that exact binding. Structural replay admission alone
does not establish reference fidelity.

## Scope and oracle

The first acceptance inventory contains two Ahem pages, thirteen ledger pages,
one manufacturing page and one invoice page. Its scope is the exact retained static
TrueType glyf outlines and face instances, filled axis-aligned rectangle paths and
nonpainting links. Images, general SVG/path graphics, composite glyphs or variable fonts,
synthetic bold, other fonts/readers, higher rendering DPI, arbitrary HTML and PDF/UA
are outside this fidelity claim, even when the native renderer can structurally
replay an operation.

Retain the original local ink/path tolerances: mean absolute RGB error at most 8,
changed-pixel fraction at most 0.20, using channel difference 24 and the unchanged
local comparator. Independent authored content facts, geometry anchors and actual
retained glyph outlines constrain the comparison. Background pixels outside actual
font support must agree within one RGB byte with an analytic rectangle model.
Each paint receives its own clipped area coverage; retained opacity times coverage
is composed in order using sRGB source-over and rounded once at the end. Adjacent
antialiased primitives are not replaced by ideal union coverage. This corrects the
earlier joint-area diagnostic model without changing native geometry or thresholds.

Require every one of the 17 baselines and all 76 applicable damaged-page controls.
Controls must actually change pixels and then fail acceptance. Omission, one-pixel
displacement, wrong barcode/border paint, counter or broad-rectangle ghost ink and
page-order changes exercise separate failure modes. Explicitly inapplicable controls
stay visible. A harness error, unsupported outline or missing case is a failure,
not a reduced passing denominator.

## Preserved failures and limits

The original direct whole-page comparison remains failed: Splash failed 17 of 17
pages and Cairo failed 11 of 17 ledger whole-page checks. Preserve those reports,
rasters and thresholds. This separate reference profile does not turn them into
passes. The old per-paint diagnostic's 17/17 and 76/76 results also remain diagnostic
receipts; fresh acceptance must run under this approved contract.

Different readers produce materially different glyph coverage from the same PDF.
This contract therefore makes no universal reader claim. Identically magnifying
96-DPI images characterizes display scaling only; it does not qualify rendering at
another DPI. Native-scale visual inspection and representative font/zoom
characterization accompany automated results, with their limits recorded.

The installed consumer must separately prove one render, native preview, review
invalidation and storage/download of the same frozen PDF. Release packaging,
platform qualification, sustained concurrency and Linux resource accounting retain
their own gates. Acceptance of this contract neither publishes a release nor
resolves a blocked accounting experiment.
