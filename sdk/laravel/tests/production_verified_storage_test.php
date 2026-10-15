<?php

declare(strict_types=1);

/**
 * Installed-SDK retained-generation verified-storage check.
 * Usage: php production_verified_storage_test.php AUTOLOAD NATIVE RETAINED_GATE FRESH_EVIDENCE
 * Does not generate HTML/PDF or prove remote durability. Evidence is retained.
 */
use Illuminate\Config\Repository;
use Illuminate\Container\Container;
use Illuminate\Events\Dispatcher;
use Illuminate\Filesystem\Filesystem;
use Illuminate\Filesystem\FilesystemManager;
use Illuminate\View\Engines\EngineResolver;
use Illuminate\View\Factory;
use Illuminate\View\FileViewFinder;
use Pliego\Laravel\PendingDocument;
use Pliego\Laravel\StoredDocument;
use Pliego\Php\DocumentEngine;
use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\PreviewEngine;
use Pliego\Php\RenderOptions;
use Pliego\Php\RenderResult;

function verifiedProductionNeed(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function verifiedProductionDescriptor(string $path): array
{
    clearstatcache(true, $path);
    $stat = lstat($path);
    verifiedProductionNeed(is_array($stat) && ($stat['mode'] & 0170000) === 0100000
        && $stat['nlink'] === 1 && ! is_link($path), 'single-link regular file required');

    return ['path' => $path, 'bytes' => $stat['size'], 'sha256' => 'sha256:'.hash_file('sha256', $path)];
}

function verifiedProductionClosure(string $root, array $metadata): array
{
    $manifest = json_decode(file_get_contents($root.'/bundle.json'), true, 512, JSON_THROW_ON_ERROR);
    $entries = ['bundle.json' => $metadata['delivery']['bundle']];
    foreach ($manifest['entries'] as $entry) {
        $path = $entry['path'];
        verifiedProductionNeed(in_array($path, ['document.pdf', 'scene.json'], true)
            || preg_match('~^resources/[0-9a-f]{64}$~D', $path) === 1, 'unsafe closure path');
        verifiedProductionNeed(! isset($entries[$path]), 'duplicate closure path');
        $entries[$path] = $entry;
    }
    $result = [];
    foreach ($entries as $path => $entry) {
        $actual = verifiedProductionDescriptor($root.'/'.$path);
        verifiedProductionNeed($actual['bytes'] === $entry['bytes'] && $actual['sha256'] === $entry['sha256'], 'source closure differs');
        $result[$path] = $actual;
    }
    ksort($result);

    return $result;
}

function verifiedProductionWrite(string $path, string $bytes): void
{
    $stream = fopen($path, 'xb');
    verifiedProductionNeed(is_resource($stream), 'exclusive evidence write failed');
    try {
        verifiedProductionNeed(fwrite($stream, $bytes) === strlen($bytes), 'short evidence write');
    } finally {
        fclose($stream);
    }
}

if ($argc !== 5) {
    fwrite(STDERR, "Usage: php production_verified_storage_test.php AUTOLOAD NATIVE RETAINED_GATE FRESH_EVIDENCE\n");
    exit(64);
}
$autoload = realpath($argv[1]);
$native = realpath($argv[2]);
$gatePath = realpath($argv[3]);
$parent = realpath(dirname($argv[4]));
verifiedProductionNeed(is_string($autoload) && is_string($native) && is_string($gatePath) && is_string($parent), 'missing input');
$root = $parent.DIRECTORY_SEPARATOR.basename($argv[4]);
verifiedProductionNeed(! file_exists($root) && ! is_link($root), 'fresh evidence required');
require $autoload;
Api2InputJob::createPrivateRuntimeRoot($root);
$report = [
    'schema' => 'pliego.production-verified-storage-proof', 'version' => 1, 'status' => 'running',
    'test' => verifiedProductionDescriptor(__FILE__), 'autoload' => verifiedProductionDescriptor($autoload),
    'native' => verifiedProductionDescriptor($native), 'source_gate' => verifiedProductionDescriptor($gatePath),
    'scope' => 'Installed SDK, retained generation replay/review, local verified storage and independent readback/download. No new generation, remote durability, human visual acceptance or release qualification.',
];
try {
    $consumer = dirname(dirname($autoload));
    foreach ([PendingDocument::class, StoredDocument::class, RenderResult::class, PreviewEngine::class, DocumentEngine::class] as $class) {
        $path = (new ReflectionClass($class))->getFileName();
        verifiedProductionNeed(is_string($path) && str_starts_with(str_replace('\\', '/', $path), str_replace('\\', '/', $consumer.'/vendor/')), 'SDK class outside installed consumer');
        $report['installed_classes'][$class] = verifiedProductionDescriptor($path);
    }
    foreach (['composer.json', 'composer.lock', 'vendor/composer/installed.json'] as $path) {
        $report['consumer_files'][$path] = verifiedProductionDescriptor($consumer.'/'.$path);
    }
    $gate = json_decode(file_get_contents($gatePath), true, 512, JSON_THROW_ON_ERROR);
    verifiedProductionNeed($gate['schema'] === 'pliego.production-review-gate' && $gate['status'] === 'passed-bounded-functional-gate', 'retained gate failed');
    $metadata = $gate['generation']['metadata'];
    verifiedProductionNeed($metadata['status'] === 'success' && $metadata['engine'] === $gate['generation']['engine']
        && $metadata['engine']['runtime']['binary_sha256'] === $report['native']['sha256']
        && $metadata['delivery']['bundle']['sha256'] === $gate['generation']['identity'], 'generation/native binding differs');
    $job = $gate['generation']['job'];
    $delivery = $job.'/runtime/delivery';
    $before = verifiedProductionClosure($delivery, $metadata);
    $render = new RenderResult(
        $delivery.'/document.pdf', $job.'/runtime/diagnostics', $job.'/runtime/input', $metadata,
        jobPath: $job, runtimeJobPath: $job.'/runtime', deliveryPath: $delivery,
    );
    foreach (['previews', 'jobs', 'stored', 'views'] as $name) {
        Api2InputJob::createPrivateRuntimeRoot($root.'/'.$name);
    }
    $preview = (new PreviewEngine([$native], $root.'/previews', 30))->preview($render);
    $review = $preview->approve();
    $review->assertCurrent($render);
    verifiedProductionNeed($review->result() === $render, 'review lost original generation');

    $app = new Container;
    $app->instance('config', new Repository(['filesystems' => [
        'default' => 'private-local',
        'disks' => ['private-local' => ['driver' => 'local', 'root' => $root.'/stored', 'throw' => true, 'visibility' => 'private']],
    ]]));
    $filesystems = new FilesystemManager($app);
    $files = new Filesystem;
    $views = new Factory(new EngineResolver, new FileViewFinder($files, [$root.'/views']), new Dispatcher($app));
    $views->setContainer($app);
    $pending = new PendingDocument(
        $views, new DocumentEngine([$native], $root.'/jobs', 30, 30), new RenderOptions,
        'must-not-render-missing-view', [], $filesystems, 'private-local',
    );
    $pending->pageSize('invalid-must-not-render')->asset('missing.png', $root.'/missing.png');
    $name = 'reviewed-'.bin2hex(random_bytes(16)).'.pdf';
    $stored = $pending->storeVerifiedResult($review->result(), $name, options: ['visibility' => 'private']);
    verifiedProductionNeed($stored instanceof StoredDocument && $stored->readbackVerified === true
        && $stored->renderResult === $render && $stored->disk === 'private-local' && $stored->path === $name, 'verified result binding differs');

    $disk = $filesystems->disk('private-local');
    $readback = $disk->get($name);
    $pdf = $metadata['delivery']['pdf'];
    verifiedProductionNeed(is_string($readback) && strlen($readback) === $pdf['bytes']
        && 'sha256:'.hash('sha256', $readback) === $pdf['sha256'], 'independent readback differs');
    $response = $pending->downloadResult($review->result(), 'reviewed.pdf');
    ob_start();
    try {
        $response->sendContent();
        $download = ob_get_contents();
    } finally {
        ob_end_clean();
    }
    verifiedProductionNeed(is_string($download) && $download === $readback
        && $response->headers->get('Content-Type') === 'application/pdf'
        && $response->headers->get('Content-Length') === (string) $pdf['bytes'], 'download differs');
    verifiedProductionWrite($root.'/downloaded.pdf', $download);
    verifiedProductionNeed((glob($root.'/jobs/*') ?: []) === [], 'render job created');
    verifiedProductionNeed(verifiedProductionClosure($delivery, $metadata) === $before, 'original closure changed');
    verifiedProductionNeed(verifiedProductionDescriptor($native) === $report['native']
        && verifiedProductionDescriptor($gatePath) === $report['source_gate'], 'native/gate changed');
    $report['source_generation'] = [
        'engine' => $metadata['engine'], 'identity' => $render->deliveryIdentity,
        'original_job' => $job, 'delivery' => $metadata['delivery'], 'closure' => $before,
    ];
    $report['preview_receipt'] = $preview->receipt;
    $report['checks'] = [
        'readback_verified' => true,
        'independent_readback' => ['bytes' => strlen($readback), 'sha256' => 'sha256:'.hash('sha256', $readback)],
        'download' => verifiedProductionDescriptor($root.'/downloaded.pdf'),
        'stored' => verifiedProductionDescriptor($disk->path($name)), 'render_jobs' => 0,
        'original_delivery_unchanged' => true, 'native_unchanged' => true, 'source_gate_unchanged' => true,
    ];
    $report['status'] = 'passed';
} catch (Throwable $error) {
    $report['status'] = 'failed';
    $report['error'] = ['type' => $error::class, 'message' => $error->getMessage()];
}
verifiedProductionWrite($root.'/proof.json', json_encode($report, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n");
echo $report['status']."\n";
exit($report['status'] === 'passed' ? 0 : 1);
