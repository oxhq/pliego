# Product execution and qualification guide

This guide connects the supported product workflow to implementation and acceptance
checks. It is an operational checklist, not a release receipt or a replacement for
the architecture decisions. A passing test definition does not establish that any
particular package or runtime passed it.

Read the [support profile](support-profile.md),
[roadmap](../../ROADMAP.md), [API 2 contract decision](adr/0018-api-2-contract-and-public-artifacts.md),
and [native preview/review decision](adr/0019-native-preview-review.md) first.
[ADR 0014](adr/0014-document-scene-v1-and-canonical-ordering.md) defines internal
scene capture/order; [ADR 0015](adr/0015-document-scene-cpu-preview-adapter.md)
defines structural CPU preview; [ADR 0016](adr/0016-document-scene-pdf-backend.md)
defines PDF export. ADR 0019 governs the public-v2 replay boundary and its current
limits. Changes to that boundary belong in an ADR and contract tests, not solely here.

## Product boundary

The initial users are PHP/Laravel teams generating trusted, application-owned
invoices, statements and operational reports, and application users reviewing those
documents before delivery. The workflow is:

1. Freeze template/data, page options, locale/timezone and supplied offline assets.
2. Negotiate the native contract and render one generation.
3. Retain its exact canonical scene, resource closure, PDF and engine identity.
4. Replay that scene through the native preview capability; show verified pages.
5. Acknowledge review against that generation and preview receipt.
6. Download or store the retained PDF, then verify durable readback where required.

Viewing, reviewing and delivering the result must not execute layout, shaping,
JavaScript, capture or PDF generation again. Changing inputs creates a new
generation requiring its own review. A review of the old generation may remain valid
for its retained original; it cannot authorize the new result.

This scope excludes arbitrary web pages, hostile tenant markup, an editable designer
and a general PDF reader. Must-haves are explicit supported-input admission, correct
document facts, exact resource closure, native replay, review invalidation, frozen
delivery, bounded operation and demonstrated consumer installation. Matching-preview
fidelity is a separate required capability, governed by the approved bounded
[Cairo96 reference contract](adr/0020-cairo96-reference-profile.md). Each candidate
must pass its exact-source acceptance gates before claiming that scope.

Native higher-resolution replay has a separate development contract in
[ADR 0021](adr/0021-native-preview-resolution.md); qualify its actual pixels and
consumer behavior separately from Cairo96. Optional later work includes selectable
preview overlays, broader image and variable-font qualification, richer graphics state, semantic editing, live
network, hostile-input isolation, pooling and GPU preview. PDF/UA needs a separate
semantic profile and validator/reader evidence; profile-null has no semantic layer.
These extensions must not silently enlarge the initial product denominator.

## Implementation authority and fidelity boundary

The exact public DocumentScene v2 bytes and content-addressed resources are the shared
authority. Strict v2 decoding may construct a private internal-v1 adapter value;
the original floating capture must not independently drive preview while quantized
v2 drives export. Krilla exports PDF and `vello_cpu` produces native PNG from this
validated authority. Neither adapter reshapes text or performs another layout.

The existing API 2 render tuple and closed delivery manifest remain unchanged.
Preview uses the separately negotiated `--preview-contract-probe` / `preview-api2`
capability, owner-private staging and a separately bound receipt. Single-page native
resolution replay additionally negotiates `--preview-resolution-contract-probe` /
`preview-resolution-api2`, preserving the original full preview and review. Do not append
preview files or fields to the old tuple as an implicit compatibility change.
A PDF reader may independently validate the frozen export; substituting a PDF-only
view changes the product architecture and needs an explicit decision.

