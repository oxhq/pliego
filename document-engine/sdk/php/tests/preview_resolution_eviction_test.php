<?php

declare(strict_types=1);

namespace Pliego\Php {
    /** Test-only interruption immediately after one real cache-file deletion. */
    function unlink(string $filename, $context = null): bool
    {
        $deleted = \unlink($filename, $context);
        $hook = &$GLOBALS['pliegoResolutionEvictionHook'];
        $normalize = static fn (string $path): string => \PHP_OS_FAMILY === 'Windows'
            ? \strtolower(\str_replace('\\', '/', $path))
            : $path;
        if ($deleted && \is_array($hook) && $hook['armed']
            && \str_starts_with($normalize($filename), $normalize($hook['root']).'/')
        ) {
            // Cleanup and the following recovery request must run without a hook.
            $hook['armed'] = false;
            $hook['successful_deletions']++;
            $hook['deleted_path'] = $filename;
            throw new \RuntimeException('injected eviction interruption after successful unlink');
        }

        return $deleted;
    }
}

namespace {
    use Pliego\Php\Internal\CanonicalJson;
    use Pliego\Php\PreviewResolutionCache;
    use Pliego\Php\PreviewResolutionResult;
    use Pliego\Php\PreviewResult;
    use Pliego\Php\RenderResult;

    spl_autoload_register(static function (string $class): void {
        if (str_starts_with($class, 'Pliego\\Php\\')) {
            require dirname(__DIR__).'/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
        }
    });

    function evictionNeed(bool $condition, string $message): void
    {
        if (! $condition) {
            throw new RuntimeException($message);
        }
    }

    function evictionWrite(string $path, string $bytes): void
    {
        evictionNeed(file_put_contents($path, $bytes) === strlen($bytes), 'cannot write eviction fixture');
    }

    function evictionTree(string $path): array
    {
        $files = [];
        foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($path, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::SELF_FIRST) as $file) {
            evictionNeed(! $file->isLink(), 'fixture contains a link');
            $relative = str_replace('\\', '/', substr($file->getPathname(), strlen($path) + 1));
            $files[$relative] = $file->isDir()
                ? ['directory' => true]
                : ['bytes' => $file->getSize(), 'sha256' => hash_file('sha256', $file->getPathname())];
        }
        ksort($files);

