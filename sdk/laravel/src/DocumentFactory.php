<?php

declare(strict_types=1);

namespace Pliego\Laravel;

use Closure;
use Illuminate\Contracts\Filesystem\Factory as FilesystemFactory;
use Illuminate\Contracts\View\Factory as ViewFactory;
use Pliego\Laravel\Internal\RetainedPdfStorage;
use Pliego\Laravel\Internal\VerifiedPdfDownload;
use Pliego\Php\DocumentEngine;
use Pliego\Php\PreviewEngine;
use Pliego\Php\PreviewResolutionCache;
use Pliego\Php\PreviewResolutionResponse;
use Pliego\Php\PreviewResolutionResult;
use Pliego\Php\PreviewResult;
use Pliego\Php\RenderOptions;
use Pliego\Php\RenderResult;
use RuntimeException;
use Symfony\Component\HttpFoundation\StreamedResponse;

final readonly class DocumentFactory
{
    public function __construct(
        private ViewFactory $views,
        private DocumentEngine $engine,
        private RenderOptions $defaults,
        private ?FilesystemFactory $filesystems = null,
        private ?string $defaultStorageDisk = null,
        private PreviewEngine|Closure|null $previewEngine = null,
    ) {}

    /**
     * @param  array<string, mixed>  $data
     */
    public function view(string $name, array $data = []): PendingDocument
    {
        return new PendingDocument(
            $this->views,
            $this->engine,
            $this->defaults,
            $name,
            $data,
            $this->filesystems,
            $this->defaultStorageDisk,
            $this->previewEngine,
        );
    }

    /** Download an explicit retained PDF without creating or rendering a view. */
    public function downloadResult(RenderResult $result, string $filename = 'document.pdf'): StreamedResponse
    {
        return VerifiedPdfDownload::response($result, $filename);
    }

    /**
     * Store an explicit retained PDF without creating or rendering a view.
     *
     * @param array<string, mixed> $options
     */
    public function storeResult(RenderResult $result, string $path, ?string $disk = null, array $options = []): StoredDocument
    {
        return (new RetainedPdfStorage($this->filesystems, $this->defaultStorageDisk))->storeResult($result, $path, $disk, $options);
    }

    /**
     * Store an explicit retained PDF and verify readback through the same disk.
     *
     * @param array<string, mixed> $options
     */
    public function storeVerifiedResult(RenderResult $result, string $path, ?string $disk = null, array $options = []): StoredDocument
    {
        return (new RetainedPdfStorage($this->filesystems, $this->defaultStorageDisk))->storeVerifiedResult($result, $path, $disk, $options);
    }

    /** Replay an explicit retained generation without rendering a view. */
    public function previewResult(RenderResult $result): PreviewResult
    {
        if ($this->previewEngine === null) {
            throw new RuntimeException('Pliego preview engine is not configured');
        }

        $engine = $this->previewEngine instanceof Closure ? ($this->previewEngine)() : $this->previewEngine;

        return $engine->preview($result);
    }

    /** Resolve one native page from an explicit retained preview without rendering a view. */
    public function previewPageResolution(PreviewResult $preview, int $page, int $scale, ?PreviewResolutionCache $cache = null): PreviewResolutionResult
    {
        return $this->resolutionEngine()->pageResolution($preview, $page, $scale, $cache);
    }

    /** JSON body for an application-owned authenticated resolution route. */
    public function previewResolutionResponse(PreviewResult $preview, array $request, ?PreviewResolutionCache $cache = null): string
    {
        return PreviewResolutionResponse::json($this->resolutionEngine(), $preview, $request, $cache);
    }

    private function resolutionEngine(): PreviewEngine
    {
        if ($this->previewEngine === null) {
            throw new RuntimeException('Pliego preview engine is not configured');
        }

        return $this->previewEngine instanceof Closure ? ($this->previewEngine)() : $this->previewEngine;
    }
}
