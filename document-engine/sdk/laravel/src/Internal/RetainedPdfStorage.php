<?php

declare(strict_types=1);

namespace Pliego\Laravel\Internal;

use Illuminate\Contracts\Filesystem\Factory as FilesystemFactory;
use InvalidArgumentException;
use Pliego\Laravel\Exception\DocumentStorageException;
use Pliego\Laravel\StoredDocument;
use Pliego\Php\RenderResult;
use RuntimeException;
use Throwable;

/** @internal Snapshot-backed storage shared by retained-result entry points. */
final readonly class RetainedPdfStorage
{
    public function __construct(
        private ?FilesystemFactory $filesystems,
        private ?string $defaultStorageDisk,
    ) {}

    /** @param array<string, mixed> $options */
    public function storeResult(
        RenderResult $result,
        string $path,
        ?string $disk = null,
        array $options = [],
    ): StoredDocument {
        $disk = $this->storageDisk($path, $disk);

        try {
            if ($this->filesystems === null) {
                throw new RuntimeException('Laravel filesystem storage is not available');
            }

            $stream = $result->verifiedPdfStream();
            try {
                if (! $this->filesystems->disk($disk)->writeStream($path, $stream, $options)) {
                    throw new RuntimeException('filesystem write returned false');
                }
            } finally {
                if (is_resource($stream)) {
                    fclose($stream);
                }
            }
        } catch (Throwable $error) {
            throw new DocumentStorageException($disk, $path, $result, $error);
        }

        return new StoredDocument($disk, $path, $result);
    }

    /** @param array<string, mixed> $options */
    public function storeVerifiedResult(
        RenderResult $result,
        string $path,
        ?string $disk = null,
        array $options = [],
    ): StoredDocument {
        $disk = $this->storageDisk($path, $disk);

        try {
            if ($this->filesystems === null) {
                throw new RuntimeException('Laravel filesystem storage is not available');
            }
            $snapshot = $result->verifiedPdfStream();
            try {
                $adapter = $this->filesystems->disk($disk);
                if (! $adapter->writeStream($path, $snapshot, $options)) {
                    throw new RuntimeException('filesystem write returned false');
                }
            } finally {
                if (is_resource($snapshot)) {
                    fclose($snapshot);
                }
            }

            $readback = $adapter->readStream($path);
            if (! is_resource($readback) || get_resource_type($readback) !== 'stream') {
                throw new RuntimeException('filesystem readback did not return a stream');
            }
            try {
                $descriptor = $result->metadata['delivery']['pdf'];
                $remaining = $descriptor['bytes'];
                $hash = hash_init('sha256');
                while ($remaining > 0) {
                    $chunk = fread($readback, min(65536, $remaining));
                    if ($chunk === false || $chunk === '') {
                        throw new RuntimeException('filesystem readback ended before the expected PDF length');
                    }
                    $remaining -= strlen($chunk);
                    hash_update($hash, $chunk);
                }
                // Read at most one additional byte; never drain an oversized stream.
                $extra = fread($readback, 1);
                if ($extra === false || ($extra === '' && ! feof($readback))) {
                    throw new RuntimeException('filesystem readback could not establish end of PDF');
                }
                if ($extra !== '' || 'sha256:'.hash_final($hash) !== $descriptor['sha256']) {
                    throw new RuntimeException('filesystem readback does not match the rendered PDF');
                }
            } finally {
                fclose($readback);
            }
        } catch (Throwable $error) {
            throw new DocumentStorageException($disk, $path, $result, $error);
        }

        return new StoredDocument($disk, $path, $result, readbackVerified: true);
    }

    public function storageDisk(string $path, ?string $disk): string
    {
        if ($path === '' || str_contains($path, "\0")) {
            throw new InvalidArgumentException('PDF storage path is invalid');
        }
        $disk ??= $this->defaultStorageDisk;
        if ($disk === null) {
            throw new InvalidArgumentException('PDF storage disk is not configured');
        }
        if ($disk === '' || str_contains($disk, "\0")) {
            throw new InvalidArgumentException('PDF storage disk is invalid');
        }

        return $disk;
    }
}