        return $files;
    }

    $GLOBALS['pliegoResolutionEvictionHook'] = null;
    $root = sys_get_temp_dir().'/pliego-resolution-eviction-'.bin2hex(random_bytes(8));
    evictionNeed(mkdir($root, 0700), 'cannot create eviction fixture root');
    register_shutdown_function(static function () use ($root): void {
        $GLOBALS['pliegoResolutionEvictionHook'] = null;
        $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
        foreach ($iterator as $file) {
            $file->isDir() && ! $file->isLink() ? rmdir($file->getPathname()) : unlink($file->getPathname());
        }
        rmdir($root);
    });
    foreach (['source', 'source/output', 'source/resources'] as $directory) {
        evictionNeed(mkdir($root.'/'.$directory, 0700), 'cannot create source fixture directory');
    }
    $descriptor = static fn (string $path, string $bytes, string $media): array => [
        'path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes),
    ];
    $png = base64_decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jT9kAAAAASUVORK5CYII=', true);
    evictionNeed(is_string($png), 'invalid eviction PNG fixture');
    $pdf = '%PDF-eviction frozen export';
    $scene = CanonicalJson::encodeFrame([
        'schema' => 'pliego.document-scene', 'version' => 2,
        'pages' => [['size_app_units' => ['width' => 60, 'height' => 60]], ['size_app_units' => ['width' => 60, 'height' => 60]]],
    ], 'eviction fixture scene');
    $pdfDescriptor = $descriptor('document.pdf', $pdf, 'application/pdf');
    $sceneDescriptor = $descriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
    $resourcePath = 'resources/'.hash('sha256', $png);
    $resourceDescriptor = $descriptor($resourcePath, $png, 'image/png');
    $bundle = CanonicalJson::encodeFrame([
        'schema' => 'pliego.bundle-manifest', 'version' => 1,
        'entries' => [$pdfDescriptor, $resourceDescriptor, $sceneDescriptor],
    ], 'eviction fixture bundle');
    $bundleDescriptor = $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json');
    foreach (['document.pdf' => $pdf, 'scene.json' => $scene, 'bundle.json' => $bundle, $resourcePath => $png,
        'output/page-0001.png' => $png, 'output/page-0002.png' => $png] as $name => $bytes) {
        evictionWrite($root.'/source/'.$name, $bytes);
    }
    $engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture',
        'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
    $source = ['bundle' => $bundleDescriptor, 'scene' => $sceneDescriptor, 'pdf' => $pdfDescriptor];
    $document = new RenderResult($root.'/source/document.pdf', $root.'/source', $root.'/source', ['engine' => $engine, 'delivery' => $source]);
    $previewReceipt = ['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $engine, 'source' => $source,
        'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96,
        'pages' => [$descriptor('output/page-0001.png', $png, 'image/png'), $descriptor('output/page-0002.png', $png, 'image/png')]];
    $previewJson = CanonicalJson::encodeFrame($previewReceipt, 'eviction base preview');
    evictionWrite($root.'/source/preview.json', $previewJson);
    $base = new PreviewResult($document, $root.'/source', $previewReceipt, 'sha256:'.hash('sha256', $previewJson));
    $review = $base->approve();
    $sourceBefore = evictionTree($root.'/source');
    $reviewIdentity = $base->receiptIdentity;
    $factoryCalls = 0;
    $receiptFor = static fn (int $page): array => [
        'schema' => 'pliego.preview-resolution-result', 'version' => 1, 'engine' => $engine, 'source' => $source,
        'renderer' => 'vello-cpu', 'page' => $page, 'scale' => 1, 'dpi' => 96, 'width' => 1, 'height' => 1,
        'output' => $descriptor(sprintf('output/page-%04d.png', $page), $png, 'image/png'),
    ];
    $factoryFor = static function (int $page) use ($base, $png, $receiptFor, &$factoryCalls): Closure {
        return static function (string $job) use ($base, $page, $png, $receiptFor, &$factoryCalls): PreviewResolutionResult {
            $factoryCalls++;
            evictionNeed(mkdir($job.'/output', 0700), 'cannot create resolution fixture output');
            $receipt = $receiptFor($page);
            $json = CanonicalJson::encodeFrame($receipt, 'eviction resolution fixture');
            evictionWrite($job.'/'.$receipt['output']['path'], $png);
            evictionWrite($job.'/resolution.json', $json);

            return new PreviewResolutionResult($base, $job, $receipt, 'sha256:'.hash('sha256', $json));
        };
    };

    $cacheRoot = $root.'/cache';
    $initial = (new PreviewResolutionCache($cacheRoot))->remember($base, 1, 1, $factoryFor(1));
    $initial->assertCurrent();
    $entryBytes = filesize($initial->jobPath.'/resolution.json') + filesize($initial->jobPath.'/output/page-0001.png');
    evictionNeed($entryBytes === strlen(CanonicalJson::encodeFrame($receiptFor(2), 'replacement fixture')) + strlen($png),
        'fixture budget must fit either entry but not both');
    $cache = new PreviewResolutionCache($cacheRoot, $entryBytes);
    $GLOBALS['pliegoResolutionEvictionHook'] = ['root' => $cacheRoot, 'armed' => true, 'successful_deletions' => 0, 'deleted_path' => null];
    try {
        $cache->remember($base, 2, 1, $factoryFor(2));
        throw new RuntimeException('eviction did not reach the injected interruption');
    } catch (RuntimeException $error) {
        evictionNeed($error->getMessage() === 'injected eviction interruption after successful unlink', 'unexpected initial eviction failure: '.$error->getMessage());
    }
    $hook = $GLOBALS['pliegoResolutionEvictionHook'];
    evictionNeed($hook['successful_deletions'] === 1 && $hook['armed'] === false && is_string($hook['deleted_path'])
        && ! file_exists($hook['deleted_path']) && $factoryCalls === 2, 'one real deletion did not precede the interruption');
    $lock = fopen($cacheRoot.'/cache.lock', 'rb');
    evictionNeed(is_resource($lock) && flock($lock, LOCK_EX | LOCK_NB), 'interrupted eviction retained the work lock');
    flock($lock, LOCK_UN);
    fclose($lock);
    echo "Resolution eviction: one successful deletion interrupted; work lock reacquired.\n";

    try {
        $replacement = $cache->remember($base, 2, 1, $factoryFor(2));
    } catch (Throwable $error) {
        throw new RuntimeException('interrupted eviction poisoned the next cache request: '.$error->getMessage(), previous: $error);
    }
    evictionNeed($factoryCalls === 3, 'recovery did not run exactly one replacement factory');
    evictionNeed($replacement->pageBytes() === $png, 'recovered replacement PNG differs');
    $names = array_values(array_diff(scandir($cacheRoot), ['.', '..', 'cache.lock']));
    evictionNeed($names === [basename($replacement->jobPath)] && preg_match('/^[0-9a-f]{64}$/D', $names[0]) === 1,
        'recovery retained a partial or unexpected cache entry');
    $remainingBytes = filesize($replacement->jobPath.'/resolution.json') + filesize($replacement->jobPath.'/output/page-0002.png');
    evictionNeed($remainingBytes <= $entryBytes, 'recovered cache exceeds its byte cap');
    $evictedRejected = false;
    try {
        $initial->pageBytes();
    } catch (RuntimeException) {
        $evictedRejected = true;
    }
    evictionNeed($evictedRejected, 'evicted resolution still served');
    $hit = $cache->remember($base, 2, 1, static function (string $job): never {
        throw new RuntimeException('recovered cache hit reran its factory');
    });
    evictionNeed($hit->jobPath === $replacement->jobPath && $hit->receiptIdentity === $replacement->receiptIdentity
        && $hit->pageBytes() === $png && $factoryCalls === 3, 'recovered cache hit changed output or work count');
    $review->assertCurrent($document);
    evictionNeed(evictionTree($root.'/source') === $sourceBefore && $base->receiptIdentity === $reviewIdentity
        && $review->result() === $document && $document->bytes() === $pdf, 'eviction recovery changed the retained generation or review');
    echo "Resolution eviction recovery: one cache, two entries, one interrupted deletion, automatic recovery, byte cap, rejected evicted result and unchanged source/review passed (three fixture factories; no HTML/PDF generation).\n";
}
