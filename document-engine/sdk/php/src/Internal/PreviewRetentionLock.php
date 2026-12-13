<?php

declare(strict_types=1);

namespace Pliego\Php\Internal;

use RuntimeException;

/** @internal Cooperative preview lifecycle; never writes inside a native job. */
final class PreviewRetentionLock
{
    public const LOCK = '.pliego-preview-retention.lock';
    public const RECORD_PREFIX = '.pliego-preview-retention-';
    public const GENERATION_PREFIX = '.pliego-preview-generation-';

    public static function root(string $path): string
    {
        if ($path === '' || str_contains($path, "\0")) {
            throw new RuntimeException('invalid preview retention root');
        }
        for ($cursor = rtrim($path, '/\\'); $cursor !== dirname($cursor); $cursor = dirname($cursor)) {
            if (is_link($cursor)) {
                throw new RuntimeException('preview retention root contains a link');
            }
        }
        $root = realpath($path);
        if ($root === false || ! is_dir($root) || dirname($root) === $root) {
            throw new RuntimeException('preview retention root must be an existing directory');
        }

        return $root;
    }

    /** @return resource|null Null means an exclusive prune lost to active work. */
    public static function acquire(string $root, bool $exclusive, bool $create = false)
    {
        $path = $root.'/'.self::LOCK;
        clearstatcache(true, $path);
        if (! file_exists($path) && ! is_link($path)) {
            if (! $create) {
                return null;
            }
            // Exclusive creation prevents replacing a concurrent caller's lock.
            $new = @fopen($path, 'x+b');
            if (is_resource($new)) {
                fclose($new);
            }
        }
        self::regular($path);
        $lock = @fopen($path, 'rb');
        if ($lock === false) {
            throw new RuntimeException('cannot read preview retention lock');
        }
        $opened = fstat($lock);
        $current = lstat($path);
        if ($opened === false || $current === false || ($opened['mode'] & 0170000) !== 0100000 || $opened['nlink'] !== 1
            || $opened['dev'] !== $current['dev'] || $opened['ino'] !== $current['ino']) {
            fclose($lock);
            throw new RuntimeException('preview retention lock changed');
        }
        if (! flock($lock, ($exclusive ? LOCK_EX : LOCK_SH) | LOCK_NB)) {
            fclose($lock);
            if ($exclusive) {
                return null;
            }
            throw new RuntimeException('preview retention is busy');
        }

        return $lock;
    }

    public static function release($lock): void
    {
        if (is_resource($lock)) {
            flock($lock, LOCK_UN);
            fclose($lock);
        }
    }

    /** Legacy, unenrolled results retain their existing read-only behavior. */
    public static function read(string $job, callable $operation): mixed
    {
        $name = basename($job);
        if (preg_match('/^preview-([0-9a-f]{32})$/D', $name, $matches) !== 1) {
            return $operation();
        }
        $root = self::root(dirname($job));
        $record = $root.'/'.self::RECORD_PREFIX.$matches[1];
        clearstatcache(true, $record);
        if (! file_exists($record) && ! is_link($record)) {
            return $operation();
        }
        $lock = self::acquire($root, false);
        if ($lock === null) {
            throw new RuntimeException('managed preview has no retention lock');
        }
        try {
            if (self::status($record) !== 'success') {
                throw new RuntimeException('preview is not retained successfully');
            }

            return $operation();
        } finally {
            self::release($lock);
        }
    }

    public static function status(string $path): string
    {
        self::regular($path);
        $contents = @file_get_contents($path, false, null, 0, 17);
        if (! in_array($contents, ["running\n", "success\n", "failure\n"], true)) {
            throw new RuntimeException('invalid preview retention status');
        }

        return trim($contents);
    }

    public static function regular(string $path): array
    {
        clearstatcache(true, $path);
        $stat = @lstat($path);
        if ($stat === false || is_link($path) || ($stat['mode'] & 0170000) !== 0100000 || $stat['nlink'] !== 1) {
            throw new RuntimeException('preview retention requires a single-link regular file');
        }

        return $stat;
    }
}
