<?php

declare(strict_types=1);

/**
 * Real native product gate, never a fake backend.
 * Usage: php production_review_test.php <native-executable> <fresh-evidence-dir> [Ahem.ttf] [--png-fixture MANIFEST]
 * PLIEGO_TEST_AUTOLOAD: existing installed consumer vendor/autoload.php (required).
 * PLIEGO_TEST_SOURCE_ROOT: optional explicit checkout mapping for development only.
 * No installs, live application boot, database, cleanup, or publication. Evidence is retained
 * on failure. A passing source-mapped run is not installed-package qualification.
 */

use Illuminate\Container\Container;
use Illuminate\Contracts\Filesystem\Factory as FilesystemFactory;
use Illuminate\Events\Dispatcher;
use Illuminate\Filesystem\Filesystem;
use Illuminate\Filesystem\FilesystemManager;
use Illuminate\Support\Arr;
use Illuminate\View\Compilers\BladeCompiler;
use Illuminate\View\Engines\CompilerEngine;
use Illuminate\View\Engines\EngineResolver;
use Illuminate\View\Factory;
use Illuminate\View\FileViewFinder;
use Pliego\Laravel\DocumentFactory;
use Pliego\Laravel\PendingDocument;
use Pliego\Php\DocumentEngine;
use Pliego\Php\PreviewEngine;
use Pliego\Php\PreviewResult;
use Pliego\Php\PreviewViewer;
use Pliego\Php\RenderOptions;
use Pliego\Php\RenderResult;
use Pliego\Php\ReviewedDocument;

