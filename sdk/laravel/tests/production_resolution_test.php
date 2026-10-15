<?php

declare(strict_types=1);

/** Real-native continuation of production_review_test.php; never renders another document. */
use Illuminate\Config\Repository;
use Illuminate\Filesystem\FilesystemServiceProvider;
use Illuminate\Foundation\Application;
use Illuminate\View\ViewServiceProvider;
use Pliego\Laravel\DocumentFactory;
use Pliego\Laravel\PliegoServiceProvider;
use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\PreviewEngine;
use Pliego\Php\PreviewResolutionCache;
use Pliego\Php\PreviewResult;
use Pliego\Php\PreviewViewer;
use Pliego\Php\RenderResult;

function resolutionExpect(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function resolutionInventory(string $root): array
{
    $files = [];
    foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS)) as $file) {
        resolutionExpect(! $file->isLink() && $file->isFile(), 'unexpected evidence entry');
        $files[substr($file->getPathname(), strlen($root) + 1)] = hash_file('sha256', $file->getPathname());
    }
    ksort($files);

    return $files;
}

if ($argc !== 4) {
    throw new RuntimeException('Supply native executable, passed production-review gate.json and fresh output directory');
}
$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
resolutionExpect(is_string($autoload) && is_file($autoload), 'installed consumer autoload required');
resolutionExpect(! getenv('PLIEGO_TEST_SOURCE_ROOT'), 'this gate requires installed SDK bytes');
require $autoload;
$native = realpath($argv[1]);
$gatePath = realpath($argv[2]);
resolutionExpect(is_string($native) && is_string($gatePath), 'native and retained gate required');
$gate = json_decode(file_get_contents($gatePath), true, flags: JSON_THROW_ON_ERROR);
resolutionExpect(($gate['status'] ?? null) === 'passed-bounded-functional-gate', 'base product gate did not pass');
resolutionExpect(($gate['native']['sha256'] ?? null) === 'sha256:'.hash_file('sha256', $native), 'base generation uses different native bytes');
$root = $argv[3];
resolutionExpect(! file_exists($root) && ! is_link($root) && is_dir(dirname($root)), 'fresh output under existing parent required');
Api2InputJob::createPrivateRuntimeRoot($root);
$job = $gate['generation']['job'];
$delivery = $job.'/runtime/delivery';
$document = new RenderResult($delivery.'/document.pdf', $delivery, $job.'/input', $gate['generation']['metadata'], jobPath: $job);
$base = new PreviewResult($document, $gate['preview']['job'], $gate['preview']['receipt'], $gate['preview']['identity']);
$base->assertCurrent();
$review = $base->approve();
$sourceBefore = resolutionInventory($delivery);
$previewBefore = resolutionInventory($base->jobPath);
$originalJobs = glob(dirname($job).'/*', GLOB_ONLYDIR);
$originalPdf = $document->metadata['delivery']['pdf']['sha256'];
foreach (['bootstrap/cache', 'resources/views', 'storage/framework/views', 'storage/app', 'previews'] as $path) {
    resolutionExpect(mkdir($root.'/'.$path, 0700, true), 'cannot create fixture directory');
}
$app = new Application($root);
$app->instance('config', new Repository([
    'app' => ['env' => 'testing', 'locale' => 'en'],
    'view' => ['paths' => [$root.'/resources/views'], 'compiled' => $root.'/storage/framework/views'],
    'filesystems' => ['default' => 'proof', 'disks' => ['proof' => ['driver' => 'local', 'root' => $root.'/stored']]],
    'pliego' => ['binary' => $native, 'work_dir' => $root.'/jobs', 'preview_work_dir' => $root.'/previews'],
]));
$app->register(FilesystemServiceProvider::class);
$app->register(ViewServiceProvider::class);
$app->register(PliegoServiceProvider::class);
$factory = $app->make(DocumentFactory::class);
$pending = $factory->view('must-not-render')->pageSize('invalid-after-review')->asset('missing.png', '/missing');
$cache = new PreviewResolutionCache($root.'/page-cache');
$results = [];
foreach ([[1, 2], [1, 3], [1, 4], [2, 2], [2, 4]] as [$page, $scale]) {
    $result = $pending->previewPageResolution($base, $page, $scale, $cache);
    $png = $result->pageBytes();
    $results[] = ['receipt' => $result->receipt, 'identity' => $result->receiptIdentity, 'job' => $result->jobPath];
    resolutionExpect(file_put_contents($root.'/page-'.$page.'-scale-'.$scale.'.png', $png) === strlen($png), 'cannot retain native PNG');
}
$again = $factory->previewPageResolution($base, 1, 4, $cache);
resolutionExpect($again->jobPath === $results[2]['job'], 'same request did not reuse verified native cache');
$query = ['bundle_sha256' => $document->deliveryIdentity, 'base_preview_sha256' => $base->receiptIdentity, 'page' => '1', 'scale' => '4'];
$response = json_decode($pending->previewResolutionResponse($base, $query, $cache), true, flags: JSON_THROW_ON_ERROR);
resolutionExpect(base64_decode($response['png_base64'], true) === $again->pageBytes(), 'endpoint changed verified PNG');
file_put_contents($root.'/viewer.html', PreviewViewer::html($base, 'Retained native resolution', '/preview/native-detail'));
$stored = $pending->storeVerifiedResult($review->result(), 'reviewed-after-zoom.pdf');
resolutionExpect($stored->readbackVerified && 'sha256:'.hash_file('sha256', $root.'/stored/reviewed-after-zoom.pdf') === $originalPdf, 'storage changed reviewed PDF');
$download = $pending->downloadResult($review->result(), 'reviewed-after-zoom.pdf');
ob_start();
try {
    $download->sendContent();
    $downloaded = ob_get_contents();
} finally {
    ob_end_clean();
}
resolutionExpect(is_string($downloaded) && 'sha256:'.hash('sha256', $downloaded) === $originalPdf, 'download changed reviewed PDF');
file_put_contents($root.'/downloaded.pdf', $downloaded);
$review->assertCurrent($document);
resolutionExpect(resolutionInventory($delivery) === $sourceBefore && resolutionInventory($base->jobPath) === $previewBefore, 'zoom changed source or original preview evidence');
resolutionExpect(glob(dirname($job).'/*', GLOB_ONLYDIR) === $originalJobs && (glob($root.'/jobs/*', GLOB_ONLYDIR) ?: []) === [], 'zoom or delivery rendered another document');
$report = ['schema' => 'pliego.production-resolution-gate', 'version' => 1, 'status' => 'passed',
    'native' => ['path' => $native, 'sha256' => 'sha256:'.hash_file('sha256', $native)],
    'base_gate' => ['path' => $gatePath, 'sha256' => 'sha256:'.hash_file('sha256', $gatePath)],
    'base_preview_identity' => $base->receiptIdentity, 'generation_identity' => $document->deliveryIdentity,
    'original_pdf_sha256' => $originalPdf, 'additional_document_renders' => 0, 'source_and_base_preview_unchanged' => true,
    'verified_storage_readback' => true, 'download_sha256' => 'sha256:'.hash('sha256', $downloaded),
    'results' => $results, 'cache_hit_job' => $again->jobPath,
    'classes' => array_map(static fn (string $class): string => (new ReflectionClass($class))->getFileName(), [DocumentFactory::class, PreviewEngine::class, PreviewViewer::class]),
    'scope' => 'Installed SDK, retained real Blade generation, native page replay, cache/endpoint, unchanged original review, verified same-PDF store/download. Browser paint and independent same-DPI fidelity are separate checks.'];
file_put_contents($root.'/gate.json', json_encode($report, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n");
file_put_contents($root.'/server.json', json_encode(['autoload' => $autoload, 'native' => $native, 'base_gate' => $gatePath, 'work' => $root.'/previews', 'cache' => $root.'/page-cache'], JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n");
echo "Installed native resolution: five native pages, verified cache/endpoint, zero document renders, unchanged review and identical stored/downloaded PDF.\n";