| Concern | Rule and evidence needed |
| --- | --- |
| Fonts and text | Preserve font bytes, face/variation/synthetic-bold identity, glyph IDs, positions and source cluster ranges. Test ligatures, combining marks, bidi and fallback ownership. No host fallback or output reshaping. Native replay preserves retained axes through the PDF adapter's pinned Skrifa normalization, including clamping and unknown-axis no-op behavior; nondefault outlines use the same location for clipping. Unsupported glyph representations reject. A restricted 13-case/52-glyph [independent rectangle check](variable-font-replay.md) passed for a recorded development binding; this does not establish general font qualification. |
| Geometry | Canonical integers use 60 app units/CSS pixel; preview is nominal 96 DPI with a ceil-sized raster surface and exact physical page clipping, PDF uses 72/96 point conversion. Test fractional edges and actual outline/paint geometry independently of a reader's pixel snapping. |
| Paint | Preserve RGBA, paint order, solid paths and supported alpha. Clipping, transforms, blend modes and unsupported graphics state must be represented and tested or rejected, never approximated silently. |
| Images | Exact resource bytes/bounds and bounded decode. Preview converts admitted PNG/JPEG color samples to declared sRGB and rejects invalid profiles without fallback. JPEG EXIF orientation is applied by both adapters inside unchanged canonical bounds, preserving encoded resource bytes. PDF-only format support does not establish preview support. Separate [PNG96 fixture checks](png96-image-checks.md) and [JPEG orientation/color checks](jpeg-image-checks.md) constrain tested cases without enlarging ADR 0020. |
| Selection/accessibility | PDF text extraction uses retained clusters; PNG has no selectable text or semantic accessibility. Any overlay must derive from the same scene. No PDF/UA claim from visual or extraction success. |
| Links | Supported canonical destinations and ownership rectangles remain PDF annotations/nonpainting metadata. Test wrapped and later-page links; overlays cannot alter raster authority. |

Development qualification separates three results:

- **Demonstrated within a bounded local setup:** native replay, canonical closure,
  generation/review invalidation and exact original-PDF download/storage.
- **Failed ordinary-view checks:** the original 17-page direct comparisons remain
  failures. Splash failed all 17 pages; Cairo passed six, with 11 ledger whole-page
  failures. Preserve the original limits, rasters and reports.
- **Diagnostic evidence:** a separately versioned per-paint-AA Cairo/geometry
  diagnostic passed 17 baselines and 76 eligible damaged-page controls, with two
  explicitly inapplicable Ahem controls. Its report sets
  `qualification_eligible=false`; preserve that status. Fresh acceptance under
  ADR 0020 is separate evidence, not a relabeling of the diagnostic.

Different readers can disagree beyond the existing local tolerance on the same
frozen PDF. Do not shift canonical geometry to satisfy one reader, widen thresholds
after seeing failures, or pool an asymmetric supersampling diagnostic into ordinary
view acceptance. A matching claim requires an explicit approved reader/profile,
predeclared tolerances, independent physical geometry checks, negative-control
sensitivity and representative native-scale visual inspection. ADR 0020 approves
the bounded Cairo96 reference; run `ports/pliego/tests/cairo96/` against the exact
candidate and fixture pack. Without a passing bound result, describe the preview
as structural, with generation identity and same-PDF delivery established separately.

## Review and delivery seam

Use the [PHP SDK](../../sdk/php/README.md) and
[Laravel SDK](../../sdk/laravel/README.md) interfaces. `PreviewEngine::preview()`
stages the frozen closure; `PreviewResult::pageBytes()` verifies served PNG bytes;
`approve()` creates a `ReviewedDocument` acknowledgement. Receipt reread, typed
identity equality and source/page hashes must reject forged, changed or pruned
artifacts. A readonly object does not freeze its files.

Laravel's factory and pending document expose `previewResult($result)` for an
explicit retained generation. Preview runtime/work-directory resolution is lazy
and independent of mutable builder options. `PreviewViewer::html()` supplies a
self-contained verified-page viewer with navigation, zoom and canonical links.
Without a resolution endpoint, 50-100% zoom scales the retained 96-DPI bitmap.
A configured native resolution endpoint enables 50-400% display zoom with
hash-bound higher-resolution page replay, subject to native admission limits.
It executes no authored document markup or scripts and performs no approval.
Applications own authenticated routes, explicit review actions and persisted records.

The Laravel factory, facade and pending document expose `storeResult()`,
`storeVerifiedResult()` and `downloadResult()` for a selected retained result,
without consulting mutable builder options or rendering another view. They verify a spillable PDF snapshot
before delivery and send that exact snapshot. A check followed by path reopening
is not sufficient. Existing `download()` retains its one-shot behavior; it does not
implicitly deliver a previously reviewed result. Authentication, persisted review
records, expiry and access control remain application responsibilities.

`PreviewRetention::prune()` and Laravel `pliego:prune --previews-only` provide
explicit expiry for SDK-enrolled preview jobs under the configured preview root.
Shared lifecycle locks protect active generation/read snapshots; a concurrent
prune reports busy and leaves them intact. Reading requires no new writes and does
not refresh expiry. Legacy unenrolled previews and unbound native staging trees
remain application-maintained. Preview-only expiry cannot delete the separate
retained generation or PDF; missing preview evidence still invalidates review.
New generation envelopes bind native staging siblings to the same enrollment;
successful output is atomically published at its usual public preview path, and
abandoned envelopes follow the failure expiry policy.

