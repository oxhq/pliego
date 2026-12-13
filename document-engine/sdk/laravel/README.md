# oxhq/pliego-laravel

Integration for application-owned Blade documents. The published 0.3.3 package
supports Laravel 13. The unreleased 0.4.0-rc.1 source candidate supports Laravel
12/13 and pins `oxhq/pliego-php` 0.4.0-rc.1; it is not available through
Packagist. Its managed runtime scope is Linux and Windows x86_64, and remains
disabled until both exact native bundles are verified. Stable 0.3.3 retains its
existing platform inventory.

Install the current stable API 2 package:

```sh
composer require oxhq/pliego-laravel:^0.3.3
php artisan pliego:install
php artisan pliego:doctor
```

For deployment checks, run `php artisan pliego:doctor --json`. It performs the same
offline smoke and writes one compact JSON object followed by a newline. Exit `0`
means `status: "passed"`; exit `1` means `status: "failed"`. Both use schema
`pliego.doctor-report`, version `1`, with `report` and `error` fields. Success
returns the existing doctor report, including the retained PDF, scene and bundle
paths and delivery identity, with `error: null`. Failure returns `report: null`
and `error: {"message": "..."}` containing the actionable failure message. The
default command keeps its human-readable output.

Ubuntu 22.04 x86_64 needs `ca-certificates`, `libfontconfig1`, `libegl1`, and
`libgl1-mesa-dri`. Headless containers also need a writable mode-0700
`XDG_RUNTIME_DIR`; no display server or Xvfb is required.
Windows x64 requires the latest
[Microsoft Visual C++ v14 Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170).
macOS Intel and Apple Silicon bundles require macOS 13 or newer. The Intel
binary is unsigned and Apple Silicon is ad-hoc signed; neither is Developer ID
signed or notarized.

The Laravel package installs the API 2 PHP client as its dependency. `pliego:install`
selects the pinned runtime for Linux x64, Windows x64, or macOS Intel/Apple
Silicon, verifies its size and SHA-256, and installs it under
`storage/app/pliego-runtime`.

Managed installation accepts only finalized package metadata and verifies the
package-pinned archive size, SHA-256, and file inventory. An unfinalized package
fails before download. Set `PLIEGO_RUNTIME_DIR` to move the managed directory.
`PLIEGO_BINARY` remains an explicit override for a reviewed system or air-gapped
installation; unset it when testing managed installation.

## Rendering a Blade view

The default render path is:

```php
use Pliego\Laravel\Facades\Document;

return Document::view('invoice', compact('rows'))->download();
```

Add locale, timezone, and reviewed local assets only when the view needs them:

```php
use Pliego\Laravel\Facades\Document;

return Document::view('invoice', ['rows' => $rows])
    ->locale('es-MX')
    ->timezone('America/Tijuana')
    ->denyNetwork()
    ->asset('fonts/invoice.woff2', resource_path('fonts/invoice.woff2'))
    ->download('invoice.pdf');
```

Use Laravel Storage when the PDF must outlive Pliego's prunable render job:

```php
$stored = Document::view('invoice', ['rows' => $rows])->store(
    path: 'invoices/42.pdf',
    disk: 'private',
    options: ['visibility' => 'private'],
);

$stored->disk;         // private
$stored->path;         // invoices/42.pdf
$stored->renderResult; // retained Pliego render and diagnostic paths
```

`store()` renders once and passes a verified PDF snapshot stream to the selected Laravel
filesystem disk. Omitting `disk` uses the application's configured default disk.
The render job is retained under the normal success/failure retention policy; it
is not deleted after the filesystem write.

To store a result you already rendered, use `storeResult()`:

```php
$document = Document::view('invoice', ['rows' => $rows]);
$result = $document->render();
$stored = Document::storeResult($result, 'invoices/42.pdf', 'private');
```

`storeResult()` verifies the PDF snapshot against the result's API 2 hash and byte
length, then writes that same snapshot without rendering again. Changes to the
request builder do not change this result. The factory and facade accept retained
results directly, so storage routes and queues need no Blade view or pending
builder; the pending builder methods remain available with the same checks.
An altered, missing or pruned PDF fails
before storage; descriptor-free API 1 results are unsupported by this method.
Large snapshots spill to temporary disk. Filesystem failures retain the result in
`DocumentStorageException`.

For storage that must be read back before recording application success, use
`storeVerifiedResult()` with the reviewed generation:

```php
$stored = Document::storeVerifiedResult($reviewed->result(), 'invoices/42.pdf', 'private');
$stored->readbackVerified; // true after exact byte-length and SHA-256 readback
```

