<?php

declare(strict_types=1);

// Direct value-object contract only: no Composer, native process or renderer.
require dirname(__DIR__).'/src/RenderResult.php';

use Pliego\Php\RenderResult;

function frozenBytesExpect(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function frozenBytesReject(callable $operation, string $message): void
{
    try {
        $operation();
    } catch (RuntimeException $error) {
        frozenBytesExpect($error->getMessage() === $message, 'unexpected PDF rejection: '.$error->getMessage());

        return;
    }

    throw new RuntimeException('changed or undescribed API 2 PDF was accepted');
}

$root = sys_get_temp_dir().DIRECTORY_SEPARATOR.'pliego-frozen-result-bytes-'.bin2hex(random_bytes(8));
if (! mkdir($root, 0700)) {
    throw new RuntimeException('cannot create private result fixture');
}
$path = $root.DIRECTORY_SEPARATOR.'document.pdf';
$original = "%PDF-1.7\nfrozen retained document\n%%EOF\n";
$pdf = ['path' => 'document.pdf', 'media_type' => 'application/pdf',
    'bytes' => strlen($original), 'sha256' => 'sha256:'.hash('sha256', $original)];
$metadata = ['engine' => ['api' => 2], 'delivery' => ['pdf' => $pdf]];

try {
    $classSource = (new ReflectionClass(RenderResult::class))->getFileName();
    frozenBytesExpect(is_string($classSource) && realpath($classSource) === realpath(dirname(__DIR__).'/src/RenderResult.php'),
        'regression did not load the isolated RenderResult source');
    file_put_contents($path, $original);
    $result = new RenderResult($path, $root, $root, $metadata);
    frozenBytesExpect($result->bytes() === $original, 'API 2 changed original PDF bytes');

    // A same-length replacement distinguishes hash verification from a size check.
    foreach ([str_replace('frozen', 'broken', $original), substr($original, 0, -1), $original.'x'] as $changed) {
        file_put_contents($path, $changed);
        frozenBytesReject(fn () => $result->bytes(), 'rendered PDF does not match its delivery descriptor');
    }
    file_put_contents($path, $original);
    frozenBytesExpect($result->bytes() === $original, 'restored frozen bytes cannot be read');

    // Declaring API 2 must not silently fall back to an unverified path read.
    foreach ([['engine' => ['api' => 2]],
              ['engine' => ['api' => 2], 'delivery' => null],
              ['delivery' => ['pdf' => ['bytes' => strlen($original), 'sha256' => 'invalid']]],
              ['engine' => ['api' => 2], 'delivery' => ['pdf' => ['bytes' => (string) strlen($original), 'sha256' => $pdf['sha256']]]]] as $invalid) {
        $undescribed = new RenderResult($path, $root, $root, $invalid);
        frozenBytesReject(fn () => $undescribed->bytes(), 'verified PDF delivery requires an API 2 PDF descriptor');
    }
    $descriptorOnly = new RenderResult($path, $root, $root, ['delivery' => ['pdf' => $pdf]]);
    frozenBytesExpect($descriptorOnly->bytes() === $original, 'delivery descriptor read was not supported');

    // Preserve the existing API 1/no-descriptor compatibility contract.
    foreach ([['engine' => ['api' => 1]], []] as $legacyMetadata) {
        $legacy = new RenderResult($path, $root, $root, $legacyMetadata);
        frozenBytesExpect($legacy->bytes() === $original, 'legacy PDF read changed');
        file_put_contents($path, 'legacy replacement');
        frozenBytesExpect($legacy->bytes() === 'legacy replacement', 'legacy read unexpectedly requires API 2 metadata');
        file_put_contents($path, $original);
    }

    echo "RenderResult bytes: frozen API 2 descriptor/tamper checks and API 1 compatibility passed; zero renders or child processes.\n";
    echo json_encode(['schema' => 'pliego.parallel-sdk.frozen-bytes-regression.v1', 'status' => 'passed',
        'php_binary' => PHP_BINARY, 'class_source' => $classSource,
        'class_source_sha256' => hash_file('sha256', $classSource),
        'api2_tamper_variants' => 3, 'api2_invalid_descriptor_variants' => 4,
        'legacy_compatibility_variants' => 2, 'native_processes' => 0, 'renders' => 0],
        JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
} finally {
    if (is_file($path)) {
        unlink($path);
    }
    rmdir($root);
}
