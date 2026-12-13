<?php

declare(strict_types=1);

namespace Pliego\Laravel;

// Bounded fixture faults use PHP's namespaced function resolution. Production
// exposes no test hook, and all ordinary writes/flushes/renames delegate to PHP.
function fwrite(mixed $stream, string $data, ?int $length = null): int|false
{
    $path = stream_get_meta_data($stream)['uri'] ?? '';
    if (($GLOBALS['pliego_test_receipt_fault'] ?? null) === 'short-write' && str_contains($path, '.receipt-')) {
        return \fwrite($stream, substr($data, 0, 7));
    }

    return $length === null ? \fwrite($stream, $data) : \fwrite($stream, $data, $length);
}

function fflush(mixed $stream): bool
{
    $path = stream_get_meta_data($stream)['uri'] ?? '';
    if (str_contains($path, '.receipt-')) {
        if (($GLOBALS['pliego_test_receipt_fault'] ?? null) === 'flush-interruption') {
            throw new \RuntimeException('bounded receipt fixture interruption');
        }
        if (($GLOBALS['pliego_test_receipt_fault'] ?? null) === 'publish-collision') {
            file_put_contents($GLOBALS['pliego_test_receipt_target'], 'existing complete receipt sentinel');
        }
    }

    return \fflush($stream);
}

function rename(string $source, string $destination): bool
{
    if (($GLOBALS['pliego_test_receipt_fault'] ?? null) === 'rename-failure'
        && str_contains(basename($source), '.receipt-')) {
        return false;
    }

    return \rename($source, $destination);
}
