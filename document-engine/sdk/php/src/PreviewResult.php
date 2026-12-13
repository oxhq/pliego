<?php

declare(strict_types=1);

namespace Pliego\Php;

use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\Internal\PreviewRetentionLock;
use RuntimeException;

/** A native preview receipt bound to one retained generation. */
final readonly class PreviewResult
{
    public function __construct(public RenderResult $document, public string $jobPath, public array $receipt, public string $receiptIdentity) {}

    public function assertCurrent(): void
    {
        PreviewRetentionLock::read($this->jobPath, fn () => $this->assertCurrentUnlocked());
    }

    private function assertCurrentUnlocked(): void
    {
        PreviewEngine::assertSource($this->document);
        $bytes = PreviewEngine::readReceipt($this->jobPath.'/preview.json', $this->receiptIdentity);
        $retained = CanonicalJson::decodeFrame($bytes, 'retained preview receipt');
        if (! PreviewEngine::same($retained, $this->receipt)) {
            throw new RuntimeException('in-memory preview receipt differs from retained receipt');
        }
        PreviewEngine::assertReceipt($this->document, $this->jobPath, $retained);
    }

    public function approve(): ReviewedDocument
    {
        $this->assertCurrent();

        return new ReviewedDocument($this);
    }

    /** Return hash-verified native PNG bytes for a one-based page number. */
    public function pageBytes(int $number): string
    {
        if ($number < 1 || $number > count($this->receipt['pages'] ?? [])) {
            throw new \InvalidArgumentException('preview page number is out of range');
        }
        return PreviewRetentionLock::read($this->jobPath, function () use ($number): string {
            $this->assertCurrentUnlocked();
            $page = $this->receipt['pages'][$number - 1];

            return PreviewEngine::verifiedBytes($this->jobPath.'/'.$page['path'], $page);
        });
    }
}
