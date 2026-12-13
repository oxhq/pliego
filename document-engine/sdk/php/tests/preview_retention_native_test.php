<?php

declare(strict_types=1);

/**
 * Actual native replay/expiry of an existing generation. No render or install.
 * Usage: php preview_retention_native_test.php <native> <fresh-evidence-dir> <canonical-result-json> <delivery-dir>
 * Its source metadata must name this exact generation engine, including binary.
 * Standalone source bootstrap; this does not prove a published/installed package.
 */

use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\Internal\PreviewRetentionLock;
use Pliego\Php\PreviewEngine;
use Pliego\Php\PreviewRetention;
use Pliego\Php\PreviewViewer;
use Pliego\Php\RenderResult;

spl_autoload_register(static function (string $class): void {
    if (str_starts_with($class, 'Pliego\\Php\\')) {
        require dirname(__DIR__).'/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
    }
});

function nativeRetentionCheck(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function nativeRetentionDescriptor(string $path): array
{
    $bytes = filesize($path);
    $hash = hash_file('sha256', $path);
    nativeRetentionCheck(is_int($bytes) && is_string($hash), 'cannot hash retained evidence');

    return ['path' => $path, 'bytes' => $bytes, 'sha256' => 'sha256:'.$hash];
}

function nativeRetentionAge(string $path, int $timestamp): void
{
    $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($path, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
    foreach ($iterator as $entry) {
        nativeRetentionCheck(touch($entry->getPathname(), $timestamp), 'cannot age owned stage fixture');
    }
    nativeRetentionCheck(touch($path, $timestamp), 'cannot age owned envelope fixture');
}

if ($argc !== 5) {
    fwrite(STDERR, "Usage: php preview_retention_native_test.php <native> <fresh-evidence-dir> <canonical-result-json> <delivery-dir>\n");
    exit(2);
}
$native = realpath($argv[1]);
nativeRetentionCheck(is_string($native) && is_file($native) && ! is_link($argv[1]) && preg_match('/\.(?:php|bat|cmd)$/i', $native) !== 1, 'actual native executable required');
$parent = realpath(dirname($argv[2]));
nativeRetentionCheck(is_string($parent) && is_dir($parent), 'existing evidence parent required');
$name = basename($argv[2]);
nativeRetentionCheck($name !== '' && $name !== '.' && $name !== '..', 'invalid evidence name');
$root = $parent.DIRECTORY_SEPARATOR.$name;
nativeRetentionCheck(! file_exists($root) && ! is_link($root), 'evidence root must be fresh');
nativeRetentionCheck(mkdir($root, 0700), 'cannot create evidence root');
$report = [
    'schema' => 'pliego.preview-retention-native-test', 'version' => 2, 'status' => 'running',
    'scope' => 'Actual native replay and preview-only expiry of one existing generation; source-mode SDK.',
    'native' => nativeRetentionDescriptor($native), 'test' => nativeRetentionDescriptor(__FILE__),
    'limits' => ['No new document rendering, visual/fidelity acceptance, package install or publication claim.'],
];
try {
    $metadataPath = realpath($argv[3]);
    $delivery = realpath($argv[4]);
    nativeRetentionCheck(is_string($metadataPath) && is_file($metadataPath) && ! is_link($argv[3]), 'existing canonical result required');
    nativeRetentionCheck(is_string($delivery) && is_dir($delivery) && ! is_link($argv[4]), 'existing source delivery required');
    $metadataBytes = file_get_contents($metadataPath);
    nativeRetentionCheck(is_string($metadataBytes) && strlen($metadataBytes) <= 1_048_576, 'source metadata exceeds bound');
    $metadata = CanonicalJson::decodeFrame($metadataBytes, 'retained native result');
    nativeRetentionCheck(is_array($metadata) && isset($metadata['engine'], $metadata['delivery']), 'source result must include engine and delivery');
    $document = new RenderResult($delivery.'/document.pdf', $delivery, $delivery, $metadata);
    $sourceBefore = PreviewEngine::assertSource($document);
    $sourceHashes = [];
    foreach ($sourceBefore as $path => $bytes) {
        $sourceHashes[$path] = ['bytes' => strlen($bytes), 'sha256' => 'sha256:'.hash('sha256', $bytes)];
    }
    $report['source_metadata'] = nativeRetentionDescriptor($metadataPath);
    $report['source_closure'] = $sourceHashes;
    Api2InputJob::createPrivateRuntimeRoot($root.'/previews');
    $preview = (new PreviewEngine([$native], $root.'/previews'))->preview($document);
    $preview->assertCurrent();
    $preview->approve()->assertCurrent($document);
    nativeRetentionCheck(dirname($preview->jobPath) === realpath($root.'/previews') && preg_match('/^preview-[0-9a-f]{32}$/D', basename($preview->jobPath)) === 1, 'public preview path changed');
    nativeRetentionCheck(glob($root.'/previews/'.PreviewRetentionLock::GENERATION_PREFIX.'*') === [], 'completed generation left its envelope');
    nativeRetentionCheck(str_contains(PreviewViewer::html($preview), 'data:image/png;base64,'), 'actual preview not readable before expiry');
    $report['preview'] = [
        'job' => $preview->jobPath, 'receipt_identity' => $preview->receiptIdentity,
        'receipt' => nativeRetentionDescriptor($preview->jobPath.'/preview.json'),
        'pages' => $preview->receipt['pages'],
    ];
    $record = $root.'/previews/'.PreviewRetentionLock::RECORD_PREFIX.substr(basename($preview->jobPath), 8);
    nativeRetentionCheck(touch($record, time() - 86401), 'cannot age only the new preview enrollment');
    // Explicit filesystem fixture, distinct from the actual successful replay:
    // an interrupted enrolled generation may leave a partial native stage.
    $id = bin2hex(random_bytes(16));
    $envelope = $root.'/previews/'.PreviewRetentionLock::GENERATION_PREFIX.$id;
    Api2InputJob::createPrivateRuntimeRoot($envelope);
    $stage = $envelope.'/.pliego-preview-stage-'.bin2hex(random_bytes(16));
    nativeRetentionCheck(mkdir($stage, 0700) && mkdir($stage.'/output', 0700), 'cannot create bounded owned stage fixture');
    $png = $preview->pageBytes(1);
    nativeRetentionCheck(file_put_contents($stage.'/output/page-0001.png', $png) === strlen($png), 'cannot retain owned stage fixture bytes');
    $abandonedRecord = $root.'/previews/'.PreviewRetentionLock::RECORD_PREFIX.$id;
    nativeRetentionCheck(file_put_contents($abandonedRecord, "running\n") === 8, 'cannot enroll abandoned stage fixture');
    nativeRetentionAge($envelope, time() - 604801);
    nativeRetentionCheck(touch($abandonedRecord, time() - 604801), 'cannot age owned stage enrollment');
    $report['synthetic_abandoned_stage'] = ['envelope' => $envelope,
        'page' => nativeRetentionDescriptor($stage.'/output/page-0001.png'),
        'scope' => 'Filesystem state fixture using actual preview PNG; not a forced native-process crash.'];
    $pruner = new PreviewRetention;
    $dry = $pruner->prune($root.'/previews', 86400, 604800, true);
    nativeRetentionCheck($dry['jobs'] === 2 && $dry['success_jobs'] === 1 && $dry['failure_jobs'] === 1 && ! $dry['busy'] && is_dir($preview->jobPath) && is_dir($envelope), 'actual preview and owned stage dry-run expiry failed');
    $pruned = $pruner->prune($root.'/previews', 86400, 604800);
    nativeRetentionCheck($pruned === $dry && ! file_exists($preview->jobPath) && ! file_exists($record), 'actual preview expiry did not match dry run');
    nativeRetentionCheck(! is_dir($envelope) && ! is_file($abandonedRecord), 'owned abandoned stage fixture did not expire');
    $missingRejected = false;
    try {
        $preview->pageBytes(1);
    } catch (RuntimeException) {
        $missingRejected = true;
    }
    nativeRetentionCheck($missingRejected, 'expired preview accepted');
    nativeRetentionCheck(PreviewEngine::assertSource($document) === $sourceBefore, 'original source closure changed');
    $pdf = $document->verifiedPdfStream();
    try {
        $hash = hash_init('sha256');
        $count = hash_update_stream($hash, $pdf);
        $sha = 'sha256:'.hash_final($hash);
        nativeRetentionCheck($count === $metadata['delivery']['pdf']['bytes'] && $sha === $metadata['delivery']['pdf']['sha256'], 'retained original PDF download changed after preview expiry');
    } finally {
        fclose($pdf);
    }
    $report['checks'] = ['dry_run' => $dry, 'pruned' => $pruned, 'expired_preview_rejected' => true,
        'public_preview_path_compatible' => true, 'owned_abandoned_stage_fixture_expired' => true,
        'retained_source_closure_unchanged' => true, 'retained_pdf_still_verified' => ['bytes' => $count, 'sha256' => $sha]];
    $report['status'] = 'passed';
} catch (Throwable $error) {
    $report['status'] = 'failed';
    $report['error'] = ['type' => $error::class, 'message' => $error->getMessage()];
} finally {
    $json = json_encode($report, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
    nativeRetentionCheck(file_put_contents($root.'/report.json', $json) === strlen($json), 'cannot retain native retention report');
}
echo json_encode(['status' => $report['status'], 'report' => $root.'/report.json'], JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
exit($report['status'] === 'passed' ? 0 : 1);
