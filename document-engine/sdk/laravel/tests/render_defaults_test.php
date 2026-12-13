<?php

declare(strict_types=1);

$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
require is_string($autoload) && $autoload !== '' ? $autoload : dirname(__DIR__).'/vendor/autoload.php';

use Composer\Autoload\ClassLoader;
use Illuminate\Container\Container;
use Illuminate\Events\Dispatcher;
use Illuminate\Filesystem\Filesystem;
use Illuminate\View\Compilers\BladeCompiler;
use Illuminate\View\Engines\CompilerEngine;
use Illuminate\View\Engines\EngineResolver;
use Illuminate\View\Factory;
use Illuminate\View\FileViewFinder;
use Pliego\Laravel\DocumentFactory;
use Pliego\Php\DocumentEngine;
use Pliego\Php\RenderOptions;

// This is a source regression test using installed framework dependencies.
$loader = new ClassLoader;
$loader->addPsr4('Pliego\\Laravel\\', dirname(__DIR__).'/src');
$loader->addPsr4('Pliego\\Php\\', dirname(__DIR__, 2).'/php/src');
$loader->register(true);
function defaultsExpect(bool $ok, string $message): void
{
    if (! $ok) {
        throw new RuntimeException($message);
    }
}
$root = sys_get_temp_dir().DIRECTORY_SEPARATOR.'pliego-render-defaults-'.bin2hex(random_bytes(8));
mkdir("{$root}/views", 0700, true);
mkdir("{$root}/cache", 0700, true);
file_put_contents("{$root}/views/invoice.blade.php", '<h1>Invoice {{ $number }}</h1>');
// Retain the isolated temporary jobs as regression evidence; do not recursively delete computed paths.

$files = new Filesystem;
$container = new Container;
$resolver = new EngineResolver;
$resolver->register('blade', fn () => new CompilerEngine(new BladeCompiler($files, "{$root}/cache"), $files));
$views = new Factory($resolver, new FileViewFinder($files, ["{$root}/views"]), new Dispatcher($container));
$views->setContainer($container);
$defaults = new RenderOptions(
    locale: 'en-US', timezone: 'UTC', pageSize: '500x700', pageMargins: '10,11,12,13',
    epochUnixMilliseconds: 123456789, virtualSpanMilliseconds: 2345,
    ordinaryTasks: 123, microtasks: 456, renderingOpportunities: 78, mutations: 910,
    hostWallMilliseconds: 1500, diagnosticsRetention: 'none',
);
$engine = new DocumentEngine([PHP_BINARY, __DIR__.'/fake_api2.php'], "{$root}/jobs", timeoutSeconds: 2);
$factory = new DocumentFactory($views, $engine, $defaults);
$pending = $factory->view('invoice', ['number' => '<42>']);
$pending->locale('es-MX')->timezone('America/Tijuana')->pageSize('600x800')->margins('20,21,22,23')->denyNetwork();
$result = $pending->render();
$request = $result->metadata['request'];
defaultsExpect($request['environment'] === ['locale' => 'es-MX', 'timezone' => 'America/Tijuana'], 'fluent environment overrides lost');
defaultsExpect($request['time']['epoch_unix_ms'] === 123456789, 'epoch default lost');
defaultsExpect($request['settlement']['limits'] === [
    'virtual_span_ms' => 2345, 'ordinary_tasks' => 123, 'microtasks' => 456,
    'rendering_opportunities' => 78, 'mutations' => 910, 'host_wall_ms' => 1500,
], 'settlement defaults lost');
defaultsExpect($request['diagnostics']['retention'] === 'none' && ! $result->metadata['diagnostics']['retained'], 'diagnostics default lost');
defaultsExpect($request['page']['size'] === ['width_app_units' => 36000, 'height_app_units' => 48000], 'page size override lost');
defaultsExpect($request['page']['margins_app_units'] === ['top' => 1200, 'right' => 1260, 'bottom' => 1320, 'left' => 1380], 'margin override lost');
defaultsExpect($request['resources'] === ['network' => 'deny', 'host_fonts' => 'deny'], 'API2 resource denial lost');
$next = $factory->view('invoice', ['number' => 43])->render()->metadata['request'];
defaultsExpect($next['environment'] === ['locale' => 'en-US', 'timezone' => 'UTC'], 'fluent state leaked into factory defaults');
defaultsExpect($next['page']['size'] === ['width_app_units' => 30000, 'height_app_units' => 42000], 'factory page defaults changed');
defaultsExpect($defaults->hostWallMilliseconds === 1500 && $defaults->locale === 'en-US', 'immutable defaults changed');
// Retain API1 compatibility roots so API2 rejects them instead of silently
// discarding public options. No live networking is attempted.
$networkFactory = new DocumentFactory($views, $engine, new RenderOptions(allowedHttpRoots: ['https://example.test/'], hostWallMilliseconds: 1500));
try {
    $networkFactory->view('invoice', ['number' => 44])->render();
    throw new RuntimeException('API2 accepted allowed HTTP roots');
} catch (InvalidArgumentException $e) {
    defaultsExpect(str_contains($e->getMessage(), 'denies live network'), 'wrong network rejection');
}
echo "Laravel render defaults regression passed (real Blade, fake API2; no native rendering)\n";
