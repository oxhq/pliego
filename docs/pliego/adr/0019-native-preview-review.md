# ADR 0019: Native preview and review of a retained generation

- Status: Implemented in development; bounded reference acceptance specified by ADR 0020
- Date: 2026-10-14

## Decision

An offline preview consumes the exact public DocumentScene v2 and complete resource
closure of an existing API 2 delivery. It does not invoke document JavaScript, layout,
capture or PDF generation. The same strict scene decoder supplies both native
`vello_cpu` raster and Krilla PDF adapters. Internal scene v1 is only an adapter
representation after public-v2 validation.

Keep the existing API 2 probe, tuple, result and delivery manifest unchanged. A separate
`--preview-contract-probe` advertises preview protocol version 1; `preview-api2` accepts
one bounded compact request on stdin. A fresh owner-private cwd-preview-v1 job contains
only `input/`, copied from the exact retained delivery closure. The request binds its
bundle SHA-256. Native handle-bound reads verify the manifest, every entry and exact
tree before rendering; successful output is atomically published to `output/`.

The preview receipt binds the native engine identity, original bundle/scene/PDF
descriptors, renderer, scale, DPI and ordered PNG page descriptors. Source and output
paths are relative. Failure produces no usable success receipt; existing output is
never overwritten. Callers expose output only after successful process and receipt
validation. Private staging evidence can remain after failed publication.

## Initial raster profile

The native raster uses one CSS pixel per output pixel, nominal 96 DPI, with page
extents rounded upward from exact app-unit integers. It preserves positioned glyphs,
font face/synthetic-bold identity, operation RGBA, paint order, paths and admitted
PNG/JPEG images. Unsupported image encodings fail rather than being approximated.
Retained variable-font design coordinates replay through the same pinned Skrifa
normalization used by PDF: omitted axes use defaults, values clamp to axis bounds,
and unknown tags have no effect. Exact canonical coordinates and instance identity
remain unchanged; replay performs no shaping, inferred axis selection or font fallback.
Nondefault variable outlines use that same normalized location for bounds and physical
page clipping, including synthetic-bold fill/stroke order. Focused tests target
TrueType `gvar` and nonlinear `avar` version 1 instances. A recorded development
candidate passed the restricted 13-case/52-glyph [rectangle oracle](../variable-font-replay.md);
this does not enlarge ADR 0020's static-font fidelity inventory.
Links are nonpainting metadata. PNG has no text selection or semantic accessibility.

PNG color conversion must preserve the original resource/profile bytes for PDF
export and canonical identity. Native preview converts admitted straight color
samples into sRGB before alpha premultiplication and declares that output color
space. Invalid profiles must fail explicitly rather than silently falling back to
unprofiled samples. Supported profile/sample bounds and independent color checks
are documented with the PNG fixture checks; this does not imply arbitrary ICC,
HDR or color-format support.

JPEG replay extends the existing public-v2 JPEG resource representation without
transcoding the canonical resource or regenerating PDF. Its bounded raster profile
admits 8-bit Huffman baseline/progressive grayscale and RGB/YCbCr input. Decode
produces opaque samples for the same image geometry, clipping and paint-order path.
Embedded profiles use bounded relative-colorimetric sRGB conversion; invalid or
incomplete profile metadata cannot silently become unprofiled color. CMYK/YCCK and
unsupported coding/color representations remain outside this profile. Existing
image budgets apply to decoded preview buffers, independently of PDF's
compressed-JPEG accounting. Separate JPEG fixture evidence is required; this
extension does not enlarge ADR 0020's image-excluded fidelity inventory.

Both image adapters derive JPEG EXIF orientation from the original resource.
Preview orients decoded pixels before mapping them into canonical bounds. PDF
retains the encoded JPEG and applies the equivalent orthogonal paint transform.
Neither adapter swaps canonical bounds: layout already derives intrinsic size
from oriented image dimensions, while explicit CSS sizes remain authored bounds.
This corrects the earlier PDF path, which painted raw JPEG samples into a box
laid out using oriented dimensions. Absent or malformed orientation follows the
same identity-orientation fallback as the controlled image decoder. Test all
eight orientations with asymmetric inputs, intrinsic and explicit CSS sizing,
unchanged resource hashes and independent PDF/preview anchors.

Before allocation, admission checks 100 pages, 4 million pixels per page, 100 million
total pixels, and a conservative reservation of 5 bytes/pixel plus 64 KiB/page under
64 MiB. This reservation is policy, not a codec-size guarantee; it makes the effective
total-pixel allowance lower than 13.42 million. Encoded pages independently have a
64 MiB aggregate limit. Bundle inputs are bounded to 128 MiB and the manifest/request
to 1 MiB. These are development limits, not universal process RAM or latency promises.

