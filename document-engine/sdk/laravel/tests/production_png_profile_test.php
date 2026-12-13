<?php

/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

declare(strict_types=1);

/**
 * Installed-SDK offline ICC support/admission check. Never generates HTML or PDF.
 * Usage: php production_png_profile_test.php AUTOLOAD SOURCE_DELIVERY NATIVE FRESH_EVIDENCE ICC_PNG
 * Imported closure metadata uses the replay engine identity solely to negotiate
 * this admission test. It is not a new PDF generation or fidelity receipt.
 */
use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\PreviewEngine;
use Pliego\Php\RenderResult;
use Pliego\Php\RuntimeContract;

function profileNeed(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function profileWrite(string $path, string $bytes): void
{
    $stream = fopen($path, 'xb');
    profileNeed(is_resource($stream), 'exclusive evidence write failed');
    try {
        profileNeed(fwrite($stream, $bytes) === strlen($bytes), 'short evidence write');
    } finally {
        fclose($stream);
    }
}

function profileDescriptor(string $path, string $bytes, string $media): array
{
    return ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
}

function profileClone(string $path, array $frozen): void
{
    Api2InputJob::createPrivateRuntimeRoot($path);
    foreach ($frozen as $relative => $bytes) {
        if (! is_dir(dirname($path.'/'.$relative))) {
            Api2InputJob::createPrivateRuntimeRoot(dirname($path.'/'.$relative));
        }
        profileWrite($path.'/'.$relative, $bytes);
    }
}

function profileResult(string $delivery, array $frozen, array $engine): RenderResult
{
    $metadata = ['engine' => $engine, 'delivery' => [
        'pdf' => profileDescriptor('document.pdf', $frozen['document.pdf'], 'application/pdf'),
        'scene' => profileDescriptor('scene.json', $frozen['scene.json'], 'application/vnd.pliego.document-scene+json'),
        'bundle' => profileDescriptor('bundle.json', $frozen['bundle.json'], 'application/vnd.pliego.bundle-manifest+json'),
    ]];

    return new RenderResult($delivery.'/document.pdf', $delivery, $delivery, $metadata);
}

/** Rebind an image in an imported scene, keeping its original PDF as a reference. */
function profileRebind(array $frozen, string $oldAddress, string $imageBytes): array
{
    $scene = CanonicalJson::decodeFrame($frozen['scene.json'], 'profile scene');
    $manifest = CanonicalJson::decodeFrame($frozen['bundle.json'], 'profile bundle');
    $newAddress = 'sha256:'.hash('sha256', $imageBytes);
    foreach ($scene['pages'] as &$page) {
        foreach ($page['operations'] as &$operation) {
            if (($operation['type'] ?? null) === 'image' && $operation['resource'] === $oldAddress) {
                $operation['resource'] = $newAddress;
                $operation['media_type'] = 'image/png';
            }
        }
    }
    unset($page, $operation);
    unset($frozen['resources/'.substr($oldAddress, 7)]);
    $newPath = 'resources/'.substr($newAddress, 7);
    $frozen[$newPath] = $imageBytes;
    $frozen['scene.json'] = CanonicalJson::encodeFrame($scene, 'ICC rebound scene');
    $entries = [];
    foreach ($frozen as $relative => $bytes) {
        if ($relative === 'bundle.json') {
            continue;
        }
        $media = $relative === 'document.pdf' ? 'application/pdf' : ($relative === 'scene.json' ? 'application/vnd.pliego.document-scene+json' : null);
        foreach ($manifest['entries'] as $entry) {
            if ($entry['path'] === $relative) {
                $media = $entry['media_type'];
            }
        }
        profileNeed(is_string($media) || $relative === $newPath, 'unknown rebound media type');
        $entries[] = profileDescriptor($relative, $bytes, $relative === $newPath ? 'image/png' : $media);
    }
    usort($entries, static fn (array $a, array $b): int => strcmp($a['path'], $b['path']));
    $frozen['bundle.json'] = CanonicalJson::encodeFrame(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => $entries], 'ICC rebound bundle');

    return $frozen;
}

/** Valid PNG framing/compression containing an invalid ICC profile body. */
function profileInvalidICC(string $png): string
{
    for ($offset = 8; $offset + 12 <= strlen($png);) {
        $length = unpack('Nlength', substr($png, $offset, 4))['length'];
        profileNeed($length <= strlen($png) - $offset - 12, 'invalid PNG chunk bounds');
        if (substr($png, $offset + 4, 4) === 'iCCP') {
            $data = "InvalidICC\0\0".gzcompress('not an ICC profile');
            $chunk = 'iCCP'.$data;

            return substr($png, 0, $offset).pack('N', strlen($data)).$chunk.hash('crc32b', $chunk, true).substr($png, $offset + $length + 12);
        }
        $offset += $length + 12;
    }
    throw new RuntimeException('ICC source has no profile chunk');
}

