<?php

declare(strict_types=1);

namespace Pliego\Php;

use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\Internal\CanonicalJson;
use RuntimeException;
use Throwable;

/** Owner-private bounded cache. A busy cache rejects work instead of queuing renderers. */
final readonly class PreviewResolutionCache
{
    public function __construct(private string $directory, private int $maxBytes = 268435456)
    {
        if ($maxBytes < 1 || $maxBytes > 268435456) {
            throw new RuntimeException('resolution cache byte budget is invalid');
        }
    }

    /** @internal The factory writes only inside the supplied exclusive job. */
    public function remember(PreviewResult $base, int $page, int $scale, callable $factory): PreviewResolutionResult
    {
        $root = $this->root();
        $lockPath = $root.'/cache.lock';
        if (is_link($lockPath)) {
            throw new RuntimeException('resolution cache lock is unsafe');
        }
        $lock = fopen($lockPath, 'c+b');
        if ($lock === false) {
            throw new RuntimeException('cannot open resolution cache lock');
        }
        try {
            $stat = fstat($lock);
            if ($stat === false || ($stat['mode'] & 0170000) !== 0100000 || $stat['nlink'] !== 1 || ! flock($lock, LOCK_EX | LOCK_NB)) {
                throw new RuntimeException('resolution cache is busy or unsafe');
            }
            $base->assertCurrent();
            $key = hash('sha256', CanonicalJson::encodeFrame([
                'bundle_sha256' => $base->document->deliveryIdentity,
                'base_preview_sha256' => $base->receiptIdentity,
                'engine' => $base->document->metadata['engine'],
                'renderer' => 'vello-cpu',
                'page' => $page,
                'scale' => $scale,
            ], 'resolution cache key'));
            $entries = $this->entries($root);
            $path = $root.'/'.$key;
            if (isset($entries[$key])) {
                $result = $this->load($base, $path);
                if (($result->receipt['page'] ?? null) !== $page || ($result->receipt['scale'] ?? null) !== $scale) {
                    throw new RuntimeException('cached resolution request differs');
                }
                $result->assertCurrent();
                if (array_sum(array_column($entries, 'bytes')) > $this->maxBytes) {
                    throw new RuntimeException('resolution cache exceeds byte budget');
                }
                if (! touch($path.'/resolution.json')) {
                    throw new RuntimeException('cannot retain resolution cache access');
                }

                return $result;
            }
            $pending = $root.'/pending-'.bin2hex(random_bytes(16));
            Api2InputJob::createPrivateRuntimeRoot($pending);
            try {
                $result = $factory($pending);
                if (! $result instanceof PreviewResolutionResult || $result->jobPath !== $pending) {
                    throw new RuntimeException('invalid resolution cache factory result');
                }
                $result->assertCurrent();
                $bytes = $this->entry($pending)['bytes'];
                if ($bytes > $this->maxBytes) {
                    throw new RuntimeException('resolution exceeds cache byte budget');
                }
                uasort($entries, static fn (array $left, array $right): int => $left['access'] <=> $right['access']);
                $total = array_sum(array_column($entries, 'bytes'));
                $retained = count($entries);
                foreach ($entries as $name => $entry) {
                    if ($total + $bytes <= $this->maxBytes && $retained < 4096) {
                        break;
                    }
                    $evicted = $root.'/'.$name;
                    $this->assertOwnedTree($evicted);
                    // Retire atomically before deleting any files. If cleanup is
                    // interrupted, the next lock owner recovers the pending tree.
                    $retired = $root.'/pending-'.bin2hex(random_bytes(16));
                    if (file_exists($retired) || is_link($retired) || ! rename($evicted, $retired)) {
                        throw new RuntimeException('cannot retire resolution cache entry');
                    }
                    $this->remove($retired);
                    $total -= $entry['bytes'];
                    $retained--;
                }
                if (! rename($pending, $path)) {
                    throw new RuntimeException('cannot publish resolution cache entry');
                }

                return new PreviewResolutionResult($base, $path, $result->receipt, $result->receiptIdentity);
            } catch (Throwable $error) {
                if (is_dir($pending)) {
                    $this->remove($pending);
                }
                throw $error;
            }
        } finally {
            flock($lock, LOCK_UN);
            fclose($lock);
        }
    }

    private function root(): string
    {
        if ($this->directory === '' || str_contains($this->directory, "\0") || preg_match('~^(?:/|[A-Za-z]:[/\\\\]|\\\\\\\\)~', $this->directory) !== 1) {
            throw new RuntimeException('resolution cache directory must be absolute');
        }
        for ($cursor = $this->directory; $cursor !== dirname($cursor); $cursor = dirname($cursor)) {
            if (is_link($cursor)) {
                throw new RuntimeException('resolution cache path contains a link');
            }
        }
        if (! file_exists($this->directory)) {
            Api2InputJob::createPrivateRuntimeRoot($this->directory);
        }
        $root = realpath($this->directory);
        if ($root === false) {
            throw new RuntimeException('resolution cache directory must be private and writable');
        }
        Api2InputJob::assertPrivateRuntimeRoot($root);

        return $root;
    }

    private function entries(string $root): array
    {
        $entries = [];
        $pending = 0;
        foreach (array_diff(scandir($root) ?: [], ['.', '..', 'cache.lock']) as $name) {
            if (preg_match('/^(?:pending-|\.pliego-preview-stage-)[0-9a-f]{32}$/D', $name) === 1) {
                if (++$pending > 32) {
                    throw new RuntimeException('resolution cache has too many abandoned jobs');
                }
                // Holding the global work lock proves no live cache caller owns it.
                $this->remove($root.'/'.$name);

                continue;
            }
            if (preg_match('/^[0-9a-f]{64}$/D', $name) !== 1 || count($entries) >= 4096) {
                throw new RuntimeException('resolution cache contains unexpected entries');
            }
            $entries[$name] = $this->entry($root.'/'.$name);
        }

        return $entries;
    }

    private function entry(string $path): array
    {
        if (is_link($path) || ! is_dir($path) || is_link($path.'/output') || ! is_dir($path.'/output')) {
            throw new RuntimeException('resolution cache entry is unsafe');
        }
        $names = array_values(array_diff(scandir($path) ?: [], ['.', '..']));
        sort($names);
        $images = array_values(array_diff(scandir($path.'/output') ?: [], ['.', '..']));
        if ($names !== ['output', 'resolution.json'] || count($images) !== 1 || preg_match('/^page-[0-9]{4}\.png$/D', $images[0]) !== 1) {
            throw new RuntimeException('resolution cache entry has unexpected files');
        }
        $bytes = 0;
        foreach ([$path.'/resolution.json', $path.'/output/'.$images[0]] as $file) {
            $stat = lstat($file);
            if ($stat === false || is_link($file) || ($stat['mode'] & 0170000) !== 0100000 || $stat['nlink'] !== 1 || $stat['size'] < 1) {
                throw new RuntimeException('resolution cache file is unsafe');
            }
            $bytes += $stat['size'];
        }
        if (filesize($path.'/resolution.json') > 1048576 || $bytes > 68157440) {
            throw new RuntimeException('resolution cache entry exceeds byte budget');
        }

        return ['bytes' => $bytes, 'access' => filemtime($path.'/resolution.json')];
    }

    private function load(PreviewResult $base, string $path): PreviewResolutionResult
    {
        $bytes = file_get_contents($path.'/resolution.json', false, null, 0, 1048577);
        if (! is_string($bytes) || strlen($bytes) > 1048576) {
            throw new RuntimeException('invalid cached resolution receipt');
        }

        return new PreviewResolutionResult($base, $path, CanonicalJson::decodeFrame($bytes, 'cached resolution'), 'sha256:'.hash('sha256', $bytes));
    }

    /** Only SDK-generated entries are removed; links and unexpected trees fail closed. */
    private function remove(string $path): void
    {
        $this->assertOwnedTree($path);
        $iterator = new \RecursiveIteratorIterator(new \RecursiveDirectoryIterator($path, \FilesystemIterator::SKIP_DOTS), \RecursiveIteratorIterator::CHILD_FIRST);
        foreach ($iterator as $file) {
            if ($file->isLink() || ! ($file->isDir() ? rmdir($file->getPathname()) : unlink($file->getPathname()))) {
                throw new RuntimeException('cannot remove resolution cache entry');
            }
        }
        if (! rmdir($path)) {
            throw new RuntimeException('cannot remove resolution cache entry');
        }
    }

    private function assertOwnedTree(string $path): void
    {
        $normalize = static fn (string $value): string => PHP_OS_FAMILY === 'Windows' ? strtolower(str_replace('\\', '/', $value)) : $value;
        $root = $this->root();
        $resolved = realpath($path);
        $name = basename($path);
        if ($resolved === false || is_link($path) || ! is_dir($path)
            || $normalize(dirname($resolved)) !== $normalize($root)
            || $normalize($resolved) !== $normalize($path)
            || preg_match('/^(?:[0-9a-f]{64}|(?:pending-|\.pliego-preview-stage-)[0-9a-f]{32})$/D', $name) !== 1
        ) {
            throw new RuntimeException('cannot remove an unsafe resolution tree');
        }
        $count = 0;
        $nativeStage = str_starts_with($name, '.pliego-preview-stage-');
        $bytes = ['input' => 0, 'output' => 0, 'receipt' => 0];
        $iterator = new \RecursiveIteratorIterator(new \RecursiveDirectoryIterator($path, \FilesystemIterator::SKIP_DOTS), \RecursiveIteratorIterator::SELF_FIRST);
        foreach ($iterator as $file) {
            $filePath = $file->getPathname();
            $relative = str_replace('\\', '/', substr($filePath, strlen($path) + 1));
            $real = realpath($filePath);
            if (++$count > 16400 || $file->isLink() || $real === false || $normalize($real) !== $normalize($filePath)) {
                throw new RuntimeException('resolution tree contains a link or exceeds entry budget');
            }
            if ($file->isDir()) {
                if (! in_array($relative, $nativeStage ? ['output'] : ['input', 'input/resources', 'output'], true)) {
                    throw new RuntimeException('resolution tree contains an unexpected directory');
                }

                continue;
            }
            $stat = lstat($filePath);
            if ($stat === false || ($stat['mode'] & 0170000) !== 0100000 || $stat['nlink'] !== 1 || $stat['size'] < 0) {
                throw new RuntimeException('resolution tree contains an unsafe file');
            }
            if ($nativeStage && ! str_starts_with($relative, 'output/')) {
                throw new RuntimeException('native preview stage contains an unexpected file');
            }
            $group = match (true) {
                preg_match('~^input/(?:bundle\.json|scene\.json|document\.pdf|resources/[0-9a-f]{64})$~D', $relative) === 1 => 'input',
                preg_match('~^output/page-(?:000[1-9]|00[1-9][0-9]|0100)\.png$~D', $relative) === 1 => 'output',
                $relative === 'resolution.json' => 'receipt',
                default => throw new RuntimeException('resolution tree contains an unexpected file'),
            };
            $bytes[$group] += $stat['size'];
            if ($bytes['input'] > 134217728 || $bytes['output'] > 67108864 || $bytes['receipt'] > 1048576) {
                throw new RuntimeException('resolution tree exceeds cleanup byte budget');
            }
        }
    }
}
