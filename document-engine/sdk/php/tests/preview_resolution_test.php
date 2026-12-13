<?php

declare(strict_types=1);

use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\PreviewEngine;
use Pliego\Php\PreviewResolutionCache;
use Pliego\Php\PreviewResolutionResponse;
use Pliego\Php\PreviewResolutionResult;
use Pliego\Php\PreviewResult;
use Pliego\Php\RenderResult;

spl_autoload_register(static function (string $class): void {
    if (str_starts_with($class, 'Pliego\\Php\\')) {
        require dirname(__DIR__).'/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
    }
});

function resolutionNeed(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function resolutionReject(callable $action, string $message): void
{
    try {
        $action();
    } catch (RuntimeException|InvalidArgumentException|UnexpectedValueException) {
        return;
    }
    throw new RuntimeException($message);
}

function resolutionPng(int $width, int $height): string
{
    $chunk = static fn (string $type, string $bytes): string => pack('N', strlen($bytes)).$type.$bytes.pack('N', crc32($type.$bytes));
    $rows = str_repeat("\0".str_repeat("\x40\x80\xc0\xff", $width), $height);

    return "\x89PNG\r\n\x1a\n".$chunk('IHDR', pack('NNCCCCC', $width, $height, 8, 6, 0, 0, 0)).$chunk('IDAT', gzcompress($rows)).$chunk('IEND', '');
}

function resolutionFixture(string $root): PreviewResult
{
    mkdir($root, 0700);
    mkdir($root.'/output', 0700);
    $descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
    $pdf = '%PDF-resolution frozen export';
    $scene = CanonicalJson::encodeFrame(['schema' => 'pliego.document-scene', 'version' => 2, 'pages' => [['size_app_units' => ['width' => 90, 'height' => 150]], ['size_app_units' => ['width' => 60, 'height' => 120]]]], 'resolution fixture scene');
    $pdfD = $descriptor('document.pdf', $pdf, 'application/pdf');
    $sceneD = $descriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
    $bundle = CanonicalJson::encodeFrame(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => [$pdfD, $sceneD]], 'resolution fixture bundle');
    $bundleD = $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json');
    foreach (['document.pdf' => $pdf, 'scene.json' => $scene, 'bundle.json' => $bundle] as $name => $bytes) {
        file_put_contents($root.'/'.$name, $bytes);
    }
    $pages = [];
    foreach ([[2, 3], [1, 2]] as $index => [$width, $height]) {
        $path = sprintf('output/page-%04d.png', $index + 1);
        $png = resolutionPng($width, $height);
        file_put_contents($root.'/'.$path, $png);
        $pages[] = $descriptor($path, $png, 'image/png');
    }
    $engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
    $document = new RenderResult($root.'/document.pdf', $root, $root, ['engine' => $engine, 'delivery' => ['pdf' => $pdfD, 'scene' => $sceneD, 'bundle' => $bundleD]]);
    $receipt = ['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $engine, 'source' => ['bundle' => $bundleD, 'scene' => $sceneD, 'pdf' => $pdfD], 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96, 'pages' => $pages];
    $json = CanonicalJson::encodeFrame($receipt, 'base preview fixture');
    file_put_contents($root.'/preview.json', $json);

    return new PreviewResult($document, $root, $receipt, 'sha256:'.hash('sha256', $json));
}

$root = sys_get_temp_dir().'/pliego-resolution-'.bin2hex(random_bytes(8));
mkdir($root, 0700);
register_shutdown_function(static function () use ($root): void {
    $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
    foreach ($iterator as $file) {
        $file->isDir() && ! $file->isLink() ? rmdir($file->getPathname()) : unlink($file->getPathname());
    }
    rmdir($root);
});
$base = resolutionFixture($root.'/source');
resolutionReject(fn () => new PreviewResolutionCache($root.'/over-budget-cache', 268435457), 'cache accepted a byte budget above its hard cap');
$review = $base->approve();
$pdf = $base->document->bytes();
$log = $root.'/native.log';
$command = [PHP_BINARY, __DIR__.'/fake_preview_resolution.php', '--log='.$log];
$engine = new PreviewEngine($command, $root);
$first = $engine->pageResolution($base, 1, 2);
resolutionNeed($first->receipt['width'] === 3 && $first->receipt['height'] === 5 && $first->receipt['dpi'] === 192, 'fractional scale2 geometry differs');
$hit = $engine->pageResolution($base, 1, 2);
resolutionNeed($hit->jobPath === $first->jobPath && $hit->receiptIdentity === $first->receiptIdentity && count(file($log)) === 1, 'cache hit rerendered or changed identity');
foreach ([[1, 3, 5, 8], [1, 4, 6, 10], [2, 2, 2, 4]] as [$page, $scale, $width, $height]) {
    $result = $engine->pageResolution($base, $page, $scale);
    resolutionNeed($result->jobPath !== $first->jobPath && $result->receipt['width'] === $width && $result->receipt['height'] === $height, 'page/scale cache key or rounding differs');
}
resolutionNeed(count(file($log)) === 4, 'unexpected native request count');
$request = ['bundle_sha256' => $base->document->deliveryIdentity, 'base_preview_sha256' => $base->receiptIdentity, 'page' => '1', 'scale' => '2'];
$response = json_decode(PreviewResolutionResponse::json($engine, $base, $request), true, flags: JSON_THROW_ON_ERROR);
resolutionNeed($response['bundle_sha256'] === $request['bundle_sha256'] && $response['base_preview_sha256'] === $request['base_preview_sha256'] && $response['receipt_sha256'] === $first->receiptIdentity && base64_decode($response['png_base64'], true) === $first->pageBytes(), 'endpoint lost exact verified bytes or identity');
foreach (['bundle_sha256', 'base_preview_sha256', 'page', 'scale', 'extra'] as $field) {
    $bad = $request;
    $bad[$field] = match ($field) {
        'bundle_sha256', 'base_preview_sha256' => 'sha256:'.str_repeat('b', 64), 'page' => '../1', 'scale' => '2.0', default => true
    };
    resolutionReject(fn () => PreviewResolutionResponse::json($engine, $base, $bad), 'stale or malformed endpoint request accepted');
}
resolutionNeed(count(file($log)) === 4, 'invalid endpoint request started native work');
$originalReceipt = file_get_contents($base->jobPath.'/preview.json');
$reordered = array_reverse($base->receipt, true);
$reorderedBytes = CanonicalJson::encodeFrame($reordered, 'new base preview identity');
file_put_contents($base->jobPath.'/preview.json', $reorderedBytes);
$newBase = new PreviewResult($base->document, $base->jobPath, $reordered, 'sha256:'.hash('sha256', $reorderedBytes));
$newBaseResolution = $engine->pageResolution($newBase, 1, 2);
resolutionNeed($newBaseResolution->jobPath !== $first->jobPath && count(file($log)) === 5, 'new base preview reused a stale cache key');
resolutionReject(fn () => PreviewResolutionResponse::json($engine, $newBase, $request), 'endpoint accepted the previous base preview identity');
file_put_contents($base->jobPath.'/preview.json', $originalReceipt);
foreach (['document.pdf', 'scene.json', 'bundle.json', 'preview.json', 'output/page-0002.png'] as $name) {
    $bytes = file_get_contents($base->jobPath.'/'.$name);
    file_put_contents($base->jobPath.'/'.$name, $bytes.'changed');
    resolutionReject(fn () => $engine->pageResolution($base, 1, 2), 'cache hit ignored changed source or base preview');
    file_put_contents($base->jobPath.'/'.$name, $bytes);
}
foreach (['resolution.json', 'output/page-0001.png'] as $name) {
    $bytes = file_get_contents($first->jobPath.'/'.$name);
    file_put_contents($first->jobPath.'/'.$name, $bytes.'changed');
    resolutionReject(fn () => $engine->pageResolution($base, 1, 2), 'cache hit ignored changed resolution receipt or PNG');
    file_put_contents($first->jobPath.'/'.$name, $bytes);
}
$forged = $first->receipt;
$forged['width']++;
resolutionReject(fn () => (new PreviewResolutionResult($base, $first->jobPath, $forged, $first->receiptIdentity))->pageBytes(), 'forged in-memory resolution accepted');
$lock = fopen($root.'/preview-resolution-cache/cache.lock', 'c+b');
flock($lock, LOCK_EX | LOCK_NB);
resolutionReject(fn () => $engine->pageResolution($base, 1, 2), 'concurrent cache native work accepted');
flock($lock, LOCK_UN);
fclose($lock);
foreach (['--wrong-probe', '--duplicate-probe', '--wrong-dimensions', '--wrong-generation', '--wrong-page', '--extra-output', '--duplicate-result', '--stderr', '--timeout'] as $flag) {
    $cache = new PreviewResolutionCache($root.'/failure-'.substr($flag, 2));
    $candidate = new PreviewEngine([...$command, $flag], $root, 1);
    resolutionReject(fn () => $candidate->pageResolution($base, 1, 2, $cache), 'invalid native resolution was published: '.$flag);
}
$entryBytes = filesize($first->jobPath.'/resolution.json') + filesize($first->jobPath.'/output/page-0001.png');
$small = new PreviewResolutionCache($root.'/small-cache', $entryBytes + 50);
$evicted = $engine->pageResolution($base, 1, 2, $small);
$replacement = $engine->pageResolution($base, 2, 2, $small);
resolutionNeed(! is_dir($evicted->jobPath) && is_dir($replacement->jobPath), 'byte budget did not evict old resolution');
resolutionReject(fn () => $evicted->pageBytes(), 'evicted resolution still served');
$tiny = new PreviewResolutionCache($root.'/tiny-cache', 1);
resolutionReject(fn () => $engine->pageResolution($base, 1, 2, $tiny), 'entry larger than cache budget accepted');
resolutionNeed(array_values(array_diff(scandir($root.'/tiny-cache'), ['.', '..'])) === ['cache.lock'], 'failed oversized cache entry was retained');
$abandoned = $root.'/preview-resolution-cache/pending-'.str_repeat('a', 32);
mkdir($abandoned, 0700);
mkdir($abandoned.'/input', 0700);
mkdir($abandoned.'/input/resources', 0700);
mkdir($abandoned.'/output', 0700);
file_put_contents($abandoned.'/input/bundle.json', 'interrupted input');
file_put_contents($abandoned.'/input/resources/'.str_repeat('c', 64), 'interrupted resource');
file_put_contents($abandoned.'/output/page-0001.png', 'interrupted output');
$engine->pageResolution($base, 1, 2);
resolutionNeed(! file_exists($abandoned), 'abandoned owned staging tree poisoned the cache');
$nativeStage = $root.'/preview-resolution-cache/.pliego-preview-stage-'.str_repeat('d', 32);
mkdir($nativeStage, 0700);
mkdir($nativeStage.'/output', 0700);
file_put_contents($nativeStage.'/output/page-0001.png', 'interrupted native publication');
$engine->pageResolution($base, 1, 2);
resolutionNeed(! file_exists($nativeStage), 'abandoned native publication stage poisoned the cache');
mkdir($abandoned, 0700);
file_put_contents($abandoned.'/application.txt', 'not SDK-owned');
resolutionReject(fn () => $engine->pageResolution($base, 1, 2), 'arbitrary pending tree accepted for cleanup');
resolutionNeed(file_get_contents($abandoned.'/application.txt') === 'not SDK-owned', 'cleanup deleted an unknown application file');
unlink($abandoned.'/application.txt');
rmdir($abandoned);
$insecure = $root.'/insecure-cache';
Api2InputJob::createPrivateRuntimeRoot($insecure);
if (PHP_OS_FAMILY === 'Windows') {
    $output = tmpfile();
    $process = proc_open([getenv('SystemRoot').'/System32/icacls.exe', $insecure, '/grant', '*S-1-1-0:(OI)(CI)RX', '/q'], [0 => ['pipe', 'r'], 1 => $output, 2 => $output], $pipes, options: ['bypass_shell' => true]);
    fclose($pipes[0]);
    resolutionNeed(is_resource($process) && proc_close($process) === 0, 'cannot set insecure DACL test control');
    fclose($output);
} else {
    chmod($insecure, 0777);
}
resolutionReject(fn () => $engine->pageResolution($base, 1, 2, new PreviewResolutionCache($insecure)), 'existing public cache directory accepted');
$review->assertCurrent();
resolutionNeed($review->result() === $base->document && $base->document->bytes() === $pdf, 'zoom changed reviewed document or frozen PDF');
echo "Resolution SDK: canonical transport, scales, page/cache identity, endpoint, mutation, eviction, lock, failure and original review passed (fixture pixels only).\n";