It writes one verified PDF snapshot, resolves the disk once, and checks a readback
stream from that same adapter. Application reads and hashing process at most the
expected PDF length plus one byte. PHP buffering or adapter prefetch can perform
additional transport I/O; application configuration owns adapter I/O timeouts.
Missing, truncated, changed or oversized data and stream failures
throw `DocumentStorageException`, retaining the original render result. Streams
close on success and failure. No render, automatic retry, deletion or compensating
overwrite occurs. Use application-owned unique names and recovery policy: readback
verification records the bytes observed then; it does not establish atomic publication,
remote durability, origin-server reads, future immutability or exactly-once
delivery. The selected adapter must support immediate readable results; write-only
or eventually consistent adapters can continue using `storeResult()` and their own
verification policy. Existing `storeResult()` results have `readbackVerified=false`.

To download the same rendered result, use `downloadResult()`:

```php
$document = Document::view('invoice', ['rows' => $rows]);
$result = $document->render();
// Review this generation before handing its PDF to the user.
return Document::downloadResult($result, 'invoice.pdf');
```

`downloadResult()` creates and verifies a PDF snapshot before returning a Symfony
`StreamedResponse`. It sends that exact snapshot once, even if the retained source
is subsequently changed or pruned. Altered or missing source bytes fail before a
response is returned. Large snapshots spill to temporary disk and are sent in
bounded chunks; the stream closes after sending, on a send exception, or when an
unused response is released. Filenames must be plain names without path separators
or control characters; Unicode names receive an encoded attachment header.
Each call creates a separate snapshot. The existing `download()` method keeps its
`BinaryFileResponse` behavior and performs its own render. These methods do not
themselves provide a preview or prove preview/PDF fidelity.

The factory and facade accept `downloadResult()` directly, so a retained-generation
download route needs no Blade view or pending builder. The pending builder's
`downloadResult()` remains available and uses the same verified sender.

The development native preview workflow requires a separately qualified matching
binary. Laravel resolves its `PreviewEngine` lazily from that same managed runtime:

```php
$document = Document::view('invoice', ['rows' => $rows]);
$result = $document->render();
$preview = $document->previewResult($result);
// The factory also accepts an explicit retained result:
// app(Pliego\Laravel\DocumentFactory::class)->previewResult($result);
$html = Pliego\Php\PreviewViewer::html($preview, 'Invoice preview');
return response($html)->header('Cache-Control', 'private, no-store');
```

Place the route behind application access control. The viewer shows verified native
pages with navigation, 50–100% display zoom and canonical links; it does not approve
them. The application records the user's explicit review action separately. Configure
`PLIEGO_PREVIEW_WORK_DIR` and `PLIEGO_PREVIEW_TIMEOUT_SECONDS` (default 180 seconds)
independently of render settings. The application provisions the work directory's
parent; an absent preview directory is created privately on first preview use.
Unused preview configuration does not affect ordinary rendering. Manual factory
constructors can pass a `PreviewEngine` as their final optional argument.

For 50–400% zoom with native detail, pass an authenticated same-origin resolution
route as the viewer's third argument. The factory, facade and pending document expose
`previewPageResolution($preview, $page, $scale, $cache = null)` for one retained page
at native scale 1–4 (96–384 DPI). `Pliego\Php\PreviewResolutionResponse::json()`
validates the viewer query and creates the JSON response; inject the same configured
`PreviewEngine`, select the retained preview under application authorization and
serve private, no-store JSON. See the [PHP example](../php/README.md) and
[resolution contract](../../docs/pliego/adr/0021-native-preview-resolution.md).
The bounded cache fails immediately when busy. Pixel and allocation admission can
reject a large page at higher scales; source resources, review and original PDF
remain bound to their existing generation.

After the application's explicit review action, a viewer can expose an original
PDF download through its optional fourth argument:

```php
$html = Pliego\Php\PreviewViewer::html(
    $preview,
    'Invoice preview',
    downloadEndpoint: '/document-generations/42/original.pdf',
);
```

Here `42` identifies one immutable retained generation, not an invoice whose latest
render can change. Supply the link only when the app's approval policy permits it.
The link is visible without JavaScript; it does not grant access or record approval.
In the download route, independently authenticate and authorize the request, select
that same record and load its application-owned review acknowledgement. Then:

```php
// $reviewed is the acknowledgement selected under the application's access checks.
$response = Document::downloadResult($reviewed->result(), 'invoice.pdf');
$response->headers->set('Cache-Control', 'private, no-store');
return $response;
```

