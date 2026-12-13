<?php

declare(strict_types=1);

use Pliego\Php\Internal\PreviewRetentionLock;
use Pliego\Php\PreviewEngine;
use Pliego\Php\PreviewResult;
use Pliego\Php\PreviewRetention;
use Pliego\Php\PreviewViewer;
use Pliego\Php\RenderResult;

spl_autoload_register(static function (string $class): void {
    if (str_starts_with($class, 'Pliego\\Php\\')) {
        require dirname(__DIR__).'/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
    }
});

function check(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function waitFor(string $path): void
{
    $deadline = hrtime(true) + 10_000_000_000;
    do {
        clearstatcache(true, $path);
        if (is_file($path)) {
            return;
        }
        usleep(10_000);
    } while (hrtime(true) < $deadline);
    throw new RuntimeException('timed out waiting for test handshake '.$path);
}

if (($argv[1] ?? '') === '--hold-reader') {
    PreviewRetentionLock::read($argv[2], static function () use ($argv): void {
        file_put_contents($argv[3].'.ready', "ready\n");
        waitFor($argv[3].'.release');
    });
    exit;
}

// Pause an actual PreviewEngine transport within its generation lease. Its
// payload remains the existing protocol fixture, not a native renderer.
if (($argv[1] ?? '') === '--paused-fixture') {
    if (end($argv) === 'preview-api2') {
        file_put_contents($argv[2].'.ready', (string) getcwd());
        waitFor($argv[2].'.release');
    }
    require __DIR__.'/fake_preview.php';
    exit;
}

if (($argv[1] ?? '') === '--abandoned-stage-fixture') {
    if (end($argv) === 'preview-api2') {
        $stage = dirname((string) getcwd()).'/.pliego-preview-stage-'.str_repeat('b', 32);
        mkdir($stage, 0700);
        mkdir($stage.'/output', 0700);
        file_put_contents($stage.'/output/page-0001.png', base64_decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jT9kAAAAASUVORK5CYII='));
        exit(9); // Native-protocol failure fixture, leaving its owned stage.
    }
    require __DIR__.'/fake_preview.php';
    exit;
}

function document(string $root): RenderResult
{
    if (! is_dir($root)) {
        mkdir($root, 0700);
    }
    $descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
    $pdf = '%PDF-test frozen retained generation';
    $scene = '{"schema":"pliego.document-scene","version":2,"pages":[{"size_app_units":{"width":60,"height":60}}]}'."\n";
    $pdfD = $descriptor('document.pdf', $pdf, 'application/pdf');
    $sceneD = $descriptor('scene.json', $scene, 'application/vnd.pliego.document-scene+json');
    $bundle = json_encode(['schema' => 'pliego.bundle-manifest', 'version' => 1, 'entries' => [$pdfD, $sceneD]], JSON_UNESCAPED_SLASHES)."\n";
    $bundleD = $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json');
    foreach (['document.pdf' => $pdf, 'scene.json' => $scene, 'bundle.json' => $bundle] as $name => $bytes) {
        if (! is_file($root.'/'.$name)) {
            file_put_contents($root.'/'.$name, $bytes);
        }
    }
    $engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];

    return new RenderResult($root.'/document.pdf', $root, $root, ['engine' => $engine, 'delivery' => ['pdf' => $pdfD, 'scene' => $sceneD, 'bundle' => $bundleD]]);
}

if (($argv[1] ?? '') === '--generate') {
    $result = (new PreviewEngine([PHP_BINARY, __FILE__, '--paused-fixture', $argv[4]], $argv[3], 15))->preview(document($argv[2]));
    $result->assertCurrent();
    file_put_contents($argv[4].'.completed', $result->jobPath);
    exit;
}

/** @return array{resource,string,string} */
function child(array $arguments, string $scope): array
{
    $pipes = [];
    $process = proc_open([PHP_BINARY, __FILE__, ...$arguments], [0 => ['pipe', 'r'], 1 => ['file', $scope.'.stdout', 'xb'], 2 => ['file', $scope.'.stderr', 'xb']], $pipes, null, null, ['bypass_shell' => true]);
    check(is_resource($process), 'cannot start retention test child');
    fclose($pipes[0]);

    return [$process, $scope.'.stdout', $scope.'.stderr'];
}

function closeChild(array &$child): void
{
    [$process, $stdout, $stderr] = $child;
    $deadline = hrtime(true) + 15_000_000_000;
    do {
        $status = proc_get_status($process);
        if (! $status['running']) {
            $closed = proc_close($process);
            $child = [];
            check(($status['exitcode'] >= 0 ? $status['exitcode'] : $closed) === 0, 'retention child failed: '.file_get_contents($stderr));
            check(file_get_contents($stderr) === '', 'retention child wrote stderr');

            return;
        }
        usleep(10_000);
    } while (hrtime(true) < $deadline);
    proc_terminate($process, 9);
    proc_close($process);
    $child = [];
    throw new RuntimeException('retention child exceeded deadline');
}

function record(string $job): string
{
    return dirname($job).'/'.PreviewRetentionLock::RECORD_PREFIX.substr(basename($job), 8);
}

function generationRecord(string $runtime): string
{
    $envelope = dirname($runtime);
    $id = substr(basename($envelope), strlen(PreviewRetentionLock::GENERATION_PREFIX));

    return dirname($envelope).'/'.PreviewRetentionLock::RECORD_PREFIX.$id;
}

function ageTree(string $path, int $time): void
{
    $iterator = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($path, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
    foreach ($iterator as $entry) {
        check(touch($entry->getPathname(), $time), 'cannot age test file');
    }
    check(touch($path, $time), 'cannot age test directory');
}

function seed(string $root, string $id, string $status, int $time): string
{
    $job = $root.'/preview-'.$id;
    mkdir($job, 0700);
    mkdir($job.'/input', 0700);
    file_put_contents($job.'/input/document.pdf', 'private copied input');
    file_put_contents(record($job), $status."\n");
    touch(record($job), $time);
    ageTree($job, $time);

    return $job;
}

$root = sys_get_temp_dir().'/pliego-preview-retention-'.bin2hex(random_bytes(8));
mkdir($root, 0700);
mkdir($root.'/previews', 0700);
mkdir($root.'/events', 0700);
$previewRoot = $root.'/previews';
$retention = new PreviewRetention;
$document = document($root.'/source');
$sourceBefore = PreviewEngine::assertSource($document);
$sourcePdfHash = hash_file('sha256', $document->pdfPath);
$zero = ['jobs' => 0, 'success_jobs' => 0, 'failure_jobs' => 0, 'bytes' => 0, 'busy' => false];
check($retention->prune($previewRoot, 0, 0, true) === $zero, 'empty legacy root dry run');
check(scandir($previewRoot) === ['.', '..'], 'dry run created no lock or enrollment');

$preview = (new PreviewEngine([PHP_BINARY, __DIR__.'/fake_preview.php'], $previewRoot))->preview($document);
$preview->assertCurrent();
check(realpath(dirname($preview->jobPath)) === realpath($previewRoot) && preg_match('/^preview-[0-9a-f]{32}$/D', basename($preview->jobPath)) === 1, 'public preview path remains compatible');
check(glob($previewRoot.'/'.PreviewRetentionLock::GENERATION_PREFIX.'*') === [], 'completed private generation envelope removed');
check(PreviewRetentionLock::status(record($preview->jobPath)) === 'success', 'completed preview enrolled outside native tree');
check(! file_exists($preview->jobPath.'/'.PreviewRetentionLock::LOCK), 'native closure has no lock');
check($retention->prune($previewRoot, 3600, 3600) === $zero, 'recent completion retained');

// Read-only consumers neither create nor update retention metadata.
$lockPath = $previewRoot.'/'.PreviewRetentionLock::LOCK;
$recordPath = record($preview->jobPath);
$before = [hash_file('sha256', $lockPath), filemtime($lockPath), hash_file('sha256', $recordPath), filemtime($recordPath)];
$unix = PHP_OS_FAMILY !== 'Windows';
if ($unix) {
    chmod($lockPath, 0400);
    chmod($recordPath, 0400);
    chmod($previewRoot, 0500);
}
try {
    $preview->assertCurrent();
    check(str_starts_with($preview->pageBytes(1), "\x89PNG"), 'read-only page consumer');
    check(str_contains(PreviewViewer::html($preview), 'data:image/png;base64,'), 'read-only viewer consumer');
} finally {
    if ($unix) {
        chmod($previewRoot, 0700);
        chmod($recordPath, 0600);
        chmod($lockPath, 0600);
    }
}
check($before === [hash_file('sha256', $lockPath), filemtime($lockPath), hash_file('sha256', $recordPath), filemtime($recordPath)], 'reads changed no retention metadata');
$exclusive = PreviewRetentionLock::acquire($previewRoot, true);
check(is_resource($exclusive), 'exclusive prune lease acquired');
try {
    check($retention->prune($previewRoot, 0, 0) === [...$zero, 'busy' => true], 'concurrent prune skipped');
    try {
        $preview->pageBytes(1);
        throw new LogicException('reader entered an exclusive prune');
    } catch (RuntimeException $error) {
        check(str_contains($error->getMessage(), 'busy'), 'reader rejects active prune explicitly');
    }
} finally {
    PreviewRetentionLock::release($exclusive);
}

$legacyRoot = $root.'/legacy-readonly';
mkdir($legacyRoot, 0700);
$legacyJob = $legacyRoot.'/preview-'.str_repeat('f', 32);
mkdir($legacyJob, 0700);
mkdir($legacyJob.'/output', 0700);
copy($preview->jobPath.'/preview.json', $legacyJob.'/preview.json');
copy($preview->jobPath.'/output/page-0001.png', $legacyJob.'/output/page-0001.png');
$legacy = new PreviewResult($document, $legacyJob, $preview->receipt, $preview->receiptIdentity);
if ($unix) {
    chmod($legacyRoot, 0500);
}
try {
    $legacy->assertCurrent();
    check($legacy->pageBytes(1) === $preview->pageBytes(1), 'legacy no-lock readonly consumer');
    check($retention->prune($legacyRoot, 0, 0) === $zero, 'legacy unenrolled preview not pruned');
    check(! file_exists($legacyRoot.'/'.PreviewRetentionLock::LOCK), 'legacy reads/prune created no lock');
} finally {
    if ($unix) {
        chmod($legacyRoot, 0700);
    }
}

$children = [];
try {
    foreach ([1, 2] as $number) {
        $signal = $root.'/events/reader-'.$number;
        $children[] = child(['--hold-reader', $preview->jobPath, $signal], $signal);
        waitFor($signal.'.ready');
    }
    $busy = $retention->prune($previewRoot, 0, 0);
    check($busy === [...$zero, 'busy' => true], 'two real readers exclude pruning');
    $preview->assertCurrent();
    check($preview->pageBytes(1) !== '', 'parallel reader remains admitted');
    foreach ([1, 2] as $number) {
        file_put_contents($root.'/events/reader-'.$number.'.release', "release\n");
    }
    foreach ($children as &$reader) {
        closeChild($reader);
    }
    unset($reader);
} finally {
    foreach ($children as $reader) {
        if ($reader !== [] && is_resource($reader[0])) {
            proc_terminate($reader[0], 9);
            proc_close($reader[0]);
        }
    }
}

$writerSignal = $root.'/events/writer';
$writer = child(['--generate', $root.'/source', $previewRoot, $writerSignal], $writerSignal);
try {
    waitFor($writerSignal.'.ready');
    $activeJob = file_get_contents($writerSignal.'.ready');
    check(is_string($activeJob) && is_dir($activeJob), 'actual PreviewEngine reached paused transport');
    $activeRecord = generationRecord($activeJob);
    check(basename($activeJob) === 'runtime' && str_starts_with(basename(dirname($activeJob)), PreviewRetentionLock::GENERATION_PREFIX), 'native transport is isolated inside its enrolled envelope');
    check(PreviewRetentionLock::status($activeRecord) === 'running', 'generation enrolled before transport');
    check($retention->prune($previewRoot, 0, 0) === [...$zero, 'busy' => true], 'active generation excludes pruning');
    check(is_dir($activeJob), 'active generation preserved');
    file_put_contents($writerSignal.'.release', "release\n");
    closeChild($writer);
    $completedJob = file_get_contents($writerSignal.'.completed');
    check(is_string($completedJob) && realpath(dirname($completedJob)) === realpath($previewRoot) && preg_match('/^preview-[0-9a-f]{32}$/D', basename($completedJob)) === 1, 'writer publishes the compatible public path');
    check(! is_dir(dirname($activeJob)) && is_dir($completedJob), 'native runtime moved atomically out of the removed envelope');
    check(PreviewRetentionLock::status(record($completedJob)) === 'success', 'writer completes after blocked prune');
} finally {
    if ($writer !== [] && is_resource($writer[0])) {
        file_put_contents($writerSignal.'.release', "release\n");
        proc_terminate($writer[0], 9);
        proc_close($writer[0]);
    }
}

$old = time() - 1000;
$envelopesBefore = glob($previewRoot.'/'.PreviewRetentionLock::GENERATION_PREFIX.'*');
try {
    (new PreviewEngine([PHP_BINARY, __FILE__, '--abandoned-stage-fixture'], $previewRoot))->preview($document);
    throw new LogicException('native failure fixture returned preview');
} catch (RuntimeException $error) {
    check(str_contains($error->getMessage(), 'native preview failed'), 'failed-stage fixture rejected by transport');
}
$failedEnvelopes = array_values(array_diff(glob($previewRoot.'/'.PreviewRetentionLock::GENERATION_PREFIX.'*'), $envelopesBefore));
check(count($failedEnvelopes) === 1, 'failed native publication retained one enrolled private envelope');
$ownedEnvelope = $failedEnvelopes[0];
$ownedRecord = generationRecord($ownedEnvelope.'/runtime');
check(PreviewRetentionLock::status($ownedRecord) === 'failure', 'failed generation classified for failure TTL');
check(is_file($ownedEnvelope.'/.pliego-preview-stage-'.str_repeat('b', 32).'/output/page-0001.png'), 'native-protocol fixture left its stage inside the owned envelope');
ageTree($ownedEnvelope, $old);
touch($ownedRecord, $old);
// A running marker plus released lease models an interrupted generation. Its
// retained shape is data; the native-failure fixture above exercised actual flow.
$abandonedEnvelope = $previewRoot.'/'.PreviewRetentionLock::GENERATION_PREFIX.str_repeat('c', 32);
mkdir($abandonedEnvelope, 0700);
mkdir($abandonedEnvelope.'/.pliego-preview-stage-'.str_repeat('d', 32), 0700);
mkdir($abandonedEnvelope.'/.pliego-preview-stage-'.str_repeat('d', 32).'/output', 0700);
file_put_contents($abandonedEnvelope.'/.pliego-preview-stage-'.str_repeat('d', 32).'/output/page-0001.png', 'abandoned partial PNG');
$abandonedRecord = generationRecord($abandonedEnvelope.'/runtime');
file_put_contents($abandonedRecord, "running\n");
ageTree($abandonedEnvelope, $old);
touch($abandonedRecord, $old);
$failed = seed($previewRoot, str_repeat('1', 32), 'failure', $old);
$abandoned = seed($previewRoot, str_repeat('2', 32), 'running', $old);
$freshPartial = seed($previewRoot, str_repeat('3', 32), 'running', $old);
touch($freshPartial.'/input/document.pdf');
$future = seed($previewRoot, str_repeat('4', 32), 'success', time() + 1000);
$boundary = seed($previewRoot, str_repeat('a', 32), 'success', time() - 100);
$unexpected = seed($previewRoot, str_repeat('5', 32), 'failure', $old);
file_put_contents($unexpected.'/unowned.txt', 'must preserve');
ageTree($unexpected, $old);
$hardlink = seed($previewRoot, str_repeat('6', 32), 'failure', $old);
unlink($hardlink.'/input/document.pdf');
$hardlinkCreated = @link($document->pdfPath, $hardlink.'/input/document.pdf');
if (! $hardlinkCreated) {
    file_put_contents($hardlink.'/unowned.txt', 'hardlink unavailable; preserve unsafe test tree');
}
$symlink = seed($previewRoot, str_repeat('7', 32), 'failure', $old);
$symlinkCreated = @symlink($document->deliveryPath, $symlink.'/input/resources');
if (! $symlinkCreated) {
    file_put_contents($symlink.'/unowned.txt', 'symlink unavailable; preserve unsafe test tree');
}
$unboundStage = $previewRoot.'/.pliego-preview-stage-'.str_repeat('8', 32);
mkdir($unboundStage, 0700);
file_put_contents($unboundStage.'/unbound.txt', 'cannot attribute stage to an enrolled preview');
ageTree($unboundStage, $old);
$malformed = seed($previewRoot, str_repeat('9', 32), 'failure', $old);
file_put_contents(record($malformed), 'unrecognized');
touch(record($malformed), $old);
$unsafeEnvelopeJob = seed($previewRoot, str_repeat('e', 32), 'failure', $old);
$unsafeEnvelope = $previewRoot.'/'.PreviewRetentionLock::GENERATION_PREFIX.str_repeat('e', 32);
mkdir($unsafeEnvelope, 0700);
mkdir($unsafeEnvelope.'/.pliego-preview-stage-'.str_repeat('f', 32), 0700);
mkdir($unsafeEnvelope.'/.pliego-preview-stage-'.str_repeat('f', 32).'/output', 0700);
file_put_contents($unsafeEnvelope.'/.pliego-preview-stage-'.str_repeat('f', 32).'/output/unowned.txt', 'must preserve both trees before deleting either');
ageTree($unsafeEnvelope, $old);
touch($recordPath, $old);
$dry = $retention->prune($previewRoot, 100, 100, true);
check($dry['jobs'] === 6 && $dry['success_jobs'] === 2 && $dry['failure_jobs'] === 4 && $dry['bytes'] > 0 && ! $dry['busy'], 'strict expiry near boundary and last-write age');
check(is_dir($preview->jobPath) && is_dir($failed) && is_dir($abandoned), 'dry run preserves eligible trees');
$pruned = $retention->prune($previewRoot, 100, 100);
check($pruned === $dry, 'dry run and deletion counts agree');
foreach ([$preview->jobPath, $failed, $abandoned, $boundary] as $expired) {
    check(! file_exists($expired) && ! file_exists(record($expired)), 'expired owned job and enrollment deleted');
}
check(! is_dir($ownedEnvelope) && ! is_file($ownedRecord), 'failed native stage and enclosing runtime expired together');
check(! is_dir($abandonedEnvelope) && ! is_file($abandonedRecord), 'abandoned enrolled stage expired after its lease was released');
foreach ([$completedJob, $freshPartial, $future, $unexpected, $hardlink, $symlink, $unboundStage, $malformed, $unsafeEnvelopeJob, $unsafeEnvelope] as $preserved) {
    check(is_dir($preserved), 'recent, future or unsafe/unbound tree preserved');
}
if ($hardlinkCreated) {
    // Remove only the test-created extra link before normal source verification.
    unlink($hardlink.'/input/document.pdf');
}
check(hash_file('sha256', $document->pdfPath) === $sourcePdfHash, 'original retained PDF unchanged after preview expiry');
check(PreviewEngine::assertSource($document) === $sourceBefore, 'entire retained source closure unchanged');
check($document->bytes() === $sourceBefore['document.pdf'], 'retained PDF still independently downloadable');
try {
    $preview->pageBytes(1);
    throw new LogicException('expired preview remained readable');
} catch (RuntimeException) {
    // Missing evidence rejects; it never replays or rerenders.
}
foreach ([-1, -PHP_INT_MAX] as $ttl) {
    try {
        $retention->prune($previewRoot, $ttl, 0);
        throw new LogicException('negative retention accepted');
    } catch (InvalidArgumentException) {
    }
}
check($retention->prune($previewRoot, PHP_INT_MAX, PHP_INT_MAX)['jobs'] === 0, 'large retention does not overflow expiry');

echo json_encode([
    'schema' => 'pliego.preview-retention-test', 'version' => 2, 'passed' => true,
    'scope' => 'real filesystem and PHP child locks; existing fake preview protocol, not native rendering',
    'expiry_jobs' => $pruned['jobs'], 'concurrent_readers' => 2,
    'active_generation_preserved' => true, 'readonly_consumers' => true,
    'retained_pdf_sha256' => $sourcePdfHash,
    'symlink_escape_tested' => $symlinkCreated, 'hardlink_tested' => $hardlinkCreated,
    'unbound_native_stages_preserved' => true, 'evidence_root' => $root,
    'owned_failed_stage_expired' => true, 'synthetic_abandoned_stage_expired' => true,
    'published_preview_path_compatible' => true,
], JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
