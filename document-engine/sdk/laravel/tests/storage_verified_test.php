<?php

declare(strict_types=1);

use Illuminate\Container\Container;
use Illuminate\Contracts\Filesystem\Factory as FilesystemFactory;
use Illuminate\Events\Dispatcher;
use Illuminate\Filesystem\Filesystem;
use Illuminate\Filesystem\FilesystemAdapter;
use Illuminate\Filesystem\FilesystemManager;
use Illuminate\Support\Arr;
use Illuminate\View\Engines\EngineResolver;
use Illuminate\View\Factory;
use Illuminate\View\FileViewFinder;
use Pliego\Laravel\DocumentFactory;
use Pliego\Laravel\Exception\DocumentStorageException;
use Pliego\Laravel\Facades\Document;
use Pliego\Laravel\PendingDocument;
use Pliego\Php\DocumentEngine;
use Pliego\Php\RenderOptions;
use Pliego\Php\RenderResult;

$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
require is_string($autoload) && $autoload !== '' ? $autoload : dirname(__DIR__).'/vendor/autoload.php';
$source = getenv('PLIEGO_TEST_SOURCE_ROOT');
if (is_string($source) && $source !== '') {
    spl_autoload_register(static function (string $class) use ($source): void {
        foreach (['Pliego\\Php\\' => '/sdk/php/src/', 'Pliego\\Laravel\\' => '/sdk/laravel/src/'] as $prefix => $directory) {
            if (str_starts_with($class, $prefix)) {
                require $source.$directory.str_replace('\\', '/', substr($class, strlen($prefix))).'.php';

                return;
            }
        }
    }, true, true);
}

