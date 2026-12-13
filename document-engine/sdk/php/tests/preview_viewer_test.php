<?php

declare(strict_types=1);

use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\PreviewResult;
use Pliego\Php\PreviewViewer;
use Pliego\Php\RenderResult;

$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
if (is_string($autoload) && $autoload !== '') {
    require $autoload;
}
$source = getenv('PLIEGO_TEST_SOURCE_ROOT');
if (is_string($source) && $source !== '') {
    $sourcePath = realpath($source.'/sdk/php/src');
    if ($sourcePath === false) {
        throw new RuntimeException('invalid explicit SDK source mapping');
    }
} elseif (! is_string($autoload) || $autoload === '') {
    // Direct source tests need no Composer install. Installed-consumer tests
    // must use generated Composer metadata unless an override is explicit.
    $sourcePath = dirname(__DIR__).'/src';
} else {
    $sourcePath = null;
}
if ($sourcePath !== null) {
    spl_autoload_register(static function (string $class) use ($sourcePath): void {
        if (str_starts_with($class, 'Pliego\\Php\\')) {
            require $sourcePath.'/'.str_replace('\\', '/', substr($class, 11)).'.php';
        }
    }, true, true);
}

function viewerExpect(bool $ok, string $message): void
{
    if (! $ok) {
        throw new RuntimeException($message);
    }
}

function viewerReject(callable $action, string $message): void
{
    try {
        $action();
    } catch (RuntimeException) {
        return;
    }
    throw new RuntimeException($message);
}

function viewerDescriptor(string $path, string $bytes, string $media): array
{
    return ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
}

function viewerPng(int $width, int $height): string
{
    $chunk = static fn (string $type, string $bytes): string => pack('N', strlen($bytes)).$type.$bytes.pack('N', crc32($type.$bytes));
    $rows = str_repeat("\0".str_repeat("\x40\x80\xc0\xff", $width), $height);

    return "\x89PNG\r\n\x1a\n".$chunk('IHDR', pack('NNCCCCC', $width, $height, 8, 6, 0, 0, 0)).$chunk('IDAT', gzcompress($rows)).$chunk('IEND', '');
}

function viewerFixture(string $root, int $count = 2, array $links = []): PreviewResult
{
    mkdir($root, 0700);
    mkdir($root.'/output', 0700);
    $pdf = '%PDF-viewer frozen';
    $scenePages = [];
    $pages = [];
    for ($i = 1; $i <= $count; $i++) {
        // A fractional 1.5 x 2.5 CSS-pixel page rounds to a 2 x 3 PNG.
        // Replacing that bitmap must not change the canonical page or links.
        $scenePages[] = ['number' => $i, 'size_app_units' => ['width' => 90, 'height' => 150], 'operations' => $links];
        $png = viewerPng(2, 3);
        $path = sprintf('output/page-%04d.png', $i);
        file_put_contents($root.'/'.$path, $png);
        $pages[] = viewerDescriptor($path, $png, 'image/png');
    }
    $scene = CanonicalJson::encodeFrame(['schema' => 'pliego.document-scene', 'version' => 2, 'pages' => $scenePages], 'viewer fixture scene');
    $pdfDescriptor = viewerDescriptor('document.pdf', $pdf, 'application/pdf');
    $sceneDescriptor = viewerDescriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
    $bundle = CanonicalJson::encodeFrame(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => [$pdfDescriptor, $sceneDescriptor]], 'viewer fixture bundle');
    $bundleDescriptor = viewerDescriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json');
    foreach (['document.pdf' => $pdf, 'scene.json' => $scene, 'bundle.json' => $bundle] as $path => $bytes) {
        file_put_contents($root.'/'.$path, $bytes);
    }
    $engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture']];
    $delivery = ['pdf' => $pdfDescriptor, 'scene' => $sceneDescriptor, 'bundle' => $bundleDescriptor];
    $document = new RenderResult($root.'/document.pdf', $root, $root, ['engine' => $engine, 'delivery' => $delivery]);
    $receipt = ['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $engine, 'source' => ['bundle' => $bundleDescriptor, 'scene' => $sceneDescriptor, 'pdf' => $pdfDescriptor], 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96, 'pages' => $pages];
    $receiptBytes = CanonicalJson::encodeFrame($receipt, 'viewer fixture receipt');
    file_put_contents($root.'/preview.json', $receiptBytes);

    return new PreviewResult($document, $root, $receipt, 'sha256:'.hash('sha256', $receiptBytes));
}

