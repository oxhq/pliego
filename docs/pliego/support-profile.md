# Pliego support profiles

This page separates the published v0.3.3 behavior from the unreleased 0.4.0
candidate below. Publication status comes from the exact tags and assets on
GitHub Releases, not from a branch.
Behavior outside this profile is not implied by Servo or by successful rendering of
a different document.

## Unreleased 0.4.0 candidate

The source candidate keeps profile-null API 2 as the default, with its existing
schema versions, offline resources and request-only page authority. API 1 remains
deprecated, not removed. A separately requested PDF/UA-2:2024 profile is available
only with host-configured official validation, as described below. No API 2 Chart.js
capability is advertised. The additions are bounded by these source and regression
contracts:

| Candidate addition | Exact boundary |
| --- | --- |
| URI links | Canonical HTTP, HTTPS and mailto destinations; axis-aligned, unclipped owner rectangles with original app-unit authority. Includes supported descendant boxes, wrapped lines and links on later pages, with duplicate owner suppression. Internal destinations, unsafe URI schemes, text decoration and cross-page owner rectangles remain excluded. |
| Collapsed tables | Entirely nonpainting borders; uniform solid visible borders on one page, including headerless tables; repeated-header paged tables; and full or partial horizontal rules with zero-width vertical edges. Headerless multipage visible borders, rowspans in this collapsed-grid path and arbitrary mixed styles/colors remain excluded. See [the exact table boundary](paged-table-compatibility.md). |
| Solid paint | Ordinary radius-free, untransformed/unclipped solid border-box colors and uniform-color sharp ordinary borders preserve original integer geometry. Resolved page-canvas colors cover the actual page areas. Table row/row-group/column/column-group solid colors retain each owning cell's exact rectangle and paint order; this does not admit image layers or arbitrary track layout. |
| Fixed page text | Page-root Flow text with explicit top or bottom placement, fresh per-page layout and decimal physical `counter(page)`/`counter(pages)`. Authors reserve footer space. No general CSS counter engine, positioned/replaced descendants or arbitrary fixed layout is implied; see [fixed-content exclusions](paged-fixed-content.md). |
| Nonpainting barcode markup | Exact zero-area ordinary backgrounds and actual zero-font-size text emit no ink while positive-size descendants remain. See [nonpainting-content capture](nonpainting-content.md); this alone is not barcode decoding evidence. |
| SDK compatibility | Maintained Laravel 12/13 dependency ranges and exact integer `au` page/margin tuples using the existing request schema. Published 0.3.3 remains Laravel 13-only and lacks the `au` input syntax. |
| Document crypto policy | RSA-OAEP decryption/unwrapping and RSA-PSS/RSASSA-PKCS1-v1_5 signing are disabled at the native operation boundary. Public RSA operations, key generation/import/export and unrelated crypto remain available where the Web Platform exposes them. See the security boundary below. |

These are candidate implementation boundaries, not a completed four-platform
release or a promise that every document using these features passes. The
[candidate notes](../releases/v0.4.0.md) list the outstanding corpus, comparison
and packaged-consumer gates. Everything below describes the published v0.3.3
baseline unless it explicitly names the candidate.

### Candidate explicit PDF/UA-2:2024 profile

The exact profile reference is `pliego.profile.pdfua2-2024` version 1, based on
PDF 2.0. The host must supply `--pdfua2-validator-config` with absolute Java/JAR
paths and pinned identities; only that configured command advertises the profile.
The caller selects it explicitly. The default profile-null tuple and null
conformance semantics remain unchanged, and API 1 rejects profile selection.