function verifiedExpect(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

/** A disk may acknowledge a write while exposing different or unreadable bytes. */
final class VerifiedTestDisk extends FilesystemAdapter
{
    public string $persisted = '';

    public int $writes = 0;

    public int $reads = 0;

    public int $deletes = 0;

    public mixed $upload = null;

    public mixed $download = null;

    public string $path = '';

    public array $options = [];

    public function __construct(public string $mode) {}

    public function writeStream($path, $resource, array $options = [])
    {
        $this->writes++;
        $this->path = $path;
        $this->options = $options;
        $this->upload = $resource;
        if ($this->mode === 'write-throw') {
            throw new RuntimeException('adapter write threw');
        }
        if ($this->mode === 'write-false') {
            return false;
        }
        $this->persisted = stream_get_contents($resource);
        if ($this->mode === 'truncate') {
            $this->persisted = substr($this->persisted, 0, 3);
        } elseif ($this->mode === 'corrupt') {
            $this->persisted[0] = '!';
        } elseif ($this->mode === 'extra') {
            $this->persisted .= str_repeat('x', 1048576);
        } elseif ($this->mode === 'upload-closed') {
            fclose($resource);
        }

        return true;
    }

    public function readStream($path)
    {
        $this->reads++;
        verifiedExpect($path === $this->path, 'readback changed path');
        if ($this->mode === 'read-throw') {
            throw new RuntimeException('adapter read threw');
        }
        if ($this->mode === 'unreadable') {
            return false;
        }
        if ($this->mode === 'nonresource') {
            return 'not a stream';
        }
        if (in_array($this->mode, ['read-error', 'stalled'], true)) {
            return $this->download = fopen('verified-fault://'.$this->mode, 'rb');
        }
        if ($this->mode === 'extra') {
            VerifiedFaultStream::$extraPayload = $this->persisted;

            return $this->download = fopen('verified-fault://extra', 'rb');
        }
        $this->download = fopen('php://temp', 'w+b');
        fwrite($this->download, $this->persisted);
        rewind($this->download);

        return $this->download;
    }

    public function delete($paths)
    {
        $this->deletes++;

        return true;
    }
}

final class VerifiedFaultStream
{
    public mixed $context;

    public static string $extraPayload = '';

    public static ?int $closedPosition = null;

    private string $mode;

    private int $position = 0;

    public function stream_open(string $path, string $mode, int $options, ?string &$openedPath): bool
    {
        $this->mode = parse_url($path, PHP_URL_HOST);

        return true;
    }

    public function stream_read(int $count): string|false
    {
        if ($this->mode === 'extra') {
            // Short reads avoid PHP wrapper prefetch obscuring the byte budget.
            $bytes = substr(self::$extraPayload, $this->position, min($count, 1));
            $this->position += strlen($bytes);

            return $bytes;
        }

        return $this->mode === 'read-error' ? false : '';
    }

    public function stream_eof(): bool
    {
        return $this->mode === 'extra' && $this->position >= strlen(self::$extraPayload);
    }

    public function stream_stat(): array
    {
        return [];
    }

    public function stream_tell(): int
    {
        return $this->position;
    }

    public function stream_close(): void
    {
        if ($this->mode === 'extra') {
            self::$closedPosition = $this->position;
        }
    }
}

final class VerifiedTestFactory implements FilesystemFactory
{
    public int $resolutions = 0;

    public function __construct(public FilesystemAdapter $adapter) {}

    public function disk($name = null)
    {
        $this->resolutions++;
        verifiedExpect($name === 'private', 'unexpected disk');

        return $this->adapter;
    }
}

stream_wrapper_register('verified-fault', VerifiedFaultStream::class);
$root = sys_get_temp_dir().'/pliego-verified-storage-'.bin2hex(random_bytes(8));
mkdir($root, 0700);
foreach (['views', 'jobs', 'local'] as $directory) {
    mkdir($root.'/'.$directory, 0700);
}
$pdf = "%PDF-1.7\n".str_repeat('original retained bytes ', 5000)."\n%%EOF";
file_put_contents($root.'/document.pdf', $pdf);
$result = new RenderResult($root.'/document.pdf', $root, $root, ['delivery' => ['pdf' => [
    'bytes' => strlen($pdf), 'sha256' => 'sha256:'.hash('sha256', $pdf),
]]]);
$app = new Container;
$views = new Factory(new EngineResolver, new FileViewFinder(new Filesystem, [$root.'/views']), new Dispatcher($app));
$makePending = static function (FilesystemFactory $filesystems) use ($views, $root): PendingDocument {
    return new PendingDocument($views, new DocumentEngine(['never-render'], $root.'/jobs'), new RenderOptions, 'never-render', [], $filesystems, 'private');
};
$makeFactory = static function (FilesystemFactory $filesystems) use ($views, $root): DocumentFactory {
    return new DocumentFactory($views, new DocumentEngine(['never-render'], $root.'/jobs'), new RenderOptions, $filesystems, 'private');
};
try {
    // Actual Illuminate/Flysystem local adapter, not a filesystem mock.
    $app->instance('config', new class(['filesystems' => ['disks' => ['private' => ['driver' => 'local', 'root' => $root.'/local', 'throw' => true]]]]) extends ArrayObject
    {
        public function offsetGet(mixed $key): mixed
        {
            return Arr::get($this->getArrayCopy(), $key);
        }
    });
    $local = (new FilesystemManager($app))->disk('private');
    $factory = new VerifiedTestFactory($local);
    $stored = $makePending($factory)->storeVerifiedResult($result, 'invoice.pdf', options: ['visibility' => 'private']);
    verifiedExpect($stored->readbackVerified && $stored->renderResult === $result, 'verified local receipt missing');
    verifiedExpect($factory->resolutions === 1 && $local->get('invoice.pdf') === $pdf, 'local exact readback failed');

    $factory = new VerifiedTestFactory($local);
    $documents = $makeFactory($factory);
    $stored = $documents->storeVerifiedResult($result, 'factory.pdf', options: ['visibility' => 'private']);
    verifiedExpect($stored->readbackVerified && $stored->renderResult === $result && $stored->disk === 'private' && $stored->path === 'factory.pdf', 'factory verified storage lost its receipt or default disk');
    verifiedExpect($factory->resolutions === 1 && $local->get('factory.pdf') === $pdf, 'factory local exact readback failed');
    $factory = new VerifiedTestFactory($local);
    $app->instance(DocumentFactory::class, $makeFactory($factory));
    Document::setFacadeApplication($app);
    $stored = Document::storeVerifiedResult($result, 'facade.pdf', 'private', ['visibility' => 'private']);
    verifiedExpect($stored->readbackVerified && $stored->renderResult === $result && $stored->path === 'facade.pdf', 'facade verified storage lost its receipt');
    verifiedExpect($factory->resolutions === 1 && $local->get('facade.pdf') === $pdf, 'facade local exact readback failed');

    foreach (['factory', 'facade'] as $entryPoint) {
        foreach (['success', 'upload-closed', 'truncate', 'corrupt', 'extra', 'unreadable', 'nonresource', 'read-throw', 'read-error', 'stalled', 'write-false', 'write-throw'] as $mode) {
            $disk = new VerifiedTestDisk($mode);
            $factory = new VerifiedTestFactory($disk);
            $documents = $makeFactory($factory);
            $store = [$documents, 'storeVerifiedResult'];
            if ($entryPoint === 'facade') {
                $app->instance(DocumentFactory::class, $documents);
                Document::clearResolvedInstance(DocumentFactory::class);
                $store = [Document::class, 'storeVerifiedResult'];
            }
            $error = null;
            $receipt = null;
            try {
                $receipt = $store($result, 'fixed.pdf', options: ['visibility' => 'private']);
            } catch (DocumentStorageException $caught) {
                $error = $caught;
            }
            $success = in_array($mode, ['success', 'upload-closed'], true);
            verifiedExpect($success ? $receipt?->readbackVerified === true && $error === null : $receipt === null && $error?->renderResult === $result, $entryPoint.' '.$mode.' returned incorrect success/failure');
            verifiedExpect($factory->resolutions === 1 && $disk->writes === 1 && $disk->deletes === 0, $entryPoint.' '.$mode.' retried/resolved/deleted');
            verifiedExpect($disk->reads === (str_starts_with($mode, 'write-') ? 0 : 1), $entryPoint.' '.$mode.' incorrect read count');
            verifiedExpect(! is_resource($disk->upload) && ! is_resource($disk->download), $entryPoint.' '.$mode.' leaked stream');
            verifiedExpect($disk->options === ['visibility' => 'private'], $entryPoint.' '.$mode.' changed options');
            if ($mode === 'extra') {
                verifiedExpect(VerifiedFaultStream::$closedPosition === strlen($pdf) + 1, 'oversized stream consumed beyond expected+1');
            }
        }
    }
    // Legacy write acknowledgement remains explicit, including write-only disks.
    $legacy = new VerifiedTestDisk('truncate');
    $receipt = $makePending(new VerifiedTestFactory($legacy))->storeResult($result, 'legacy.pdf');
    verifiedExpect(! $receipt->readbackVerified && $legacy->reads === 0 && strlen($legacy->persisted) === 3, 'legacy semantics changed');
    // Descriptor mismatch fails before the first adapter write.
    file_put_contents($result->pdfPath, 'tampered');
    $disk = new VerifiedTestDisk('success');
    try {
        $makeFactory(new VerifiedTestFactory($disk))->storeVerifiedResult($result, 'tampered.pdf');
        throw new RuntimeException('tampered PDF accepted');
    } catch (DocumentStorageException $error) {
        verifiedExpect($error->renderResult === $result && $disk->writes === 0, 'tamper wrote/lost original result');
    }
    verifiedExpect(glob($root.'/jobs/*') === [], 'verified storage rendered a new job');
    echo "Verified storage: real local adapter, factory/facade and 12 adapter modes passed; exact bounded readback, no rerender.\n";
} finally {
    Document::clearResolvedInstances();
    Document::setFacadeApplication(null);
    $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
    foreach ($iterator as $entry) {
        $entry->isDir() && ! $entry->isLink() ? rmdir($entry->getPathname()) : unlink($entry->getPathname());
    }
    rmdir($root);
    stream_wrapper_unregister('verified-fault');
}