$root = sys_get_temp_dir().'/pliego-viewer-'.bin2hex(random_bytes(8));
mkdir($root, 0700);
register_shutdown_function(static function () use ($root): void {
    $files = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
    foreach ($files as $file) {
        $file->isDir() && ! $file->isLink() ? rmdir($file->getPathname()) : unlink($file->getPathname());
    }
    rmdir($root);
});
$link = ['type' => 'link', 'bounds' => ['x' => 30, 'y' => 60, 'width' => 60, 'height' => 60], 'target' => 'https://example.test/?a=1&b=2'];
$preview = viewerFixture($root.'/two-pages', links: [$link]);
$title = '</title><script>injected()</script><img src=https://evil.test>&"';
$html = PreviewViewer::html($preview, $title);
viewerExpect(! str_contains($html, '<script>injected') && str_contains($html, '&lt;/title&gt;'), 'title became executable markup');
viewerExpect(substr_count($html, 'src="data:image/png;base64,') === 2, 'not every native page was inlined');
viewerExpect(str_contains($html, 'width="2" height="3"') && str_contains($html, '#sheet-2{width:calc(90px / 60 * var(--zoom));height:calc(150px / 60 * var(--zoom))}'), 'viewer lost canonical CSS geometry');
viewerExpect(str_contains($html, '#sheet-1 .source-scale-1{width:calc(2px / 1 * var(--zoom));height:calc(3px / 1 * var(--zoom))}') && str_contains($html, '.sheet{position:relative;overflow:hidden;') && ! str_contains($html, '.sheet img{display:block;width:100%;'), 'viewer stretches fractional base raster padding into the physical page');
viewerExpect(str_contains($html, '#link-1{left:33.33333333%;top:40.00000000%;width:66.66666667%;height:40.00000000%}'), 'link rectangle does not follow exact app-unit coordinates');
viewerExpect(str_contains($html, 'href="https://example.test/?a=1&amp;b=2"') && str_contains($html, 'rel="noopener noreferrer"'), 'document link was not safely escaped');
viewerExpect(! str_contains($html, $root) && ! str_contains($html, 'pliego.document-scene') && ! str_contains($html, '%PDF-'), 'viewer leaked host paths, scene JSON or PDF bytes');
viewerExpect(! str_contains($html, 'onclick=') && ! str_contains($html, 'style="') && ! str_contains($html, '<script src='), 'viewer requires unsafe inline handlers/styles or remote scripts');
viewerExpect(str_contains($html, 'id="page-picker"') && str_contains($html, 'aria-live="polite"') && str_contains($html, 'id="zoom"'), 'accessible controls are missing');
viewerExpect(str_contains($html, '<noscript>') && ! str_contains($html, 'approve('), 'viewer requires scripts to see pages or approves automatically');
viewerExpect(str_contains($html, 'Bitmap zoom uses the embedded 96 DPI preview, up to 100%.') && ! str_contains($html, '<option value="1.25">') && ! str_contains($html, '<option value="4">'), 'static bitmap viewer overstates its zoom support');
viewerExpect(! str_contains($html, 'connect-src &#039;self&#039;') && ! str_contains($html, 'img-src data: blob:'), 'static viewer permits native endpoint traffic');
preg_match('/<style nonce="([A-Za-z0-9+\/=]+)">/', $html, $nonce);
viewerExpect(isset($nonce[1]) && str_contains($html, '<script nonce="'.$nonce[1].'">') && str_contains($html, 'nonce-'.$nonce[1]), 'CSP does not bind scripts/styles');
preg_match_all('/src="data:image\/png;base64,([A-Za-z0-9+\/=]+)"/', $html, $images);
foreach ($images[1] as $i => $encoded) {
    viewerExpect(base64_decode($encoded, true) === file_get_contents($preview->jobPath.'/'.$preview->receipt['pages'][$i]['path']), 'inline image differs from hash-bound native bytes');
}