The admitted author-semantic model covers sections, headings/paragraphs, figures with authored
alternative text, explicitly decorative images, lists and typed table/header
associations, including bounded spans and repeated-header ownership. Retained DOM
ownership and pagination bind the semantic graph, public scene, PDF and evidence
resources. Unknown roles, ambiguous ownership and unsupported authoring fail rather
than being flattened or silently classified as artifacts. Semantic URI links require
canonical HTTP, HTTPS or mailto targets and explicitly owned annotations. Their
labels derive from retained text or linked-figure alternative text. Wrapped and
multipage links retain one logical owner; nested links, internal destinations and
unsupported label content fail closed. Text decoration remains outside the visual
profile.

Authored `strong` and `em` elements retain PDF `Strong` and `Em` semantics inside
supported text containers. Nested emphasis preserves the logical order of parent
text and child content, including wrapped or paged text and supported URI links.
CSS weight/style alone does not create these roles; `b` and `i` remain outside
this semantic profile. Emphasis at the document root or directly inside a section,
block content inside emphasis, and unsupported role/language overrides fail closed.

Neutral `Div` groups retain generic `div` content without inventing paragraph or
section meaning. They are transparent to hierarchy checks: raw text or inline
emphasis under a document/section still requires an authored content container
(such as a paragraph); a neutral wrapper cannot supply that missing meaning. A table explicitly authored with `role="presentation"` or
`role="none"` retains its content and order in neutral groups; its owned row and
cell wrappers do not become data-table roles. Nested data tables and lists retain
their own structure. Purpose is never inferred from borders, widths, blank cells
or class names. Focus, unsupported ARIA overrides and header-association attributes
on presentational cells fail closed. Data-table cells, including empty cells and
their spans, retain the data grid and authored header associations.

Compatibility attributes remain bounded: HTML/UTF-8 Content-Type metadata,
stylesheet `media` evaluated by Servo, and positive bounded numeric or percentage
cell `width` hints. These preserve the captured layout and do not assign semantic
roles. Other metadata pragmas, non-stylesheet media and unsupported width syntax
remain outside the profile.

Implicit column headers are admitted for one leading `thead` row of unit-width
`th` cells and a regular grid of `td` cells without rowspans or explicit `headers`
attributes. Column scope and the retained grid associate data cells across body
groups, including a footer cell spanning multiple columns. Validated `colgroup`
and `col` descriptors retain their layout purpose without adding logical content.
Ambiguous header rows and conflicting column descriptors fail closed. Explicit
header associations and bounded spans retain their existing supported boundary.

The candidate requires official veraPDF 1.30.3 `ua2` machine validation for each
profiled PDF before publishing success. Native fixtures and SDK evidence establish
bounded capture, tagging, identity and review/download of the same retained PDF.
They do not establish arbitrary HTML/CSS coverage, alternate-text quality or
human/assistive-technology acceptance. This remains an unreleased candidate;
passing those fixtures does not complete the unified release gates.

### Candidate WebCrypto security boundary

The candidate restricts private RSA operations because the bundled `rsa`
dependency is affected by [RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html).
The advisory has no patched version as of 2026-09-07. This is an exposure
restriction, not a dependency fix or a general security guarantee. Attempts to
sign with RSA or decrypt/unwrap with RSA-OAEP reject with `NotSupportedError`;
`SubtleCrypto.supports()` reflects the restriction. The common document startup
also disables `navigator.servo`, including privileged `about:` pages, so authored
content cannot change the host preferences through that internal API.

API 1 file documents are secure contexts and can exercise these guarded
operations. API 2's `pliego-input:///` documents currently are not secure contexts:
`crypto.subtle` and `crypto.randomUUID` are absent; `getRandomValues` remains
available. That absence is a separate exposure boundary, not evidence that an
RSA operation was rejected. No new secure-context scheme is introduced here.

