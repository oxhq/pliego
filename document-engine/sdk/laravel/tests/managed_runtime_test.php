<?php

declare(strict_types=1);

use Illuminate\Http\Client\Factory as HttpFactory;
use Pliego\Laravel\ManagedRuntime;

$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
require is_string($autoload) && $autoload !== ''
    ? $autoload
    : dirname(__DIR__).'/vendor/autoload.php';
require __DIR__.'/fixtures/runtime_receipt_faults.php';

function runtimeExpect(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

$testSource = getenv('PLIEGO_TEST_LARAVEL_SOURCE');
$testSource = is_string($testSource) && $testSource !== '' ? $testSource : dirname(__DIR__);
$bundled = json_decode(
    (string) file_get_contents($testSource.'/resources/runtimes.json'),
    true,
    flags: JSON_THROW_ON_ERROR,
);
runtimeExpect(
    ($bundled['version'] ?? null) === '0.4.0-rc.1'
        && ($bundled['api'] ?? null) === 2
        && ($bundled['release_scope'] ?? null) === 'linux-windows-x86_64-preview'
        && ($bundled['release_ready'] ?? null) === false
        && ($bundled['assets'] ?? null) === [],
    'bundled v0.4.0-rc.1 must remain scoped and unpinned until native promotion',
);

function removeRuntimeFixture(string $path): void
{
    if (! is_dir($path)) {
        return;
    }
    $iterator = new RecursiveIteratorIterator(
        new RecursiveDirectoryIterator($path, FilesystemIterator::SKIP_DOTS),
        RecursiveIteratorIterator::CHILD_FIRST,
    );
    foreach ($iterator as $entry) {
        $entry->isDir() && ! $entry->isLink()
            ? rmdir($entry->getPathname())
            : unlink($entry->getPathname());
    }
    rmdir($path);
}

function runtimeReject(callable $action, string $cause): void
{
    try {
        $action();
    } catch (RuntimeException $error) {
        runtimeExpect(str_contains($error->getMessage(), $cause), 'runtime error lost its cause: '.$error->getMessage());

        return;
    }
    throw new RuntimeException('managed runtime unexpectedly accepted: '.$cause);
}

/** @return array{int, string} */
function runtimeCommand(ManagedRuntime $runtime, array $options): array
{
    $command = new \Pliego\Laravel\Console\InstallCommand;
    $input = new \Symfony\Component\Console\Input\ArrayInput($options, $command->getDefinition());
    $output = new \Symfony\Component\Console\Output\BufferedOutput;
    $command->setInput($input);
    $command->setOutput(new \Illuminate\Console\OutputStyle($input, $output));

    return [$command->handle($runtime), $output->fetch()];
}

$platforms = [
    ['Linux', 'x86_64', 'linux-x86_64'],
    ['Linux', 'AMD64', 'linux-x86_64'],
    ['Windows', 'amd64', 'windows-x86_64'],
    ['Darwin', 'x86_64', 'macos-x86_64'],
    ['Darwin', 'arm64', 'macos-aarch64'],
    ['Darwin', 'aarch64', 'macos-aarch64'],
];
foreach ($platforms as [$os, $machine, $expected]) {
    runtimeExpect(ManagedRuntime::platformKey($os, $machine) === $expected, "platform mapping failed for {$os} {$machine}");
}
try {
    ManagedRuntime::platformKey('Linux', 'aarch64');
    throw new RuntimeException('unsupported Linux architecture was accepted');
} catch (RuntimeException $error) {
    runtimeExpect(str_contains($error->getMessage(), 'no runtime'), 'unsupported platform error is not actionable');
}

$fixture = sys_get_temp_dir().DIRECTORY_SEPARATOR.'pliego-runtime-test-'.bin2hex(random_bytes(8));
runtimeExpect(mkdir($fixture, 0700), 'cannot create managed-runtime fixture');
register_shutdown_function(static fn () => removeRuntimeFixture($fixture));

$version = '9.8.7-test.1';
$bundle = "pliego-{$version}-linux-x86_64";
$nestedLicense = 'licenses/krilla-0.8.2/LICENSE_MIT';
$files = ['pliego', 'LICENSE', 'INSTALL.txt', 'VERSION.txt', $nestedLicense];
$tarPath = $fixture.DIRECTORY_SEPARATOR.'runtime.tar';
$archive = new PharData($tarPath);
foreach ($files as $file) {
    $archive->addFromString("{$bundle}/{$file}", $file === 'pliego' ? 'fake executable' : $file);
}
$archive->addFromString("{$bundle}/unexpected.txt", 'must not be extracted');
$compressed = $archive->compress(Phar::GZ);
unset($compressed, $archive);
$archivePath = $tarPath.'.gz';

$manifest = [
    'schema' => 1,
    'version' => $version,
    'api' => 2,
    'release_ready' => true,
    'assets' => [
        'linux-x86_64' => [
            'bytes' => filesize($archivePath),
            'sha256' => hash_file('sha256', $archivePath),
            'files' => $files,
        ],
        'windows-x86_64' => [
            'bytes' => 1,
            'sha256' => str_repeat('1', 64),
            'files' => ['pliego.exe', 'libEGL.dll', 'libGLESv2.dll', 'LICENSE', 'INSTALL.txt', 'VERSION.txt'],
        ],
        'macos-x86_64' => [
            'bytes' => 1,
            'sha256' => str_repeat('2', 64),
            'files' => $files,
        ],
        'macos-aarch64' => [
            'bytes' => 1,
            'sha256' => str_repeat('3', 64),
            'files' => $files,
        ],
    ],
];
$manifestPath = $fixture.DIRECTORY_SEPARATOR.'runtimes.json';
file_put_contents($manifestPath, json_encode($manifest, JSON_PRETTY_PRINT | JSON_THROW_ON_ERROR));
$url = "https://github.com/oxhq/pliego/releases/download/v{$version}/{$bundle}.tar.gz";
$body = file_get_contents($archivePath);
runtimeExpect(is_string($body), 'cannot read runtime fixture archive');
$http = new HttpFactory;
$http->fake([$url => HttpFactory::response($body)]);
$probe = static fn (string $binary): string => is_file($binary)
    ? "pliego {$version}\npliego-api 2\n"
    : throw new RuntimeException('version probe did not receive the installed binary');
$runtimeRoot = $fixture.DIRECTORY_SEPARATOR.'installed';
$runtime = new ManagedRuntime($runtimeRoot, $manifestPath, $http, versionProbe: $probe);

$binary = $runtime->install('linux-x86_64');
runtimeExpect(is_file($binary), 'managed binary was not installed');
runtimeExpect(file_get_contents($binary) === 'fake executable', 'managed binary contents changed');
runtimeExpect(is_file(dirname($binary).DIRECTORY_SEPARATOR.$nestedLicense), 'nested license was not installed');
runtimeExpect(! file_exists(dirname($binary).DIRECTORY_SEPARATOR.'unexpected.txt'), 'unlisted archive file was extracted');
runtimeExpect($runtime->binary('linux-x86_64') === $binary, 'managed binary was not resolved');
runtimeExpect($runtime->install('linux-x86_64') === $binary, 'managed install is not idempotent');
runtimeExpect($http->recorded()->count() === 1, 'idempotent install downloaded the archive again');
runtimeExpect($runtime->verify('linux-x86_64') === $binary, 'installed receipt verification failed');
$receiptPath = dirname($binary).DIRECTORY_SEPARATOR.'.pliego-runtime-install.json';
$receiptRaw = file_get_contents($receiptPath);
$receipt = json_decode((string) $receiptRaw, true, flags: JSON_THROW_ON_ERROR);
runtimeExpect($receipt['schema'] === 'pliego.managed-runtime-install.v1'
    && $receipt['manifest_sha256'] === hash_file('sha256', $manifestPath)
    && $receipt['archive']['sha256'] === $manifest['assets']['linux-x86_64']['sha256']
    && count($receipt['files']) === count($files), 'installation receipt is not bound to its manifest and complete file inventory');

$offlineHttp = new HttpFactory;
$offlineHttp->fake(static fn () => throw new RuntimeException('offline install attempted HTTP'));
$offline = new ManagedRuntime($fixture.DIRECTORY_SEPARATOR.'offline-install', $manifestPath, $offlineHttp, versionProbe: $probe);
$offlineBinary = $offline->install('linux-x86_64', $archivePath);
runtimeExpect($offline->verify('linux-x86_64') === $offlineBinary, 'local archive did not produce a verified installation');
runtimeExpect($offlineHttp->recorded()->count() === 0, 'local archive install made an HTTP request');

$licensePath = dirname($binary).DIRECTORY_SEPARATOR.'LICENSE';
$license = file_get_contents($licensePath);
file_put_contents($licensePath, 'changed after installation');
runtimeReject(static fn () => $runtime->verify('linux-x86_64'), 'integrity receipt or file bytes differ');
runtimeReject(static fn () => $runtime->install('linux-x86_64'), 'integrity receipt or file bytes differ');
runtimeExpect(file_get_contents($licensePath) === 'changed after installation', 'verification silently replaced a damaged cached file');
file_put_contents($licensePath, $license);
runtimeExpect($runtime->verify('linux-x86_64') === $binary, 'restored fixture failed verification');

$changedReceipt = $receipt;
$changedReceipt['archive']['sha256'] = str_repeat('0', 64);
file_put_contents($receiptPath, json_encode($changedReceipt, JSON_THROW_ON_ERROR));
runtimeReject(static fn () => $runtime->verify('linux-x86_64'), 'integrity receipt or file bytes differ');
file_put_contents($receiptPath, $receiptRaw);

// Legacy cached installs remain usable through binary().  Explicit verification
// needs a receipt; install migrates only after comparison with a pinned archive.
unlink($receiptPath);
runtimeExpect($runtime->binary('linux-x86_64') === $binary, 'legacy cached binary resolution regressed');
runtimeReject(static fn () => $runtime->verify('linux-x86_64'), 'no safe integrity receipt');
$priorBinaryInode = fileinode($binary);
runtimeExpect($runtime->install('linux-x86_64', $archivePath) === $binary, 'legacy archive-verified migration failed');
runtimeExpect(fileinode($binary) === $priorBinaryInode, 'legacy migration replaced an existing runtime file');
runtimeExpect($runtime->verify('linux-x86_64') === $binary, 'migrated legacy receipt failed verification');

foreach (['short-write' => 'Cannot write the complete', 'flush-interruption' => 'fixture interruption',
    'rename-failure' => 'Cannot publish the complete', 'publish-collision' => 'Cannot exclusively publish'] as $fault => $cause) {
    unlink($receiptPath);
    $priorRuntimeHash = hash_file('sha256', $binary);
    $GLOBALS['pliego_test_receipt_fault'] = $fault;
    $GLOBALS['pliego_test_receipt_target'] = $receiptPath;
    try {
        runtimeReject(static fn () => $runtime->install('linux-x86_64', $archivePath), $cause);
    } finally {
        unset($GLOBALS['pliego_test_receipt_fault'], $GLOBALS['pliego_test_receipt_target']);
    }
    if ($fault === 'publish-collision') {
        runtimeExpect(file_get_contents($receiptPath) === 'existing complete receipt sentinel',
            'receipt publication overwrote an existing destination');
        unlink($receiptPath);
    } else {
        runtimeExpect(! file_exists($receiptPath), 'failed publication left a partial final receipt');
    }
    runtimeExpect(hash_file('sha256', $binary) === $priorRuntimeHash
        && file_get_contents($licensePath) === $license, 'failed receipt publication changed the prior runtime');
    runtimeExpect(glob($runtimeRoot.DIRECTORY_SEPARATOR.'.install-*') === [], 'receipt failure leaked an owned staging directory');
    runtimeExpect($runtime->install('linux-x86_64', $archivePath) === $binary
        && $runtime->verify('linux-x86_64') === $binary, 'receipt failure prevented a clean retry');
}

unlink($receiptPath);
file_put_contents($licensePath, 'damaged legacy cache');
runtimeReject(static fn () => $runtime->install('linux-x86_64', $archivePath), 'differs from the verified archive');
runtimeExpect(! file_exists($receiptPath) && file_get_contents($licensePath) === 'damaged legacy cache',
    'legacy migration blessed or overwrote damaged bytes');
file_put_contents($licensePath, $license);
$runtime->install('linux-x86_64', $archivePath);

$extraPath = dirname($binary).DIRECTORY_SEPARATOR.'unexpected-cache-file';
file_put_contents($extraPath, 'unlisted');
runtimeReject(static fn () => $runtime->verify('linux-x86_64'), 'unexpected file');
unlink($extraPath);

$nextVersion = '9.8.8-test.1';
$nextBundle = "pliego-{$nextVersion}-linux-x86_64";
$nextTarPath = $fixture.DIRECTORY_SEPARATOR.'update-runtime.tar';
$nextArchive = new PharData($nextTarPath);
foreach ($files as $file) {
    $nextArchive->addFromString("{$nextBundle}/{$file}", $file === 'pliego' ? 'updated fake executable' : $file);
}
$nextCompressed = $nextArchive->compress(Phar::GZ);
unset($nextCompressed, $nextArchive);
$nextArchivePath = $nextTarPath.'.gz';
$nextManifest = $manifest;
$nextManifest['version'] = $nextVersion;
$nextManifest['assets']['linux-x86_64']['bytes'] = filesize($nextArchivePath);
$nextManifest['assets']['linux-x86_64']['sha256'] = hash_file('sha256', $nextArchivePath);
$nextManifestPath = $fixture.DIRECTORY_SEPARATOR.'next-runtimes.json';
file_put_contents($nextManifestPath, json_encode($nextManifest, JSON_THROW_ON_ERROR));
$nextProbe = static fn (string $path): string => "pliego {$nextVersion}\npliego-api 2\n";
$priorReceiptHash = hash_file('sha256', $receiptPath);
$brokenUpdateManifest = $nextManifest;
$brokenUpdateManifest['assets']['linux-x86_64']['sha256'] = str_repeat('0', 64);
$brokenUpdatePath = $fixture.DIRECTORY_SEPARATOR.'broken-update-runtimes.json';
file_put_contents($brokenUpdatePath, json_encode($brokenUpdateManifest, JSON_THROW_ON_ERROR));
$brokenUpdate = new ManagedRuntime($runtimeRoot, $brokenUpdatePath, $offlineHttp, versionProbe: $nextProbe);
runtimeReject(static fn () => $brokenUpdate->install('linux-x86_64', $nextArchivePath), 'SHA-256 mismatch');
$badVersionUpdate = new ManagedRuntime($runtimeRoot, $nextManifestPath, $offlineHttp, versionProbe: $probe);
runtimeReject(static fn () => $badVersionUpdate->install('linux-x86_64', $nextArchivePath), 'incompatible version');
runtimeExpect(! is_dir($runtimeRoot.DIRECTORY_SEPARATOR.$nextVersion.DIRECTORY_SEPARATOR.'linux-x86_64'),
    'failed update published a candidate');
runtimeExpect(hash_file('sha256', $receiptPath) === $priorReceiptHash
    && $runtime->verify('linux-x86_64') === $binary, 'failed update changed the prior verified installation');

$updated = new ManagedRuntime($runtimeRoot, $nextManifestPath, $offlineHttp, versionProbe: $nextProbe);
$updatedBinary = $updated->install('linux-x86_64', $nextArchivePath);
runtimeExpect($updated->verify('linux-x86_64') === $updatedBinary && $updatedBinary !== $binary,
    'update did not preserve separate verified versions');
runtimeExpect($runtime->install('linux-x86_64') === $binary && $runtime->verify('linux-x86_64') === $binary,
    'selecting the previous explicit manifest could not reuse the verified prior runtime');
runtimeExpect($updated->binary('linux-x86_64') === $updatedBinary,
    'previous-version selection changed another runtime object');
runtimeExpect(glob($runtimeRoot.DIRECTORY_SEPARATOR.'.install-*') === [], 'runtime staging directories leaked');

if (PHP_OS_FAMILY === 'Linux' && ManagedRuntime::platformKey() === 'linux-x86_64') {
    $consoleRuntime = new ManagedRuntime($fixture.DIRECTORY_SEPARATOR.'console-install', $manifestPath,
        $offlineHttp, versionProbe: $probe);
    [$exit, $output] = runtimeCommand($consoleRuntime, ['--archive' => $archivePath]);
    runtimeExpect($exit === 0 && str_contains($output, 'installed:'), 'console local archive install failed');
    [$exit, $output] = runtimeCommand($consoleRuntime, ['--verify' => true]);
    runtimeExpect($exit === 0 && str_contains($output, 'verified:'), 'console existing installation verification failed');
    [$exit, $output] = runtimeCommand($consoleRuntime, ['--verify' => true, '--archive' => $archivePath]);
    runtimeExpect($exit === 1 && str_contains($output, 'not both'), 'console accepted conflicting verify/archive modes');
}

$pendingManifest = $manifest;
$pendingManifest['release_ready'] = false;
$pendingManifestPath = $fixture.DIRECTORY_SEPARATOR.'pending-runtimes.json';
file_put_contents($pendingManifestPath, json_encode($pendingManifest, JSON_THROW_ON_ERROR));
try {
    (new ManagedRuntime(
        $fixture.DIRECTORY_SEPARATOR.'pending-install',
        $pendingManifestPath,
        new HttpFactory,
        versionProbe: $probe,
    ))->install('linux-x86_64');
    throw new RuntimeException('unfinalized managed runtime metadata was installed');
} catch (RuntimeException $error) {
    runtimeExpect(str_contains($error->getMessage(), 'not finalized'), 'pending runtime error is not actionable');
}
runtimeReject(static fn () => (new ManagedRuntime(
    $fixture.DIRECTORY_SEPARATOR.'pending-local-install', $pendingManifestPath, $offlineHttp, versionProbe: $probe,
))->install('linux-x86_64', $archivePath), 'not finalized');
runtimeReject(static fn () => (new ManagedRuntime(
    $fixture.DIRECTORY_SEPARATOR.'pending-local-install', $pendingManifestPath, $offlineHttp, versionProbe: $probe,
))->verify('linux-x86_64'), 'not finalized');

$override = new ManagedRuntime(
    $fixture.DIRECTORY_SEPARATOR.'override-root',
    $pendingManifestPath,
    new HttpFactory,
    'custom-pliego',
    $probe,
);
runtimeExpect($override->binary('linux-x86_64') === 'custom-pliego', 'PLIEGO_BINARY override lost precedence');
try {
    $override->install('linux-x86_64');
    throw new RuntimeException('managed runtime installed while PLIEGO_BINARY was set');
} catch (RuntimeException $error) {
    runtimeExpect(str_contains($error->getMessage(), 'Unset PLIEGO_BINARY'), 'override install error is not actionable');
}

$badManifest = $manifest;
$badManifest['assets']['linux-x86_64']['sha256'] = str_repeat('0', 64);
$badManifestPath = $fixture.DIRECTORY_SEPARATOR.'bad-runtimes.json';
file_put_contents($badManifestPath, json_encode($badManifest, JSON_THROW_ON_ERROR));
$badHttp = new HttpFactory;
$badHttp->fake([$url => HttpFactory::response($body)]);
try {
    (new ManagedRuntime(
        $fixture.DIRECTORY_SEPARATOR.'bad-install',
        $badManifestPath,
        $badHttp,
        versionProbe: $probe,
    ))->install('linux-x86_64');
    throw new RuntimeException('tampered runtime archive was installed');
} catch (RuntimeException $error) {
    runtimeExpect(str_contains($error->getMessage(), 'SHA-256 mismatch'), 'tampered archive error lost its cause');
}
runtimeExpect(
    ! is_dir($fixture.DIRECTORY_SEPARATOR."bad-install/{$version}/linux-x86_64"),
    'tampered runtime reached the final directory',
);

$unsafeManifest = $manifest;
$unsafeManifest['assets']['linux-x86_64']['files'][] = '../escape';
$unsafeManifestPath = $fixture.DIRECTORY_SEPARATOR.'unsafe-runtimes.json';
file_put_contents($unsafeManifestPath, json_encode($unsafeManifest, JSON_THROW_ON_ERROR));
try {
    new ManagedRuntime($fixture.DIRECTORY_SEPARATOR.'unsafe-install', $unsafeManifestPath, new HttpFactory, versionProbe: $probe);
    throw new RuntimeException('unsafe runtime manifest path was accepted');
} catch (RuntimeException $error) {
    runtimeExpect(str_contains($error->getMessage(), 'unsafe'), 'unsafe path error lost its cause');
}
runtimeExpect(! file_exists($fixture.DIRECTORY_SEPARATOR.'escape'), 'unsafe manifest escaped its install root');

foreach (['pliego', '.pliego-runtime-install.json'] as $file) {
    $invalidInventory = $manifest;
    $invalidInventory['assets']['linux-x86_64']['files'][] = $file;
    $invalidPath = $fixture.DIRECTORY_SEPARATOR.'invalid-inventory-'.md5($file).'.json';
    file_put_contents($invalidPath, json_encode($invalidInventory, JSON_THROW_ON_ERROR));
    runtimeReject(static fn () => new ManagedRuntime($runtimeRoot, $invalidPath, $offlineHttp, versionProbe: $probe),
        'duplicated or reserved');
}

$scopedRoot = $fixture.DIRECTORY_SEPARATOR.'scoped-runtime';
$bundledPath = $testSource.'/resources/runtimes.json';
$pendingScope = new ManagedRuntime($scopedRoot, $bundledPath, $offlineHttp, versionProbe: $probe);
runtimeReject(static fn () => $pendingScope->binary('linux-x86_64'), 'not finalized');
runtimeReject(static fn () => $pendingScope->install('windows-x86_64'), 'not finalized');
runtimeExpect(! file_exists($scopedRoot), 'pending scoped manifest wrote installation state');
$explicitScope = new ManagedRuntime($scopedRoot, $bundledPath, $offlineHttp, 'custom-pliego', $probe);
runtimeExpect($explicitScope->binary() === 'custom-pliego', 'pending scope blocked explicit PLIEGO_BINARY');
$scopedManifest = array_replace($bundled, [
    'release_ready' => true,
    'assets' => array_intersect_key($manifest['assets'], array_flip(['linux-x86_64', 'windows-x86_64'])),
]);
$scopedPath = $fixture.DIRECTORY_SEPARATOR.'scoped.json';
file_put_contents($scopedPath, json_encode($scopedManifest, JSON_THROW_ON_ERROR));
$scoped = new ManagedRuntime($scopedRoot, $scopedPath, $offlineHttp, versionProbe: $probe);
runtimeExpect($scoped->version() === '0.4.0-rc.1', 'scoped manifest version changed');
foreach (['linux-x86_64', 'windows-x86_64'] as $platform) {
    runtimeReject(static fn () => $scoped->binary($platform), 'not installed');
}
foreach (['macos-x86_64', 'macos-aarch64'] as $platform) {
    runtimeReject(static fn () => $scoped->binary($platform), "no {$platform} asset");
    runtimeReject(static fn () => $scoped->verify($platform), "no {$platform} asset");
    runtimeReject(static fn () => $scoped->install($platform), "no {$platform} asset");
}
runtimeExpect(! file_exists($scopedRoot), 'unavailable platform wrote installation state');
$missingScope = $scopedManifest;
unset($missingScope['release_scope']);
foreach ([
    [$missingScope, 'release scope is invalid'],
    [array_replace($scopedManifest, ['version' => '0.3.3']), 'release scope is invalid'],
    [array_replace($scopedManifest, ['version' => '0.4.0']), 'release scope is invalid'],
    [array_replace($scopedManifest, ['api' => 1]), 'release scope is invalid'],
    [array_replace($scopedManifest, ['release_ready' => false]), 'contract is invalid'],
    [array_replace($scopedManifest, ['assets' => $manifest['assets']]), 'contract is invalid'],
    [array_replace($scopedManifest, ['assets' => []]), 'contract is invalid'],
    [array_replace($manifest, ['version' => '0.3.3', 'assets' => $scopedManifest['assets']]), 'contract is invalid'],
] as [$rejectedManifest, $reason]) {
    file_put_contents($scopedPath, json_encode($rejectedManifest, JSON_THROW_ON_ERROR));
    runtimeReject(static fn () => new ManagedRuntime($scopedRoot, $scopedPath, $offlineHttp, versionProbe: $probe), $reason);
}
$legacy033 = $manifest;
$legacy033['version'] = '0.3.3';
file_put_contents($scopedPath, json_encode($legacy033, JSON_THROW_ON_ERROR));
runtimeExpect((new ManagedRuntime($scopedRoot, $scopedPath, $offlineHttp, versionProbe: $probe))->version() === '0.3.3',
    'four-platform stable manifest no longer parses');

echo "managed runtime: ok\n";
