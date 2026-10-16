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
use Pliego\Laravel\Facades\Document;
use Pliego\Php\DocumentEngine;
use Pliego\Php\RenderOptions;
use Symfony\Component\HttpFoundation\StreamedResponse;

$loader = new ClassLoader;
$loader->addPsr4('Pliego\\Laravel\\', dirname(__DIR__).'/src');
$loader->addPsr4('Pliego\\Php\\', dirname(__DIR__, 2).'/php/src');
$loader->register(true);

function downloadExpect(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function downloadBody(StreamedResponse $response): string
{
    ob_start();
    try {
        $response->sendContent();

        return (string) ob_get_contents();
    } finally {
        ob_end_clean();
    }
}

// Inspect lifecycle only: sending must close the snapshot, and abandoning the
// response must release the callback owner's last reference to its spill file.
function downloadSnapshot(StreamedResponse $response): mixed
{
    $sender = (new ReflectionFunction($response->getCallback()))->getClosureThis();

    return (new ReflectionProperty($sender, 'stream'))->getValue($sender);
}

$root = sys_get_temp_dir().DIRECTORY_SEPARATOR.'pliego-result-download-'.bin2hex(random_bytes(8));
mkdir("{$root}/views", 0700, true);
mkdir("{$root}/cache", 0700, true);
file_put_contents("{$root}/views/invoice.blade.php", '<h1>Invoice {{ $number }}</h1>');
register_shutdown_function(static function () use ($root): void {
    if (! is_dir($root)) {
        return;
    }
    $entries = new RecursiveIteratorIterator(
        new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS),
        RecursiveIteratorIterator::CHILD_FIRST,
    );
    foreach ($entries as $entry) {
        $entry->isDir() && ! $entry->isLink() ? rmdir($entry->getPathname()) : unlink($entry->getPathname());
    }
    rmdir($root);
});

$files = new Filesystem;
$container = new Container;
$resolver = new EngineResolver;
$resolver->register('blade', fn () => new CompilerEngine(new BladeCompiler($files, "{$root}/cache"), $files));
$views = new Factory($resolver, new FileViewFinder($files, ["{$root}/views"]), new Dispatcher($container));
$views->setContainer($container);
$factory = new DocumentFactory(
    $views,
    new DocumentEngine([PHP_BINARY, __DIR__.'/fake_api2.php'], "{$root}/jobs"),
    new RenderOptions,
);
$pending = $factory->view('invoice', ['number' => 42]);
$result = $pending->render();
$bytes = $result->bytes();
$jobs = glob("{$root}/jobs/*");
$factoryResponse = $factory->downloadResult($result, 'retained.pdf');
downloadExpect(downloadBody($factoryResponse) === $bytes, 'factory download changed the retained PDF');
downloadExpect(glob("{$root}/jobs/*") === $jobs, 'factory download rendered another document');
downloadExpect($factoryResponse->headers->get('Content-Disposition') === 'attachment; filename=retained.pdf', 'factory download lost the filename');
$container->instance(DocumentFactory::class, $factory);
Document::setFacadeApplication($container);
try {
    downloadExpect(downloadBody(Document::downloadResult($result)) === $bytes, 'facade download changed the retained PDF');
    downloadExpect(glob("{$root}/jobs/*") === $jobs, 'facade download rendered another document');
} finally {
    Document::clearResolvedInstances();
    Document::setFacadeApplication(null);
}
$pending->pageSize('invalid-after-review')->asset('missing.css', "{$root}/missing.css");
$response = $pending->downloadResult($result, 'invoice.pdf');
downloadExpect(glob("{$root}/jobs/*") === $jobs, 'result download created another render job');
downloadExpect($response->headers->get('Content-Type') === 'application/pdf', 'wrong response type');
downloadExpect($response->headers->get('Content-Length') === (string) strlen($bytes), 'wrong response length');
downloadExpect($response->headers->get('Content-Disposition') === 'attachment; filename=invoice.pdf', 'wrong attachment name');
$stream = downloadSnapshot($response);
file_put_contents($result->pdfPath, 'changed-after-response');
downloadExpect(downloadBody($response) === $bytes, 'source mutation changed response bytes');
downloadExpect(! is_resource($stream), 'successful send left snapshot open');
downloadExpect(downloadBody($response) === '', 'repeated send emitted duplicate bytes');
try {
    ($response->getCallback())();
    throw new RuntimeException('direct callback reused a closed stream');
} catch (LogicException $error) {
    downloadExpect($error->getMessage() === 'verified PDF download has already been sent', 'callback reuse was not explicit');
}

