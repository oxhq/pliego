# ADR 0021: Bounded native page resolution

- Status: Development contract; candidate-specific qualification required
- Date: 2026-10-15

## Decision

Add a separately negotiated single-page replay capability. The existing API 2 render
tuple and preview-v1 capability remain unchanged. Resolution replay consumes the
same frozen public DocumentScene v2, complete resource closure and original PDF
descriptors. It performs no HTML execution, layout, shaping, capture or PDF generation.

`--preview-resolution-contract-probe` advertises
`pliego.preview-resolution-contract` version 1. `preview-resolution-api2` accepts
one compact canonical JSON request through stdin, with exactly these fields:

```json
{"bundle_sha256":"sha256:...","page":1,"scale":2,"schema":"pliego.preview-resolution-request","version":1}
```

The page is one-based. Scale is an integer from 1 through 4, corresponding to 96,
192, 288 or 384 DPI. The owner-private cwd-preview-resolution-v1 job initially
contains only the hash-bound `input/` closure. Native validation uses the existing
handle-bound manifest, closed-tree, single-link and Windows reparse checks.

The success receipt is `pliego.preview-resolution-result` version 1. It binds
`engine`, original `source` bundle/scene/PDF descriptors, `renderer`, `page`, `scale`,
`dpi`, `width`, `height` and one `output` descriptor. The output path preserves the
original page number: `output/page-0001.png` for page 1. Serialize the complete
receipt before atomic output publication; errors do not overwrite existing output.

## Geometry and admission

Each target dimension is computed from canonical integer app units as
`ceil(app_units * scale / 60)`, rather than multiplying a rounded base bitmap.
Rasterize the retained vector paint and positioned font outlines at that scale.
Physical page clipping remains in canonical CSS coordinates before the output
transform. Preserve font instance normalization, synthetic bold, image transforms,
alpha, sRGB conversion, ICC validation and JPEG EXIF orientation from the original
native replay path. Scaling never changes canonical resource bytes or PDF bytes.

Resolution requests have independent limits:

| Limit | Value |
| --- | ---: |
| Request / manifest | 1 MiB each |
| Input closure | 128 MiB |
| Document page count | 100 |
| Selected output page | 16,000,000 pixels |
| Encoded PNG | 64 MiB |
| Raster allocation admission estimate | 512 MiB |

The allocation estimate reserves 24 bytes per output pixel plus 64 MiB fixed,
selected-page font copies, unique decoded image storage and the largest admitted
image codec transient. Check it before raster context creation, font copies and
full image decoding. Existing encoded-image, dimension and decoded-document limits
also apply. The PNG writer independently bounds actual output. The estimate is a
conservative admission policy, not an operating-system RSS ceiling or a guarantee
for arbitrary backend allocations. Measure resource usage separately.

A page admitted at 96 DPI can exceed a higher-scale limit. Reject that request
explicitly; do not shrink silently, enlarge the original bitmap or regenerate the
document. An admitted 4× request increases output dimensions and retained detail;
it does not promise a particular latency or all-reader pixel equality.

## SDK and viewer

`PreviewEngine::pageResolution($base, $page, $scale, $cache)` returns a separate
`PreviewResolutionResult`. Revalidate the entire base generation and preview on
every request and cache hit, then validate the new engine/source/geometry/output
receipt and PNG bytes. Resolution output cannot replace the full preview receipt
or change an existing `ReviewedDocument` acknowledgement.

The owner-private disk cache keys include bundle identity, base preview identity,
engine, renderer, page and scale. It has an explicit byte cap (256 MiB by default)
and one nonblocking exclusive work lock. A busy cache fails instead of queuing
unbounded native processes. Existing cache roots require the same owner-private
validation as newly created roots, including Windows DACL checks. After acquiring
the lock, recover only bounded, recognized abandoned staging trees; interruption
must not permanently poison later requests. Eviction is limited to owned cache entries; pruning a
resolution entry cannot prune the original generation or review evidence.

`PreviewViewer::html($base, $title, $resolutionEndpoint)` can request native pages
on demand from an application-owned same-origin route. It displays 50–400% zoom,
selects the next sufficient integer native scale, and keeps CSS page and link
geometry derived from canonical dimensions. Keep the PNG's rounded pixel extent
at its native pixel-to-CSS ratio and clip its padding to the physical page; stretching
the entire rounded bitmap to a fractional page would distort paint geometry.
Verify response generation, base
preview, page, scale, DPI, dimensions and PNG identity. Bound browser cache usage,
abort superseded requests and ignore late responses. Keep the current page and
report failure if higher-resolution replay fails. Without a resolution endpoint,
offer 50–100% display of the retained base bitmap.

`PreviewResolutionResponse::json()` implements the bounded response body; the
application selects the retained base preview and owns authentication, authorization,
HTTP error handling, private cache headers, persistence and retention. Request
hashes identify evidence; they do not authorize access. Document-authored scripts
never run in the viewer.

## Qualification

Require fresh native and installed-SDK evidence for capability parsing, invalid
page/scale, fractional page extents, physical clipping, pixel/allocation/output
limits, corrupt/stale evidence, bounded cache eviction and concurrency, and browser
out-of-order responses. A real viewer must receive larger native PNG dimensions,
not merely change CSS size. Preserve the original reviewed generation and deliver
the identical PDF after zoom, with no additional document render.

Compare frozen PDF rasters produced at the actual requested DPI with native pixels
at that same DPI. Use independently authored geometric/detail fixtures and reject
nearest/bilinear enlargement controls. Include retained variable-font axes,
clamping and nonlinear avar, PNG alpha/ICC, JPEG ICC and all EXIF orientations.
Record excluded or budget-rejected cases explicitly. Reader antialiasing differences
and the restricted variable-font oracle do not establish general font fidelity.

This capability does not enlarge [ADR 0020's Cairo96 acceptance profile](0020-cairo96-reference-profile.md).
Retain earlier reader failures and thresholds. Higher-resolution evidence is separate
from that profile, multiplatform qualification, public package publication and PDF/UA.
