<?php

declare(strict_types=1);

namespace Pliego\Php;

use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\Internal\NativeProcesses;
use Pliego\Php\Internal\PreviewRetentionLock;
use RuntimeException;

/** Offline native preview; never calls the document renderer. */
final readonly class PreviewEngine
{
    public function __construct(private array $command, private string $workDirectory, private int $timeoutSeconds = 180)
    {
        if ($command === [] || ! array_is_list($command) || $timeoutSeconds < 1) {
            throw new RuntimeException('invalid preview command or deadline');
        }
        foreach ($command as $part) {
            if (! is_string($part) || $part === '' || str_contains($part, "\0")) {
                throw new RuntimeException('invalid preview command argument');
            }
        }
        if (preg_match('/\.(bat|cmd)$/i', $command[0])) {
            throw new RuntimeException('preview requires a native executable');
        }
    }

    public function preview(RenderResult $document): PreviewResult
    {
        $root = PreviewRetentionLock::root($this->workDirectory);
        $lock = PreviewRetentionLock::acquire($root, false, true);
        $record = null;
        try {
            $id = bin2hex(random_bytes(16));
            $record = @fopen($root.'/'.PreviewRetentionLock::RECORD_PREFIX.$id, 'x+b');
            if ($record === false) {
                throw new RuntimeException('cannot enroll preview retention');
            }
            self::retentionStatus($record, 'running');
            // Native publication uses sibling staging directories. A private
            // per-generation envelope binds those siblings to this enrolled id
            // without adding entries to the native job's exclusive input tree.
            $envelope = $root.'/'.PreviewRetentionLock::GENERATION_PREFIX.$id;
            Api2InputJob::createPrivateRuntimeRoot($envelope);
            $result = $this->previewAt($document, $envelope.'/runtime');
            $entries = array_values(array_diff(scandir($envelope) ?: [], ['.', '..']));
            if ($entries !== ['runtime']) {
                throw new RuntimeException('preview generation envelope contains unpublished entries');
            }
            $published = $root.'/preview-'.$id;
            if (file_exists($published) || is_link($published) || ! rename($envelope.'/runtime', $published)) {
                throw new RuntimeException('cannot publish retained preview');
            }
            if (! rmdir($envelope)) {
                throw new RuntimeException('cannot close preview generation envelope');
            }
            self::retentionStatus($record, 'success');

            return new PreviewResult($document, $published, $result->receipt, $result->receiptIdentity);
        } catch (\Throwable $error) {
            if (is_resource($record)) {
                try {
                    self::retentionStatus($record, 'failure');
                } catch (\Throwable) {
                    // Keep the original rendering/validation error. A partial
                    // status cannot become an eligible successful preview.
                }
            }
            throw $error;
        } finally {
            if (is_resource($record)) {
                fclose($record);
            }
            PreviewRetentionLock::release($lock);
        }
    }

    /** Retention metadata stays in the parent: native input remains unchanged. */
    private function previewAt(RenderResult $document, string $job): PreviewResult
    {
        // Source bytes are hash-bound snapshots. The native worker additionally
        // attests the exclusive staged tree using platform file handles.
        $probe = $this->run([...$this->command, '--preview-contract-probe'], null, '');
        self::keys($probe, ['schema', 'version', 'engine', 'request_version', 'result_version', 'renderer', 'scale', 'dpi', 'job_root_transport', 'request_max_bytes', 'input_max_bytes', 'page_max_count', 'page_max_pixels', 'total_max_pixels', 'output_max_bytes']);
        $expected = ['schema' => 'pliego.preview-contract', 'version' => 1, 'request_version' => 1, 'result_version' => 1, 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96, 'job_root_transport' => 'cwd-preview-v1', 'request_max_bytes' => 1048576, 'input_max_bytes' => 134217728, 'page_max_count' => 100, 'page_max_pixels' => 4000000, 'total_max_pixels' => 100000000, 'output_max_bytes' => 67108864];
        foreach ($expected as $key => $value) {
            if (($probe[$key] ?? null) !== $value) {
                throw new RuntimeException('unsupported native preview capability');
            }
        }
        if (! self::same($probe['engine'] ?? null, $document->metadata['engine'] ?? null)) {
            throw new RuntimeException('preview engine differs from generation engine');
        }
        $source = self::assertSource($document);
        Api2InputJob::createPrivateRuntimeRoot($job);
        if (! mkdir($job.'/input', 0700)) {
            throw new RuntimeException('cannot create preview input');
        }
        foreach ($source as $relative => $bytes) {
            $path = $job.'/input/'.$relative;
            if (! is_dir(dirname($path)) && ! mkdir(dirname($path), 0700, true)) {
                throw new RuntimeException('cannot create preview resource directory');
            }
            $stream = fopen($path, 'xb');
            if ($stream === false) {
                throw new RuntimeException('cannot stage preview input');
            }
            try {
                if (fwrite($stream, $bytes) !== strlen($bytes)) {
                    throw new RuntimeException('short preview input write');
                }
            } finally {
                fclose($stream);
            }
        }
        $request = json_encode(['bundle_sha256' => $document->deliveryIdentity, 'schema' => 'pliego.preview-request', 'version' => 1], JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR);
        $receipt = $this->run([...$this->command, 'preview-api2'], $job, $request);
        self::keys($receipt, ['schema', 'version', 'engine', 'source', 'renderer', 'scale', 'dpi', 'pages']);
        foreach (['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $probe['engine'], 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96] as $key => $value) {
            if (! self::same($receipt[$key] ?? null, $value)) {
                throw new RuntimeException('invalid preview receipt identity');
            }
        }
        $delivery = $document->metadata['delivery'];
        $expectedSource = [];
        foreach (['bundle', 'scene', 'pdf'] as $key) {
            $expectedSource[$key] = $delivery[$key];
            $expectedSource[$key]['path'] = basename($delivery[$key]['path']);
        }
        if (! self::same($receipt['source'], $expectedSource)) {
            throw new RuntimeException('preview source identity mismatch');
        }
        $pages = $receipt['pages'];
        if (! is_array($pages) || ! array_is_list($pages) || count($pages) < 1 || count($pages) > 100) {
            throw new RuntimeException('invalid preview page count');
        }
        $total = 0;
        $pixels = 0;
        $names = [];
        foreach ($pages as $i => $page) {
            self::keys($page, ['path', 'media_type', 'sha256', 'bytes']);
            if ($page['path'] !== sprintf('output/page-%04d.png', $i + 1) || $page['media_type'] !== 'image/png') {
                throw new RuntimeException('invalid preview page descriptor');
            }
            $total += $page['bytes'];
            if ($total > 67108864) {
                throw new RuntimeException('preview output exceeds budget');
            }
            $bytes = self::verifiedBytes($job.'/'.$page['path'], $page);
            if (! str_starts_with($bytes, "\x89PNG\r\n\x1a\n")) {
                throw new RuntimeException('preview page is not PNG');
            }
            $size = getimagesizefromstring($bytes);
            if ($size === false || ($size[2] ?? null) !== IMAGETYPE_PNG || $size[0] < 1 || $size[1] < 1 || $size[0] * $size[1] > 4000000) {
                throw new RuntimeException('invalid preview dimensions');
            }
            $pixels += $size[0] * $size[1];
            $names[] = basename($page['path']);
            if ($pixels > 100000000) {
                throw new RuntimeException('preview pixels exceed budget');
            }
        }
        $actual = array_values(array_diff(scandir($job.'/output') ?: [], ['.', '..']));
        sort($actual);
        sort($names);
        if ($actual !== $names) {
            throw new RuntimeException('preview output contains uninventoried entries');
        }
        self::assertPages($document, $job, $receipt);
        $json = CanonicalJson::encodeFrame($receipt, 'native preview receipt');
        if (file_put_contents($job.'/preview.json', $json) !== strlen($json)) {
            throw new RuntimeException('cannot retain preview receipt');
        }

        return new PreviewResult($document, $job, $receipt, 'sha256:'.hash('sha256', $json));
    }

    /** Replay just one page at an integer native scale, retaining the original review. */
    public function pageResolution(PreviewResult $base, int $page, int $scale, ?PreviewResolutionCache $cache = null): PreviewResolutionResult
    {
        return PreviewRetentionLock::read($base->jobPath, fn (): PreviewResolutionResult => $this->pageResolutionUnlocked($base, $page, $scale, $cache));
    }

    private function pageResolutionUnlocked(PreviewResult $base, int $page, int $scale, ?PreviewResolutionCache $cache): PreviewResolutionResult
    {
        if ($page < 1 || $page > count($base->receipt['pages'] ?? []) || $scale < 1 || $scale > 4) {
            throw new \InvalidArgumentException('resolution page or scale is out of range');
        }
        $base->assertCurrent();
        $probe = $this->run([...$this->command, '--preview-resolution-contract-probe'], null, '');
        $expected = ['schema' => 'pliego.preview-resolution-contract', 'version' => 1, 'engine' => $base->document->metadata['engine'], 'request_version' => 1, 'result_version' => 1, 'renderer' => 'vello-cpu', 'scale_min' => 1, 'scale_max' => 4, 'dpi_per_scale' => 96, 'job_root_transport' => 'cwd-preview-resolution-v1', 'request_max_bytes' => 1048576, 'input_max_bytes' => 134217728, 'page_max_count' => 100, 'page_max_pixels' => 16000000, 'output_max_bytes' => 67108864, 'raster_estimate_max_bytes' => 536870912];
        if (! self::same($probe, $expected)) {
            throw new RuntimeException('unsupported native page-resolution capability');
        }
        $work = realpath($this->workDirectory);
        if ($work === false || ! is_dir($work) || is_link($this->workDirectory) || dirname($work) === $work) {
            throw new RuntimeException('resolution work directory must be an existing private directory');
        }
        $cache ??= new PreviewResolutionCache($work.'/preview-resolution-cache');

        return $cache->remember($base, $page, $scale, function (string $job) use ($base, $page, $scale): PreviewResolutionResult {
            $source = self::assertSource($base->document);
            if (! mkdir($job.'/input', 0700)) {
                throw new RuntimeException('cannot create resolution input');
            }
            foreach ($source as $relative => $bytes) {
                $path = $job.'/input/'.$relative;
                if (! is_dir(dirname($path)) && ! mkdir(dirname($path), 0700, true)) {
                    throw new RuntimeException('cannot create resolution resource directory');
                }
                $stream = fopen($path, 'xb');
                if ($stream === false) {
                    throw new RuntimeException('cannot stage resolution input');
                }
                try {
                    if (fwrite($stream, $bytes) !== strlen($bytes)) {
                        throw new RuntimeException('short resolution input write');
                    }
                } finally {
                    fclose($stream);
                }
            }
            $request = json_encode(['bundle_sha256' => $base->document->deliveryIdentity, 'page' => $page, 'scale' => $scale, 'schema' => 'pliego.preview-resolution-request', 'version' => 1], JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR);
            $receipt = $this->run([...$this->command, 'preview-resolution-api2'], $job, $request);
            if (($receipt['page'] ?? null) !== $page || ($receipt['scale'] ?? null) !== $scale) {
                throw new RuntimeException('native resolution differs from request');
            }
            $base->assertCurrent();
            PreviewResolutionResult::assertReceipt($base, $job, $receipt);
            $json = CanonicalJson::encodeFrame($receipt, 'native resolution receipt');
            if (file_put_contents($job.'/resolution.json', $json) !== strlen($json)) {
                throw new RuntimeException('cannot retain resolution receipt');
            }
            // Resolution cache retention needs no duplicate source closure.
            foreach ($source as $relative => $_) {
                if (! unlink($job.'/input/'.$relative)) {
                    throw new RuntimeException('cannot remove staged resolution input');
                }
            }
            if (is_dir($job.'/input/resources') && ! rmdir($job.'/input/resources')) {
                throw new RuntimeException('cannot remove staged resolution resources');
            }
            if (! rmdir($job.'/input')) {
                throw new RuntimeException('cannot remove staged resolution input directory');
            }

            return new PreviewResolutionResult($base, $job, $receipt, 'sha256:'.hash('sha256', $json));
        });
    }

    /** @return array<string,string> Verified bounded snapshots of the closure. */
    public static function assertSource(RenderResult $document): array
    {
        $delivery = $document->metadata['delivery'] ?? null;
        if (! is_array($delivery) || $document->deliveryIdentity === null) {
            throw new RuntimeException('preview requires API 2 delivery');
        }
        $bundleBytes = self::verifiedBytes($document->bundlePath, $delivery['bundle']);
        $bundle = CanonicalJson::decodeFrame($bundleBytes, 'preview source bundle');
        if (($bundle['schema'] ?? null) !== 'pliego.bundle-manifest' || ($bundle['version'] ?? null) !== 1 || ! is_array($bundle['entries'] ?? null)) {
            throw new RuntimeException('invalid preview bundle');
        }
        $result = ['bundle.json' => $bundleBytes];
        $total = strlen($bundleBytes);
        foreach ($bundle['entries'] as $entry) {
            $path = $entry['path'] ?? '';
            if (! is_string($path) || preg_match('~^(?:scene\.json|document\.pdf|resources/[0-9a-f]{64})$~D', $path) !== 1 || isset($result[$path])) {
                throw new RuntimeException('invalid preview closure path');
            }
            $total += $entry['bytes'] ?? 134217729;
            if ($total > 134217728) {
                throw new RuntimeException('preview closure exceeds budget');
            }
            $result[$path] = self::verifiedBytes($document->deliveryPath.'/'.$path, $entry);
        }
        foreach (['scene' => 'scene.json', 'pdf' => 'document.pdf'] as $key => $path) {
            if (! isset($result[$path]) || self::verifiedBytes($document->deliveryPath.'/'.$path, $delivery[$key]) !== $result[$path]) {
                throw new RuntimeException('preview closure descriptor mismatch');
            }
        }

        return $result;
    }

    public static function verifiedBytes(string $path, array $descriptor): string
    {
        if (! is_int($descriptor['bytes'] ?? null) || $descriptor['bytes'] < 1 || $descriptor['bytes'] > 134217728 || ! is_string($descriptor['sha256'] ?? null) || preg_match('/^sha256:[0-9a-f]{64}$/D', $descriptor['sha256']) !== 1) {
            throw new RuntimeException('invalid preview file descriptor');
        }
        $parts = [];
        $cursor = $path;
        while ($cursor !== dirname($cursor)) {
            $parts[] = $cursor;
            $cursor = dirname($cursor);
        }
        foreach ($parts as $part) {
            if (is_link($part)) {
                throw new RuntimeException('preview path contains link');
            }
        }
        $stat = @lstat($path);
        if ($stat === false || ($stat['mode'] & 0170000) !== 0100000 || $stat['nlink'] !== 1) {
            throw new RuntimeException('preview source must be an unlinked regular file');
        }
        $stream = @fopen($path, 'rb');
        if ($stream === false) {
            throw new RuntimeException('cannot open preview file');
        }
        try {
            $opened = fstat($stream);
            if ($opened === false || ($opened['mode'] & 0170000) !== 0100000 || $opened['nlink'] !== 1) {
                throw new RuntimeException('preview handle must be an unlinked regular file');
            }
            $bytes = stream_get_contents($stream, $descriptor['bytes'] + 1);
        } finally {
            fclose($stream);
        }
        if (! is_string($bytes) || strlen($bytes) !== $descriptor['bytes'] || 'sha256:'.hash('sha256', $bytes) !== $descriptor['sha256']) {
            throw new RuntimeException('preview file changed');
        }

        return $bytes;
    }

    public static function assertPages(RenderResult $document, string $job, array $receipt): void
    {
        $sceneBytes = self::verifiedBytes($document->scenePath, $document->metadata['delivery']['scene']);
        $scene = CanonicalJson::decodeFrame($sceneBytes, 'preview scene');
        $scenePages = $scene['pages'] ?? null;
        if (! is_array($scenePages) || count($scenePages) !== count($receipt['pages'])) {
            throw new RuntimeException('preview page count differs from scene');
        }
        $pages = $receipt['pages'] ?? null;
        if (! is_array($pages) || ! array_is_list($pages) || count($pages) < 1 || count($pages) > 100) {
            throw new RuntimeException('invalid preview page count');
        }
        $names = [];
        $total = 0;
        $pixels = 0;
        foreach ($receipt['pages'] as $i => $page) {
            if (! is_array($page)) {
                throw new RuntimeException('invalid preview page');
            }
            self::keys($page, ['path', 'media_type', 'sha256', 'bytes']);
            if ($page['path'] !== sprintf('output/page-%04d.png', $i + 1) || $page['media_type'] !== 'image/png' || ! is_int($page['bytes']) || $page['bytes'] < 1) {
                throw new RuntimeException('invalid preview page descriptor');
            }
            $total += $page['bytes'];
            if ($total > 67108864) {
                throw new RuntimeException('preview output exceeds budget');
            }
            $size = getimagesizefromstring(self::verifiedBytes($job.'/'.$page['path'], $page));
            $geometry = $scenePages[$i]['size_app_units'] ?? [];
            $width = $geometry['width'] ?? null;
            $height = $geometry['height'] ?? null;
            if (! is_int($width) || ! is_int($height) || $width < 1 || $height < 1 || $width > 240000000 || $height > 240000000 || $size === false || ($size[2] ?? null) !== IMAGETYPE_PNG || $size[0] !== intdiv($width + 59, 60) || $size[1] !== intdiv($height + 59, 60) || $size[0] * $size[1] > 4000000) {
                throw new RuntimeException('preview dimensions differ from scene');
            }
            $pixels += $size[0] * $size[1];
            if ($pixels > 100000000) {
                throw new RuntimeException('preview pixels exceed budget');
            }
            $names[] = basename($page['path']);
        }
        $actual = array_values(array_diff(scandir($job.'/output') ?: [], ['.', '..']));
        sort($actual);
        sort($names);
        if ($actual !== $names) {
            throw new RuntimeException('preview output contains uninventoried entries');
        }
    }

    public static function assertReceipt(RenderResult $document, string $job, array $receipt): void
    {
        self::keys($receipt, ['schema', 'version', 'engine', 'source', 'renderer', 'scale', 'dpi', 'pages']);
        foreach (['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $document->metadata['engine'] ?? null, 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96] as $key => $value) {
            if ($value === null || ! self::same($receipt[$key], $value)) {
                throw new RuntimeException('invalid preview receipt identity');
            }
        }
        $expected = [];
        foreach (['bundle', 'scene', 'pdf'] as $key) {
            $descriptor = $document->metadata['delivery'][$key] ?? null;
            if (! is_array($descriptor) || ! is_string($descriptor['path'] ?? null)) {
                throw new RuntimeException('invalid preview source descriptor');
            }
            $expected[$key] = $descriptor;
            $expected[$key]['path'] = basename($descriptor['path']);
        }
        if (! self::same($receipt['source'], $expected)) {
            throw new RuntimeException('preview source identity mismatch');
        }
        self::assertPages($document, $job, $receipt);
    }

    public static function readReceipt(string $path, string $identity): string
    {
        clearstatcache(true, $path);
        $size = @filesize($path);
        if (! is_int($size) || $size < 1 || $size > 1048576) {
            throw new RuntimeException('preview receipt exceeds budget');
        }

        return self::verifiedBytes($path, ['bytes' => $size, 'sha256' => $identity]);
    }

    private static function keys(array $value, array $keys): void
    {
        $actual = array_keys($value);
        sort($actual);
        sort($keys);
        if ($actual !== $keys) {
            throw new RuntimeException('unexpected preview contract fields');
        }
    }

    public static function same(mixed $left, mixed $right): bool
    {
        if (! is_array($left) || ! is_array($right)) {
            return $left === $right;
        }
        if (array_is_list($left) !== array_is_list($right) || count($left) !== count($right)) {
            return false;
        }
        foreach ($left as $key => $value) {
            if (! array_key_exists($key, $right) || ! self::same($value, $right[$key])) {
                return false;
            }
        }

        return true;
    }

    /** @param resource $record */
    private static function retentionStatus($record, string $status): void
    {
        $bytes = $status."\n";
        // All states have exactly eight bytes; never truncate a valid state
        // before replacement, including during asynchronous worker termination.
        if (! rewind($record) || fwrite($record, $bytes) !== strlen($bytes) || ! fflush($record)) {
            throw new RuntimeException('cannot retain preview lifecycle status');
        }
    }

    private function run(array $command, ?string $cwd, string $input): array
    {
        $out = tmpfile();
        $err = tmpfile();
        $in = tmpfile();
        if ($out === false || $err === false || $in === false) {
            throw new RuntimeException('cannot allocate preview transport');
        }
        fwrite($in, $input);
        rewind($in);
        $pipes = [];
        $process = NativeProcesses::open($command, [0 => $in, 1 => $out, 2 => $err], $pipes, $cwd, null, ['bypass_shell' => true]);
        if (! is_resource($process)) {
            fclose($in);
            fclose($out);
            fclose($err);
            throw new RuntimeException('cannot start preview process');
        }
        $deadline = hrtime(true) + $this->timeoutSeconds * 1000000000;
        try {
            do {
                $status = proc_get_status($process);
                if (hrtime(true) >= $deadline || (fstat($out)['size'] ?? 0) > 1048576 || (fstat($err)['size'] ?? 0) > 65536) {
                    proc_terminate($process, 9);
                    throw new RuntimeException('preview process exceeded transport budget');
                }
                if ($status['running']) {
                    usleep(10000);
                }
            } while ($status['running']);
            $exit = $status['exitcode'];
            $closed = NativeProcesses::close($process);
            $process = null;
            if ($exit < 0) {
                $exit = $closed;
            }
            rewind($out);
            rewind($err);
            $stdout = stream_get_contents($out, 1048577);
            $stderr = stream_get_contents($err, 65537);
            if ($exit !== 0 || $stderr !== '' || strlen($stdout) > 1048576) {
                throw new RuntimeException('native preview failed');
            }
            if (! str_ends_with($stdout, "\n") || str_contains(substr($stdout, 0, -1), "\n") || str_contains($stdout, "\r")) {
                throw new RuntimeException('preview must return one compact JSON frame');
            }
            $value = CanonicalJson::decodeFrame($stdout, 'native preview');
            if (! is_array($value) || array_is_list($value)) {
                throw new RuntimeException('invalid native preview JSON');
            }

            return $value;
        } finally {
            if (is_resource($process)) {
                proc_terminate($process, 9);
                NativeProcesses::close($process);
            }
            fclose($in);
            fclose($out);
            fclose($err);
        }
    }
}
