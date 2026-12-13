<?php

declare(strict_types=1);

namespace Pliego\Laravel;

use Pliego\Php\Internal\NativeProcesses;

use Closure;
use FilesystemIterator;
use Illuminate\Http\Client\Factory as HttpFactory;
use JsonException;
use PharData;
use RecursiveDirectoryIterator;
use RecursiveIteratorIterator;
use RuntimeException;
use Throwable;

final class ManagedRuntime
{
    private const RELEASE_ROOT = 'https://github.com/oxhq/pliego/releases/download';
    private const INSTALL_RECEIPT = '.pliego-runtime-install.json';

    private string $manifestSha256;

    /** @var array{schema: int, version: string, api: int, release_ready: bool, assets: array<string, array{bytes: int, sha256: string, files: list<string>}>} */
    private array $manifest;

    /** @var Closure(string): string */
    private Closure $versionProbe;

    public function __construct(
        private readonly string $installRoot,
        string $manifestPath,
        private readonly HttpFactory $http,
        private readonly ?string $binaryOverride = null,
        ?Closure $versionProbe = null,
    ) {
        if ($installRoot === '' || str_contains($installRoot, "\0")) {
            throw new RuntimeException('Pliego runtime directory is invalid');
        }
        if ($binaryOverride !== null && ($binaryOverride === '' || str_contains($binaryOverride, "\0"))) {
            throw new RuntimeException('PLIEGO_BINARY is invalid');
        }

        $this->manifest = $this->readManifest($manifestPath);
        $this->versionProbe = $versionProbe ?? Closure::fromCallable([$this, 'probeVersion']);
    }

    public function version(): string
    {
        return $this->manifest['version'];
    }

    public static function platformKey(string $osFamily = PHP_OS_FAMILY, ?string $machine = null): string
    {
        $architecture = match (strtolower(trim($machine ?? php_uname('m')))) {
            'amd64', 'x86_64' => 'x86_64',
            'aarch64', 'arm64' => 'aarch64',
            default => null,
        };

        $platform = match ([$osFamily, $architecture]) {
            ['Linux', 'x86_64'] => 'linux-x86_64',
            ['Windows', 'x86_64'] => 'windows-x86_64',
            ['Darwin', 'x86_64'] => 'macos-x86_64',
            ['Darwin', 'aarch64'] => 'macos-aarch64',
            default => null,
        };
        if ($platform === null) {
            throw new RuntimeException("Pliego has no runtime for {$osFamily} ".($machine ?? php_uname('m')));
        }

        return $platform;
    }

    public function binary(?string $platform = null): string
    {
        if ($this->binaryOverride !== null) {
            return $this->binaryOverride;
        }
        $this->requireReleaseReady();

        $platform ??= self::platformKey();
        $this->asset($platform);
        $path = $this->runtimeDirectory($this->installRoot, $platform)
            .DIRECTORY_SEPARATOR.$this->executable($platform);
        if (! is_file($path) || is_link($path)) {
            throw new RuntimeException('Pliego is not installed. Run `php artisan pliego:install`.');
        }

        return $path;
    }

    /** Verify the installed bytes explicitly; binary() keeps its inexpensive resolver behavior. */
    public function verify(?string $platform = null): string
    {
        if ($this->binaryOverride !== null) {
            throw new RuntimeException('Unset PLIEGO_BINARY before verifying the managed Pliego runtime.');
        }
        $this->requireReleaseReady();
        $platform ??= self::platformKey();
        $asset = $this->asset($platform);
        $directory = $this->runtimeDirectory($this->installRoot, $platform);
        $this->verifyInstalledReceipt($directory, $platform, $asset);
        $this->assertInstalled($directory, $platform, $asset['files']);

        return $directory.DIRECTORY_SEPARATOR.$this->executable($platform);
    }