$normalizeNonce = static function (string $value): string {
    preg_match('/<style nonce="([A-Za-z0-9+\/=]+)">/', $value, $match);
    viewerExpect(isset($match[1]), 'viewer nonce is missing');

    return str_replace($match[1], '__NONCE__', $value);
};
$downloadEndpoint = '/documents/retained-generation/pdf';
$downloadLink = '<p><a href="'.$downloadEndpoint.'">Download original PDF</a></p>';
$download = PreviewViewer::html($preview, $title, null, $downloadEndpoint);
viewerExpect(substr_count($download, $downloadLink) === 1, 'explicit application download endpoint has no plain link');
viewerExpect(str_contains($download, '</nav>'.$downloadLink), 'download link is hidden inside JavaScript-only controls');
viewerExpect($normalizeNonce(str_replace($downloadLink, '', $download)) === $normalizeNonce($html), 'download handoff changes viewer scripts, CSP, approval or page content');
viewerExpect(! str_contains($html, 'Download original PDF') && $normalizeNonce(PreviewViewer::html($preview, $title, null, null)) === $normalizeNonce($html), 'default viewer unexpectedly offers a download or changed HTML');
$downloadInjection = '/documents/\'"><script>injected()</script>&pdf';
$escapedDownload = PreviewViewer::html($preview, downloadEndpoint: $downloadInjection);
viewerExpect(str_contains($escapedDownload, 'href="/documents/&#039;&quot;&gt;&lt;script&gt;injected()&lt;/script&gt;&amp;pdf"') && ! str_contains($escapedDownload, '<script>injected'), 'download endpoint became executable markup');
foreach (['', 'document.pdf', '//evil.test/pdf', 'https://evil.test/pdf', 'javascript:alert(1)', 'data:application/pdf,bad', '/\\evil.test/pdf', '/pdf?token=secret', '/pdf#fragment', "/pdf\nInjected", '/pdf%0aInjected', '/pdf%5cevil', '/pdf path', "/pdf\u{0085}control", "/pdf\xffinvalid", '/'.str_repeat('p', 4096)] as $endpoint) {
    viewerReject(fn () => PreviewViewer::html($preview, downloadEndpoint: $endpoint), 'unsafe download endpoint accepted: '.json_encode($endpoint));
}

$native = PreviewViewer::html($preview, $title, '/preview/native-detail');
viewerExpect(! str_contains($native, 'Download original PDF'), 'three-argument native viewer unexpectedly offers a download');
$nativeDownload = PreviewViewer::html($preview, $title, '/preview/native-detail', $downloadEndpoint);
viewerExpect(str_contains($nativeDownload, '</nav>'.$downloadLink) && $normalizeNonce(str_replace($downloadLink, '', $nativeDownload)) === $normalizeNonce($native), 'download handoff changes native zoom or requires JavaScript');
viewerExpect(str_contains($native, '<option value="0.5">50%</option>') && str_contains($native, '<option value="1.25">125%</option>') && str_contains($native, '<option value="4">400%</option>'), 'native viewer lacks 50–400% zoom choices');
viewerExpect(str_contains($native, 'connect-src &#039;self&#039;') && str_contains($native, 'img-src data: blob:'), 'native viewer CSP does not restrict fetches to the same origin');
viewerExpect(str_contains($native, '"endpoint":"/preview/native-detail"') && str_contains($native, '"bundle_sha256":"'.$preview->document->deliveryIdentity.'"') && str_contains($native, '"base_preview_sha256":"'.$preview->receiptIdentity.'"'), 'native viewer does not bind requests to this generation and base receipt');
viewerExpect(str_contains($native, '"pages":[{"width":90,"height":150},{"width":90,"height":150}]'), 'native viewer lost exact source geometry');
viewerExpect(str_contains($native, '#sheet-1 .source-scale-2{width:calc(3px / 2 * var(--zoom));height:calc(5px / 2 * var(--zoom))}') && str_contains($native, '#sheet-1 .source-scale-3{width:calc(5px / 3 * var(--zoom));height:calc(8px / 3 * var(--zoom))}'), 'native raster CSS does not preserve painted coordinates while clipping ceil padding');
viewerExpect(str_contains($native, 'new AbortController()') && str_contains($native, 'generation === request.generation') && str_contains($native, 'sourceScale = Math.max(1, Math.ceil(scale))'), 'native requests lack cancellation, stale-response protection or discrete resolution');
viewerExpect(str_contains($native, 'cache.size >= 3 || memory + png.memory > maxMemory') && str_contains($native, 'png.memory > maxMemory') && str_contains($native, 'URL.revokeObjectURL(entry.url)') && str_contains($native, 'width * height * 4 + bytes.byteLength'), 'native retained PNG/pixel cache is not bounded and released');
viewerExpect(str_contains($native, "crypto.subtle.digest('SHA-256', bytes)") && str_contains($native, 'result.base_preview_sha256 !== config.base_preview_sha256') && str_contains($native, 'result.page !== page || result.scale !== scale'), 'native response identity or PNG integrity is not checked');
viewerExpect(str_contains($native, 'The base preview is still available. Use Retry native detail to try again at this page and zoom.') && str_contains($native, "credentials: 'same-origin', redirect: 'error'"), 'native failure fallback or same-origin fetch safeguards are missing');
viewerExpect(! str_contains($native, 'approve(') && ! str_contains($native, '%PDF-') && ! str_contains($native, $root), 'native zoom exposes the source or mutates approval');
foreach (['', 'native-detail', '//evil.test/native', 'https://user:secret@evil.test/native', '/\\evil.test/native', '/native?token=secret', '/native#fragment', "/native\nInjected", '/native%0aInjected', '/native%5cevil', '/native path', "/native\u{0085}control", "/native\xffinvalid"] as $endpoint) {
    viewerReject(fn () => PreviewViewer::html($preview, resolutionEndpoint: $endpoint), 'unsafe native endpoint accepted: '.json_encode($endpoint));
}
$injectedEndpoint = '/preview/\'"><script>injected()</script>';
$safeConfig = PreviewViewer::html($preview, resolutionEndpoint: $injectedEndpoint);
viewerExpect(! str_contains($safeConfig, '<script>injected') && str_contains($safeConfig, '\\u003Cscript\\u003E'), 'native configuration became executable markup');
preg_match('/<style nonce="([A-Za-z0-9+\/=]+)">/', $native, $nativeNonce);
viewerExpect(isset($nativeNonce[1]) && str_contains($native, '<script nonce="'.$nativeNonce[1].'">') && str_contains($native, 'nonce-'.$nativeNonce[1]), 'native CSP does not bind configuration and code to the nonce');