Storage failure retains native evidence but must not create an application success
record. Verify durable readback, use unique names and define adapter-specific
retry/commit/cleanup policy. Local stream success does not establish remote atomicity
or exactly-once delivery. Missing/pruned evidence must fail rather than rerender.

Use `storeVerifiedResult()` when application success requires a readback check. It
writes the verified retained PDF snapshot, then reads through that same resolved
adapter and checks exact byte length and SHA-256. Only successful readback returns
`StoredDocument::readbackVerified === true`. Existing `storeResult()` retains its
write-acknowledgment behavior for adapters that cannot provide immediate readback.
Verification describes the bytes observed through the adapter at that time; it
does not establish fsync, remote-origin persistence, atomic replacement or future
immutability. A failed check may leave a written destination. The SDK preserves
the render result and does not delete, retry or render automatically; applications
still own unique naming, I/O deadlines and recovery policy.

## Qualification gates and executable entry points

Use eight capability gates for the bounded MVP: controlled render, canonical closure,
offline native replay, review identity/invalidation, frozen download, frozen storage,
installed-consumer operation and matching ordinary-view fidelity. The first seven
have bounded development evidence; fidelity requires fresh ADR 0020 acceptance. This is a capability
denominator, not a completion percentage or release-readiness score. Public package
operation, cross-platform qualification, sustained concurrency/recovery, arbitrary
HTML and PDF/UA are separate denominators.

| Gate | Entry point and required evidence |
| --- | --- |
| Existing contract | Frozen API 2 accepted/rejected goldens and byte-closure checks. A preview change must preserve the original tuple, framing and artifact grammar. |
| Native adapter/admission | Focused tests in `ports/pliego/src/api2/artifacts.rs`, `preview.rs` and the raster library. Include unsupported paint/fonts/images, physical clipping, checked preallocation limits and explicit rejection. |
| SDK integrity | `sdk/php/tests/preview_identity_test.php --transport`, Laravel `storage_test.php`, `storage_verified_test.php` and `download_result_test.php`. Readback controls include adapters reporting successful writes but returning altered bytes. Record fake-process/adapter scope; these do not establish native parity, native deadlines or remote persistence. |
| Real workflow | `sdk/laravel/tests/production_review_test.php` on a newly built exact-source native executable, an installed consumer and a fresh evidence directory. Require one original render through replay/review/store/download, exact PDF body/readback hashes, invalidation and tamper rejection. |
| Retained verified storage | `sdk/laravel/tests/production_verified_storage_test.php` uses a retained production generation, real native replay/review and the installed verified-storage API with a local disk. Require unchanged source closure and PDF, exact readback/download, and no new HTML render. This tests reuse and local adapter observation, not a new render or remote durability. |
| Real replay corruption | Fresh protected job per baseline/control: same-size PDF/scene/font changes, missing resources, manifest/request hash mismatches, unlisted files, preexisting output and noncanonical/oversized requests. Require bounded nonzero rejection, no success frame/new output and unchanged original inputs. Never corrupt or reuse successful evidence roots. |
| Export fidelity | `ports/pliego/tests/cairo96/accept.py` implements ADR 0020 using the unchanged local comparator in `check_preview_product.py`. Pin reader/settings/comparator, document facts, physical geometry, actual font support and damaged-page controls. Retain the original failed whole-page checks separately. Passing replay or similar-looking pages are insufficient. |
| Operation/recovery | Follow [native consumer checks](native-consumer-checks.md), including real deadlines/cancellation, storage/queue recovery and selected concurrency. The optional eight-job queue mode targets same-worker caller-deadline recovery with a one-second SDK limit and 999 ms engine budget; the default six-job mode remains separate. Require the exact caller transport error: a native timeout winning first is separate bounded-failure evidence, not a passing caller-specific gate. Preserve factory `RenderOptions` defaults when applying the four fluent document overrides. Native input rejection is not process containment or deadline proof; Windows observation needs its own retained boundary. |
| Release | Follow [v0.4.0 qualification](../releases/v0.4.0.md), coordinated packaging and target-specific consumer gates. Local ZIP qualification does not prove public registry discovery, managed installation, upgrade or rollback. |

For the real review gate, set `PLIEGO_TEST_AUTOLOAD` to the consumer's generated
`vendor/autoload.php`, unset `PLIEGO_TEST_SOURCE_ROOT`, and invoke the **installed
package's** test:

```sh
PLIEGO_TEST_AUTOLOAD=/consumer/vendor/autoload.php \
  php /consumer/vendor/oxhq/pliego-laravel/tests/production_review_test.php \
  /runtime/pliego /evidence/fresh-review /fixtures/Ahem.ttf
```

Wrap native checks in an independent host/process-tree watchdog. Windows must use
its actual protected-directory/file-handle and reparse/multilink behavior; Linux
cgroup receipts do not qualify Windows containment. A source-mapped development
run remains useful but must never be labeled installed-package proof.

## Reproducibility and evidence retention

The shared fragment-ID encoder reserves both low node-ID bits and rejects a
misaligned input even when debug assertions are disabled. Existing body/before/after
tag values remain unchanged. This guard does not add marker identity, nested-pseudo
identity, semantic capture or an allocation-lifetime guarantee.

Run the layout API's `fragment_identity` unit tests for crate integration and the
[optimized regression helper](../../components/shared/layout/tests/check_fragment_identity_release.py)
for the exact arithmetic and source tests with `debug-assertions=no`:

```sh
python components/shared/layout/tests/check_fragment_identity_release.py \
  --output /evidence/fresh-fragment-release
```

The helper records extracted-source, compiler and executable hashes. It requires
an existing Rust compiler and proves isolated optimized behavior, not a full Servo
release build. Keep the invalid-input reproduction separate from ordinary document
capture: aligned node IDs must preserve their original encoded values.

Each run must record source HEAD and dirty delta, binary SHA-256/build target, exact
SDK archive hashes/file inventory, Composer lock/installed metadata, reflection
class paths, test/comparator hashes, runtime tuple, fixtures/resources/fonts,
locale/timezone, reader versions/settings and host/toolchain identities. Installed
SDK files must exactly match the approved source snapshot; reject stale archives
or newly added unarchived files. Reused framework dependency bytes must be identified
and kept separate from fresh public dependency installation.

Retain commands, stdout/stderr, exit status, watchdog outcome, canonical frames,
output descriptors, source snapshots, comparison rasters, positive/negative-control
results and explicit scope limits in a fresh externally stored evidence directory.
Seal report hashes with their source/binary references. Preserve failures and partial
denominators; a harness failure must be identified separately from a native defect.
Evidence may contain application data, so follow application retention/access policy.
Do not put local absolute paths or receipt journals into public product claims.

Representative fidelity includes multipage invoices/statements, ordinary fonts,
small text, barcode readability, fractional backgrounds/borders, images/alpha,
links, repeated/table fragments and multilingual clusters. Missing ink, translations,
wrong color/alpha, omitted bars and altered resources must fail the declared oracle.
Capture-local fragment identities need lifetime/ownership and repeated-allocation
checks; excluding an ID from canonical hashing alone does not prove join correctness.

## Resource and maintenance costs

Use ADR 0019's separate preview budgets and
[API 2 qualification budgets](api2-qualification-budgets.md). Input/encoded-output
limits do not promise total process memory, bounded layout complexity or latency.
Validate allocations before publication; partial pages cannot become a successful
receipt. Set temporary-disk/retention policy, outer deadlines and measured concurrency
admission. Record preview cost separately from initial HTML rendering and PDF export.

An earlier document timing campaign recorded eight of nine qualified document repeats;
two native repeats and one invoice repeat stopped at the accounting gate. Their
partial populations must not be pooled into successful timing or rerun silently.
Cold-process hosted measurements are not warm application throughput or cross-platform
rankings. Faster ledger/manufacturing wall time coexists with higher CPU/RAM, and the
invoice path showed a latency regression. Investigate accounting without weakening
its failure gate or merging unfinished diagnostics into product behavior.

Optimize after correctness: measure font/path raster coverage, barcode readability,
startup/canonical conversion, process memory and retained/temp-disk costs. Small
paired debug-process replay samples are exploratory cost observations, not formal
benchmarks or support promises.

Follow [fork governance](adr/0013-hard-fork-governance.md) and ownership boundaries.
Budget for graphics/JS build dependencies, platform packaging, font/image/security
updates, upstream conflict resolution and full requalification. Shared layout/script
changes require continuous-layout regression as well as paged checks. Record sync
time, conflicts, changed ownership zones, upstream/security range and CI/storage cost
before promising a maintenance SLA. Publication, promotion and version changes
remain separate explicit release actions.