    public function install(?string $platform = null, ?string $archivePath = null): string
    {
        if ($this->binaryOverride !== null) {
            throw new RuntimeException('Unset PLIEGO_BINARY before installing the managed Pliego runtime.');
        }
        $this->requireReleaseReady();

        $platform ??= self::platformKey();
        $asset = $this->asset($platform);
        $root = $this->ensureDirectory($this->installRoot);
        $lock = fopen($root.DIRECTORY_SEPARATOR.'.install.lock', 'c+b');
        if (! is_resource($lock) || ! flock($lock, LOCK_EX)) {
            if (is_resource($lock)) {
                fclose($lock);
            }
            throw new RuntimeException("Cannot lock Pliego runtime directory {$root}");
        }

        try {
            $final = $this->runtimeDirectory($root, $platform);
            $existing = is_dir($final) && ! is_link($final);
            if ($existing && (file_exists($final.DIRECTORY_SEPARATOR.self::INSTALL_RECEIPT)
                || is_link($final.DIRECTORY_SEPARATOR.self::INSTALL_RECEIPT))) {
                $this->verifyInstalledReceipt($final, $platform, $asset);
                $this->assertInstalled($final, $platform, $asset['files']);

                return $final.DIRECTORY_SEPARATOR.$this->executable($platform);
            }
            if (! $existing && (file_exists($final) || is_link($final))) {
                throw new RuntimeException("Unsafe Pliego runtime path {$final}");
            }

            $stage = $root.DIRECTORY_SEPARATOR.'.install-'.bin2hex(random_bytes(8));
            if (! mkdir($stage, 0700)) {
                throw new RuntimeException("Cannot create Pliego staging directory {$stage}");
            }

            try {
                $archive = $stage.DIRECTORY_SEPARATOR.$asset['archive'];
                if ($archivePath === null) {
                    $this->download($asset['url'], $archive);
                } else {
                    $this->copyArchive($archivePath, $archive, $asset['bytes']);
                }
                $this->verifyArchive($archive, $asset['bytes'], $asset['sha256']);
                $candidate = $this->extract($archive, $stage, $asset['bundle'], $asset['files']);
                $this->assertInstalled($candidate, $platform, $asset['files'], prepareExecutable: true);
                $inventory = $this->fileInventory($candidate, $asset['files']);

                if ($existing) {
                    // Older managed installs had no receipt.  Verify their exact
                    // bytes against the pinned archive before recording one;
                    // never bless a cached hash merely observed from disk.
                    try {
                        $existingInventory = $this->fileInventory($final, $asset['files'], $inventory);
                    } catch (RuntimeException $error) {
                        throw new RuntimeException('Existing Pliego runtime differs from the verified archive; no files were replaced.', 0, $error);
                    }
                    if ($existingInventory !== $inventory) {
                        throw new RuntimeException('Existing Pliego runtime differs from the verified archive; no files were replaced.');
                    }
                    $this->assertInstalled($final, $platform, $asset['files']);
                    $this->writeReceipt($final, $platform, $asset, $inventory, $stage);

                    return $final.DIRECTORY_SEPARATOR.$this->executable($platform);
                }
                $this->writeReceipt($candidate, $platform, $asset, $inventory, $stage);

                $versionDirectory = dirname($final);
                $this->ensureDirectory($versionDirectory);
                if (! rename($candidate, $final)) {
                    throw new RuntimeException("Cannot publish Pliego runtime to {$final}");
                }
            } finally {
                $this->removeTree($stage);
            }

            return $final.DIRECTORY_SEPARATOR.$this->executable($platform);
        } finally {
            flock($lock, LOCK_UN);
            fclose($lock);
        }
    }

    /**
     * @return array{archive: string, bundle: string, bytes: int, sha256: string, files: list<string>, url: string}
     */
    private function asset(string $platform): array
    {
        $entry = $this->manifest['assets'][$platform] ?? null;
        if (! is_array($entry)) {
            throw new RuntimeException("Pliego runtime manifest has no {$platform} asset");
        }

        $bundle = "pliego-{$this->manifest['version']}-{$platform}";
        $archive = $bundle.($platform === 'windows-x86_64' ? '.zip' : '.tar.gz');

        return [
            'archive' => $archive,
            'bundle' => $bundle,
            'bytes' => $entry['bytes'],
            'sha256' => $entry['sha256'],
            'files' => $entry['files'],
            'url' => self::RELEASE_ROOT.'/v'.$this->manifest['version'].'/'.$archive,
        ];
    }

