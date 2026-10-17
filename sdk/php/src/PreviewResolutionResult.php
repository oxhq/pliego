<?php

declare(strict_types=1);

namespace Pliego\Php;

use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\Internal\PreviewRetentionLock;
use RuntimeException;

/** A disposable page-resolution receipt; it does not replace or approve the base preview. */
final readonly class PreviewResolutionResult
{
    public function __construct(public PreviewResult $base, public string $jobPath, public array $receipt, public string $receiptIdentity) {}

    public function assertCurrent(): void
    {
        $this->verifiedCurrentPageBytes();
    }

    public function pageBytes(): string
    {
        return $this->verifiedCurrentPageBytes();
    }

    private function verifiedCurrentPageBytes(): string
    {
        return PreviewRetentionLock::read($this->base->jobPath, fn (): string => $this->verifiedCurrentPageBytesUnlocked());
    }

    private function verifiedCurrentPageBytesUnlocked(): string
    {
        $this->base->assertCurrent();
        $bytes = PreviewEngine::readReceipt($this->jobPath.'/resolution.json', $this->receiptIdentity);
        $retained = CanonicalJson::decodeFrame($bytes, 'retained resolution receipt');
        if (! PreviewEngine::same($retained, $this->receipt)) {
            throw new RuntimeException('in-memory resolution differs from retained receipt');
        }
        return self::verifiedReceiptPageBytes($this->base, $this->jobPath, $retained);
    }

    /** @internal Validate every member before retaining or serving native output. */
    public static function assertReceipt(PreviewResult $base, string $job, array $receipt): void
    {
        self::verifiedReceiptPageBytes($base, $job, $receipt);
    }

    private static function verifiedReceiptPageBytes(PreviewResult $base, string $job, array $receipt): string
    {
        self::keys($receipt, ['schema', 'version', 'engine', 'source', 'renderer', 'page', 'scale', 'dpi', 'width', 'height', 'output']);
        foreach (['schema' => 'pliego.preview-resolution-result', 'version' => 1, 'engine' => $base->document->metadata['engine'] ?? null, 'source' => $base->receipt['source'], 'renderer' => 'vello-cpu'] as $key => $value) {
            if ($value === null || ! PreviewEngine::same($receipt[$key], $value)) {
                throw new RuntimeException('invalid resolution receipt identity');
            }
        }
        $page = $receipt['page'];
        $scale = $receipt['scale'];
        if (! is_int($page) || $page < 1 || $page > count($base->receipt['pages']) || ! is_int($scale) || $scale < 1 || $scale > 4 || $receipt['dpi'] !== 96 * $scale) {
            throw new RuntimeException('invalid resolution page or scale');
        }
        $output = $receipt['output'];
        if (! is_array($output)) {
            throw new RuntimeException('invalid resolution output');
        }
        self::keys($output, ['path', 'media_type', 'sha256', 'bytes']);
        if ($output['path'] !== sprintf('output/page-%04d.png', $page) || $output['media_type'] !== 'image/png' || ! is_int($output['bytes']) || $output['bytes'] < 1 || $output['bytes'] > 67108864) {
            throw new RuntimeException('invalid resolution output descriptor');
        }
        $scene = CanonicalJson::decodeFrame(PreviewEngine::verifiedBytes($base->document->scenePath, $base->document->metadata['delivery']['scene']), 'resolution scene');
        $geometry = $scene['pages'][$page - 1]['size_app_units'] ?? [];
        foreach (['width', 'height'] as $axis) {
            $units = $geometry[$axis] ?? null;
            if (! is_int($units) || $units < 1 || $units > 240000000 || $receipt[$axis] !== intdiv($units * $scale + 59, 60)) {
                throw new RuntimeException('resolution dimensions differ from scene');
            }
        }
        if ($receipt['width'] * $receipt['height'] > 16000000) {
            throw new RuntimeException('resolution pixels exceed budget');
        }
        $png = PreviewEngine::verifiedBytes($job.'/'.$output['path'], $output);
        $size = getimagesizefromstring($png);
        if (! str_starts_with($png, "\x89PNG\r\n\x1a\n") || $size === false || ($size[2] ?? null) !== IMAGETYPE_PNG || $size[0] !== $receipt['width'] || $size[1] !== $receipt['height']) {
            throw new RuntimeException('resolution PNG dimensions differ from receipt');
        }
        $actual = array_values(array_diff(scandir($job.'/output') ?: [], ['.', '..']));
        if ($actual !== [basename($output['path'])]) {
            throw new RuntimeException('resolution output contains uninventoried entries');
        }

        // Serve the exact snapshot whose identity and dimensions were checked.
        return $png;
    }

    private static function keys(array $value, array $keys): void
    {
        $actual = array_keys($value);
        sort($actual);
        sort($keys);
        if ($actual !== $keys) {
            throw new RuntimeException('unexpected resolution contract fields');
        }
    }
}