if ($argc !== 6) {
    fwrite(STDERR, "Usage: php production_png_profile_test.php AUTOLOAD SOURCE_DELIVERY NATIVE FRESH_EVIDENCE ICC_PNG\n");
    exit(64);
}
require $argv[1];
$source = realpath($argv[2]);
$native = realpath($argv[3]);
$root = $argv[4];
profileNeed(is_string($source) && is_dir($source) && is_string($native) && is_file($native), 'source/native missing');
profileNeed(! file_exists($root) && is_dir(dirname($root)), 'fresh evidence directory required');
Api2InputJob::createPrivateRuntimeRoot($root);
$report = ['schema' => 'pliego.sdk-png-profile-admission', 'version' => 1, 'status' => 'running',
    'harness_sha256' => 'sha256:'.hash_file('sha256', __FILE__),
    'native_sha256' => 'sha256:'.hash_file('sha256', $native),
    'source_delivery' => $source, 'checks' => [],
    'scope' => 'Imported frozen closure; offline native/SDK bounded ICC support and invalid-profile admission, no HTML/PDF render. Original PDF remains a fixed reference, not an export of rebound scenes. Independent transformed-pixel qualification required.'];
try {
    $engine = RuntimeContract::probe([$native])->engine();
    $report['replay_engine'] = $engine;
    profileNeed($engine['runtime']['binary_sha256'] === $report['native_sha256'], 'native executable identity mismatch');
    $bundle = file_get_contents($source.'/bundle.json');
    profileNeed(is_string($bundle) && strlen($bundle) <= 1048576, 'source bundle budget');
    $manifest = CanonicalJson::decodeFrame($bundle, 'profile source bundle');
    $frozen = ['bundle.json' => $bundle];
    $total = strlen($bundle);
    foreach ($manifest['entries'] as $entry) {
        $relative = $entry['path'];
        profileNeed(is_string($relative) && preg_match('~^(document\.pdf|scene\.json|resources/[0-9a-f]{64})$~D', $relative) === 1 && ! isset($frozen[$relative]), 'unsafe source closure path');
        profileNeed(is_int($entry['bytes']) && $entry['bytes'] > 0, 'source descriptor length');
        $total += $entry['bytes'];
        profileNeed($total <= 134217728, 'source closure budget');
        $frozen[$relative] = PreviewEngine::verifiedBytes($source.'/'.$relative, $entry);
    }
    $report['original_pdf'] = profileDescriptor('document.pdf', $frozen['document.pdf'], 'application/pdf');
    $report['original_bundle_sha256'] = 'sha256:'.hash('sha256', $bundle);
    profileClone($root.'/positive', $frozen);
    Api2InputJob::createPrivateRuntimeRoot($root.'/previews');
    $positive = profileResult($root.'/positive', $frozen, $engine);
    $preview = (new PreviewEngine([$native], $root.'/previews', 30))->preview($positive);
    $preview->approve()->assertCurrent($positive);
    $report['checks']['profile-free-positive'] = ['passed' => true, 'preview_job' => $preview->jobPath, 'receipt' => $preview->receipt];

    $iccSize = filesize($argv[5]);
    profileNeed(is_int($iccSize) && $iccSize > 8 && $iccSize <= 16777216, 'ICC PNG byte budget');
    $iccBytes = PreviewEngine::verifiedBytes($argv[5], ['bytes' => $iccSize, 'sha256' => 'sha256:'.hash_file('sha256', $argv[5])]);
    profileNeed(str_starts_with($iccBytes, "\x89PNG\r\n\x1a\n"), 'ICC fixture must be PNG');
    $profile = null;
    for ($offset = 8; $offset + 12 <= strlen($iccBytes);) {
        $length = unpack('Nlength', substr($iccBytes, $offset, 4))['length'];
        profileNeed($length <= strlen($iccBytes) - $offset - 12, 'ICC PNG chunk bounds');
        $chunk = substr($iccBytes, $offset + 4, $length + 4);
        profileNeed(hash('crc32b', $chunk, true) === substr($iccBytes, $offset + 8 + $length, 4), 'ICC PNG CRC mismatch');
        if (substr($chunk, 0, 4) === 'iCCP') {
            profileNeed($profile === null, 'duplicate iCCP fixture');
            $data = substr($chunk, 4);
            $separator = strpos($data, "\0");
            profileNeed(is_int($separator) && $separator > 0 && $separator <= 79 && ($data[$separator + 1] ?? '') === "\0", 'ICC compression framing');
            $profile = gzuncompress(substr($data, $separator + 2), 1048576);
            profileNeed(is_string($profile) && strlen($profile) >= 128 && substr($profile, 36, 4) === 'acsp', 'real ICC profile required');
        }
        $offset += 12 + $length;
    }
    profileNeed(is_string($profile), 'fixture has no iCCP profile');
    $report['icc_fixture'] = profileDescriptor(realpath($argv[5]), $iccBytes, 'image/png');
    $report['icc_profile_bytes'] = strlen($profile);
    $scene = CanonicalJson::decodeFrame($frozen['scene.json'], 'profile scene');
    $oldAddress = null;
    foreach ($scene['pages'] as $page) {
        foreach ($page['operations'] as $operation) {
            if (($operation['type'] ?? null) === 'image') {
                $oldAddress = $operation['resource'];
                break 2;
            }
        }
    }
    profileNeed(is_string($oldAddress), 'source must contain an image');
    $mutant = profileRebind($frozen, $oldAddress, $iccBytes);
    profileNeed($mutant['document.pdf'] === $frozen['document.pdf'], 'ICC control changed PDF');
    profileClone($root.'/icc', $mutant);
    $iccResult = profileResult($root.'/icc', $mutant, $engine);
    $iccPreview = (new PreviewEngine([$native], $root.'/previews', 30))->preview($iccResult);
    $reviewed = $iccPreview->approve();
    profileNeed($reviewed->result() === $iccResult, 'ICC review changed selected result');
    $pdfStream = $reviewed->result()->verifiedPdfStream();
    try {
        $pdfHash = hash_init('sha256');
        $pdfLength = hash_update_stream($pdfHash, $pdfStream);
        profileNeed($pdfLength === strlen($frozen['document.pdf']) && hash_final($pdfHash) === hash('sha256', $frozen['document.pdf']), 'ICC review changed frozen PDF stream');
    } finally {
        fclose($pdfStream);
    }
    Api2InputJob::createPrivateRuntimeRoot($root.'/icc-pages');
    $served = [];
    foreach ($iccPreview->receipt['pages'] as $index => $page) {
        $bytes = $iccPreview->pageBytes($index + 1);
        $path = $root.'/icc-pages/page-'.sprintf('%04d', $index + 1).'.png';
        profileWrite($path, $bytes);
        $served[] = profileDescriptor($path, $bytes, 'image/png');
    }
    $report['checks']['icc-positive-sdk'] = ['passed' => true, 'preview_job' => $iccPreview->jobPath,
        'receipt' => $iccPreview->receipt, 'served_pages' => $served, 'scene_path' => $root.'/icc/scene.json',
        'scene_sha256' => 'sha256:'.hash('sha256', $mutant['scene.json']),
        'icc_resource' => 'sha256:'.hash('sha256', $iccBytes), 'original_pdf_retained' => true,
        'verified_pdf_stream_matches_original' => true,
        'expected_transform_policy' => 'bounded RGB/RGBA8 ICC to sRGB, RelativeColorimetric',
        'independent_pixel_check' => 'pending-authored-LCMS-reference',
        'note' => 'Actual native raster bytes, not pixel-replicated fixtures. Original PDF is not an export of this imported rebound scene.'];
    $invalidBytes = profileInvalidICC($iccBytes);
    $invalid = profileRebind($frozen, $oldAddress, $invalidBytes);
    profileNeed($invalid['document.pdf'] === $frozen['document.pdf'], 'invalid-profile control changed PDF');
    profileClone($root.'/invalid-icc', $invalid);
    $negative = profileResult($root.'/invalid-icc', $invalid, $engine);
    PreviewEngine::assertSource($negative);
    $before = glob($root.'/previews/*', GLOB_ONLYDIR);
    $error = null;
    try {
        (new PreviewEngine([$native], $root.'/previews', 30))->preview($negative);
    } catch (RuntimeException $caught) {
        $error = $caught;
    }
    $created = array_values(array_diff(glob($root.'/previews/*', GLOB_ONLYDIR), $before));
    $report['checks']['invalid-icc-self-consistent-sdk'] = ['rejected' => $error !== null, 'message' => $error?->getMessage(), 'created_preview_jobs' => $created,
        'original_pdf_retained' => true, 'note' => 'Negative scene mutation, not a new PDF generation.'];
    profileNeed($error !== null && $error->getMessage() === 'native preview failed', 'invalid ICC control was accepted or failed outside native replay');
    profileNeed(count($created) === 1 && ! file_exists($created[0].'/output') && ! file_exists($created[0].'/preview.json'), 'ICC rejection published preview output');
    profileNeed(file_get_contents($created[0].'/input/bundle.json') === $invalid['bundle.json'], 'invalid ICC SDK staging changed closure');
    foreach ($frozen as $relative => $bytes) {
        profileNeed(file_get_contents($source.'/'.$relative) === $bytes, 'original source changed');
    }
    profileNeed('sha256:'.hash_file('sha256', $native) === $report['native_sha256'], 'native executable changed');
    $report['original_source_unchanged'] = true;
    $report['native_render_calls'] = 0;
    $report['status'] = 'passed-sdk-native-icc-functional-pixels-pending';
} catch (Throwable $error) {
    $report['status'] = 'failed';
    $report['failure'] = ['type' => $error::class, 'message' => $error->getMessage()];
    fwrite(STDERR, $error->getMessage()."\n");
}
if (isset($frozen)) {
    $report['original_source_unchanged'] = true;
    foreach ($frozen as $relative => $bytes) {
        if (file_get_contents($source.'/'.$relative) !== $bytes) {
            $report['original_source_unchanged'] = false;
            $report['status'] = 'failed';
        }
    }
}
$report['native_unchanged'] = 'sha256:'.hash_file('sha256', $native) === $report['native_sha256'];
$report['native_render_calls'] = 0;
profileWrite($root.'/profile.json', json_encode($report, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n");
echo $report['status']."\n";
exit($report['status'] === 'passed-sdk-native-icc-functional-pixels-pending' ? 0 : 1);
