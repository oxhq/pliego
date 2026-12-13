# oxhq/pliego-php

PHP 8.3+ 64-bit client for controlled, one-document-per-process Pliego rendering.
The current stable package is 0.3.3; new integrations should use `DocumentEngine` and API 2.

This source tree prepares the unreleased 0.4.0-rc.1 package. The command below installs
the current public package, not the candidate. The candidate retains the same
profile-null API 2 tuple and adds the bounded rendering changes described in the
[0.4.0 candidate notes](https://github.com/oxhq/pliego/blob/main/docs/releases/v0.4.0.md).

```sh
composer require oxhq/pliego-php:^0.3.3
```

## Explicit PDF/UA-2 candidate profile

The development candidate can request the exact PDF/UA-2:2024 profile explicitly.
Configure the trusted validator with absolute Java/JAR paths and their SHA-256 pins;
the runtime advertises this profile only with that configuration. The ordinary
profile-null path remains the default. Use the same configured command for render
and retained preview:

```php
$command = [$binary, '--pdfua2-validator-config', '/absolute/private/ua2-validator.json'];
$engine = new Pliego\Php\DocumentEngine($command, $renderWorkDirectory);
$result = $engine->render(
    '<!doctype html><html lang="en"><head><title>Example</title></head>'
        .'<body><h1>Example</h1><p>One paragraph.</p></body></html>',
    new Pliego\Php\RenderOptions(profile: Pliego\Php\RenderOptions::PDFUA2_2024),
);
$originalHash = hash('sha256', $result->bytes());
$preview = (new Pliego\Php\PreviewEngine($command, $previewWorkDirectory))->preview($result);
// Present the preview for review before acknowledging this retained generation.
$reviewed = $preview->approve();
$frozenPdf = $reviewed->result()->bytes(); // reads the existing PDF; no render
if (!hash_equals($originalHash, hash('sha256', $frozenPdf))) {
    throw new RuntimeException('Reviewed PDF identity changed');
}
```

The admitted vocabulary is bounded: neutral Div groups, sections, headings/paragraphs, authored inline
Strong/Emphasis, URI links, figures with authored
alternative text, explicitly decorative images, lists and typed table/header
associations. Unsupported authoring fails rather than being silently reclassified.
The SDK verifies deterministic evidence and resource identities; official veraPDF
1.30.3 checks machine-verifiable UA2 requirements on each admitted PDF. Human review
and assistive-technology acceptance remain unverified; this capability does not
establish arbitrary-document support or completion of the public release gates.

The unreleased candidate also accepts
`new RenderOptions(entrypoint: 'long-statement/document.html')` with either
profile selection. The default is `document.html`. Stage the stylesheet as
`long-statement/styles.css` and shared files under `assets/` to preserve relative
URLs such as `../assets/DejaVuSans.ttf`. The entrypoint must be a portable relative
input path; traversal, absolute paths and asset collisions are rejected. API 1
rejects a nondefault entrypoint.

## API 2 rendering

`DocumentEngine` probes the executable, selects the exact public API 2 tuple, stages a canonical
input closure, and validates the returned PDF, DocumentScene, bundle manifest, diagnostics, and
their real bytes before returning.

```php
use Pliego\Php\DocumentEngine;
use Pliego\Php\InputAsset;
use Pliego\Php\RenderOptions;

$engine = new DocumentEngine(
    command: ['/opt/pliego/bin/pliego'],
    workDirectory: '/var/lib/my-app/pliego',
);

$result = $engine->render(
    html: '<!doctype html><link rel="stylesheet" href="assets/invoice.css"><h1>Invoice</h1>',
    options: new RenderOptions(locale: 'en-US', timezone: 'UTC'),
    assets: [
        new InputAsset(
            path: 'assets/invoice.css',
            sourcePath: '/srv/my-app/resources/invoice.css',
            mediaType: 'text/css;charset=utf-8',
        ),
    ],
);

file_put_contents('/srv/my-app/storage/invoice.pdf', $result->bytes());
```

For a verified stream of an existing API 2 result, call
`$result->verifiedPdfStream()`. It snapshots the retained PDF, checks that snapshot
against the result's hash and byte length, and rewinds it for delivery. Close the
returned stream when finished. Large snapshots spill to temporary disk; missing,
changed or descriptor-free results fail. `bytes()` retains its existing direct
file-read behavior and does not revalidate a retained file after rendering.

### Development native preview and review

The development interface requires an exact-source binary advertising the separate
`--preview-contract-probe` capability. Published v0.3.3 does not provide it. Native
compilation, installed-package qualification and the declared fidelity acceptance
gates must pass for the exact candidate before making a supported matching claim.
Functional same-PDF checks establish artifact identity separately from visual fidelity.

The approved [Cairo96 reference profile](../../docs/pliego/adr/0020-cairo96-reference-profile.md)
defines the bounded matching target; its executable acceptance checks live in
[`ports/pliego/tests/cairo96`](../../ports/pliego/tests/cairo96). Approval of the
profile is not a passing qualification receipt. Acceptance is limited to 96 DPI,
the measured static TrueType `glyf` font instances and axis-aligned rectangle paint
admitted by that profile. PNG images are excluded from this acceptance scope.
Unsupported fonts, paint or resources must fail acceptance even when native
structural replay can render them. There is no all-reader, arbitrary-zoom, general-font
or PDF/UA claim. Earlier direct-reader failures remain evidence; they must not be
relabelled as passes under the separate profile.

Preview remains a native scene raster, with no runtime Cairo dependency. Cairo is
the independent frozen-PDF reference used by qualification. The existing API 2
tuple and separately negotiated preview protocol remain unchanged. Broader admitted
runtime replay is structural unless the document also passes the bounded profile's
acceptance gates.

```php
$preview = (new Pliego\Php\PreviewEngine([$binary], $existingPreviewWorkDirectory))
    ->preview($result);
$png = $preview->pageBytes(1); // verified native PNG bytes; one-based page number
// Show the native pages, then acknowledge the selected generation.
$reviewed = $preview->approve();
$sameResult = $reviewed->result();
```

`PreviewViewer::html($preview, 'Invoice preview')` creates a self-contained page
viewer from verified native PNG snapshots, with page navigation, 50–100% display
zoom and canonical link rectangles. It never executes the document's authored HTML or JavaScript and
does not approve a generation. Serve it as HTML behind application access control;
the application owns review actions, persistence, expiry and retention. The embedded
nonce-based Content Security Policy permits only its controls, styles and data images.
An application HTTP CSP can impose additional restrictions.

The optional fourth `downloadEndpoint` argument adds a plain "Download original
PDF" link that also works without JavaScript:

```php
$html = Pliego\Php\PreviewViewer::html(
    $preview,
    'Invoice preview',
    downloadEndpoint: '/document-generations/42/original.pdf',
);
```

Use a root-relative path without a query or fragment for an immutable retained
generation. Supply it only when the application's approval policy permits
download. The route must independently authenticate and authorize the request,
revalidate the selected review, and deliver a verified snapshot of that same PDF.
The link does not validate the HTTP response or approve a generation. Viewing and
download GET requests must not record approval. Do not route it to a fresh render
or a mutable "latest document" record; hashes alone do not grant access. Laravel's
`Document::downloadResult($reviewed->result(), 'invoice.pdf')` supplies the existing
snapshot-backed response. Serve both routes with private, no-store cache headers.

The viewer accepts up to 100 pages and 64 MiB of encoded PNGs, matching native page
admission. Base64 adds about one third to the image body size; source verification,
HTML construction and browser decoding need additional memory. It supplies raster
pages with clickable links, not selectable document text or a semantic accessibility
profile. Changed or pruned evidence fails before a viewer is returned.

For native detail at higher zoom, use a binary advertising the separate
`--preview-resolution-contract-probe` capability and an authenticated same-origin
resolution route:

```php
$previewEngine = new Pliego\Php\PreviewEngine([$binary], $existingPreviewWorkDirectory);
$page = $previewEngine->pageResolution($preview, page: 1, scale: 2);
$pngAt192Dpi = $page->pageBytes();

$html = Pliego\Php\PreviewViewer::html(
    $preview, 'Invoice preview', '/documents/retained-id/preview-resolution',
);
// Inside that route, load this user's retained $preview and return JSON:
$json = Pliego\Php\PreviewResolutionResponse::json($previewEngine, $preview, $_GET);
```

Serve the route with `Content-Type: application/json` and private, no-store cache
headers; apply application authorization and normal HTTP error handling. It accepts
only the viewer's bundle/base-preview identities, page and scale. Those identities
do not grant access. The viewer requests native scale 1, 2, 3 or 4 on demand for
50–400% display zoom. Source scene/resources and the original PDF remain frozen;
the resolution result does not replace the full preview or its review acknowledgement.

The default owner-private disk cache retains at most 256 MiB and admits one native
resolution operation at a time per cache. Pass an explicit
`PreviewResolutionCache($privateDirectory, $maxBytes)` to `pageResolution()` or
`PreviewResolutionResponse::json()` to control ownership and retention. Busy caches
fail immediately. Each selected page is limited to 16 million output pixels and
64 MiB encoded PNG, with a separate 512 MiB raster allocation admission estimate;
this estimate is not a process-memory ceiling. Large pages can reject at higher
scales. Base64 responses, source verification and browser decoding use additional
memory. The viewer bounds its own cache and discards superseded responses.

Expire base previews explicitly with
`(new Pliego\Php\PreviewRetention)->prune($existingPreviewWorkDirectory, 86400, 604800)`;
the optional fourth argument enables a dry run. These seconds apply to completed
and incomplete/failed previews respectively. Cleanup takes an exclusive,
nonblocking lifecycle lock; active generation and reading hold shared locks, and
a busy root reports `busy: true` without deleting anything. Read operations open
existing metadata read-only and do not extend expiry. Retry cleanup on a schedule.

Only new SDK-enrolled preview directories and their separate lifecycle records
are eligible. Each generation uses a private envelope so its native staging
siblings remain bound to that enrollment. Completed output is moved atomically
to the usual `preview-<id>` path; incomplete envelopes expire under the failure
policy. Legacy previews remain readable without enrollment, including from
read-only storage, and are skipped by this pruner. Unexpected or linked trees and
unbound native staging directories are preserved. The pruner never follows source
document paths or deletes the separate retained generation/PDF. Expired preview
evidence fails closed; applications choose expiry policy and maintain older trees.

See [ADR 0021](../../docs/pliego/adr/0021-native-preview-resolution.md) for exact
geometry, budgets and separate same-DPI qualification requirements. This capability
does not extend the Cairo96 acceptance profile or imply arbitrary-zoom reader parity.

Replay reads the frozen scene/resources and verifies the original PDF; it does
not render HTML again. Review rechecks the receipt, engine/source identities,
page inventory and bytes. Changed or pruned artifacts invalidate it. Approval is
an identity acknowledgement; the application owns access control and persistence.
Native preview replays retained variable-font coordinates using PDF's pinned Skrifa
normalization, with clamping and unknown-axis no-op behavior. It preserves instance
identity and glyph positions without reshaping or font fallback; nondefault outlines
use the same location for clipping. A restricted TrueType `gvar`/`avar` version 1
[13-case/52-glyph rectangle check](../../docs/pliego/variable-font-replay.md) passed
for a recorded development binding; general font qualification is not implied. Unsupported
image encodings reject, and page, pixel and byte admission limits apply. It is a raster view without
text selection or an accessibility profile. See
[ADR 0019](../../docs/pliego/adr/0019-native-preview-review.md) for the runtime
boundary; admitting a PNG resource there does not admit it to Cairo96 acceptance.

Profile-null remains the default. The explicit PDF/UA-2:2024 candidate profile requires
the configured validator command described above. API 2 always denies live network access
and host-font discovery. Fetch remote resources before the render, stage them as local files, and
pass their paths through `InputAsset` entries in `assets`. `allowedHttpRoots` remains only for the
deprecated API 1 compatibility client and is rejected by `DocumentEngine` with a migration message.

The advertised v0.3.3 API 2 surface excludes link annotations, collapsed-table-border capture, and
the current upstream Chart.js 4.5.1 fixture. Unsupported scene operations fail closed and do not
deliver a partial PDF. See the support profile below for the exact rendering boundary. This package
makes no comparative performance claim.

The default page remains the previous 816 by 1056 CSS-pixel Letter surface with 48-pixel margins;
the SDK converts it to exact 60-app-unit geometry. `pageSize: 'A4'` selects named A4. The canonical
timezones are `UTC` and `America/Tijuana`; `PST8PDT` is accepted as a deprecated input alias and
normalized to `America/Tijuana` in the request.

The unreleased 0.4.0 candidate also accepts exact API 2 app-unit geometry: append `au`
to the whole size or margin tuple. For example,
`new RenderOptions(pageSize: '67351x47622au', pageMargins: '2268,2268,5669,2268au')`
requests A4 landscape with 1 cm top/right/left and 2.5 cm bottom margins,
quantized once to the engine's 60 app units per CSS pixel. Integer values pass
through unchanged; unqualified tuples retain their existing CSS-pixel meaning.
This adds no new protocol fields or CSS `@page` interpretation: page authority
remains `request-only-v1`. The application must explicitly map its document
geometry into the request. This form is API 2 only and is not in released 0.3.3.

Successful results expose:

- `pdfPath`, `scenePath`, `bundlePath`, and `deliveryPath`;
- `jobPath`, the SDK-owned retained job containing `.pliego-status`;
- `runtimeJobPath`, the isolated native `cwd-v1` directory;
- `inputPath` and `diagnosticsPath`;
- the validated terminal result in `metadata`; and
- `deliveryIdentity`, the SHA-256 descriptor of canonical `bundle.json`.

`inputBundlePath` and `artifactsPath` remain compatibility aliases for `inputPath` and
`diagnosticsPath`. A caller can copy or stream `pdfPath` into durable application storage and later
prune the private render job independently.

The SDK creates `runtimeJobPath` with exact Unix mode `0700`. On Windows it fails closed unless the
standard `%SystemRoot%\\System32\\whoami.exe` and `icacls.exe` tools can establish and verify one
protected, current-user-only DACL before any input is staged; the tools are invoked directly, never
through a command shell.

Accepted render failures throw `RenderFailedException` with a stable failure `kind` and validated
diagnostic inventory. Exit 64 throws `InvocationException`. The advertised exit 74 boundary throws
`TransportException` with its validated one-line engine diagnostic while retaining any unusable
partial stdout for evidence. Other process, framing, timeout, identity, tampering, and closure
failures also throw `TransportException`; an unavailable exact tuple throws
`UnsupportedContractException`. All invoked failures retain `jobPath` evidence.

## Package tests

After installing the development dependencies, `composer test` includes the
preview identity and transport rejection, page-resolution and viewer-output tests.
These use fake native processes and fixture bytes; they do not establish native
pixel fidelity.
`composer test:preview` runs that group separately.

With Node.js 24 available, run `composer test:preview-client` for client-side
response integrity, cancellation and cache limits. Set `PHP_BINARY` to the intended
PHP executable if `php` on PATH selects another installation. Node.js is a test
dependency, not a dependency of the native renderer or PHP integration.

## API 1 compatibility

`CliRenderer` is deprecated since 0.3.0 and remains available as an explicit migration
boundary, including in the 0.4.0 candidate. It continues to invoke `pliego render`
and preserve its existing `RenderResult` and exception behavior. New integrations
and framework bindings should use `DocumentEngine`; API 1 is
not the default.

The development candidate limits compatibility-process captures to 16 MiB stdout
and 1 MiB stderr, inclusive. Oversized output fails with the existing
`EngineRenderException` and `PLIEGO_PROCESS_FAILED` code before parsing a result.
Noisy output within those limits retains the API 1 last-JSON-result behavior.
The SDK closes its direct child and capture streams; these limits are not a hard
disk quota or a process-tree containment guarantee. Files already written by an
API 1 process remain retained evidence. `composer test:cli-output` checks these
cases with fake processes and a 64 MiB PHP parser budget.

See the project [support profile](https://github.com/oxhq/pliego/blob/main/docs/pliego/support-profile.md)
for the current rendering and resource boundaries.

## Unreleased 0.4 support report

Collect a diagnostic JSON object with `SupportBundle::collect(new Doctor([$binary]),
$privateWorkRoot)`. It runs one offline doctor transaction and includes its engine
identity, delivery paths/hash, SDK/PHP versions and extension versions. A failed
probe returns `status: failed` with an actionable diagnostic; it is never a passing
health check. Serialize with `JSON_INVALID_UTF8_SUBSTITUTE | JSON_THROW_ON_ERROR`.
The collector does not copy inputs, PDF bytes, environment variables, application
configuration or credentials. Reports include filesystem paths and diagnostic
text; review the JSON before sharing it. Nothing is uploaded automatically.