Viewing and downloading are GET operations; neither should call `approve()` or
persist a new approval. The viewer does not verify the route's PDF response, so the
route must use the retained result rather than call `download()`, which renders.

`previewResult()` always replays the supplied retained result, ignoring mutable
builder settings and performing no new render. Serve `pageBytes(1)` as `image/png` under
the application's access control; after review, pass `$preview->approve()->result()`
to `storeResult()` or `downloadResult()`. Acknowledgement revalidates the retained
generation and native PNG receipt. Published v0.3.3 does not advertise this preview
capability. Same-PDF identity, visual acceptance and public-package qualification
remain separate gates.

The approved [Cairo96 reference profile](../../docs/pliego/adr/0020-cairo96-reference-profile.md)
sets a bounded matching target, with acceptance checks in
[`ports/pliego/tests/cairo96`](../../ports/pliego/tests/cairo96). A candidate must
pass those checks and installed-consumer gates before claiming qualification;
profile approval alone is insufficient. The acceptance scope is 96 DPI, measured
static TrueType `glyf` font instances and admitted axis-aligned rectangle paint,
with no PNG images. Acceptance rejects unsupported fonts, paint or resources even
if the native runtime admits them for structural replay. It does not cover all PDF
readers, arbitrary zoom, general font support or PDF/UA. Original direct-reader
failures remain retained evidence rather than being renamed as passes.

The product view stays a native raster of the retained canonical scene. Cairo is
an independent qualification reference for the frozen PDF, not a runtime dependency
or a PDF-derived replacement view. The API 2 tuple and separate preview protocol
are unchanged. Wider runtime image/paint admission remains structural outside the
profile's fail-closed acceptance boundary.

Retrieve or download the document through the same Laravel disk:

```php
use Illuminate\Support\Facades\Storage;

return Storage::disk($stored->disk)->download(
    $stored->path,
    'invoice.pdf',
);
```

The API 2 engine owns its private job, input, diagnostics, and delivery paths.
Laravel uses the requested filename only for the HTTP download name; the retained
delivery is always `delivery/document.pdf`.

Omit `disk` to use `filesystems.default`, including a local disk. After installing
Laravel's S3 adapter, pass `s3` for that disk. MinIO, Cloudflare R2, and other
S3-compatible services work through the normal Laravel `endpoint` and
`use_path_style_endpoint` disk settings; Pliego does not read cloud credentials or
bypass Laravel's filesystem adapter.

Queue scalar document IDs, the destination path, and disk name, then resolve and
render the document inside the job's `handle()` method. Do not serialize a
`PendingDocument`, `RenderResult`, or open stream into the queue payload:

```php
use Illuminate\Contracts\Queue\ShouldQueue;
use Pliego\Laravel\DocumentFactory;

final readonly class StoreInvoicePdf implements ShouldQueue
{
    public function __construct(public int $invoiceId) {}

    public function handle(DocumentFactory $documents): void
    {
        $invoice = Invoice::findOrFail($this->invoiceId);

        $documents->view('invoice', compact('invoice'))->store(
            path: "invoices/{$invoice->id}.pdf",
            disk: 'private',
        );
    }
}
```

Static Blade views need no readiness calls. Pliego infers readiness after page load
and waits for `document.fonts.ready`. Call `defer()` only when JavaScript continues
changing the document or a canvas after load, then finish with `ready()` or
`fail()`:

```html
<script>
window.pliego?.defer();
loadReportData()
    .then(drawReport)
    .then(() => window.pliego?.ready())
    .catch(error => window.pliego?.fail(error.message));
</script>
```

The broader controlled-capture regression corpus contains a fixed, non-animated
Chart.js 4.5.1 fixture with a synchronous full-canvas readback. That fixture has not
passed the narrower v0.3.3 API 2 scene-encoding gate, so Chart.js is not advertised
as a current API 2 package capability.

`render()` and `download()` reject partial scene capture instead of returning a PDF
with unsupported paint omitted. Retained artifacts remain available on the typed
exception.

PDF paint retains resolved sRGB text colors, solid backgrounds, and uniform-color
sharp axis-aligned solid borders. In v0.3.3 API 2, an unsupported
`collapsed-table-borders` capture event fails closed; use separated table borders.
Link annotations are also outside the advertised v0.3.3 API 2 profile. CSS
gradients and background-image layers, box and text shadows, text decorations,
rounded or mixed-color borders, clips, non-solid and image borders, transforms,
opacity, filters, and blend modes are explicitly unsupported and reported rather
than approximated.

