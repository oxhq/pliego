<?php

declare(strict_types=1);

namespace Pliego\Laravel;

use BadMethodCallException;
use Closure;
use Illuminate\Contracts\Filesystem\Factory as FilesystemFactory;
use Illuminate\Contracts\View\Factory as ViewFactory;
use InvalidArgumentException;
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
use Symfony\Component\HttpFoundation\BinaryFileResponse;
use Symfony\Component\HttpFoundation\StreamedResponse;

/**
 * Blade-to-one-shot API 2 render request.
 */
final class PendingDocument
{
    /** @var array<string, string> */
    private array $assets = [];

    private string $locale;

    private string $timezone;

    private string $pageSize;

    private string $pageMargins;

    private ?array $profile;

    private string $entrypoint;

    /**
     * @param  array<string, mixed>  $data
     */
    public function __construct(
        private readonly ViewFactory $views,
        private readonly DocumentEngine $engine,
        private readonly RenderOptions $defaults,
        private readonly string $view,
        private readonly array $data,
        private readonly ?FilesystemFactory $filesystems = null,
        private readonly ?string $defaultStorageDisk = null,
        private readonly PreviewEngine|Closure|null $previewEngine = null,
    ) {
        $this->locale = $defaults->locale;
        $this->timezone = $defaults->timezone;
        $this->pageSize = $defaults->pageSize;
        $this->pageMargins = $defaults->pageMargins;
        $this->profile = $defaults->profile;
        $this->entrypoint = $defaults->entrypoint;
    }

    public function entrypoint(string $path): self
    {
        \Pliego\Php\Internal\Api2InputJob::validateEntrypoint($path);
        $this->entrypoint = $path;

        return $this;
    }

    public function pdfUa2(): self
    {
        $this->profile = RenderOptions::PDFUA2_2024;

        return $this;
    }

    public function pageSize(string $value): self
    {
        $this->pageSize = $value;

        return $this;
    }

    public function margins(string $value): self
    {
        $this->pageMargins = $value;

        return $this;
    }

    public function locale(string $value): self
    {
        $this->locale = $value;

        return $this;
    }

    public function timezone(string $value): self
    {
        $this->timezone = $value;

        return $this;
    }

    public function denyNetwork(): self
    {
        return $this;
    }

    /**
     * @deprecated API 2 profile-null denies live network access. Prefetch and pass the resource to asset().
     */
    public function allowHttpRoot(string $url): self
    {
        throw new BadMethodCallException(
            'Pliego API 2 denies live network access; prefetch the resource and pass it to asset()',
        );
    }

    public function asset(string $bundlePath, string $source): self
    {
        $this->assets[$bundlePath] = $source;

        return $this;
    }

    public function render(): RenderResult
    {
        $totalStartedAt = hrtime(true);
        $viewStartedAt = hrtime(true);
        $html = $this->views->make($this->view, $this->data)->render();
        $viewFinishedAt = hrtime(true);

        return $this->engine->render(
            $html,
            new RenderOptions(
                locale: $this->locale,
                timezone: $this->timezone,
                pageSize: $this->pageSize,
                pageMargins: $this->pageMargins,
                allowedHttpRoots: $this->defaults->allowedHttpRoots,
                epochUnixMilliseconds: $this->defaults->epochUnixMilliseconds,
                virtualSpanMilliseconds: $this->defaults->virtualSpanMilliseconds,
                ordinaryTasks: $this->defaults->ordinaryTasks,
                microtasks: $this->defaults->microtasks,
                renderingOpportunities: $this->defaults->renderingOpportunities,
                mutations: $this->defaults->mutations,
                hostWallMilliseconds: $this->defaults->hostWallMilliseconds,
                diagnosticsRetention: $this->defaults->diagnosticsRetention,
                profile: $this->profile,
                entrypoint: $this->entrypoint,
            ),
            $this->assets,
            bridgeContext: [
                'total_started_ns' => $totalStartedAt,
                'laravel_setup_ns' => $viewStartedAt - $totalStartedAt,
                'view_render_ns' => $viewFinishedAt - $viewStartedAt,
            ],
        );
    }

    /** Replay an explicit retained generation; mutable request options are ignored. */
    public function previewResult(RenderResult $result): PreviewResult
    {
        if ($this->previewEngine === null) {
            throw new RuntimeException('Pliego preview engine is not configured');
        }

        $engine = $this->previewEngine instanceof Closure ? ($this->previewEngine)() : $this->previewEngine;

        return $engine->preview($result);
    }

    /** Mutable request options do not affect an explicit retained preview. */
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

    public function download(string $filename = 'document.pdf'): BinaryFileResponse
    {
        if ($filename === '' || basename($filename) !== $filename || str_contains($filename, "\0")) {
            throw new InvalidArgumentException('PDF filename must be a plain file name');
        }
        $result = $this->render();

        return response()->download(
            $result->pdfPath,
            $filename,
            ['Content-Type' => 'application/pdf'],
        );
    }

    /**
     * Download an already rendered PDF from a verified snapshot, without rerendering.
     * The response sends its content once; releasing an unused response closes it.
     */
    public function downloadResult(RenderResult $result, string $filename = 'document.pdf'): StreamedResponse
    {
        return VerifiedPdfDownload::response($result, $filename);
    }

    /**
     * @param  array<string, mixed>  $options
     */
    public function store(
        string $path,
        ?string $disk = null,
        array $options = [],
    ): StoredDocument {
        $disk = $this->storageDisk($path, $disk);

        return $this->storeResult($this->render(), $path, $disk, $options);
    }

    /**
     * Store an already rendered result without consulting or rendering this request.
     *
     * @param  array<string, mixed>  $options
     */
    public function storeResult(
        RenderResult $result,
        string $path,
        ?string $disk = null,
        array $options = [],
    ): StoredDocument {
        return (new RetainedPdfStorage($this->filesystems, $this->defaultStorageDisk))->storeResult($result, $path, $disk, $options);
    }

    /**
     * Write one verified snapshot and verify exact readback through the same disk.
     * After a failed verification, no further storage changes are made; application
     * recovery owns the object that the initial write may already have changed.
     *
     * @param  array<string, mixed>  $options
     */
    public function storeVerifiedResult(
        RenderResult $result,
        string $path,
        ?string $disk = null,
        array $options = [],
    ): StoredDocument {
        return (new RetainedPdfStorage($this->filesystems, $this->defaultStorageDisk))->storeVerifiedResult($result, $path, $disk, $options);
    }

    private function storageDisk(string $path, ?string $disk): string
    {
        return (new RetainedPdfStorage($this->filesystems, $this->defaultStorageDisk))->storageDisk($path, $disk);
    }
}
