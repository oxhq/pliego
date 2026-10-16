<?php

declare(strict_types=1);

namespace Pliego\Php {
    /** Test-only hook: preserve the read bytes, then mutate only the selected file after close. */
    function stream_get_contents($stream, ?int $length = null, int $offset = -1): string|false
    {
        $bytes = \stream_get_contents($stream, $length, $offset);
        $hook = &$GLOBALS['pliegoResolutionSnapshotHook'];
        $uri = \stream_get_meta_data($stream)['uri'] ?? null;
        if (\is_array($hook) && \is_string($uri) && \realpath($uri) === $hook['path']) {
            $hook['reads']++;
            if ($hook['armed']) {
                if ($bytes !== $hook['original']) {
                    throw new \RuntimeException('snapshot hook did not observe the original PNG');
                }
                $hook['pending_stream'] = \get_resource_id($stream);
                $hook['armed'] = false;
            }
        }

        return $bytes;
    }

    function fclose($stream): bool
    {
        $id = \get_resource_id($stream);
        $closed = \fclose($stream);
        $hook = &$GLOBALS['pliegoResolutionSnapshotHook'];
        if (\is_array($hook) && $hook['pending_stream'] === $id) {
            $hook['pending_stream'] = null;
            if (! $closed || \file_put_contents($hook['path'], $hook['mutated']) !== \strlen($hook['mutated'])) {
                throw new \RuntimeException('snapshot hook could not mutate the closed PNG');
            }
            $hook['mutations']++;
        }

        return $closed;
    }
}

namespace {
    use Pliego\Php\Internal\CanonicalJson;
    use Pliego\Php\PreviewResolutionResult;
    use Pliego\Php\PreviewResult;
    use Pliego\Php\RenderResult;

    spl_autoload_register(static function (string $class): void {
        if (str_starts_with($class, 'Pliego\\Php\\')) {
            require dirname(__DIR__).'/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
        }
    });

    function snapshotNeed(bool $condition, string $message): void
    {
        if (! $condition) {
            throw new RuntimeException($message);
        }
    }

    function snapshotReject(callable $action, string $expected): void
    {
        try {
            $action();
        } catch (RuntimeException $error) {
            snapshotNeed($error->getMessage() === $expected, 'unexpected rejection: '.$error->getMessage());

            return;
        }
        throw new RuntimeException('changed resolution evidence was accepted');
    }