The package test runs generated, imported and cloned synthetic keys through both
API 1 compatibility commands, and checks API 2's existing exposure separately.
A native realtime-session test checks `srcdoc` internal-API exposure; this is not
a supported nested-frame claim for the controlled product runtime. Ordinary
Servo keeps its default preferences. The exact d8df source passed these checks;
the [advisory evidence](../security/dependency-advisories.md#evidence-and-limits)
distinguishes production checks from the source-bound realtime child test.
Later candidate and release packages still require their own qualification.

## Intended documents

Pliego renders trusted, application-owned HTML such as Blade invoices, statements,
and operational reports. Each document runs in its own native process. It is not a
sandbox for hostile or tenant-authored markup and does not promise general browser
compatibility.

Published bundles target Linux x86_64, Windows x86_64, macOS x86_64, and macOS
arm64. The same engine API is checked after unpacking on each target; document-level
regression coverage is deepest on Linux x86_64.

## API 2 and the controlled-capture runtime

The preferred PHP and Laravel packages negotiate the exact profile-null API 2 tuple
and invoke `render-api2`. The command accepts one canonical request through stdin,
resolves only the fixed cwd-v1 input closure, runs one controlled transaction, and
publishes a hash-bound PDF, public `DocumentScene` v2, resource set, and bundle
manifest. Live network access and host-font discovery are rejected by this tuple.

The stable-syntax `render` route remains as a deprecated engine API 1 compatibility
boundary. `render-controlled` is its explicit alias with narrower syntax: the alias
rejects `--allow-partial-scene`, while `render` retains that diagnostic option.

The controlled transaction installs the Pliego readiness bootstrap: static pages become ready after
load and the font wait, while pages with asynchronous work use
`window.pliego.defer()`, `ready()`, and `fail()`. After a ready snapshot, the
transaction settles again and accepts the snapshot only with a fresh capture
candidate for the same target. It creates the document clock before navigation,
settles the sources it owns, and consumes one ScriptThread capture candidate together
with one Paint presentation ticket bound to the same generation.
It has no realtime or shell fallback: stale capture state, a lost or indeterminate
consume outcome, and open-ended or unsupported sources all fail without publishing
the requested PDF or any success-only artifact.

The API 1 compatibility routes check path identity, output occupancy, and transaction preconditions
before starting the document process. After a normal child exit, it prepares and holds
the external PDF before making the artifact tree visible. An API 1 failure result still
reports the requested `artifacts` and `document_pdf` strings after a render identity is
formed, but those strings are locators rather than an existence guarantee.
`OUTPUT_ARTIFACTS_OVERLAP`, `OUTPUT_ALREADY_EXISTS`, and
`PUBLICATION_TRANSACTION_FAILED` create no public artifact tree; an already-existing
output is left unchanged. Only validated staged failure evidence that can be promoted
atomically becomes a public failure tree, and ordinary preflight completion leaves no
`.pliego-runtime-*` container.

New artifact roots require direct, non-aliased paths with an already-resolvable
external output parent. Unresolved symbolic-link traversal and prospective Windows
DOS 8.3 alias paths are unsupported and rejected fail-closed before success.
DOS-short-shaped final output names beside a future artifact root are rejected
conservatively. An alias proven to enter the future scaffold returns
`OUTPUT_ARTIFACTS_OVERLAP`.

New artifact roots must leave enough pathname headroom on the destination filesystem
for the owner-only private staging tree and its longest bounded resource descendant.
The runtime proves that headroom with a private, identity-checked probe before it
starts the document process. A rejected probe returns `ARTIFACTS_CREATE_FAILED`,
publishes no artifact root or PDF, and may take precedence over an already-known
resource-setup failure. No portable character-count limit is part of the profile;
the destination filesystem's path rules decide.

The package gate unpacks the Linux x86_64 checked-release archive
and runs its binary in two fresh processes against one pinned offline font, script,
and visible retained-subset Canvas 2D fixture. That fixture directly authors one API 1
defer/ready transition. The gate requires byte-identical readiness evidence, pixels,
normalized semantic layout, scene, and PDF; exact readiness payload, timeout,
`requestAnimationFrame`, paint-observer, and document-time evidence; and PDF text
extraction. Separate cases verify an authored readiness failure, a deferred-readiness
timeout, interval-based open-ended-source rejection, and active-clip Canvas rejection;
each must retain matching typed failure/readiness evidence without a success artifact.
The proof manifest records SHA-256 hashes of the binary, success and failure fixtures,
materialized inputs, font, retained comparison artifacts, and retained failure evidence.
Other packaged targets currently have engine API, native
publication primitives, help, version, dependency-boundary, and archive smoke coverage,
not this document-level controlled-capture proof.

The controlled-capture boundary introduced in v0.2 and retained by v0.3 is
deliberately narrow:

- it captures one fully active painted pipeline; multi-pipeline and cross-event-loop
  frame trees are unsupported;
- the packaged fixture is offline and uses a pinned inline font; it does not establish
  a controlled network-resource or arbitrary-page contract;
- intervals, infinite animations, WebSocket, EventSource, BroadcastChannel,
  MessagePort, storage-event listeners, visible embedder controls, and retained media
  action handlers are open ended and prevent capture;
- Canvas 2D contexts are accepted only when their paint-thread observation, image key,
  retained transcript, and registry generation can be bound atomically to the consumed
  candidate; bitmap renderer, WebGL/WebGL2, WebGPU, OffscreenCanvas, unsealed unsupported
  commands, attempts to seal unsupported state with a partial readback, and retained draws made
  under an active clip without a later full-surface readback are rejected. A full-surface readback
  seals exact prior pixels but keeps the clip depth active. Any later retained draw fails closed
  while that clip remains active; popping it afterward does not repair the rejected draw without
  another full-surface readback. A zero-area Canvas does not establish a retained paint-image
  binding and therefore also fails closed. Media elements and streams,
  dedicated workers, worklets, IndexedDB, pending CookieStore requests, ServiceWorker backend
  work or messaging, WebXR, StorageManager, Bluetooth, WebRTC, Web Audio, and notifications are
  rejected rather than settled;
- invalid CSS timing, worker-owned timers, and unclassified non-DOM timer callbacks
  are rejected; a future Servo event source has no controlled support until it gains
  an explicit typed disposition and whatever owned lifecycle or producer-fence
  evidence its execution model requires;
- host- or cross-process-supplied performance timestamps, cross-event-loop navigation,
    and auxiliary WebViews fail closed; the controlled ledger does not interrupt one
  already-running JavaScript turn, so deployments still need an outer process
  deadline; and
- Unix launchers must preserve the default waitable `SIGCHLD` disposition: custom handlers,
  `SIG_IGN`, and `SA_NOCLDWAIT` are rejected before a document worker is spawned so the
  supervisor can reserve the worker process-group identity until teardown completes; and
- API 2 advertises only the profile-null tuple; this profile is not a semantic or
  accessible-PDF profile, a hostile-input sandbox, or a cross-platform
  byte-determinism claim.

The exact transaction and source inventory are documented in
[generation capture preconditions](generation-capture-precondition.md) and the
[controlled execution ledger](controlled-execution-ledger.md). Supporting an excluded
source requires a typed inventory entry plus owned lifecycle evidence and, for external
producers, producer-fence coverage; merely rendering one page that uses it does not
expand this profile.

Unless a section explicitly names API 1 compatibility behavior, the remaining
capability and operational boundaries on this page apply to the controlled runtime
used by API 2 and the retained API 1 commands.

## Resource modes

- **API 2 offline closure:** network and host-font discovery denied, assets supplied
  by the application, and exact bytes recorded in the input and evidence manifests.
  This is the preferred and only advertised API 2 resource mode.
- **Deprecated API 1 allowlisted mode:** the caller opts in to explicit HTTP(S)
  roots. Successful requests record URL, status, content type, byte count, and
  SHA-256. Repeatability depends on the provider returning the same bytes.

For deprecated API 1 only, host fonts, network access, redirects, and asset caching
are disabled by default and explicit URL-root flags can opt into network access.
Google Fonts then requires both `https://fonts.googleapis.com/` and
`https://fonts.gstatic.com/s/`; allowing the stylesheet origin does not implicitly
allow the font origin. API 2 has no network opt-in.

## Capabilities

| Capability | Status | Boundary |
| --- | --- | --- |
| Trusted Blade or HTML | Supported | Application-owned documents. SDK defaults cover locale, timezone, and page geometry; callers may override them and must explicitly declare external resources. |
| Authored page breaks and keep-together | Supported | Unsupported fragmentation reports a failure or diagnostic instead of silently dropping content. |
| Paged tables and repeated headers | Supported | Rows remain unique across pages; see [paged-table compatibility](paged-table-compatibility.md). |
| Rowspans contained in one page fragment | Supported | The complete touched-row run must fit together. |
| Cross-page rowspan continuation | Rejected | Pliego does not split or synthesize spanning cells across pages. |
| Solid CSS paint | Supported | Resolved sRGB text colors, solid root and element backgrounds, and uniform-color sharp axis-aligned ordinary borders retain paint order. Collapsed-table behavior has the narrower API 2 boundary below. |
| Complex CSS paint | Explicitly unsupported | CSS gradients and background-image layers, box and text shadows, text decorations, border radii and rounded clips, mixed-color or non-solid borders, border images, negative paint origins, transforms, clips and `clip-path`, opacity, filters, and blend modes are reported instead of approximated. |
| Table borders | Partial | Uniform-color sharp ordinary solid borders are verified. The v0.3.3 API 2 publication path fails closed when capture reports an unsupported `collapsed-table-borders` event; use separated borders for advertised API 2 documents. Non-uniform, mixed-color or non-solid styles, border images, rounded borders, transforms, clips, and unsupported writing modes remain outside the verified contract. |
| Local TTF, OTF, WOFF, and WOFF2 | Supported | Declared fonts are embedded or subset with Unicode mappings; missing fonts do not silently fall back to the host. |
| Fonts without embedding rights | Rejected | The application must supply an authorized face. |
| Materialized CSS, images, and fonts | Supported | API 2 callers place every authorized byte in the input manifest and identify it by content hash. |
| Allowlisted CSS, images, and fonts | Deprecated API 1 compatibility | Every permitted root is explicit and fetched bytes contribute to the resolved input identity. |
| Google Fonts stylesheet links | Deprecated API 1 compatibility | Both stylesheet and font roots must be allowlisted; API 2 callers must prefetch and materialize the stylesheet and font bytes. |
| Denied URLs | Supported failure | The render records `RESOURCE_DENIED` and publishes no final PDF. |
| Redirects | Rejected | Redirects produce a typed resource failure. |
| Variable-font axes | Bounded development replay | Native preview retains exact axis coordinates and instance identity, using the same pinned Skrifa normalization as PDF, with clamping and unknown-axis no-op behavior. Nondefault outlines drive clipping without reshaping or font fallback. A restricted TrueType `gvar`/`avar` version 1 [13-case/52-glyph rectangle check](variable-font-replay.md) passed for a recorded development binding; general variable-font guarantees are excluded. |
| JavaScript readiness | Supported within profile | Static documents are zero-config: Pliego infers readiness after page load and waits for `document.fonts.ready`. Pages that continue asynchronous work after load call `window.pliego.defer()` before that work, then `ready()` or `fail()`. |
| Selectable text | Supported | Embedded or subset fonts retain Unicode mappings inside the verified fixture boundary. |
| PDF link annotations | Not advertised in v0.3.3 API 2 | A link operation without exact fixed-point authority fails closed with `SCENE_ENCODING_FAILED`; no PDF is delivered. |
| Canvas | Partial | Retained Canvas 2D operations and bounded raster patches are covered. A synchronous full-canvas pixel readback can become the authoritative result; other Canvas APIs are not implied. |
| Chart.js 4.5.1 | Retained controlled-capture fixture; not advertised for v0.3.3 API 2 | The controlled-capture fixture uses fixed dimensions, disables animations and events, and performs a full-canvas readback. It has not passed the narrower v0.3.3 exact API 2 scene-encoding gate, so it is not a current API 2 product claim. |
| SVG and complex scripts | Partial | Only behavior covered by focused fixtures is included. |

Partial scene capture is a failure in the default CLI and SDK paths, and the
requested PDF is not published. `--allow-partial-scene` retains diagnostic output
for engine development; it is not a delivery mode.

## Readiness and final canvas state

`render-api2` and the retained API 1 commands install the Pliego readiness
bootstrap. A static HTML or Blade document does not call
the readiness API itself: once the page load event has fired, Pliego waits for the
document font set and proceeds automatically. This is the default path, including
documents with declared local or allowlisted fonts.

Use `window.pliego.defer()` only when work that affects the PDF continues after
load, such as fetching application data or drawing a chart. Call it before starting
that work, call `window.pliego.ready()` only after the final DOM or canvas change,
and call `window.pliego.fail(error)` when the work cannot produce the document.

For the retained API 1 controlled-capture Chart.js fixture—not an advertised
v0.3.3 API 2 product path—the page performs a synchronous readback of the entire
canvas after `chart.update('none')`. The retained RGBA pixels replace the preceding
Canvas command stream as the authoritative final canvas. The covered sequence ends
at that readback; later drawing is outside this API 1 Chart.js proof.

## Operational limits

| Boundary | Current behavior |
| --- | --- |
| Resource body or cache | 64 MiB maximum; oversize is a typed resource failure. |
| Resource connection | 10 seconds by default; configurable from 1 to 60,000 ms. |
| Whole render | The PHP bridge has a configurable wall-clock timeout, terminates the child on timeout, and publishes no partial PDF. |
| Document length | Regression coverage includes a 100-page statement; this is not an arbitrary-length guarantee. |
| API 2 input size | Request JSON is limited to 1 MiB, its input manifest to 16 MiB, and aggregate HTML plus supplied asset bytes to 64 MiB, with entry/depth bounds. These are not decoded-memory or layout-complexity limits. |
| Whole-process memory and execution | No engine-wide memory or CPU cap is defined, and one running JavaScript turn is not preempted by the controlled ledger. Deployments must impose process/resource limits and an outer deadline. API 1 input limits are not the API 2 input contract. |
| Retained jobs | Successful jobs default to one day and failed jobs to seven days; `pliego:prune` applies configurable retention. |

Invalid requests, denied resources, timeouts, and engine failures are typed. A failed
render must not publish a final PDF or silently substitute a declared resource.
Callers must check that a reported artifact path is a directory before reading
diagnostics; the path field alone is not retained-evidence proof.

## Verification boundary

The [product execution guide](execution-guide.md) connects the bounded
render/review/delivery workflow to implementation checks and retained evidence.
The approved [Cairo96 reference contract](adr/0020-cairo96-reference-profile.md)
defines a separate bounded fidelity acceptance gate for exact retained fonts,
rectangle paints and frozen document identities. A native replay receipt alone
does not establish that qualification. PNG images and broader runtime operations
are outside this first fidelity scope. Release gates remain separate.

The release matrix builds, packages, and checks the unpacked engine API on every
published target. Focused fixtures cover document pagination, text extraction,
fonts, tables, resource policy, PDF structure, and repeatability. Composer checks
exercise the PHP and Laravel package contracts. These are release and regression
checks for the profile above, not a promise that arbitrary web pages will render.

Outside the current profile: persistent daemon or hosted rendering, credentialed or
unrestricted network access, redirect chains, untrusted HTML, browser-wide parity,
OS-native/system installers, unattended automatic updates, and general variable-font
guarantees.