    private function download(string $url, string $destination): void
    {
        $this->http
            ->connectTimeout(15)
            ->timeout(600)
            ->maxRedirects(5)
            ->sink($destination)
            ->get($url)
            ->throw();
    }

    private function copyArchive(string $source, string $destination, int $expectedBytes): void
    {
        if ($source === '' || str_contains($source, "\0") || ! is_file($source) || is_link($source)) {
            throw new RuntimeException('Local Pliego archive must be a regular non-symlink file.');
        }
        clearstatcache(true, $source);
        $before = lstat($source);
        if (! is_array($before) || ($before['mode'] & 0170000) !== 0100000 || $before['nlink'] !== 1) {
            throw new RuntimeException('Local Pliego archive must be a single-link regular file.');
        }
        if ($before['size'] !== $expectedBytes) {
            throw new RuntimeException('Local Pliego archive size mismatch before copying.');
        }
        $input = fopen($source, 'rb');
        $output = null;
        try {
            if (! is_resource($input) || $this->fileIdentity(fstat($input)) !== $this->fileIdentity($before)) {
                throw new RuntimeException('Local Pliego archive changed while opening it.');
            }
            $output = fopen($destination, 'xb');
            if (! is_resource($output) || stream_copy_to_stream($input, $output, $expectedBytes + 1) !== $expectedBytes) {
                throw new RuntimeException('Cannot copy the complete local Pliego archive.');
            }
            clearstatcache(true, $source);
            if ($this->fileIdentity(fstat($input)) !== $this->fileIdentity($before)
                || $this->fileIdentity(lstat($source)) !== $this->fileIdentity($before)) {
                throw new RuntimeException('Local Pliego archive changed while copying it.');
            }
        } finally {
            if (is_resource($input)) {
                fclose($input);
            }
            if (is_resource($output)) {
                fclose($output);
            }
        }
    }

    private function verifyArchive(string $archive, int $bytes, string $sha256): void
    {
        $actualBytes = filesize($archive);
        if ($actualBytes !== $bytes) {
            throw new RuntimeException("Pliego archive size mismatch: expected {$bytes}, received ".($actualBytes === false ? 'unknown' : $actualBytes));
        }

        $actualHash = hash_file('sha256', $archive);
        if (! is_string($actualHash) || ! hash_equals($sha256, $actualHash)) {
            throw new RuntimeException('Pliego archive SHA-256 mismatch');
        }
    }

    /** @param list<string> $files */
    private function extract(string $archive, string $stage, string $bundle, array $files): string
    {
        if (! class_exists(PharData::class)) {
            throw new RuntimeException('The PHP Phar extension is required by `pliego:install`');
        }

        $entries = [];
        try {
            $package = new PharData($archive);
            foreach ($files as $file) {
                $entry = "{$bundle}/{$file}";
                if (! isset($package[$entry]) || ! $package[$entry]->isFile() || $package[$entry]->isLink()) {
                    throw new RuntimeException("Pliego archive is missing safe file {$entry}");
                }
                $entries[] = $entry;
            }
            if (! $package->extractTo($stage, $entries, false)) {
                throw new RuntimeException('Cannot extract the Pliego archive');
            }
        } catch (RuntimeException $error) {
            throw $error;
        } catch (Throwable $error) {
            throw new RuntimeException('Cannot read the Pliego archive: '.$error->getMessage(), 0, $error);
        }

        $candidate = $stage.DIRECTORY_SEPARATOR.$bundle;
        $resolvedCandidate = realpath($candidate);
        if ($resolvedCandidate === false || ! is_dir($resolvedCandidate) || is_link($candidate)) {
            throw new RuntimeException('Pliego archive did not contain its expected root');
        }
        foreach ($files as $file) {
            $path = $candidate.DIRECTORY_SEPARATOR.str_replace('/', DIRECTORY_SEPARATOR, $file);
            $resolved = realpath($path);
            if ($resolved === false || ! is_file($resolved) || is_link($path) || ! $this->within($resolved, $resolvedCandidate)) {
                throw new RuntimeException("Pliego archive published an unsafe file {$file}");
            }
        }

        return $candidate;
    }