The 0.4.0 candidate adds narrowly bounded URI links, collapsed tables, solid
backgrounds/borders and page-owned fixed text with decimal `page`/`pages`
counters. This is not general CSS or Chart.js support. Its
[candidate support boundary](https://github.com/oxhq/pliego/blob/main/docs/pliego/support-profile.md#unreleased-040-candidate)
keeps the admitted geometry and exclusions explicit.

The candidate also accepts exact integer app-unit geometry through
`->pageSize('67351x47622au')->margins('2268,2268,5669,2268au')`.
The suffix applies to the whole tuple; unqualified values remain CSS pixels.
It maps application page settings into the existing API 2 request and does not
enable CSS `@page` as a second source of page authority.

For existing nested asset layouts, the candidate accepts
`->entrypoint('long-statement/document.html')`. Declare the stylesheet with
`->asset('long-statement/styles.css', $stylesheet)` and shared files under
`assets/` to preserve their original relative URLs. The default entrypoint remains
`document.html`. Paths must be portable and relative to the input root; API 1
rejects a nondefault entrypoint. Retained-result preview and download keep using
the original generation.

Blade is rendered first. The API 2 PHP client creates the private cwd-v1 job,
copies only declared relative assets, records their hashes in the canonical input
manifest, negotiates the exact public contract, and launches one
`pliego render-api2` process. `download()` returns a Laravel file response;
`render()` returns the retained PDF, scene v2, bundle, input, diagnostics, and
job paths.

API 2 profile-null denies live network and host-font discovery. Prefetch every
stylesheet, font, image, or script and pass it with `asset()`. The legacy
`allowHttpRoot()` method is deprecated and throws an actionable exception; it
never silently ignores the requested origin.

## Package tests

`composer test` includes snapshot-backed downloads and verified storage readback;
`composer test:delivery` runs those checks separately. These tests use fake native
processes and do not establish native rendering or pixel fidelity.

`composer test:preview` checks the service-provider and facade wiring for retained
previews and page resolution. Run it in a consumer with the full Laravel framework
installed. It is separate from the component-only package tests; the Composer
distribution workflow runs it against both supported framework majors.

## Failures and retained evidence

Catch `Pliego\Php\Exception\RenderFailedException` when an accepted API 2
request produces a validated failed result. It preserves the stable error kind,
canonical result, retained job, runtime and diagnostics paths, and bridge timings.
`InvocationException` identifies a rejected invocation; `TransportException`
identifies process, framing, or artifact-integrity failure. Failed renders never
publish a delivery PDF.

Catch `Pliego\Laravel\Exception\DocumentStorageException` when rendering succeeds
but the storage operation fails. It preserves the requested disk and path, the original
`RenderResult`, and the filesystem exception as its previous error.

Successful jobs are retained for one day and failed jobs for seven days by default.
Preview or apply cleanup with:

```sh
php artisan pliego:prune --dry-run
php artisan pliego:prune
```

The command also expires newly created SDK previews in `preview_work_dir`, using
`preview_success_retention_seconds` (one day) and
`preview_failure_retention_seconds` (seven days). Use `--previews-only` to leave
the original document jobs and their PDFs untouched. Successful preview age starts
at completion; incomplete jobs use their latest owned-file timestamp. A busy
preview root is skipped, so schedule another prune rather than forcing deletion.
Dry runs do not create retention files or delete evidence.

Only previews enrolled by the SDK's lifecycle metadata are eligible. Older,
unenrolled previews, unbound native staging directories, unexpected files and
linked trees are preserved for application maintenance. Preview expiry invalidates
its review evidence; it does not rerender or delete the separate retained PDF.
Applications still own authorization, review persistence and retention policy.

New generations isolate their native staging siblings inside a private enrolled
envelope. Successful output keeps the existing `preview-<id>` path after atomic
publication; abandoned envelopes are eligible under the failure retention policy.

## Unreleased 0.4 support report

`php artisan pliego:doctor --support-bundle > pliego-support.json` writes one raw
JSON diagnostic object and exits 0 only when its offline smoke succeeds. It also
reports runtime-resolution failures as JSON with exit 1. The report includes
PHP/extension versions, engine identity and smoke delivery paths/hash, without
copying document bytes, environment values or application configuration. It runs
one doctor transaction, not a second render of an application document. Review
the diagnostic text and paths before sharing; the command does not upload files.
Existing human output and `--json` health-check output retain their envelopes.
