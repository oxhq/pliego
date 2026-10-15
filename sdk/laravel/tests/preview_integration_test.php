<?php

declare(strict_types=1);

use Illuminate\Config\Repository;
use Illuminate\Filesystem\FilesystemServiceProvider;
use Illuminate\Foundation\Application;
use Illuminate\View\ViewServiceProvider;
use Pliego\Laravel\DocumentFactory;
use Pliego\Laravel\PliegoServiceProvider;
use Pliego\Php\DocumentEngine;
use Pliego\Php\PreviewEngine;
use Pliego\Php\RenderResult;

// Framework/protocol wiring only; the fake native process proves no pixel fidelity.
$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
$loader = require is_string($autoload) && $autoload !== '' ? $autoload : dirname(__DIR__).'/vendor/autoload.php';
$sourceRoot = getenv('PLIEGO_TEST_SOURCE_ROOT');
if (is_string($sourceRoot) && $sourceRoot !== '') {
    $sourceRoot = realpath($sourceRoot);
    if (! is_string($sourceRoot) || ! is_file($sourceRoot.'/sdk/laravel/src/DocumentFactory.php')
        || ! is_file($sourceRoot.'/sdk/php/src/PreviewEngine.php')
    ) {
        throw new RuntimeException('PLIEGO_TEST_SOURCE_ROOT must identify a Pliego source checkout');
    }
    $loader->setPsr4('Pliego\\Laravel\\', $sourceRoot.'/sdk/laravel/src');
    $loader->setPsr4('Pliego\\Php\\', $sourceRoot.'/sdk/php/src');
}