    /** @param list<string> $files */
    private function assertInstalled(string $directory, string $platform, array $files, bool $prepareExecutable = false): void
    {
        if (! is_dir($directory) || is_link($directory)) {
            throw new RuntimeException('Installed Pliego runtime directory is missing or unsafe.');
        }
        foreach ($files as $file) {
            $path = $directory.DIRECTORY_SEPARATOR.str_replace('/', DIRECTORY_SEPARATOR, $file);
            if (! is_file($path) || is_link($path)) {
                throw new RuntimeException("Installed Pliego runtime is missing {$file}");
            }
        }

        $binary = $directory.DIRECTORY_SEPARATOR.$this->executable($platform);
        if ($prepareExecutable && $platform !== 'windows-x86_64' && ! chmod($binary, 0755)) {
            throw new RuntimeException("Cannot make Pliego executable {$binary}");
        }
        if ($platform !== 'windows-x86_64' && ! is_executable($binary)) {
            throw new RuntimeException("Installed Pliego binary is not executable: {$binary}");
        }
        $lines = preg_split('/\R/', trim(($this->versionProbe)($binary))) ?: [];
        if (
            ($lines[0] ?? null) !== 'pliego '.$this->manifest['version']
            || ! in_array('pliego-api '.$this->manifest['api'], $lines, true)
        ) {
            throw new RuntimeException('Installed Pliego runtime reported an incompatible version');
        }
    }

    /** @param array<string, mixed> $asset */
    private function verifyInstalledReceipt(string $directory, string $platform, array $asset): void
    {
        $path = $directory.DIRECTORY_SEPARATOR.self::INSTALL_RECEIPT;
        if (! is_file($path) || is_link($path)) {
            throw new RuntimeException('Installed Pliego runtime has no safe integrity receipt; run pliego:install to verify it against the archive.');
        }
        clearstatcache(true, $path);
        $before = lstat($path);
        if (! is_array($before) || ($before['mode'] & 0170000) !== 0100000 || $before['nlink'] !== 1
            || $before['size'] > 1_048_576 || is_link($path)) {
            throw new RuntimeException('Installed Pliego runtime has no safe integrity receipt; run pliego:install to verify it against the archive.');
        }
        $raw = file_get_contents($path);
        clearstatcache(true, $path);
        if (! is_string($raw) || $this->fileIdentity($before) !== $this->fileIdentity(lstat($path))) {
            throw new RuntimeException('Installed Pliego runtime receipt changed while reading it.');
        }
        try {
            $receipt = json_decode($raw, true, flags: JSON_THROW_ON_ERROR);
        } catch (JsonException $error) {
            throw new RuntimeException('Installed Pliego runtime integrity receipt is invalid JSON.', 0, $error);
        }
        $files = is_array($receipt) ? ($receipt['files'] ?? null) : null;
        $paths = $asset['files'];
        sort($paths, SORT_STRING);
        if (! is_array($files) || array_keys($files) !== $paths
            || $receipt !== $this->receipt($platform, $asset, $files)) {
            throw new RuntimeException('Installed Pliego runtime integrity receipt or file bytes differ from the verified installation.');
        }
        foreach ($files as $pin) {
            if (! is_array($pin) || array_keys($pin) !== ['bytes', 'sha256'] || ! is_int($pin['bytes']) || $pin['bytes'] < 0
                || ! is_string($pin['sha256']) || preg_match('/^[0-9a-f]{64}$/D', $pin['sha256']) !== 1) {
                throw new RuntimeException('Installed Pliego runtime integrity receipt has invalid file pins.');
            }
        }
        if ($this->fileInventory($directory, $asset['files'], $files) !== $files) {
            throw new RuntimeException('Installed Pliego runtime integrity receipt or file bytes differ from the verified installation.');
        }
    }

