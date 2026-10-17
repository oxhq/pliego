<?php

declare(strict_types=1);

namespace Pliego\Php\Internal {
    /** Forward to an actual PHP child; the optional hook only injects a signal before return. */
    function proc_open(array $command, array $descriptors, array &$pipes,
        ?string $cwd = null, ?array $environment = null, ?array $options = null): mixed
    {
        $process = \proc_open($command, $descriptors, $pipes, $cwd, $environment, $options ?? []);
        $hook = $GLOBALS['pliegoNativeProcessOpenHook'] ?? null;
        if (\is_resource($process) && \is_callable($hook)) {
            $hook($process);
        }

        return $process;
    }
}

namespace {
    use Pliego\Php\Internal\NativeProcesses;

    $consumerAutoload = getenv('PLIEGO_TEST_AUTOLOAD');
    if (is_string($consumerAutoload) && $consumerAutoload !== '') {
        require $consumerAutoload;
    } else {
        spl_autoload_register(static function (string $class): void {
            if (str_starts_with($class, 'Pliego\\Php\\')) {
                require dirname(__DIR__).'/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
            }
        });
    }

    function nativeProcessNeed(bool $condition, string $message): void
    {
        if (! $condition) {
            throw new RuntimeException($message);
        }
    }

    /** @param array<int, array<string, mixed>> $children */
    function nativeProcessStart(array &$children, string $name, bool $tracked, bool $ready = true): int
    {
        // Every child also has its own finite lifetime if the fixture parent disappears.
        $code = <<<'PHP'
stream_set_blocking(STDIN, false);
fwrite(STDOUT, 'READY '.getmypid()."\n");
fflush(STDOUT);
$deadline = hrtime(true) + 15_000_000_000;
$input = '';
while (hrtime(true) < $deadline) {
    $chunk = fread(STDIN, 4096);
    if ($chunk !== false && $chunk !== '') {
        $input .= $chunk;
        while (($end = strpos($input, "\n")) !== false) {
            $line = substr($input, 0, $end);
            $input = substr($input, $end + 1);
            if (str_starts_with($line, 'PING ')) {
                fwrite(STDOUT, 'PONG '.substr($line, 5).' '.getmypid()."\n");
                fflush(STDOUT);
            } elseif (preg_match('/^EXIT ([0-9]+)$/D', $line, $match) === 1) {
                exit((int) $match[1]);
            }
        }
    }
    if (feof(STDIN)) {
        exit(0);
    }
    usleep(2_000);
}
fwrite(STDERR, "fixture child exceeded its finite lifetime\n");
exit(70);
PHP;
        $command = [PHP_BINARY, '-r', $code];
        $descriptors = [0 => ['pipe', 'r'], 1 => ['pipe', 'w'], 2 => ['pipe', 'w']];
        $pipes = [];
        $process = $tracked
            ? NativeProcesses::open($command, $descriptors, $pipes, options: ['bypass_shell' => true])
            : \proc_open($command, $descriptors, $pipes, options: ['bypass_shell' => true]);
        nativeProcessNeed(is_resource($process), $name.': proc_open failed');
        $index = count($children);
        $status = proc_get_status($process);
        $children[$index] = ['name' => $name, 'process' => $process, 'pipes' => $pipes,
            'tracked' => $tracked, 'pid' => $status['pid'], 'buffer' => '', 'closed' => false];
        stream_set_blocking($pipes[1], false);
        stream_set_blocking($pipes[2], false);
        if ($ready) {
            nativeProcessNeed(nativeProcessLine($children[$index]) === 'READY '.$status['pid'], $name.': child handshake mismatch');
        }

        return $index;
    }

