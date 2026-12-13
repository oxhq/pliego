<?php

declare(strict_types=1);

namespace Pliego\Php;

use InvalidArgumentException;
use Pliego\Php\Internal\PreviewRetentionLock;
use RuntimeException;

/** Explicit expiry of SDK-enrolled previews, independent of retained generations. */
final class PreviewRetention
{
    /** @return array{jobs:int,success_jobs:int,failure_jobs:int,bytes:int,busy:bool} */
    public function prune(string $root, int $successRetentionSeconds, int $failureRetentionSeconds, bool $dryRun = false): array
    {
        if ($successRetentionSeconds < 0 || $failureRetentionSeconds < 0) {
            throw new InvalidArgumentException('preview retention seconds must be zero or greater');
        }
        $root = PreviewRetentionLock::root($root);
        $result = ['jobs' => 0, 'success_jobs' => 0, 'failure_jobs' => 0, 'bytes' => 0, 'busy' => false];
        // Never enroll a legacy tree by pruning it. In particular a dry run is read-only.
        $lock = PreviewRetentionLock::acquire($root, true);
        if ($lock === null) {
            $result['busy'] = file_exists($root.'/'.PreviewRetentionLock::LOCK);

            return $result;
        }
        try {
            $now = time();
            foreach (new \FilesystemIterator($root, \FilesystemIterator::SKIP_DOTS) as $entry) {
                if (preg_match('/^\.pliego-preview-retention-([0-9a-f]{32})$/D', $entry->getFilename(), $match) !== 1) {
                    continue;
                }
                $record = $entry->getPathname();
                try {
                    $status = PreviewRetentionLock::status($record);
                } catch (RuntimeException) {
                    // A malformed or linked marker does not grant ownership,
                    // and must not prevent cleanup of other valid entries.
                    continue;
                }
                $recordStat = PreviewRetentionLock::regular($record);
                $job = $root.'/preview-'.$match[1];
                $envelope = $root.'/'.PreviewRetentionLock::GENERATION_PREFIX.$match[1];
                $contents = $this->inspect($job);
                $privateContents = $this->inspect($envelope, true);
                if ($contents === null || $privateContents === null) {
                    continue;
                }
                [$bytes, $paths, $latest] = $contents;
                [$privateBytes, $privatePaths, $privateLatest] = $privateContents;
                $bytes += $privateBytes;
                $paths = [...$paths, ...$privatePaths];
                $latest = max($latest, $privateLatest);
                $success = $status === 'success';
                if ($success && is_dir($envelope)) {
                    // Success is published only after the envelope was removed.
                    // An unexpected later envelope cannot inherit its ownership.
                    continue;
                }
                $retention = $success ? $successRetentionSeconds : $failureRetentionSeconds;
                // Incomplete writers may have died after their initial status write.
                // Count age from their last owned file, never from an older root mtime.
                $modified = $success ? $recordStat['mtime'] : max($recordStat['mtime'], $latest);
                if ($modified > $now - $retention) {
                    continue;
                }
                $result['jobs']++;
                $result[$success ? 'success_jobs' : 'failure_jobs']++;
                $result['bytes'] += $bytes + $recordStat['size'];
                if (! $dryRun) {
                    foreach ($paths as [$path, $directory]) {
                        if (! ($directory ? @rmdir($path) : @unlink($path))) {
                            throw new RuntimeException('cannot prune owned preview path');
                        }
                    }
                    foreach ([$job, $envelope] as $directory) {
                        if (is_dir($directory) && ! @rmdir($directory)) {
                            throw new RuntimeException('cannot prune retained preview directory');
                        }
                    }
                    if (! @unlink($record)) {
                        throw new RuntimeException('cannot prune retained preview');
                    }
                }
            }

            return $result;
        } finally {
            PreviewRetentionLock::release($lock);
        }
    }

    /** @return array{int,list<array{string,bool}>,int}|null */
    private function inspect(string $job, bool $envelope = false): ?array
    {
        clearstatcache(true, $job);
        if (! file_exists($job) && ! is_link($job)) {
            return [0, [], 0]; // Crash after enrollment but before exclusive mkdir.
        }
        if (is_link($job) || ! is_dir($job)) {
            return null;
        }
        $resolved = realpath($job);
        $normalize = static fn (string $path): string => PHP_OS_FAMILY === 'Windows' ? strtolower(str_replace('\\', '/', $path)) : $path;
        if ($resolved === false || $normalize($resolved) !== $normalize($job)) {
            return null;
        }
        $paths = [];
        $bytes = ['input' => 0, 'output' => 0, 'receipt' => 0];
        $latest = filemtime($job);
        if ($latest === false) {
            return null;
        }
        $count = 0;
        $stages = 0;
        // Reject an unrecognized directory before descending into it.
        $iterator = new \RecursiveIteratorIterator(new \RecursiveDirectoryIterator($job, \FilesystemIterator::SKIP_DOTS), \RecursiveIteratorIterator::SELF_FIRST);
        foreach ($iterator as $entry) {
            $path = $entry->getPathname();
            $relative = str_replace('\\', '/', substr($path, strlen($job) + 1));
            $real = realpath($path);
            if (++$count > 16400 || $entry->isLink() || $real === false || $normalize($real) !== $normalize($path)) {
                return null;
            }
            $directory = $entry->isDir();
            $stat = lstat($path);
            if ($stat === false) {
                return null;
            }
            $latest = max($latest, $stat['mtime']);
            $ownedRelative = $relative;
            $nativeStage = false;
            if ($envelope) {
                if ($relative === 'runtime' && $directory) {
                    $paths[] = [$path, true];

                    continue;
                }
                if (str_starts_with($relative, 'runtime/')) {
                    $ownedRelative = substr($relative, 8);
                } elseif (preg_match('~^(\.pliego-preview-stage-[0-9a-f]{32})(?:/(.*))?$~D', $relative, $stage) === 1) {
                    $nativeStage = true;
                    $ownedRelative = $stage[2] ?? '';
                    if ($ownedRelative === '' && $directory) {
                        if (++$stages > 32) {
                            return null;
                        }
                        $paths[] = [$path, true];

                        continue;
                    }
                } else {
                    return null;
                }
            }
            if ($directory) {
                if (! in_array($ownedRelative, $nativeStage ? ['output'] : ['input', 'input/resources', 'output'], true)) {
                    return null;
                }
            } else {
                if (($stat['mode'] & 0170000) !== 0100000 || $stat['nlink'] !== 1) {
                    return null;
                }
                $group = match (true) {
                    ! $nativeStage && preg_match('~^input/(?:bundle\.json|scene\.json|document\.pdf|resources/[0-9a-f]{64})$~D', $ownedRelative) === 1 => 'input',
                    preg_match('~^output/page-(?:000[1-9]|00[1-9][0-9]|0100)\.png$~D', $ownedRelative) === 1 => 'output',
                    ! $nativeStage && $ownedRelative === 'preview.json' => 'receipt',
                    default => null,
                };
                if ($group === null) {
                    return null;
                }
                $bytes[$group] += $stat['size'];
                if ($bytes['input'] > 134217728 || $bytes['output'] > 67108864 || $bytes['receipt'] > 1048576) {
                    return null;
                }
            }
            $paths[] = [$path, $directory];
        }

        return [array_sum($bytes), array_reverse($paths), $latest];
    }
}