foreach (['document.pdf', 'scene.json', 'bundle.json', 'preview.json', 'output/page-0001.png'] as $path) {
    $bytes = file_get_contents($preview->jobPath.'/'.$path);
    file_put_contents($preview->jobPath.'/'.$path, $bytes.'changed');
    viewerReject(fn () => PreviewViewer::html($preview), 'changed source/receipt/page accepted: '.$path);
    viewerReject(fn () => PreviewViewer::html($preview, downloadEndpoint: $downloadEndpoint), 'download handoff accepted changed source/receipt/page: '.$path);
    file_put_contents($preview->jobPath.'/'.$path, $bytes);
}
unlink($preview->jobPath.'/output/page-0002.png');
viewerReject(fn () => PreviewViewer::html($preview), 'pruned page accepted');
viewerReject(fn () => PreviewViewer::html($preview, downloadEndpoint: $downloadEndpoint), 'download handoff accepted a pruned preview');
file_put_contents($preview->jobPath.'/output/page-0002.png', viewerPng(2, 3));
$forged = $preview->receipt;
$forged['renderer'] = 'pdf-reader';
viewerReject(fn () => PreviewViewer::html(new PreviewResult($preview->document, $preview->jobPath, $forged, $preview->receiptIdentity)), 'forged in-memory receipt accepted');

foreach (['javascript:alert(1)', 'data:text/html,bad', '//example.test', "https://example.test/\r\nInjected:x", 'https://example.test/"onmouseover="evil', 'mailto:a@example.test?subject=x%0ABcc:evil'] as $i => $target) {
    $unsafe = $link;
    $unsafe['target'] = $target;
    $bad = viewerFixture($root.'/unsafe-'.$i, 1, [$unsafe]);
    viewerReject(fn () => PreviewViewer::html($bad), 'unsafe link target accepted');
}
foreach (['http://example.test/path', 'mailto:reader@example.test'] as $i => $target) {
    $safe = $link;
    $safe['target'] = $target;
    viewerExpect(str_contains(PreviewViewer::html(viewerFixture($root.'/safe-'.$i, 1, [$safe])), 'href="'.$target.'"'), 'admitted link target rejected');
}
$negative = $link;
$negative['bounds']['width'] = -1;
viewerReject(fn () => PreviewViewer::html(viewerFixture($root.'/negative-link', 1, [$negative])), 'negative link extent accepted');
$over = $preview->receipt;
$over['pages'][0]['bytes'] = PreviewViewer::MAX_INLINE_PNG_BYTES + 1;
viewerReject(fn () => PreviewViewer::html(new PreviewResult($preview->document, $preview->jobPath, $over, $preview->receiptIdentity)), 'viewer byte budget not preflighted');
viewerReject(fn () => PreviewViewer::html($preview, str_repeat('x', 4097)), 'unbounded title accepted');
$many = PreviewViewer::html(viewerFixture($root.'/hundred', 100));
viewerExpect(substr_count($many, 'src="data:image/png;base64,') === 100, 'viewer excludes admitted 100-page document');
if (isset($argv[1])) {
    file_put_contents($argv[1], $html);
}
if (isset($argv[2])) {
    file_put_contents($argv[2], $native);
}
echo "Preview viewer: integrity, CSP, native contract, download handoff, injection, exact geometry, links and 100 pages passed (fixture bytes; no render/approval)\n";
