<?php

declare(strict_types=1);

namespace Pliego\Php;

use RuntimeException;

final readonly class RenderResult
{
    public string $jobPath;
    public string $runtimeJobPath;
    public string $inputPath;
    public string $deliveryPath;
    public string $diagnosticsPath;
    public string $scenePath;
    public string $bundlePath;
    public ?string $deliveryIdentity;

    /**
     * @param array<string, mixed> $metadata
     * @param array<string, mixed> $bridgeTimings
     */
    public function __construct(
        public string $pdfPath,
        public string $artifactsPath,
        public string $inputBundlePath,
        public array $metadata,
        public array $bridgeTimings = [],
        ?string $jobPath = null,
        ?string $runtimeJobPath = null,
        ?string $inputPath = null,
        ?string $deliveryPath = null,
        ?string $diagnosticsPath = null,
        ?string $scenePath = null,
        ?string $bundlePath = null,
    ) {
        $this->jobPath = $jobPath ?? dirname($inputBundlePath);
        $this->runtimeJobPath = $runtimeJobPath ?? $this->jobPath;
        $this->inputPath = $inputPath ?? $inputBundlePath;
        $this->deliveryPath = $deliveryPath ?? dirname($pdfPath);
        $this->diagnosticsPath = $diagnosticsPath ?? $artifactsPath;
        $this->scenePath = $scenePath ?? $this->deliveryPath.DIRECTORY_SEPARATOR.'scene.json';
        $this->bundlePath = $bundlePath ?? $this->deliveryPath.DIRECTORY_SEPARATOR.'bundle.json';
        $identity = $metadata['delivery']['bundle']['sha256'] ?? null;
        $this->deliveryIdentity = is_string($identity) ? $identity : null;
    }

    /** API 2 reads verify the frozen delivery; legacy API 1 reads remain compatible. */
    public function bytes(): string
    {
        if (($this->metadata['engine']['api'] ?? null) === 2 || array_key_exists('delivery', $this->metadata)) {
            $snapshot = $this->verifiedPdfStream();
            try {
                $bytes = stream_get_contents($snapshot);
                if ($bytes === false || strlen($bytes) !== $this->metadata['delivery']['pdf']['bytes']) {
                    throw new RuntimeException('cannot read verified PDF delivery snapshot');
                }

                return $bytes;
            } finally {
                fclose($snapshot);
            }
        }

        $bytes = file_get_contents($this->pdfPath);
        if ($bytes === false) {
            throw new RuntimeException("cannot read rendered PDF {$this->pdfPath}");
        }

        return $bytes;
    }

    /**
     * Snapshot and verify the exact PDF stream to be delivered, without reopening
     * the retained path after verification. Requires an API 2 delivery descriptor;
     * legacy API 1 results remain readable through bytes(). Caller closes stream.
     *
     * @return resource
     */
    public function verifiedPdfStream()
    {
        $descriptor = $this->metadata['delivery']['pdf'] ?? null;
        if (!is_array($descriptor)
            || !is_int($descriptor['bytes'] ?? null)
            || $descriptor['bytes'] < 1
            || !is_string($descriptor['sha256'] ?? null)
            || preg_match('/^sha256:[0-9a-f]{64}$/D', $descriptor['sha256']) !== 1
        ) {
            throw new RuntimeException('verified PDF delivery requires an API 2 PDF descriptor');
        }

        $source = @fopen($this->pdfPath, 'rb');
        if (!is_resource($source)) {
            throw new RuntimeException("cannot open rendered PDF {$this->pdfPath}");
        }
        $snapshot = null;
        try {
            // Spill large PDFs to a temporary file rather than buffering in memory.
            $snapshot = fopen('php://temp/maxmemory:2097152', 'w+b');
            if (!is_resource($snapshot)) {
                throw new RuntimeException('cannot create PDF delivery snapshot');
            }
            $copied = stream_copy_to_stream($source, $snapshot, $descriptor['bytes']);
            if ($copied === false || !rewind($snapshot)) {
                throw new RuntimeException('cannot snapshot rendered PDF');
            }
            $hash = hash_init('sha256');
            $hashed = hash_update_stream($hash, $snapshot);
            if ($copied !== $descriptor['bytes'] || fgetc($source) !== false || $hashed !== $copied
                || 'sha256:'.hash_final($hash) !== $descriptor['sha256']
            ) {
                throw new RuntimeException('rendered PDF does not match its delivery descriptor');
            }
            if (!rewind($snapshot)) {
                throw new RuntimeException('cannot rewind verified PDF delivery snapshot');
            }

            return $snapshot;
        } catch (\Throwable $error) {
            if (is_resource($snapshot)) {
                fclose($snapshot);
            }
            throw $error;
        } finally {
            fclose($source);
        }
    }
}
