<?php

declare(strict_types=1);

use Illuminate\Config\Repository;
use Illuminate\Filesystem\FilesystemServiceProvider;
use Illuminate\Foundation\Application;
use Illuminate\View\ViewServiceProvider;
use Pliego\Laravel\DocumentFactory;
use Pliego\Laravel\Facades\Document;
use Pliego\Laravel\PliegoServiceProvider;
use Pliego\Php\DocumentEngine;
use Pliego\Php\PreviewEngine;
use Pliego\Php\RenderResult;

// Framework and protocol wiring only; no native pixels or document generation.
$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
$loader = require is_string($autoload) && $autoload !== '' ? $autoload : dirname(__DIR__).'/vendor/autoload.php';
$source = getenv('PLIEGO_TEST_SOURCE_ROOT');
if (is_string($source) && $source !== '') {
    $source = realpath($source);
    if (! is_string($source) || ! is_file($source.'/sdk/php/src/PreviewResolutionResult.php')) {
        throw new RuntimeException('invalid explicit SDK source root');
    }
    $loader->setPsr4('Pliego\\Laravel\\', $source.'/sdk/laravel/src');
    $loader->setPsr4('Pliego\\Php\\', $source.'/sdk/php/src');
}
$root = sys_get_temp_dir().'/pliego-resolution-laravel-'.bin2hex(random_bytes(8));
foreach (['bootstrap/cache', 'resources/views', 'storage/framework/views', 'storage/app', 'source', 'previews'] as $path) {
    mkdir($root.'/'.$path, 0700, true);
}
try {
    $app = new Application($root);
    $app->instance('config', new Repository([
        'app' => ['env' => 'testing', 'locale' => 'en'],
        'view' => ['paths' => [$root.'/resources/views'], 'compiled' => $root.'/storage/framework/views'],
        'filesystems' => ['default' => 'local', 'disks' => ['local' => ['driver' => 'local', 'root' => $root.'/stored']]],
        'pliego' => ['binary' => PHP_BINARY, 'work_dir' => $root.'/jobs', 'preview_work_dir' => $root.'/previews'],
    ]));
    $app->register(FilesystemServiceProvider::class);
    $app->register(ViewServiceProvider::class);
    $app->register(PliegoServiceProvider::class);
    $app->instance(DocumentEngine::class, new DocumentEngine([PHP_BINARY, __DIR__.'/fake_api2.php'], $root.'/jobs'));
    $factory = $app->make(DocumentFactory::class);
    $descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
    $pdf = '%PDF-laravel resolution frozen';
    $scene = '{"schema":"pliego.document-scene","version":2,"pages":[{"size_app_units":{"width":60,"height":60}}]}'."\n";
    $pdfD = $descriptor('document.pdf', $pdf, 'application/pdf');
    $sceneD = $descriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
    $bundle = json_encode(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => [$pdfD, $sceneD]], JSON_UNESCAPED_SLASHES)."\n";
    foreach (['document.pdf' => $pdf, 'scene.json' => $scene, 'bundle.json' => $bundle] as $path => $bytes) {
        file_put_contents($root.'/source/'.$path, $bytes);
    }
    $engineIdentity = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
    $result = new RenderResult($root.'/source/document.pdf', $root, $root, ['engine' => $engineIdentity, 'delivery' => ['pdf' => $pdfD, 'scene' => $sceneD, 'bundle' => $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json')]]);
    $phpSource = dirname((new ReflectionClass(PreviewEngine::class))->getFileName(), 2);
    $base = (new PreviewEngine([PHP_BINARY, $phpSource.'/tests/fake_preview.php'], $root.'/previews'))->preview($result);
    $review = $base->approve();
    $log = $root.'/resolution.log';
    $app->instance(PreviewEngine::class, new PreviewEngine([PHP_BINARY, $phpSource.'/tests/fake_preview_resolution.php', '--log='.$log], $root.'/previews'));
    $pending = $factory->view('must-not-render')->pageSize('invalid')->asset('missing.png', '/missing');
    $native = $pending->previewPageResolution($base, 1, 3);
    $again = $factory->previewPageResolution($base, 1, 3);
    if ($native->receipt['width'] !== 3 || $native->receipt['height'] !== 3 || $native->receipt['dpi'] !== 288 || $again->jobPath !== $native->jobPath) {
        throw new RuntimeException('Laravel native page resolution or cache identity differs');
    }
    $request = ['bundle_sha256' => $result->deliveryIdentity, 'base_preview_sha256' => $base->receiptIdentity, 'page' => '1', 'scale' => '3'];
    $response = json_decode($factory->previewResolutionResponse($base, $request), true, flags: JSON_THROW_ON_ERROR);
    if (base64_decode($response['png_base64'], true) !== $native->pageBytes() || $pending->previewResolutionResponse($base, $request) !== $factory->previewResolutionResponse($base, $request)) {
        throw new RuntimeException('Laravel endpoint helper lost verified native bytes');
    }
    Document::setFacadeApplication($app);
    if (Document::previewPageResolution($base, 1, 3)->jobPath !== $native->jobPath || count(file($log)) !== 1 || glob($root.'/jobs/*') !== []) {
        throw new RuntimeException('Laravel replay rendered again or facade bypassed cache');
    }
    $review->assertCurrent($result);
    if ($result->bytes() !== $pdf) {
        throw new RuntimeException('resolution changed frozen PDF');
    }
    echo "Laravel resolution: factory, pending, facade and endpoint preserve retained review/PDF and share one cached page request; zero document renders.\n";
} finally {
    $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
    foreach ($iterator as $file) {
        $file->isDir() && ! $file->isLink() ? rmdir($file->getPathname()) : unlink($file->getPathname());
    }
    rmdir($root);
}
