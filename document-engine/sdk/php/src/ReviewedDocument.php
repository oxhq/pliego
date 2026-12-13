<?php

declare(strict_types=1);

namespace Pliego\Php;

use RuntimeException;

/** Review acknowledgement, not authorization or a storage transaction. */
final readonly class ReviewedDocument
{
    public function __construct(public PreviewResult $preview) {}

    public function assertCurrent(?RenderResult $document = null): void
    {
        if ($document !== null && $document !== $this->preview->document) {
            throw new RuntimeException('review belongs to a different generation');
        }
        $this->preview->assertCurrent();
    }

    public function result(): RenderResult
    {
        $this->assertCurrent();

        return $this->preview->document;
    }
}