    /** @param list<string> $files @param array<string, array{bytes: int, sha256: string}>|null $expected @return array<string, array{bytes: int, sha256: string}> */
    private function fileInventory(string $directory, array $files, ?array $expected = null): array
    {
        if (! is_dir($directory) || is_link($directory)) {
            throw new RuntimeException('Installed Pliego runtime directory is missing or unsafe.');
        }
        $allowed = array_fill_keys($files, true);
        $allowed[self::INSTALL_RECEIPT] = true;
        $iterator = new RecursiveIteratorIterator(
            new RecursiveDirectoryIterator($directory, FilesystemIterator::SKIP_DOTS),
            RecursiveIteratorIterator::SELF_FIRST,
        );
        foreach ($iterator as $entry) {
            $relative = str_replace(DIRECTORY_SEPARATOR, '/', substr($entry->getPathname(), strlen(rtrim($directory, '/\\')) + 1));
            if ($entry->isLink()) {
                throw new RuntimeException("Installed Pliego runtime contains a symlink: {$relative}");
            }
            if ($entry->isDir()) {
                if (! array_filter($files, static fn (string $file): bool => str_starts_with($file, $relative.'/'))) {
                    throw new RuntimeException("Installed Pliego runtime contains an unexpected directory: {$relative}");
                }
            } elseif (! isset($allowed[$relative])) {
                throw new RuntimeException("Installed Pliego runtime contains an unexpected file: {$relative}");
            }
        }
        sort($files, SORT_STRING);
        $inventory = [];
        foreach ($files as $file) {
            $path = $directory.DIRECTORY_SEPARATOR.str_replace('/', DIRECTORY_SEPARATOR, $file);
            if (! is_file($path) || is_link($path)) {
                throw new RuntimeException("Installed Pliego runtime has an unsafe or missing file: {$file}");
            }
            clearstatcache(true, $path);
            $before = lstat($path);
            if (! is_array($before) || ($before['mode'] & 0170000) !== 0100000 || $before['nlink'] !== 1 || is_link($path)) {
                throw new RuntimeException("Installed Pliego runtime has an unsafe or missing file: {$file}");
            }
            if ($expected !== null && $before['size'] !== $expected[$file]['bytes']) {
                throw new RuntimeException('Installed Pliego runtime integrity receipt or file bytes differ from the verified installation.');
            }
            $hash = hash_file('sha256', $path);
            clearstatcache(true, $path);
            if (! is_string($hash) || $this->fileIdentity($before) !== $this->fileIdentity(lstat($path))) {
                throw new RuntimeException("Installed Pliego runtime changed while hashing: {$file}");
            }
            $inventory[$file] = ['bytes' => $before['size'], 'sha256' => $hash];
        }

        return $inventory;
    }

    /** @param array<string, mixed> $asset @param array<string, mixed> $inventory @return array<string, mixed> */
    private function receipt(string $platform, array $asset, array $inventory): array
    {
        return ['schema' => 'pliego.managed-runtime-install.v1', 'version' => $this->manifest['version'],
            'api' => $this->manifest['api'], 'platform' => $platform, 'manifest_sha256' => $this->manifestSha256,
            'archive' => ['bytes' => $asset['bytes'], 'sha256' => $asset['sha256']], 'files' => $inventory];
    }

    /** @param array<string, mixed> $asset @param array<string, mixed> $inventory */
    private function writeReceipt(string $directory, string $platform, array $asset, array $inventory, string $stage): void
    {
        $path = $directory.DIRECTORY_SEPARATOR.self::INSTALL_RECEIPT;
        // install() holds .install.lock throughout publication. Keep incomplete
        // bytes in its exclusive staging directory, outside an existing runtime.
        // Even an uncatchable interruption then leaves no partial final receipt.
        if (file_exists($path) || is_link($path)) {
            throw new RuntimeException('Cannot exclusively publish the Pliego runtime integrity receipt.');
        }
        $raw = json_encode($this->receipt($platform, $asset, $inventory), JSON_THROW_ON_ERROR)."\n";
        $temporary = $stage.DIRECTORY_SEPARATOR.'.receipt-'.bin2hex(random_bytes(8)).'.tmp';
        $stream = fopen($temporary, 'xb');
        if (! is_resource($stream)) {
            throw new RuntimeException('Cannot exclusively stage the Pliego runtime integrity receipt.');
        }
        try {
            if (fwrite($stream, $raw) !== strlen($raw) || ! fflush($stream) || ! fsync($stream)) {
                throw new RuntimeException('Cannot write the complete Pliego runtime integrity receipt.');
            }
            if (! fclose($stream)) {
                throw new RuntimeException('Cannot close the complete Pliego runtime integrity receipt.');
            }
            $stream = null;
            clearstatcache(true, $path);
            if (file_exists($path) || is_link($path)) {
                throw new RuntimeException('Cannot exclusively publish the Pliego runtime integrity receipt.');
            }
            if (! rename($temporary, $path)) {
                throw new RuntimeException('Cannot publish the complete Pliego runtime integrity receipt.');
            }
        } finally {
            if (is_resource($stream)) {
                fclose($stream);
            }
            if ((file_exists($temporary) || is_link($temporary)) && ! unlink($temporary)) {
                throw new RuntimeException('Cannot remove the unpublished Pliego runtime integrity receipt.');
            }
        }
    }