function previewIntegrationNeed(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

$root = sys_get_temp_dir().'/pliego-preview-integration-'.bin2hex(random_bytes(8));
foreach (['bootstrap/cache', 'resources/views', 'storage/framework/views', 'storage/app', 'source'] as $path) {
    mkdir($root.'/'.$path, 0700, true);
}
try {
    $app = new Application($root);
    $app->instance('config', new Repository([
        'app' => ['env' => 'testing', 'locale' => 'en'],
        'view' => ['paths' => [$root.'/resources/views'], 'compiled' => $root.'/storage/framework/views'],
        'filesystems' => ['default' => 'local', 'disks' => ['local' => ['driver' => 'local', 'root' => $root.'/stored']]],
        'pliego' => ['binary' => PHP_BINARY, 'work_dir' => $root.'/jobs', 'preview_work_dir' => $root.'/storage/app/previews'],
    ]));
    $app->register(FilesystemServiceProvider::class);
    $app->register(ViewServiceProvider::class);
    $app->register(PliegoServiceProvider::class);
    $app->instance(DocumentEngine::class, new DocumentEngine([PHP_BINARY, __DIR__.'/fake_api2.php'], $root.'/jobs'));
    $app['config']->set('pliego.preview_work_dir', 'invalid-relative-preview-root');
    $factory = $app->make(DocumentFactory::class);
    previewIntegrationNeed(! $app->resolved(PreviewEngine::class), 'factory eagerly resolved preview');
    file_put_contents($root.'/resources/views/plain.blade.php', '<p>Render-only compatibility</p>');
    $factory->view('plain')->render();
    $renderJobsBefore = glob($root.'/jobs/*');
    previewIntegrationNeed(count($renderJobsBefore) === 1, 'render-only compatibility failed');
    $app['config']->set('pliego.preview_work_dir', $root.'/storage/app/previews');
    $providerEngine = $app->make(PreviewEngine::class);
    previewIntegrationNeed($providerEngine === $app->make(PreviewEngine::class), 'preview binding not singleton');
    $reflection = new ReflectionClass($providerEngine);
    $fakePreview = dirname($reflection->getFileName(), 2).'/tests/fake_preview.php';
    previewIntegrationNeed(is_file($fakePreview), 'installed PHP package preview fixture missing');
    previewIntegrationNeed($reflection->getProperty('command')->getValue($providerEngine) === [PHP_BINARY], 'provider lost shared runtime binary');
    previewIntegrationNeed($reflection->getProperty('timeoutSeconds')->getValue($providerEngine) === 180, 'preview deadline default differs');
    previewIntegrationNeed(is_dir($root.'/storage/app/previews'), 'provider did not provision preview root');
    previewIntegrationNeed(realpath($root.'/jobs') !== realpath($root.'/storage/app/previews'), 'preview root shares render root');
    // Substitute only process transport; keep provider factory and real view/filesystem bindings.
    $app->instance(PreviewEngine::class, new PreviewEngine([PHP_BINARY, $fakePreview], $root.'/storage/app/previews'));
    $descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
    $pdf = '%PDF-test frozen';
    $scene = '{"schema":"pliego.document-scene","version":2,"pages":[{"size_app_units":{"width":60,"height":60}}]}'."\n";
    $pdfD = $descriptor('document.pdf', $pdf, 'application/pdf');
    $sceneD = $descriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
    $bundle = json_encode(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => [$pdfD, $sceneD]], JSON_UNESCAPED_SLASHES)."\n";
    foreach (['document.pdf' => $pdf, 'scene.json' => $scene, 'bundle.json' => $bundle] as $path => $bytes) {
        file_put_contents($root.'/source/'.$path, $bytes);
    }
    $engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
    $metadata = ['engine' => $engine, 'delivery' => ['pdf' => $pdfD, 'scene' => $sceneD, 'bundle' => $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json')]];
    $result = new RenderResult($root.'/source/document.pdf', $root, $root, $metadata);
    $app->forgetInstance(PreviewEngine::class);
    $app['config']->set('pliego.preview_work_dir', 'invalid-relative-preview-root');
    $rejected = false;
    try {
        $factory->previewResult($result);
    } catch (RuntimeException) {
        $rejected = true;
    }
    previewIntegrationNeed($rejected, 'invalid preview configuration accepted');
    $app->instance(PreviewEngine::class, new PreviewEngine([PHP_BINARY, $fakePreview], $root.'/storage/app/previews'));
    $pending = $factory->view('missing-must-not-render')->pageSize('invalid')->asset('missing.png', '/missing');
    $preview = $pending->previewResult($result);
    previewIntegrationNeed($preview->approve()->result() === $result, 'pending lost explicit generation');
    previewIntegrationNeed(count(glob($root.'/storage/app/previews/preview-*')) === 1, 'pending did not make exactly one preview');
    previewIntegrationNeed($factory->previewResult($result)->approve()->result() === $result, 'factory lost explicit generation');
    foreach (['wrong-engine', 'tampered-source'] as $mode) {
        $before = glob($root.'/storage/app/previews/preview-*');
        $candidate = $result;
        if ($mode === 'wrong-engine') {
            $bad = $metadata;
            $bad['engine']['source_commit'] = 'other';
            $candidate = new RenderResult($result->pdfPath, $root, $root, $bad);
        } else {
            file_put_contents($result->pdfPath, 'tampered');
        }
        $rejected = false;
        try {
            $pending->previewResult($candidate);
        } catch (RuntimeException) {
            $rejected = true;
        }
        previewIntegrationNeed($rejected && glob($root.'/storage/app/previews/preview-*') === $before, $mode.' accepted or staged a preview');
    }
    previewIntegrationNeed(glob($root.'/jobs/*') === $renderJobsBefore, 'preview rendered a job');
    echo "Laravel preview integration: provider/runtime/config, render-only compatibility, pending/factory retained-result replay, mutation isolation and rejection passed; zero additional renders.\n";
} finally {
    $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
    foreach ($iterator as $entry) {
        $entry->isDir() && ! $entry->isLink() ? rmdir($entry->getPathname()) : unlink($entry->getPathname());
    }
    rmdir($root);
}
