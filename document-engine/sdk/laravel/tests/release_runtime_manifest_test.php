<?php

declare(strict_types=1);

$releaseManifest = getenv('PLIEGO_RELEASE_RUNTIME_MANIFEST');
if (! is_string($releaseManifest) || $releaseManifest === '') {
    throw new RuntimeException('PLIEGO_RELEASE_RUNTIME_MANIFEST must name the promoted runtimes.json');
}

$testSource = getenv('PLIEGO_TEST_LARAVEL_SOURCE');
$testSource = is_string($testSource) && $testSource !== '' ? $testSource : dirname(__DIR__);
$bundledManifest = $testSource.'/resources/runtimes.json';
$releaseBytes = file_get_contents($releaseManifest);
$bundledBytes = file_get_contents($bundledManifest);
if (! is_string($releaseBytes) || ! is_string($bundledBytes) || $releaseBytes !== $bundledBytes) {
    throw new RuntimeException('Bundled runtimes.json is not byte-identical to the promoted release asset');
}

$manifest = json_decode($bundledBytes, true, flags: JSON_THROW_ON_ERROR);
$composer = json_decode(
    (string) file_get_contents($testSource.'/composer.json'),
    true,
    flags: JSON_THROW_ON_ERROR,
);
$bridgeVersion = $composer['require']['oxhq/pliego-php'] ?? null;
if (
    ! is_array($manifest)
    || ($manifest['release_ready'] ?? null) !== true
    || ($manifest['api'] ?? null) !== 2
    || ! is_string($bridgeVersion)
    || ($manifest['version'] ?? null) !== $bridgeVersion
    || trim((string) file_get_contents($testSource.'/VERSION')) !== $bridgeVersion
) {
    throw new RuntimeException('Bundled runtimes.json is not finalized for the pinned Pliego PHP/native version');
}

$platforms = ['linux-x86_64', 'windows-x86_64', 'macos-x86_64', 'macos-aarch64'];
if ($bridgeVersion === '0.4.0-rc.1' || array_key_exists('release_scope', $manifest)) {
    if ($bridgeVersion !== '0.4.0-rc.1'
        || ($manifest['release_scope'] ?? null) !== 'linux-windows-x86_64-preview') {
        throw new RuntimeException('Promoted runtime manifest has invalid release scope');
    }
    $platforms = ['linux-x86_64', 'windows-x86_64'];
}
if (($manifest['schema'] ?? null) !== 1 || ! is_array($manifest['assets'] ?? null)
    || array_keys($manifest['assets']) !== $platforms) {
    throw new RuntimeException('Promoted runtime assets do not have the supported exact platform inventory');
}
foreach ($platforms as $platform) {
    $asset = $manifest['assets'][$platform];
    $files = $asset['files'] ?? null;
    if (! is_int($asset['bytes'] ?? null) || $asset['bytes'] < 1
        || ! is_string($asset['sha256'] ?? null) || preg_match('/^[0-9a-f]{64}$/D', $asset['sha256']) !== 1
        || ! is_array($files) || ! array_is_list($files) || $files === []
        || in_array('.pliego-runtime-install.json', $files, true)) {
        throw new RuntimeException("Promoted runtime asset {$platform} has invalid pins or a reserved local receipt path");
    }
    foreach ($files as $file) {
        if (! is_string($file) || $file === '' || str_contains($file, "\0") || str_contains($file, '\\')
            || str_starts_with($file, '/') || str_contains($file, ':')) {
            throw new RuntimeException("Promoted runtime asset {$platform} has an unsafe file path");
        }
        foreach (explode('/', $file) as $segment) {
            if (in_array($segment, ['', '.', '..'], true)) {
                throw new RuntimeException("Promoted runtime asset {$platform} has an unsafe file path");
            }
        }
    }
    if (count(array_unique($files, SORT_STRING)) !== count($files)
        || ! in_array($platform === 'windows-x86_64' ? 'pliego.exe' : 'pliego', $files, true)) {
        throw new RuntimeException("Promoted runtime asset {$platform} has duplicate paths or no executable");
    }
}

echo "release runtime manifest: ok\n";