    /** @param array<string|int, mixed>|false $row @return array<int, mixed> */
    private function fileIdentity(array|false $row): array
    {
        return $row === false ? [] : array_map(static fn (string $key): mixed => $row[$key],
            ['dev', 'ino', 'mode', 'nlink', 'size', 'mtime', 'ctime']);
    }

    private function probeVersion(string $binary): string
    {
        $pipes = [];
        $process = NativeProcesses::open(
            [$binary, '--version'],
            [
                0 => ['pipe', 'r'],
                1 => ['pipe', 'w'],
                2 => ['pipe', 'w'],
            ],
            $pipes,
        );
        if (! is_resource($process)) {
            throw new RuntimeException("Cannot start installed Pliego runtime {$binary}");
        }

        fclose($pipes[0]);
        $stdout = stream_get_contents($pipes[1]);
        $stderr = stream_get_contents($pipes[2]);
        fclose($pipes[1]);
        fclose($pipes[2]);
        $exitCode = NativeProcesses::close($process);
        if ($exitCode !== 0 || $stdout === false) {
            throw new RuntimeException('Installed Pliego runtime failed `--version`: '.trim($stderr === false ? '' : $stderr));
        }

        return $stdout;
    }

    /**
     * @return array{schema: int, version: string, api: int, release_ready: bool, assets: array<string, array{bytes: int, sha256: string, files: list<string>}>}
     */
    private function readManifest(string $path): array
    {
        try {
            $contents = file_get_contents($path);
            $manifest = is_string($contents) ? json_decode($contents, true, flags: JSON_THROW_ON_ERROR) : null;
        } catch (JsonException $error) {
            throw new RuntimeException('Pliego runtime manifest is invalid JSON', 0, $error);
        }
        if (! is_array($manifest)) {
            throw new RuntimeException("Cannot read Pliego runtime manifest {$path}");
        }

        $version = $manifest['version'] ?? null;
        $api = $manifest['api'] ?? null;
        $assets = $manifest['assets'] ?? null;
        $platforms = ['linux-x86_64', 'windows-x86_64', 'macos-x86_64', 'macos-aarch64'];
        if ($version === '0.4.0-rc.1' || array_key_exists('release_scope', $manifest)) {
            if ($version !== '0.4.0-rc.1' || $api !== 2
                || ($manifest['release_scope'] ?? null) !== 'linux-windows-x86_64-preview') {
                throw new RuntimeException('Pliego runtime manifest release scope is invalid');
            }
            // Do not carry hashes from earlier or differently named binaries.
            $platforms = ($manifest['release_ready'] ?? null) === false
                ? []
                : ['linux-x86_64', 'windows-x86_64'];
        }
        if (
            ($manifest['schema'] ?? null) !== 1
            || ! is_string($version)
            || preg_match('/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/D', $version) !== 1
            || ! is_int($api)
            || $api < 1
            || ! is_bool($manifest['release_ready'] ?? null)
            || ! is_array($assets)
            || array_keys($assets) !== $platforms
        ) {
            throw new RuntimeException('Pliego runtime manifest contract is invalid');
        }
        foreach ($platforms as $platform) {
            $asset = $assets[$platform];
            if (
                ! is_array($asset)
                || ! is_int($asset['bytes'] ?? null)
                || $asset['bytes'] < 1
                || ! is_string($asset['sha256'] ?? null)
                || preg_match('/^[0-9a-f]{64}$/D', $asset['sha256']) !== 1
                || ! is_array($asset['files'] ?? null)
                || $asset['files'] === []
                || ! array_is_list($asset['files'])
            ) {
                throw new RuntimeException("Pliego runtime manifest asset {$platform} is invalid");
            }
            foreach ($asset['files'] as $file) {
                if (! is_string($file) || ! $this->safeRelativePath($file)) {
                    throw new RuntimeException("Pliego runtime manifest file for {$platform} is unsafe");
                }
            }
            if (count(array_unique($asset['files'], SORT_STRING)) !== count($asset['files'])
                || in_array(self::INSTALL_RECEIPT, $asset['files'], true)) {
                throw new RuntimeException("Pliego runtime manifest file inventory for {$platform} is duplicated or reserved");
            }
            if (! in_array($this->executable($platform), $asset['files'], true)) {
                throw new RuntimeException("Pliego runtime manifest asset {$platform} has no executable");
            }
        }

        $this->manifestSha256 = hash('sha256', $contents);

        /** @var array{schema: int, version: string, api: int, release_ready: bool, assets: array<string, array{bytes: int, sha256: string, files: list<string>}>} $manifest */
        return $manifest;
    }

