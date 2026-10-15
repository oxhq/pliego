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
        // A fractional 1.5 x 2.5 CSS-pixel page rounds to a 2 x 3 PNG. Link
        // percentages must use that raster box, not stretch the physical page.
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
viewerExpect(str_contains($html, 'width="2" height="3"') && str_contains($html, '#sheet-2{width:calc(2px * var(--zoom))}'), 'viewer lost raster aspect ratio');
viewerExpect(str_contains($html, '#link-1{left:25.00000000%;top:33.33333333%;width:50.00000000%;height:33.33333333%}'), 'link rectangle does not follow exact raster coordinates');
viewerExpect(str_contains($html, 'href="https://example.test/?a=1&amp;b=2"') && str_contains($html, 'rel="noopener noreferrer"'), 'document link was not safely escaped');
viewerExpect(! str_contains($html, $root) && ! str_contains($html, 'pliego.document-scene') && ! str_contains($html, '%PDF-'), 'viewer leaked host paths, scene JSON or PDF bytes');
viewerExpect(! str_contains($html, 'onclick=') && ! str_contains($html, 'style="') && ! str_contains($html, '<script src='), 'viewer requires unsafe inline handlers/styles or remote scripts');
viewerExpect(str_contains($html, 'id="page-picker"') && str_contains($html, 'aria-live="polite"') && str_contains($html, 'id="zoom"'), 'accessible controls are missing');
viewerExpect(str_contains($html, '<noscript>') && ! str_contains($html, 'approve('), 'viewer requires scripts to see pages or approves automatically');
preg_match('/<style nonce="([A-Za-z0-9+\/=]+)">/', $html, $nonce);
viewerExpect(isset($nonce[1]) && str_contains($html, '<script nonce="'.$nonce[1].'">') && str_contains($html, 'nonce-'.$nonce[1]), 'CSP does not bind scripts/styles');
preg_match_all('/src="data:image\/png;base64,([A-Za-z0-9+\/=]+)"/', $html, $images);
foreach ($images[1] as $i => $encoded) {
    viewerExpect(base64_decode($encoded, true) === file_get_contents($preview->jobPath.'/'.$preview->receipt['pages'][$i]['path']), 'inline image differs from hash-bound native bytes');
}

foreach (['document.pdf', 'scene.json', 'bundle.json', 'preview.json', 'output/page-0001.png'] as $path) {
    $bytes = file_get_contents($preview->jobPath.'/'.$path);
    file_put_contents($preview->jobPath.'/'.$path, $bytes.'changed');
    viewerReject(fn () => PreviewViewer::html($preview), 'changed source/receipt/page accepted: '.$path);
    file_put_contents($preview->jobPath.'/'.$path, $bytes);
}
unlink($preview->jobPath.'/output/page-0002.png');
viewerReject(fn () => PreviewViewer::html($preview), 'pruned page accepted');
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
echo "Preview viewer: integrity, CSP, injection, geometry, links and 100 pages passed (fixture bytes; no render/approval)\n";