file_put_contents($result->pdfPath, $bytes);
$deleted = $pending->downloadResult($result);
unlink($result->pdfPath);
downloadExpect(downloadBody($deleted) === $bytes, 'source deletion changed response bytes');
file_put_contents($result->pdfPath, $bytes);
$unused = $pending->downloadResult($result);
$unusedStream = downloadSnapshot($unused);
unset($unused);
downloadExpect(! is_resource($unusedStream), 'unused response left snapshot open');

// PHP output handlers can throw: the callback must still close its snapshot.
$failed = $pending->downloadResult($result);
$failedStream = downloadSnapshot($failed);
ob_start();
ob_start(static function (string $chunk): string {
    throw new RuntimeException('synthetic output failure');
}, 1);
try {
    $failed->sendContent();
    throw new RuntimeException('output failure was swallowed');
} catch (RuntimeException $error) {
    downloadExpect($error->getMessage() === 'synthetic output failure', 'output failure changed its cause');
} finally {
    ob_end_clean();
    ob_end_clean();
}
downloadExpect(! is_resource($failedStream), 'output exception left snapshot open');

foreach (['', '.', '..', '../invoice.pdf', 'dir\\invoice.pdf', "invoice\r\nX-Test: yes", "invoice\0.pdf", "invoice\t.pdf"] as $invalid) {
    try {
        $pending->downloadResult($result, $invalid);
        throw new RuntimeException('invalid filename was accepted');
    } catch (InvalidArgumentException) {
    }
    try {
        $factory->downloadResult($result, $invalid);
        throw new RuntimeException('factory accepted an invalid filename');
    } catch (InvalidArgumentException) {
    }
}
$unicode = $pending->downloadResult($result, 'factura-é.pdf');
downloadExpect(str_contains((string) $unicode->headers->get('Content-Disposition'), "filename*=utf-8''factura-%C3%A9.pdf"), 'Unicode attachment was not safely encoded');
unset($unicode);
file_put_contents($result->pdfPath, str_replace('PDF', 'BAD', $bytes));
try {
    $pending->downloadResult($result);
    throw new RuntimeException('tampered PDF produced a response');
} catch (RuntimeException $error) {
    downloadExpect($error->getMessage() === 'rendered PDF does not match its delivery descriptor', 'tamper rejection lost its cause');
}
try {
    $factory->downloadResult($result);
    throw new RuntimeException('factory accepted a tampered PDF');
} catch (RuntimeException $error) {
    downloadExpect($error->getMessage() === 'rendered PDF does not match its delivery descriptor', 'factory tamper rejection lost its cause');
}
file_put_contents($result->pdfPath, $bytes);

putenv('PLIEGO_LARAVEL_FAKE_LARGE_PDF=1');
try {
    $large = $factory->view('invoice', ['number' => 43])->render();
} finally {
    putenv('PLIEGO_LARAVEL_FAKE_LARGE_PDF');
}
$memory = memory_get_usage(true);
memory_reset_peak_usage();
$largeResponse = $factory->downloadResult($large);
$length = 0;
$hash = hash_init('sha256');
ob_start(static function (string $chunk) use (&$length, $hash): string {
    $length += strlen($chunk);
    hash_update($hash, $chunk);

    return '';
}, 8192);
try {
    $largeResponse->sendContent();
} finally {
    ob_end_flush();
}
downloadExpect($length === $large->metadata['delivery']['pdf']['bytes'], 'large response truncated');
downloadExpect('sha256:'.hash_final($hash) === $large->metadata['delivery']['pdf']['sha256'], 'large response bytes changed');
downloadExpect(memory_get_peak_usage(true) - $memory < 20 * 1024 * 1024, 'download buffered the 32 MiB PDF in memory');

echo "Laravel result download: ok\n";