    private function requireReleaseReady(): void
    {
        if (! $this->manifest['release_ready']) {
            throw new RuntimeException(
                'Pliego managed runtime metadata is not finalized; use PLIEGO_BINARY until the native release manifest is published.',
            );
        }
    }

    private function safeRelativePath(string $path): bool
    {
        if ($path === '' || str_contains($path, "\0") || str_contains($path, '\\') || str_starts_with($path, '/')) {
            return false;
        }
        foreach (explode('/', $path) as $segment) {
            if ($segment === '' || $segment === '.' || $segment === '..' || str_contains($segment, ':')) {
                return false;
            }
        }

        return true;
    }

    private function executable(string $platform): string
    {
        return $platform === 'windows-x86_64' ? 'pliego.exe' : 'pliego';
    }

    private function runtimeDirectory(string $root, string $platform): string
    {
        return rtrim($root, '/\\').DIRECTORY_SEPARATOR.$this->manifest['version'].DIRECTORY_SEPARATOR.$platform;
    }

    private function ensureDirectory(string $path): string
    {
        if (is_link($path)) {
            throw new RuntimeException("Pliego runtime directory cannot be a symlink: {$path}");
        }
        if (! is_dir($path) && ! mkdir($path, 0700, true) && ! is_dir($path)) {
            throw new RuntimeException("Cannot create Pliego runtime directory {$path}");
        }
        $resolved = realpath($path);
        if ($resolved === false || ! is_dir($resolved) || is_link($path)) {
            throw new RuntimeException("Cannot resolve Pliego runtime directory {$path}");
        }

        return $resolved;
    }

    private function within(string $path, string $root): bool
    {
        $prefix = rtrim($root, '/\\').DIRECTORY_SEPARATOR;

        return DIRECTORY_SEPARATOR === '\\'
            ? strncasecmp($path, $prefix, strlen($prefix)) === 0
            : str_starts_with($path, $prefix);
    }

    private function removeTree(string $path): void
    {
        if (! file_exists($path) && ! is_link($path)) {
            return;
        }
        if (is_file($path) || is_link($path)) {
            @unlink($path);

            return;
        }

        $iterator = new RecursiveIteratorIterator(
            new RecursiveDirectoryIterator($path, FilesystemIterator::SKIP_DOTS),
            RecursiveIteratorIterator::CHILD_FIRST,
        );
        foreach ($iterator as $entry) {
            $entry->isDir() && ! $entry->isLink()
                ? @rmdir($entry->getPathname())
                : @unlink($entry->getPathname());
        }
        @rmdir($path);
    }
}