function productExpect(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function productWrite(string $path, string $bytes): void
{
    productExpect(file_put_contents($path, $bytes) === strlen($bytes), "cannot retain {$path}");
}

function productDescriptor(string $path): array
{
    $bytes = filesize($path);
    $hash = hash_file('sha256', $path);
    productExpect(is_int($bytes) && is_string($hash), "cannot hash {$path}");

    return ['path' => $path, 'bytes' => $bytes, 'sha256' => 'sha256:'.$hash];
}

function productReject(callable $action, string $name, array &$checks): void
{
    try {
        $action();
    } catch (Throwable $error) {
        $checks[$name] = ['rejected' => true, 'type' => $error::class, 'message' => $error->getMessage()];

        return;
    }
    throw new RuntimeException("negative control unexpectedly succeeded: {$name}");
}

function productJobs(string $root): array
{
    $jobs = array_values(array_filter(glob($root.'/*') ?: [], 'is_dir'));
    sort($jobs);

    return $jobs;
}

// Refuse reuse before loading any application dependencies or spawning a process.
if (! in_array($argc, [3, 4, 6], true) || ($argc === 6 && $argv[4] !== '--png-fixture')) {
    fwrite(STDERR, "Usage: php production_review_test.php <native-executable> <fresh-evidence-dir> [Ahem.ttf] [--png-fixture MANIFEST]\n");
    exit(2);
}
$pngFixture = $argc === 6 ? $argv[5] : null;
$native = realpath($argv[1]);
productExpect(is_string($native) && is_file($native) && ! is_link($argv[1]), 'native executable must exist');
productExpect(preg_match('/\.(?:bat|cmd|php)$/i', $native) !== 1, 'gate requires the actual native executable');
$parent = realpath(dirname($argv[2]));
productExpect(is_string($parent) && is_dir($parent), 'evidence parent must already exist');
$name = basename($argv[2]);
productExpect($name !== '' && $name !== '.' && $name !== '..', 'invalid evidence directory');
$root = $parent.DIRECTORY_SEPARATOR.$name;
productExpect(! file_exists($root) && ! is_link($root), 'evidence directory must be fresh');
productExpect(mkdir($root, 0700), 'cannot create evidence directory');
$report = [
    'schema' => 'pliego.production-review-gate', 'version' => 1, 'status' => 'running',
    'started_utc' => gmdate(DATE_ATOM), 'native' => productDescriptor($native),
    'test' => productDescriptor(__FILE__), 'checks' => [],
    'scope' => 'One real controlled Blade generation, native scene replay, verified result reuse.',
    'expected_pdf_text' => ['REVIEW 42', 'SECOND PAGE'],
    // Authored CSS expectations, independent of capture/decoder/raster output.
    // Letter request margins 48 + section padding 20 place the first text at (68,68).
    'expected_pixel_anchors' => (object) [
        '1' => [
            ['name' => 'first-glyph', 'point' => [76, 76], 'rgb' => [23, 37, 84]],
            ['name' => 'red-fill', 'point' => [100, 124], 'rgb' => [220, 38, 38]],
            ['name' => 'border-top', 'point' => [100, 162], 'rgb' => [22, 101, 52]],
            ['name' => 'border-left', 'point' => [70, 185], 'rgb' => [22, 101, 52]],
            ['name' => 'border-right', 'point' => [254, 185], 'rgb' => [22, 101, 52]],
            ['name' => 'border-bottom', 'point' => [100, 214], 'rgb' => [22, 101, 52]],
        ],
        '2' => [
            ['name' => 'first-glyph', 'point' => [76, 76], 'rgb' => [23, 37, 84]],
            ['name' => 'blue-fill', 'point' => [100, 124], 'rgb' => [37, 99, 235]],
            ['name' => 'border-top', 'point' => [100, 162], 'rgb' => [22, 101, 52]],
            ['name' => 'border-left', 'point' => [70, 185], 'rgb' => [22, 101, 52]],
            ['name' => 'border-right', 'point' => [254, 185], 'rgb' => [22, 101, 52]],
            ['name' => 'border-bottom', 'point' => [100, 214], 'rgb' => [22, 101, 52]],
        ],
    ],
    'limits' => ['Automated approve() is a binding check, not human visual acceptance.',
        'PDF raster comparison, accessibility, public installation and cross-platform proof remain separate gates.'],
];

try {
    $autoload = getenv('PLIEGO_TEST_AUTOLOAD');
    productExpect(is_string($autoload) && is_file($autoload), 'PLIEGO_TEST_AUTOLOAD must name installed consumer dependencies');
    $report['autoload'] = productDescriptor(realpath($autoload));
    require $autoload;
    $source = getenv('PLIEGO_TEST_SOURCE_ROOT');
    if (is_string($source) && $source !== '') {
        $source = realpath($source);
        productExpect(is_string($source) && is_dir($source.'/sdk/php/src'), 'invalid source mapping root');
        spl_autoload_register(static function (string $class) use ($source): void {
            foreach (['Pliego\\Php\\' => '/sdk/php/src/', 'Pliego\\Laravel\\' => '/sdk/laravel/src/'] as $prefix => $directory) {
                if (str_starts_with($class, $prefix)) {
                    $file = $source.$directory.str_replace('\\', '/', substr($class, strlen($prefix))).'.php';
                    if (is_file($file)) {
                        require $file;
                    }

                    return;
                }
            }
        }, true, true);
    }
    $report['mode'] = is_string($source) && $source !== '' ? 'explicit-source-mapping-development' : 'installed-consumer';
    foreach ([DocumentFactory::class, DocumentEngine::class, PreviewEngine::class, PreviewResult::class,
        ReviewedDocument::class, RenderResult::class, PendingDocument::class, PreviewViewer::class] as $class) {
        $file = (new ReflectionClass($class))->getFileName();
        productExpect(is_string($file), "cannot locate {$class}");
        $report['sdk_files'][$class] = productDescriptor($file);
    }
    $consumer = dirname(dirname(realpath($autoload)));
    foreach (['composer.json', 'composer.lock', 'vendor/composer/installed.json'] as $relative) {
        if (is_file($consumer.'/'.$relative)) {
            $report['consumer_files'][$relative] = productDescriptor($consumer.'/'.$relative);
        }
    }
    $font = realpath($argv[3] ?? dirname(__DIR__, 3).'/ports/pliego/tests/fixtures/text-scene/Ahem.ttf');
    productExpect(is_string($font) && is_file($font), 'supply an existing Ahem.ttf fixture');
    foreach (['views', 'cache', 'jobs', 'previews', 'stored', 'assets', 'review-pages'] as $directory) {
        productExpect(mkdir($root.'/'.$directory, 0700), "cannot create {$directory}");
    }
    productExpect(copy($font, $root.'/assets/Ahem.ttf'), 'cannot retain Ahem font');
    $report['font'] = productDescriptor($root.'/assets/Ahem.ttf');
    // Use only admitted static paint; no host fonts, network, transforms, filters or JS.
    $blade = <<<'HTML'
<!doctype html><html lang="en"><head><meta charset="utf-8"><style>
@font-face { font-family: Ahem; src: url("Ahem.ttf"); }
html,body { margin:0; padding:0; font-family:Ahem; font-size:16px; color:#172554; }
.page { height:900px; padding-top:20px; box-sizing:border-box; } .second { break-before:page; page-break-before:always; }
.line { width:300px; height:32px; margin:0 20px 20px; }
.red { background:#dc2626; } .blue { background:#2563eb; }
.border { border:4px solid #166534; width:180px; height:48px; margin:0 20px 20px; }
p { margin:0 20px 20px; line-height:20px; }
</style></head><body><section class="page"><p>REVIEW {{ $number }}</p>
<div class="line red"></div><div class="border"></div></section>
<section class="page second"><p>SECOND PAGE</p><div class="line blue"></div><div class="border"></div></section>
</body></html>
HTML;
    $assets = ['Ahem.ttf' => $root.'/assets/Ahem.ttf'];
    $pngManifest = null;
    if ($pngFixture !== null) {
        $manifestPath = realpath($pngFixture);
        productExpect(is_string($manifestPath) && is_file($manifestPath), 'PNG fixture manifest missing');
        $manifestBytes = file_get_contents($manifestPath);
        $pngManifest = json_decode($manifestBytes, true, 512, JSON_THROW_ON_ERROR);
        productExpect(($pngManifest['schema'] ?? null) === 'pliego.png96-fixture'
            && ($pngManifest['version'] ?? null) === 1 && ($pngManifest['id'] ?? null) === 'png96-basic-v1', 'unsupported PNG fixture');
        productExpect(count($pngManifest['page'] ?? []) === 3, 'PNG fixture page keys differ');
        foreach (['width' => 816, 'height' => 1056, 'margin' => 48] as $key => $value) {
            productExpect(($pngManifest['page'][$key] ?? null) === $value, 'PNG fixture page must preserve Letter/48px request');
        }
        productWrite($root.'/png-fixture.json', $manifestBytes);
        $report['png_fixture'] = ['manifest' => productDescriptor($manifestPath), 'retained' => productDescriptor($root.'/png-fixture.json'), 'id' => $pngManifest['id']];
        $report['expected_pdf_text'] = [];
        $report['expected_pixel_anchors'] = (object) [];
        $report['scope'] = 'Separate PNG96 real Blade generation, native replay, image resource integrity and exact same-PDF delivery; independent PNG96 acceptance required.';
        $assets = [];
        $assetInfo = [];
        foreach ($pngManifest['assets'] as $asset) {
            $name = $asset['name'];
            productExpect(is_string($name) && preg_match('/^[a-z0-9-]+\.png$/D', $name) === 1 && ! isset($assetInfo[$name]), 'unsafe/duplicate PNG fixture name');
            productExpect($asset['path'] === 'assets/'.$name, 'unsafe PNG fixture path');
            $path = dirname($manifestPath).'/'.$asset['path'];
            $bytes = file_get_contents($path);
            productExpect(is_string($bytes) && strlen($bytes) === $asset['bytes'] && 'sha256:'.hash('sha256', $bytes) === $asset['sha256'], 'PNG fixture bytes differ');
            $size = getimagesizefromstring($bytes);
            productExpect(is_array($size) && $size[2] === IMAGETYPE_PNG && $size[0] === $asset['width'] && $size[1] === $asset['height'], 'PNG fixture dimensions/type differ');
            productExpect(count($asset['rgba_pixels']) === $asset['width'] * $asset['height'], 'PNG fixture authored pixel count differs');
            productWrite($root.'/assets/'.$name, $bytes);
            $assets[$name] = $root.'/assets/'.$name;
            $assetInfo[$name] = $asset;
            $report['png_fixture']['assets'][$name] = productDescriptor($root.'/assets/'.$name);
        }
        productExpect(count($assets) >= 2, 'PNG fixture requires distinct assets for swap control');
        $elements = [];
        $firstImage = true;
        foreach ($pngManifest['paints'] as $paint) {
            foreach (['x', 'y', 'width', 'height'] as $key) {
                productExpect((is_int($paint[$key]) || is_float($paint[$key])) && is_finite((float) $paint[$key]), 'PNG fixture geometry must be finite');
            }
            productExpect($paint['width'] > 0 && $paint['height'] > 0, 'PNG fixture paint must have positive extent');
            $left = (string) $paint['x'];
            if ($paint['kind'] === 'image' && $firstImage) {
                $left = '{{ '.$left.' + ($number === 42 ? 0 : 1) }}';
                $firstImage = false;
            }
            $style = 'position:absolute;left:'.$left.'px;top:'.$paint['y'].'px;width:'.$paint['width'].'px;height:'.$paint['height'].'px;';
            if ($paint['kind'] === 'image') {
                productExpect(isset($assetInfo[$paint['asset']]), 'PNG paint references unknown asset');
                $elements[] = '<img src="'.$paint['asset'].'" style="'.$style.'display:block">';
            } else {
                productExpect($paint['kind'] === 'rectangle' && count($paint['rgba']) === 4, 'unsupported PNG fixture paint');
                foreach ($paint['rgba'] as $channel) productExpect(is_int($channel) && $channel >= 0 && $channel <= 255, 'invalid authored color');
                [$r, $g, $b, $a] = $paint['rgba'];
                $elements[] = '<div style="'.$style.'background:rgba('.$r.','.$g.','.$b.','.($a / 255).')"></div>';
            }
        }
        productExpect(! $firstImage, 'PNG fixture contains no image paints');
        $blade = '<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;padding:0}</style></head><body>'.implode('', $elements).'</body></html>';
    }
    productWrite($root.'/views/review.blade.php', $blade);
    $report['fixture'] = productDescriptor($root.'/views/review.blade.php');

    $app = new Container;
    // Minimal framework services only; never boot a user's app or read its environment.
    $config = new class(['filesystems' => ['default' => 'gate', 'disks' => ['gate' => ['driver' => 'local', 'root' => $root.'/stored', 'throw' => true]]]]) implements ArrayAccess
    {
        public function __construct(private array $items) {}

        public function get(string $key, mixed $default = null): mixed
        {
            return Arr::get($this->items, $key, $default);
        }

        public function offsetExists(mixed $offset): bool
        {
            return is_string($offset) && Arr::has($this->items, $offset);
        }

        public function offsetGet(mixed $offset): mixed
        {
            return is_string($offset) ? $this->get($offset) : null;
        }

        public function offsetSet(mixed $offset, mixed $value): void
        {
            Arr::set($this->items, (string) $offset, $value);
        }

        public function offsetUnset(mixed $offset): void
        {
            Arr::forget($this->items, (string) $offset);
        }
    };
    $app->instance('config', $config);
    $filesystems = new FilesystemManager($app);
    $app->instance(FilesystemFactory::class, $filesystems);
    $files = new Filesystem;
    $resolver = new EngineResolver;
    $resolver->register('blade', fn () => new CompilerEngine(new BladeCompiler($files, $root.'/cache'), $files));
    $views = new Factory($resolver, new FileViewFinder($files, [$root.'/views']), new Dispatcher($app));
    $views->setContainer($app);
    $documents = new DocumentFactory($views, new DocumentEngine([$native], $root.'/jobs', 180, 180), new RenderOptions, $filesystems, 'gate', new PreviewEngine([$native], $root.'/previews', 180));
    $pending = $documents->view('review', ['number' => 42]);
    foreach ($assets as $name => $path) $pending->asset($name, $path);
    $render = $pending->render();
    $jobs = productJobs($root.'/jobs');
    productExpect(count($jobs) === 1, 'initial generation did not create exactly one render job');
    $report['generation'] = ['engine' => $render->metadata['engine'], 'identity' => $render->deliveryIdentity,
        'metadata' => $render->metadata, 'job' => $render->jobPath];
    productWrite($root.'/generation.json', json_encode($render->metadata, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n");
    $original = $render->bytes();
    productWrite($root.'/frozen-export.pdf', $original);
    $originalHash = 'sha256:'.hash('sha256', $original);
    productExpect($originalHash === $render->metadata['delivery']['pdf']['sha256'], 'initial PDF descriptor differs');
    $sceneBytes = file_get_contents($render->scenePath);
    productExpect(is_string($sceneBytes), 'cannot retain canonical scene');
    productWrite($root.'/frozen-scene.json', $sceneBytes);
    $scene = json_decode($sceneBytes, true, 512, JSON_THROW_ON_ERROR);
    $expectedPages = $pngManifest === null ? 2 : 1;
    productExpect(count($scene['pages'] ?? []) === $expectedPages, 'fixture canonical page count differs');
    $paintKinds = [];
    $paintColors = [];
    $sceneText = '';
    foreach ($scene['pages'] as $page) {
        foreach ($page['operations'] as $operation) {
            $paintKinds[] = $operation['type'];
            if ($operation['type'] === 'text') {
                $sceneText .= $operation['text'];
            }
            if ($operation['type'] === 'path') {
                $paintColors[] = $operation['fill'];
            }
        }
    }
    if ($pngManifest === null) {
        productExpect(in_array('text', $paintKinds, true) && in_array('path', $paintKinds, true), 'fixture lost text or path paint');
        foreach ($report['expected_pdf_text'] as $fact) {
            productExpect(str_contains($sceneText, $fact), 'canonical scene lost authored text: '.$fact);
        }
        foreach ([[220, 38, 38], [37, 99, 235], [22, 101, 52]] as [$r, $g, $b]) {
            productExpect(in_array(['r' => $r, 'g' => $g, 'b' => $b, 'a' => 255], $paintColors, true), 'fixture lost a colored path or solid border');
        }
    } else {
        productExpect(! in_array('text', $paintKinds, true), 'PNG fixture unexpectedly captured text/font');
        $captured = array_values(array_filter($scene['pages'][0]['operations'], static fn (array $op): bool => $op['type'] === 'image'));
        $authored = array_values(array_filter($pngManifest['paints'], static fn (array $paint): bool => $paint['kind'] === 'image'));
        productExpect(count($captured) === count($authored), 'PNG fixture lost/added image operations');
        foreach ($authored as $index => $paint) {
            $op = $captured[$index];
            productExpect($op['resource'] === $assetInfo[$paint['asset']]['sha256'] && $op['media_type'] === 'image/png', 'captured PNG resource differs from authored bytes');
            foreach (['x', 'y', 'width', 'height'] as $key) {
                $expected = (int) round(($paint[$key] + (in_array($key, ['x', 'y'], true) ? 48 : 0)) * 60);
                productExpect($op['bounds'][$key] === $expected, 'captured PNG bounds differ: '.$paint['id'].'.'.$key);
            }
        }
        $report['checks']['png_authored_capture'] = ['image_count' => count($captured), 'operations' => $captured];
    }
    $preview = $pending->previewResult($render);
    productExpect(count($preview->receipt['pages']) === $expectedPages, 'native preview page count differs');
    productExpect(productJobs($root.'/jobs') === $jobs, 'preview recaptured the document');
    $viewer = PreviewViewer::html($preview, 'Reviewed document');
    productExpect(substr_count($viewer, 'data:image/png;base64,') === $expectedPages, 'viewer native page inventory differs');
    productWrite($root.'/viewer.html', $viewer);
    $report['viewer'] = productDescriptor($root.'/viewer.html');
    productExpect(productJobs($root.'/jobs') === $jobs, 'viewer recaptured the document');
    $review = $preview->approve();
    $review->assertCurrent($render);
    productExpect($review->result() === $render, 'review did not retain original generation');
    $pending->pageSize('invalid-after-review')->asset('missing.css', $root.'/missing.css');
    $stored = $pending->storeVerifiedResult($review->result(), 'reviewed.pdf');
    productExpect($stored->readbackVerified, 'storage readback was not verified');
    $readback = $filesystems->disk('gate')->get($stored->path);
    productExpect('sha256:'.hash('sha256', $readback) === $originalHash, 'durable readback differs from reviewed PDF');
    $response = $pending->downloadResult($review->result(), 'reviewed.pdf');
    ob_start();
    try {
        $response->sendContent();
        $body = ob_get_contents();
    } finally {
        ob_end_clean();
    }
    productExpect(is_string($body) && 'sha256:'.hash('sha256', $body) === $originalHash, 'download body differs from reviewed PDF');
    productWrite($root.'/downloaded.pdf', $body);
    productExpect(productJobs($root.'/jobs') === $jobs, 'review/store/download rerendered');
    $report['checks']['initial_workflow'] = ['render_jobs' => 1, 'pdf_sha256' => $originalHash,
        'download_sha256' => 'sha256:'.hash('sha256', $body), 'stored_sha256' => 'sha256:'.hash('sha256', $readback),
        'review_receipt_identity' => $preview->receiptIdentity, 'generation_identity' => $render->deliveryIdentity];
    $report['preview'] = ['receipt' => $preview->receipt, 'identity' => $preview->receiptIdentity, 'job' => $preview->jobPath];
    $images = '';
    foreach ($preview->receipt['pages'] as $index => $page) {
        $name = sprintf('page-%04d.png', $index + 1);
        productWrite($root.'/review-pages/'.$name, $preview->pageBytes($index + 1));
        $size = getimagesize($root.'/review-pages/'.$name);
        $box = $scene['pages'][$index]['size_app_units'];
        productExpect(is_array($size) && $size[0] === (int) ceil($box['width'] / 60)
            && $size[1] === (int) ceil($box['height'] / 60), 'native preview dimensions differ from canonical CSS-pixel box');
        $images .= '<figure><figcaption>Native page '.($index + 1).'</figcaption><img alt="Native preview page '.($index + 1).'" src="review-pages/'.$name.'"></figure>';
    }
    productWrite($root.'/review.html', '<!doctype html><html lang="en"><meta charset="utf-8"><title>Native Pliego review evidence</title><style>body{font:16px sans-serif;background:#ddd}img{display:block;max-width:100%;background:white}figure{margin:24px auto;max-width:800px}</style><h1>Native scene preview</h1><p>Automated binding gate; human visual acceptance and independent frozen PDF raster comparison are pending.</p><p>Generation '.htmlspecialchars((string) $render->deliveryIdentity, ENT_QUOTES, 'UTF-8').'</p>'.$images.'</html>');

    // Restore each original file in finally, and retain all failed-control observations.
    $pagePath = $preview->jobPath.'/'.$preview->receipt['pages'][0]['path'];
    foreach (['pdf' => $render->pdfPath, 'scene' => $render->scenePath, 'preview-page' => $pagePath] as $kind => $path) {
        $bytes = file_get_contents($path);
        productExpect(is_string($bytes) && $bytes !== '', 'cannot retain negative-control source');
        try {
            productWrite($path, $bytes.'tampered');
            productReject(fn () => $preview->approve(), $kind.'-before-review', $report['checks']);
            productReject(fn () => PreviewViewer::html($preview), $kind.'-before-viewer', $report['checks']);
            productReject(fn () => $pending->storeResult($review->result(), 'tampered-'.$kind.'.pdf'), $kind.'-before-store', $report['checks']);
            productReject(fn () => $pending->downloadResult($review->result()), $kind.'-before-download', $report['checks']);
            productExpect(! $filesystems->disk('gate')->exists('tampered-'.$kind.'.pdf'), 'tamper control wrote storage');
        } finally {
            productWrite($path, $bytes);
        }
    }
    productExpect(productJobs($root.'/jobs') === $jobs, 'tamper controls rerendered');
    if ($pngManifest !== null) {
        $target = $render->deliveryPath.'/resources/'.substr($assetInfo[$authored[0]['asset']]['sha256'], 7);
        $originalImage = file_get_contents($target);
        $swap = null;
        foreach ($assets as $name => $path) if ($assetInfo[$name]['sha256'] !== $assetInfo[$authored[0]['asset']]['sha256']) { $swap = file_get_contents($path); break; }
        productExpect(is_string($originalImage) && is_string($swap), 'image controls require distinct valid PNG resources');
        foreach (['missing', 'swapped', 'corrupted'] as $control) {
            try {
                if ($control === 'missing') unlink($target);
                elseif ($control === 'swapped') productWrite($target, $swap);
                else { $broken = $originalImage; $at = intdiv(strlen($broken), 2); $broken[$at] = chr(ord($broken[$at]) ^ 1); productWrite($target, $broken); }
                productReject(fn () => (new PreviewEngine([$native], $root.'/previews', 180))->preview($render), 'image-'.$control.'-before-replay-sdk', $report['checks']);
                productReject(fn () => $preview->approve(), 'image-'.$control.'-before-review', $report['checks']);
                productReject(fn () => $pending->storeResult($review->result(), 'image-'.$control.'.pdf'), 'image-'.$control.'-before-store', $report['checks']);
                productReject(fn () => $pending->downloadResult($review->result()), 'image-'.$control.'-before-download', $report['checks']);
                productExpect(! $filesystems->disk('gate')->exists('image-'.$control.'.pdf'), 'image tamper wrote a durable target');
            } finally { productWrite($target, $originalImage); }
        }
        productExpect(productJobs($root.'/jobs') === $jobs, 'image controls rerendered');
    }
    // Explicit regeneration is a separate negative-control job, not part of the one-render workflow.
    $regenerate = $documents->view('review', ['number' => 43]);
    foreach ($assets as $name => $path) $regenerate->asset($name, $path);
    $new = $regenerate->render();
    if ($pngManifest !== null) {
        productExpect($new->metadata['delivery']['scene']['sha256'] !== $render->metadata['delivery']['scene']['sha256'], 'PNG regeneration did not visibly change scene identity');
    }
    productReject(fn () => $review->assertCurrent($new), 'review-does-not-bind-new-generation', $report['checks']);
    productExpect(count(productJobs($root.'/jobs')) === 2, 'regeneration control must add exactly one job');
    $report['checks']['regeneration'] = ['render_jobs_total' => 2, 'new_identity' => $new->deliveryIdentity,
        'note' => 'Old review remains valid for its retained original; it cannot authorize the new result.'];
    $report['status'] = 'passed-bounded-functional-gate';
} catch (Throwable $error) {
    $report['status'] = 'failed';
    $report['failure'] = ['type' => $error::class, 'message' => $error->getMessage()];
    fwrite(STDERR, $error::class.': '.$error->getMessage()."\n");
} finally {
    $report['finished_utc'] = gmdate(DATE_ATOM);
    $inventory = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS));
    foreach ($inventory as $file) {
        if ($file->isFile() && ! $file->isLink()) {
            $relative = str_replace('\\', '/', substr($file->getPathname(), strlen($root) + 1));
            $report['files'][$relative] = productDescriptor($file->getPathname());
        }
    }
    productWrite($root.'/gate.json', json_encode($report, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n");
}
if ($report['status'] === 'failed') {
    exit(1);
}
echo "Native production review gate: bounded functional checks passed; evidence {$root}\n";