Native preview and independently rasterized frozen PDF must pass the declared
fixture geometry/content/pixel checks before callers can claim a matching preview.
No API 1 structural-preview result establishes that qualification. A PDF reader is
an independent export oracle, not a substitute for this native product view.

Retained Windows development binary and locally installed SDK archive receipts
demonstrate the bounded functional render/review/same-PDF delivery gate for their
recorded source/binary/package identities; each new candidate must repeat it.
Direct 96-DPI comparison remains
failed for the initial Ahem fixture and retained normal-font business corpus. A
fourfold PDF raster reduced by RGB BOX coverage is an explicitly asymmetric
diagnostic only: its agreement on Ahem does not replace ordinary-view failure or
qualify matching preview. Preserve all original comparisons and thresholds. A final
coverage gate would require a fixed symmetric profile, damaged-page sensitivity
controls and representative native-scale visual checks. Geometry/identity and
same-PDF delivery are established separately from raster fidelity.

## Raster precision and physical page clipping

The development raster selects the floating-point quality pipeline. This preserves
repeated low-alpha paint accumulation: an analytic 32-overlay fixture rounds to 225,
where the earlier byte pipeline produced 223.

Native glyph painting uses the pinned Cairo reference's nearest-quarter-device-pixel
origin phase. For each device coordinate, `q(z) = floor(4*z + 0.5)/4`; ties round toward
positive infinity. At raster scale `s`, the paint-only CSS origin is `q(s*x)/s`,
`q(s*y)/s`. This changes the native paint transform, not the retained glyph position,
advance, outline, font instance or text mapping. The canonical scene and exported
PDF remain unchanged, and PDF text remains selectable. This is a raster origin
policy, not font hinting or an additional layout/shaping step. Its fidelity claim
is bounded by ADR 0020's Cairo96 inventory; other rendering DPI require separate
qualification.

Paint crossing a fractional physical page edge is intersected geometrically before
rasterization. Multiplying two antialias coverage masks incorrectly reduced opacity at an
already aligned edge. Crossing paths use linear approximation with a maximum
1/1024 CSS-pixel interpolation error; stroke outlines and positioned font outlines
are clipped with the same rule. Images retain their original paint transform.

Crossing-path work has explicit admission limits: 4096 input elements, 32768 planned
linear vertices, coordinate magnitude at most one million CSS pixels, and bounded
stroke expansion. Complex crossing strokes can reject even when the original scene
is otherwise valid. These limits do not bound all font outline acquisition or
inside-page backend processing. Color, bitmap and SVG glyph representations reject
before outline bounds can establish admission. Ordinary static outline fonts retain
the original canonical glyph positions and fill/stroke order, with the paint-only
origin phase applied consistently to outline bounds, clipping and fill/stroke paint.

The original all-reader ordinary-view qualification remains failed. The same frozen ledger PDF produces
Splash and Cairo glyph-region rasters whose mean absolute RGB difference exceeds
16; a single native raster cannot be within the existing local limit of 8 of both.
Fractional filled-rectangle edges also differ between these readers. A supported
matching-preview claim therefore needs an explicit reader/profile decision, with
independent geometry and damaged-page controls. Existing whole-page and local
threshold failures remain evidence; no new profile is activated by these fixes.
[ADR 0020](0020-cairo96-reference-profile.md) separately approves a bounded Cairo96
reference contract requiring fresh candidate-specific acceptance.

## SDK and review boundary

`PreviewEngine` negotiates the separate capability and stages hash-bound snapshots;
the native worker owns staged file-handle and Windows reparse/multilink validation.
`PreviewResult` retains the source and PNG receipt identities. Approval creates a
review acknowledgement; it is not authorization or a remote storage transaction.
Revalidation rejects changed/pruned source or preview bytes and a different render
result. Applications own authentication, approval persistence and retention.

`PendingDocument::storeResult()` and `downloadResult()` deliver an existing result
without consulting mutable builder options or rendering again. PDF bytes are copied
to a spillable private snapshot and verified before storage/response creation; that
exact snapshot is delivered. Checking and then reopening a mutable path is forbidden.
Existing one-shot `download()` remains compatible, and does not imply reviewed export.

## Qualification

Require strict capability/framing/closure controls, unsupported and budget cases,
source/receipt/page tampering, no additional render, snapshot-backed download/storage,
cleanup on failure, and the real Blade → one render → native preview → review → exact
PDF delivery gate on a newly compiled exact-source binary. Add independent frozen-PDF
raster checks for the admitted fidelity corpus. Fake process tests establish SDK
behavior only. Public publication and coordinated packaging remain separately gated.
