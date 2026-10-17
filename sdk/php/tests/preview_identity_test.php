<?php

declare(strict_types=1);

use Pliego\Php\Internal\PreviewRetentionLock;
use Pliego\Php\PreviewEngine;
use Pliego\Php\PreviewResult;
use Pliego\Php\RenderResult;

spl_autoload_register(static function (string $class): void {
    if (str_starts_with($class, 'Pliego\\Php\\')) {
        require dirname(__DIR__).'/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
    }
});

$root = sys_get_temp_dir().'/pliego-preview-identity-'.bin2hex(random_bytes(8));
mkdir($root, 0700);
$descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
$pdf = '%PDF-test frozen';
$scene = '{"schema":"pliego.document-scene","version":2,"pages":[{"size_app_units":{"width":60,"height":60}}]}'."\n";
$pdfD = $descriptor('document.pdf', $pdf, 'application/pdf');
$sceneD = $descriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
$bundle = json_encode(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => [$pdfD, $sceneD]], JSON_UNESCAPED_SLASHES)."\n";
$bundleD = $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json');
file_put_contents($root.'/document.pdf', $pdf);
file_put_contents($root.'/scene.json', $scene);
file_put_contents($root.'/bundle.json', $bundle);
$engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
$result = new RenderResult($root.'/document.pdf', $root, $root, ['engine' => $engine, 'delivery' => ['pdf' => $pdfD, 'scene' => $sceneD, 'bundle' => $bundleD]]);
if (in_array('--transport', $argv, true)) {
    $nativeFixture = (new PreviewEngine([PHP_BINARY, __DIR__.'/fake_preview.php'], $root))->preview($result);
    $nativeFixture->approve()->assertCurrent($result);
    unlink($nativeFixture->jobPath.'/output/page-0001.png');
    rmdir($nativeFixture->jobPath.'/output');
    unlink($nativeFixture->jobPath.'/preview.json');
    foreach (['document.pdf', 'scene.json', 'bundle.json'] as $file) {
        unlink($nativeFixture->jobPath.'/input/'.$file);
    }
    rmdir($nativeFixture->jobPath.'/input');
    rmdir($nativeFixture->jobPath);
    foreach (['--duplicate-probe', '--duplicate-result'] as $flag) {
        try {
            (new PreviewEngine([PHP_BINARY, __DIR__.'/fake_preview.php', $flag], $root))->preview($result);
            throw new RuntimeException('duplicate key accepted');
        } catch (UnexpectedValueException) { /* canonical frame rejection */
        }
    }
    $sourceBefore = PreviewEngine::assertSource($result);
    foreach (['--timeout', '--stderr', '--oversize'] as $flag) {
        $jobsBefore = glob($root.'/preview-*') ?: [];
        $envelopesBefore = glob($root.'/'.PreviewRetentionLock::GENERATION_PREFIX.'*') ?: [];
        $recordsBefore = glob($root.'/'.PreviewRetentionLock::RECORD_PREFIX.'*') ?: [];
        $started = hrtime(true);
        $rejected = false;
        try {
            (new PreviewEngine([PHP_BINARY, __DIR__.'/fake_preview.php', $flag], $root, 1))->preview($result);
        } catch (RuntimeException $error) {
            $expected = $flag === '--stderr' ? 'native preview failed' : 'transport budget';
            if (! str_contains($error->getMessage(), $expected)) {
                throw $error;
            }
            $rejected = true;
        }
        if (! $rejected) {
            throw new RuntimeException("{$flag} returned a PreviewResult");
        }
        $elapsed = (hrtime(true) - $started) / 1000000000;
        // Probe deadline is separate. A generous ceiling detects hangs while
        // accommodating Windows ACL setup; the worker itself sleeps two seconds.
        if ($elapsed > 10) {
            throw new RuntimeException("{$flag} exceeded bounded host duration");
        }
        $created = array_values(array_diff(glob($root.'/preview-*') ?: [], $jobsBefore));
        $envelopes = array_values(array_diff(glob($root.'/'.PreviewRetentionLock::GENERATION_PREFIX.'*') ?: [], $envelopesBefore));
        $records = array_values(array_diff(glob($root.'/'.PreviewRetentionLock::RECORD_PREFIX.'*') ?: [], $recordsBefore));
        if ($created !== [] || count($envelopes) !== 1 || count($records) !== 1) {
            throw new RuntimeException("{$flag} did not retain exactly one private failed generation without public output");
        }
        $id = substr(basename($records[0]), strlen(PreviewRetentionLock::RECORD_PREFIX));
        $expectedEnvelope = $root.'/'.PreviewRetentionLock::GENERATION_PREFIX.$id;
        $public = $root.'/preview-'.$id;
        $failedJob = $envelopes[0].'/runtime';
        if (preg_match('/^[0-9a-f]{32}$/D', $id) !== 1
            || realpath($envelopes[0]) !== realpath($expectedEnvelope)
            || PreviewRetentionLock::status($records[0]) !== 'failure'
            || ! is_dir($failedJob)
            || file_exists($public) || is_link($public)
            || file_exists($failedJob.'/preview.json') || is_link($failedJob.'/preview.json')
        ) {
            throw new RuntimeException("{$flag} retained an invalid failure enrollment or published a successful preview receipt");
        }
        if ($flag === '--timeout' && (file_exists($failedJob.'/output') || is_link($failedJob.'/output'))) {
            throw new RuntimeException('timed out worker reached output publication');
        }
        if (PreviewEngine::assertSource($result) !== $sourceBefore || $result->bytes() !== $pdf) {
            throw new RuntimeException("{$flag} changed retained generation");
        }
        echo "{$flag} rejected; retained generation unchanged\n";
    }
}
$pages = $root.'/output';
mkdir($pages);
$png = base64_decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jT9kAAAAASUVORK5CYII=');
$page = $descriptor('output/page-0001.png', $png, 'image/png');
file_put_contents($root.'/'.$page['path'], $png);
$receipt = ['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $engine, 'source' => ['bundle' => $bundleD, 'scene' => $sceneD, 'pdf' => $pdfD], 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96, 'pages' => [$page]];
$json = json_encode($receipt, JSON_UNESCAPED_SLASHES)."\n";
file_put_contents($root.'/preview.json', $json);
$preview = new PreviewResult($result, $root, $receipt, 'sha256:'.hash('sha256', $json));
$review = $preview->approve();
$review->assertCurrent($result);
if ($preview->pageBytes(1) !== $png) {
    throw new RuntimeException('page serving changed verified PNG bytes');
}
foreach ([0, 2] as $number) {
    try {
        $preview->pageBytes($number);
        throw new RuntimeException('invalid page number accepted');
    } catch (InvalidArgumentException) { /* one-based bounded page access */
    }
}
$reject = static function (callable $operation): void {
    try {
        $operation();
    } catch (RuntimeException) {
        return;
    } throw new RuntimeException('mutation accepted');
};
foreach (['source', 'engine', 'renderer', 'unknown_page_member', 'page_path', 'profile', 'unknown_receipt_member'] as $field) {
    $forged = $receipt;
    if ($field === 'source') {
        $forged['source']['bundle']['sha256'] = 'sha256:'.str_repeat('b', 64);
    } elseif ($field === 'engine') {
        $forged['engine']['source_commit'] = 'forged';
    } elseif ($field === 'renderer') {
        $forged['renderer'] = 'pdf-reader';
    } elseif ($field === 'unknown_page_member') {
        $forged['pages'][0]['unknown'] = true;
    } elseif ($field === 'page_path') {
        $forged['pages'][0]['path'] = 'output/../output/page-0001.png';
    } elseif ($field === 'profile') {
        $forged['scale'] = 2;
    } else {
        $forged['unknown'] = true;
    }
    // Both a forged in-memory value with genuine disk bytes, and matching
    // forged disk bytes must fail: the wrapper is publicly constructible.
    $reject(fn () => (new PreviewResult($result, $root, $forged, 'sha256:'.hash('sha256', $json)))->approve());
    $forgedJson = json_encode($forged, JSON_UNESCAPED_SLASHES)."\n";
    file_put_contents($root.'/preview.json', $forgedJson);
    $reject(fn () => (new PreviewResult($result, $root, $forged, 'sha256:'.hash('sha256', $forgedJson)))->approve());
    file_put_contents($root.'/preview.json', $json);
}
$oversized = str_repeat('x', 1048577);
file_put_contents($root.'/preview.json', $oversized);
$reject(fn () => (new PreviewResult($result, $root, $receipt, 'sha256:'.hash('sha256', $oversized)))->approve());
file_put_contents($root.'/preview.json', $json);
file_put_contents($pages.'/extra.png', $png);
$reject(fn () => $review->assertCurrent());
unlink($pages.'/extra.png');
file_put_contents($root.'/document.pdf', $pdf.'x');
$reject(fn () => $review->assertCurrent());
file_put_contents($root.'/document.pdf', $pdf);
file_put_contents($root.'/scene.json', $scene.'x');
$reject(fn () => $review->assertCurrent());
file_put_contents($root.'/scene.json', $scene);
file_put_contents($root.'/'.$page['path'], $png.'x');
$reject(fn () => $review->assertCurrent());
file_put_contents($root.'/'.$page['path'], $png);
file_put_contents($root.'/preview.json', $json.'x');
$reject(fn () => $review->assertCurrent());
file_put_contents($root.'/preview.json', $json);
$other = new RenderResult($root.'/document.pdf', $root, $root, $result->metadata);
$reject(fn () => $review->assertCurrent($other));
// Preserve successful and rejected transport evidence, including enrolled
// private envelopes. Cleanup is an explicit retention operation, not part of
// this identity/tamper gate.
echo "preview identity tests passed (snapshot/tamper only; no native parity); evidence retained at {$root}\n";
