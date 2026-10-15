<?php

declare(strict_types=1);

namespace Pliego\Php;

use InvalidArgumentException;
use RuntimeException;

/** JSON body for an application-authenticated same-origin resolution route. */
final class PreviewResolutionResponse
{
    public const MAX_JSON_BYTES = 89494872;

    /**
     * Accept the four GET query members emitted by PreviewViewer. The application
     * selects the retained preview and owns authentication and HTTP headers.
     */
    public static function json(PreviewEngine $engine, PreviewResult $base, array $request, ?PreviewResolutionCache $cache = null): string
    {
        $keys = array_keys($request);
        sort($keys);
        if ($keys !== ['base_preview_sha256', 'bundle_sha256', 'page', 'scale']) {
            throw new InvalidArgumentException('resolution request has unexpected fields');
        }
        foreach (['bundle_sha256', 'base_preview_sha256'] as $key) {
            if (! is_string($request[$key]) || preg_match('/^sha256:[0-9a-f]{64}$/D', $request[$key]) !== 1) {
                throw new InvalidArgumentException('resolution request identity is invalid');
            }
        }
        if ($request['bundle_sha256'] !== $base->document->deliveryIdentity || $request['base_preview_sha256'] !== $base->receiptIdentity) {
            throw new RuntimeException('resolution request refers to a stale generation or preview');
        }
        $number = static function (mixed $value, int $maximum): int {
            if (is_string($value) && preg_match('/^[1-9][0-9]{0,2}$/D', $value) === 1) {
                $value = (int) $value;
            }
            if (! is_int($value) || $value < 1 || $value > $maximum) {
                throw new InvalidArgumentException('resolution page or scale is invalid');
            }

            return $value;
        };
        $page = $number($request['page'], count($base->receipt['pages'] ?? []));
        $scale = $number($request['scale'], 4);
        $result = $engine->pageResolution($base, $page, $scale, $cache);
        $png = $result->pageBytes();
        $receipt = $result->receipt;
        $descriptor = $receipt['output'];
        $json = json_encode([
            'schema' => 'pliego.preview-resolution-response',
            'version' => 1,
            'bundle_sha256' => $base->document->deliveryIdentity,
            'base_preview_sha256' => $base->receiptIdentity,
            'receipt_sha256' => $result->receiptIdentity,
            'page' => $page,
            'scale' => $scale,
            'dpi' => $receipt['dpi'],
            'width' => $receipt['width'],
            'height' => $receipt['height'],
            'media_type' => 'image/png',
            'sha256' => $descriptor['sha256'],
            'bytes' => strlen($png),
            'png_base64' => base64_encode($png),
        ], JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR);
        if (strlen($json) > self::MAX_JSON_BYTES) {
            throw new RuntimeException('resolution response exceeds byte budget');
        }

        return $json;
    }
}