    /** @param array<string, mixed> $child */
    function nativeProcessLine(array &$child): string
    {
        $deadline = hrtime(true) + 2_000_000_000;
        do {
            $chunk = fread($child['pipes'][1], 8192);
            nativeProcessNeed($chunk !== false, $child['name'].': cannot read child output');
            $child['buffer'] .= $chunk;
            if (($end = strpos($child['buffer'], "\n")) !== false) {
                $line = substr($child['buffer'], 0, $end);
                $child['buffer'] = substr($child['buffer'], $end + 1);

                return rtrim($line, "\r");
            }
            usleep(2_000);
        } while (hrtime(true) < $deadline);
        throw new RuntimeException($child['name'].': no complete child response within two seconds');
    }

    /** @param array<string, mixed> $child */
    function nativeProcessSend(array &$child, string $line): void
    {
        $bytes = $line."\n";
        nativeProcessNeed(fwrite($child['pipes'][0], $bytes) === strlen($bytes), $child['name'].': cannot send child command');
        nativeProcessNeed(fflush($child['pipes'][0]), $child['name'].': cannot flush child command');
    }

    /** @param array<string, mixed> $child */
    function nativeProcessResponsive(array &$child): void
    {
        $token = bin2hex(random_bytes(8));
        nativeProcessSend($child, 'PING '.$token);
        nativeProcessNeed(nativeProcessLine($child) === 'PONG '.$token.' '.$child['pid'], $child['name'].': live child response mismatch');
    }

    /** @param array<string, mixed> $child
     *  @return array<string, mixed>
     */
    function nativeProcessStopped(array &$child): array
    {
        $deadline = hrtime(true) + 2_000_000_000;
        do {
            $status = proc_get_status($child['process']);
            if (! $status['running']) {
                return $status;
            }
            usleep(2_000);
        } while (hrtime(true) < $deadline);
        throw new RuntimeException($child['name'].': child remained alive after two seconds');
    }

    /** Close only a child already observed stopped; never wait on a running child. */
    function nativeProcessClose(array &$child): int
    {
        nativeProcessNeed(! proc_get_status($child['process'])['running'], $child['name'].': refusing a blocking close of a live child');
        foreach ($child['pipes'] as $pipe) {
            if (is_resource($pipe)) {
                fclose($pipe);
            }
        }
        $code = $child['tracked'] ? NativeProcesses::close($child['process']) : proc_close($child['process']);
        $child['closed'] = true;

        return $code;
    }

    /** @param array<string, mixed> $child */
    function nativeProcessExit(array &$child, int $exitCode = 0): int
    {
        nativeProcessSend($child, 'EXIT '.$exitCode);
        $status = nativeProcessStopped($child);
        nativeProcessNeed(! $status['signaled'] && $status['exitcode'] === $exitCode, $child['name'].': normal child exit changed');
        $closed = nativeProcessClose($child);
        nativeProcessNeed($closed === $exitCode, $child['name'].': proc_close did not return the real exit code');

        return $closed;
    }

    /** Only the exact fork child created by this fixture may be reaped or killed. */
    function nativeProcessWaitFork(int $pid, array &$forkChildren): int
    {
        $deadline = hrtime(true) + 2_000_000_000;
        do {
            $waited = pcntl_waitpid($pid, $status, WNOHANG);
            if ($waited === $pid) {
                unset($forkChildren[$pid]);

                return $status;
            }
            nativeProcessNeed($waited === 0, 'cannot wait for the exact fork child');
            usleep(2_000);
        } while (hrtime(true) < $deadline);
        throw new RuntimeException('fork child did not exit within two seconds');
    }

