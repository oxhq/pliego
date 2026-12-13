<?php

declare(strict_types=1);

namespace Pliego\Php\Internal;

use RuntimeException;
use Throwable;

/** @internal Process-local ownership for API 2 native commands. */
final class NativeProcesses
{
    /** @var array<int, array{process: resource, owner: int}> */
    private static array $processes = [];

    /**
     * @param list<string> $command
     * @param array<int, mixed> $descriptors
     * @param array<int, resource> $pipes
     * @return resource|false
     */
    public static function open(array $command, array $descriptors, array &$pipes,
        ?string $cwd = null, ?array $environment = null, ?array $options = null): mixed
    {
        $previousMask = [];
        $masked = function_exists('pcntl_sigprocmask') && defined('SIGALRM');
        if ($masked && ! pcntl_sigprocmask(SIG_BLOCK, [SIGALRM], $previousMask)) {
            throw new RuntimeException('cannot protect native process registration from a queue alarm');
        }
        try {
            $process = proc_open($command, $descriptors, $pipes, $cwd, $environment, $options ?? []);
            if (is_resource($process)) {
                self::$processes[(int) $process] = ['process' => $process, 'owner' => getmypid()];
            }

            return $process;
        } finally {
            if ($masked) {
                // PHP rejects an empty signal list, including SIG_SETMASK.
                // Only SIGALRM was added, so unblocking it restores an empty mask.
                if ($previousMask === []) {
                    pcntl_sigprocmask(SIG_UNBLOCK, [SIGALRM]);
                } else {
                    pcntl_sigprocmask(SIG_SETMASK, $previousMask);
                }
            }
        }
    }

    /** @param resource $process */
    public static function close(mixed $process): int
    {
        $key = (int) $process;
        try {
            return proc_close($process);
        } finally {
            unset(self::$processes[$key]);
        }
    }

    /** Called synchronously before Laravel kills this PHP worker. */
    public static function cancelOwned(): void
    {
        // An observer must never interrupt Laravel's subsequent worker exit.
        try {
            $owner = getmypid();
            $pending = [];
            foreach (self::$processes as $key => $entry) {
                if ($entry['owner'] !== $owner) {
                    continue;
                }
                $process = $entry['process'];
                if (! is_resource($process)) {
                    unset(self::$processes[$key]);
                    continue;
                }
                if (proc_get_status($process)['running']) {
                    @proc_terminate($process, 9);
                    $pending[$key] = $process;
                }
            }
            $deadline = hrtime(true) + 500_000_000;
            do {
                foreach ($pending as $key => $process) {
                    if (! is_resource($process) || ! proc_get_status($process)['running']) {
                        unset($pending[$key]);
                    }
                }
                if ($pending !== []) {
                    usleep(1_000);
                }
            } while ($pending !== [] && hrtime(true) < $deadline);
        } catch (Throwable) {
            // The framework remains responsible for its failure and stop events.
        }
    }
}
