<?php

declare(strict_types=1);

namespace Pliego\Laravel\Facades;

use Illuminate\Support\Facades\Facade;
use Pliego\Laravel\DocumentFactory;

/**
 * @method static \Pliego\Laravel\PendingDocument view(string $name, array $data = [])
 * @method static \Symfony\Component\HttpFoundation\StreamedResponse downloadResult(\Pliego\Php\RenderResult $result, string $filename = 'document.pdf')
 * @method static \Pliego\Laravel\StoredDocument storeResult(\Pliego\Php\RenderResult $result, string $path, ?string $disk = null, array $options = [])
 * @method static \Pliego\Laravel\StoredDocument storeVerifiedResult(\Pliego\Php\RenderResult $result, string $path, ?string $disk = null, array $options = [])
 * @method static \Pliego\Php\PreviewResult previewResult(\Pliego\Php\RenderResult $result)
 * @method static \Pliego\Php\PreviewResolutionResult previewPageResolution(\Pliego\Php\PreviewResult $preview, int $page, int $scale, ?\Pliego\Php\PreviewResolutionCache $cache = null)
 * @method static string previewResolutionResponse(\Pliego\Php\PreviewResult $preview, array $request, ?\Pliego\Php\PreviewResolutionCache $cache = null)
 */
final class Document extends Facade
{
    protected static function getFacadeAccessor(): string
    {
        return DocumentFactory::class;
    }
}