    $GLOBALS['pliegoNativeProcessOpenHook'] = null;
    $children = [];
    $forkChildren = [];
    $cases = [];
    $cleanupErrors = [];
    $failure = null;
    $started = hrtime(true);
    try {
        $tracked = nativeProcessStart($children, 'selective-tracked', true);
        $untracked = nativeProcessStart($children, 'selective-untracked', false);
        NativeProcesses::cancelOwned();
        $stopped = nativeProcessStopped($children[$tracked]);
        nativeProcessResponsive($children[$untracked]);
        NativeProcesses::cancelOwned();
        nativeProcessNeed(! proc_get_status($children[$tracked]['process'])['running'], 'repeated cancellation revived a child');
        nativeProcessResponsive($children[$untracked]);
        $cases['selective_and_idempotent'] = ['status' => 'passed', 'tracked_pid' => $children[$tracked]['pid'],
            'untracked_pid' => $children[$untracked]['pid'], 'cancel_calls' => 2, 'untracked_live_responses' => 2,
            'tracked_signaled' => $stopped['signaled'], 'tracked_termsig' => $stopped['termsig']];
        nativeProcessClose($children[$tracked]);
        nativeProcessExit($children[$untracked]);

        $normal = nativeProcessStart($children, 'normal-close', true);
        $normalPid = $children[$normal]['pid'];
        $normalCode = nativeProcessExit($children[$normal], 7);
        NativeProcesses::cancelOwned();
        $successor = nativeProcessStart($children, 'after-normal-close-tracked', true);
        $bystander = nativeProcessStart($children, 'after-normal-close-untracked', false);
        NativeProcesses::cancelOwned();
        nativeProcessStopped($children[$successor]);
        nativeProcessResponsive($children[$bystander]);
        $cases['normal_close_then_new_ownership'] = ['status' => 'passed', 'closed_pid' => $normalPid,
            'normal_exit_code' => $normalCode, 'successor_canceled_pid' => $children[$successor]['pid'],
            'untracked_live_pid' => $children[$bystander]['pid']];
        nativeProcessClose($children[$successor]);
        nativeProcessExit($children[$bystander]);

        $linuxSignals = PHP_OS_FAMILY === 'Linux' && extension_loaded('pcntl') && extension_loaded('posix');
        if ($linuxSignals) {
            $inherited = nativeProcessStart($children, 'fork-parent-owned', true);
            $forkPid = pcntl_fork();
            nativeProcessNeed($forkPid !== -1, 'cannot create the ownership fork');
            if ($forkPid === 0) {
                // exit bypasses the fixture parent's finally; inherited handles are never explicitly closed here.
                NativeProcesses::cancelOwned();
                exit(0);
            }
            $forkChildren[$forkPid] = true;
            $forkStatus = nativeProcessWaitFork($forkPid, $forkChildren);
            nativeProcessNeed(pcntl_wifexited($forkStatus) && pcntl_wexitstatus($forkStatus) === 0, 'ownership fork failed');
            nativeProcessResponsive($children[$inherited]);
            NativeProcesses::cancelOwned();
            nativeProcessStopped($children[$inherited]);
            $cases['fork_owner_isolation'] = ['status' => 'passed', 'parent_pid' => getmypid(),
                'fork_pid' => $forkPid, 'parent_owned_live_after_fork_cancel_pid' => $children[$inherited]['pid'],
                'parent_cancel_then_stopped' => true];
            nativeProcessClose($children[$inherited]);

            $previousHandler = pcntl_signal_get_handler(SIGALRM);
            $previousAsync = pcntl_async_signals();
            $originalMask = [];
            nativeProcessNeed(pcntl_sigprocmask(SIG_SETMASK, [SIGALRM], $originalMask), 'cannot save the original alarm fixture mask');
            nativeProcessNeed(pcntl_sigprocmask(SIG_UNBLOCK, [SIGALRM]), 'cannot establish an empty alarm fixture mask');
            $alarmCalls = 0;
            $injected = [];
            try {
                nativeProcessNeed(pcntl_signal(SIGALRM, static function () use (&$alarmCalls): void {
                    $alarmCalls++;
                    NativeProcesses::cancelOwned();
                }), 'cannot install the alarm fixture handler');
                pcntl_async_signals(true);
                $GLOBALS['pliegoNativeProcessOpenHook'] = static function ($process) use (&$alarmCalls, &$injected): void {
                    $mask = [];
                    $maskRead = pcntl_sigprocmask(SIG_BLOCK, [SIGALRM], $mask);
                    $status = proc_get_status($process);
                    $injected = ['pid' => $status['pid'], 'real_child_running_before_return' => $status['running'],
                        'mask_read' => $maskRead, 'alarm_blocked_before_return' => in_array(SIGALRM, $mask, true),
                        'signal_sent' => posix_kill(getmypid(), SIGALRM), 'handler_calls_before_return' => $alarmCalls];
                };
                $alarmed = nativeProcessStart($children, 'alarm-registration-window', true, false);
                $GLOBALS['pliegoNativeProcessOpenHook'] = null;
                pcntl_signal_dispatch();
                nativeProcessNeed(($injected['real_child_running_before_return'] ?? false) && ($injected['mask_read'] ?? false), 'alarm hook did not observe a real running child');
                nativeProcessNeed($injected['alarm_blocked_before_return'] && $injected['signal_sent'] && $injected['handler_calls_before_return'] === 0, 'alarm was not held pending across proc_open return');
                nativeProcessNeed($alarmCalls === 1, 'pending alarm was not delivered exactly once after registration');
                nativeProcessStopped($children[$alarmed]);
                $cases['alarm_during_open'] = ['status' => 'passed', ...$injected,
                    'handler_calls_after_open' => $alarmCalls, 'registered_child_stopped' => true];
                nativeProcessClose($children[$alarmed]);
            } finally {
                $GLOBALS['pliegoNativeProcessOpenHook'] = null;
                pcntl_signal_dispatch();
                pcntl_signal(SIGALRM, $previousHandler);
                pcntl_async_signals($previousAsync);
                if ($originalMask === []) {
                    pcntl_sigprocmask(SIG_UNBLOCK, [SIGALRM]);
                } else {
                    pcntl_sigprocmask(SIG_SETMASK, $originalMask);
                }
            }
        } else {
            foreach (['fork_owner_isolation', 'alarm_during_open'] as $name) {
                $cases[$name] = ['status' => 'skipped', 'reason' => 'requires Linux with pcntl and posix'];
            }
        }
    } catch (Throwable $error) {
        $failure = $error;
    } finally {
        $GLOBALS['pliegoNativeProcessOpenHook'] = null;
        foreach (array_keys($forkChildren) as $forkPid) {
            posix_kill($forkPid, SIGKILL);
            try {
                nativeProcessWaitFork($forkPid, $forkChildren);
            } catch (Throwable $error) {
                $cleanupErrors[] = 'fork '.$forkPid.': '.$error->getMessage();
            }
        }
        foreach ($children as &$child) {
            if ($child['closed'] || ! is_resource($child['process'])) {
                continue;
            }
            try {
                if (proc_get_status($child['process'])['running']) {
                    proc_terminate($child['process'], 9);
                }
                nativeProcessStopped($child);
                nativeProcessClose($child);
            } catch (Throwable $error) {
                $cleanupErrors[] = $child['name'].': '.$error->getMessage();
            }
        }
        unset($child);
    }
    $report = ['schema' => 'pliego.native-process-cancellation-test', 'version' => 1,
        'status' => $failure === null && $cleanupErrors === [] ? 'passed' : 'failed',
        'php' => PHP_VERSION, 'php_binary' => PHP_BINARY, 'os_family' => PHP_OS_FAMILY,
        'owner_pid' => getmypid(), 'pcntl' => extension_loaded('pcntl'), 'posix' => extension_loaded('posix'),
        'cases' => $cases, 'cleanup_errors' => $cleanupErrors,
        'elapsed_seconds' => (hrtime(true) - $started) / 1_000_000_000,
        'scope' => 'real PHP child ownership, registration and cancellation; no native rendering or Laravel queue claim'];
    if ($failure !== null) {
        $report['error'] = $failure::class.': '.$failure->getMessage();
    }
    echo json_encode($report, JSON_THROW_ON_ERROR | JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES)."\n";
    exit($report['status'] === 'passed' ? 0 : 1);
}