    $GLOBALS['pliegoResolutionSnapshotHook'] = null;
    $root = sys_get_temp_dir().'/pliego-resolution-snapshot-'.bin2hex(random_bytes(8));
    snapshotNeed(mkdir($root, 0700), 'cannot create snapshot fixture');
    register_shutdown_function(static function () use ($root): void {
        $GLOBALS['pliegoResolutionSnapshotHook'] = null;
        $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
        foreach ($iterator as $file) {
            $file->isDir() && ! $file->isLink() ? rmdir($file->getPathname()) : unlink($file->getPathname());
        }
        rmdir($root);
    });
    foreach (['source', 'source/output', 'resolution', 'resolution/output'] as $directory) {
        snapshotNeed(mkdir($root.'/'.$directory, 0700), 'cannot create fixture directory');
    }
    $descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
    $pdf = '%PDF-snapshot frozen export';
    $scene = CanonicalJson::encodeFrame(['schema' => 'pliego.document-scene', 'version' => 2, 'pages' => [['size_app_units' => ['width' => 60, 'height' => 60]]]], 'snapshot scene');
    $pdfD = $descriptor('document.pdf', $pdf, 'application/pdf');
    $sceneD = $descriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
    $bundle = CanonicalJson::encodeFrame(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => [$pdfD, $sceneD]], 'snapshot bundle');
    $bundleD = $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json');
    foreach (['document.pdf' => $pdf, 'scene.json' => $scene, 'bundle.json' => $bundle] as $name => $bytes) {
        file_put_contents($root.'/source/'.$name, $bytes);
    }
    $png = base64_decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jT9kAAAAASUVORK5CYII=', true);
    snapshotNeed(is_string($png), 'invalid PNG fixture');
    $page = $descriptor('output/page-0001.png', $png, 'image/png');
    file_put_contents($root.'/source/'.$page['path'], $png);
    file_put_contents($root.'/resolution/'.$page['path'], $png);
    $engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
    $source = ['bundle' => $bundleD, 'scene' => $sceneD, 'pdf' => $pdfD];
    $document = new RenderResult($root.'/source/document.pdf', $root.'/source', $root.'/source', ['engine' => $engine, 'delivery' => $source]);
    $previewReceipt = ['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $engine, 'source' => $source, 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96, 'pages' => [$page]];
    $previewJson = CanonicalJson::encodeFrame($previewReceipt, 'snapshot base preview');
    file_put_contents($root.'/source/preview.json', $previewJson);
    $base = new PreviewResult($document, $root.'/source', $previewReceipt, 'sha256:'.hash('sha256', $previewJson));
    $receipt = ['schema' => 'pliego.preview-resolution-result', 'version' => 1, 'engine' => $engine, 'source' => $source, 'renderer' => 'vello-cpu', 'page' => 1, 'scale' => 1, 'dpi' => 96, 'width' => 1, 'height' => 1, 'output' => $page];
    $receiptJson = CanonicalJson::encodeFrame($receipt, 'snapshot resolution');
    file_put_contents($root.'/resolution/resolution.json', $receiptJson);
    $result = new PreviewResolutionResult($base, $root.'/resolution', $receipt, 'sha256:'.hash('sha256', $receiptJson));
    $result->assertCurrent();
    snapshotNeed($result->pageBytes() === $png, 'valid fixture changed PNG bytes');
    foreach (['assertCurrent', 'assertReceipt'] as $method) {
        snapshotNeed((string) (new ReflectionMethod(PreviewResolutionResult::class, $method))->getReturnType() === 'void', 'public validation return type changed');
    }
    $mutated = $png;
    $mutated[0] = chr(ord($mutated[0]) ^ 1);
    $target = realpath($root.'/resolution/'.$page['path']);
    snapshotNeed(is_string($target), 'cannot resolve mutation target');
    $GLOBALS['pliegoResolutionSnapshotHook'] = ['path' => $target, 'original' => $png, 'mutated' => $mutated, 'armed' => true, 'pending_stream' => null, 'reads' => 0, 'mutations' => 0];
    try {
        $served = $result->pageBytes();
    } catch (RuntimeException $error) {
        throw new RuntimeException('pageBytes reopened the PNG after its verified snapshot: '.$error->getMessage(), previous: $error);
    }
    $hook = &$GLOBALS['pliegoResolutionSnapshotHook'];
    snapshotNeed($hook['mutations'] === 1 && $hook['reads'] === 1 && $hook['pending_stream'] === null, 'one-shot mutation did not follow exactly one PNG read');
    snapshotNeed($served === $png && file_get_contents($target) === $mutated && strlen($mutated) === strlen($png), 'served bytes are not the verified snapshot');
    snapshotReject(fn () => $result->pageBytes(), 'preview file changed');
    snapshotNeed($hook['reads'] === 2 && $hook['mutations'] === 1, 'next call reused an old snapshot or repeated the mutation');
    file_put_contents($target, $png);
    snapshotNeed($result->pageBytes() === $png && $hook['reads'] === 3, 'restored PNG did not receive a fresh validation');
    file_put_contents($root.'/resolution/output/unexpected.txt', 'unexpected');
    snapshotReject(fn () => $result->pageBytes(), 'resolution output contains uninventoried entries');
    unlink($root.'/resolution/output/unexpected.txt');
    $result->assertCurrent();
    $base->assertCurrent();
    snapshotNeed($document->bytes() === $pdf, 'snapshot serving changed the frozen PDF');
    echo "Resolution snapshot: one verified PNG read, post-read mutation, fresh-call rejection/restoration and inventory checks passed (fixture bytes only).\n";
}
