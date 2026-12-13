<?php

declare(strict_types=1);

/**
 * Actual Illuminate console command with synthetic retained filesystem fixtures.
 * Usage: PLIEGO_TEST_AUTOLOAD=<existing full Laravel vendor/autoload.php>
 *        php preview_retention_command_test.php <fresh-evidence-dir>
 * Optional PLIEGO_TEST_SOURCE_ROOT explicitly maps this checkout for development.
 * No native renderer, application boot, database, installs or network.
 */

use Illuminate\Config\Repository;
use Illuminate\Foundation\Application;
use Pliego\Laravel\Console\PruneCommand;
use Pliego\Php\Internal\PreviewRetentionLock;
use Pliego\Php\JobRetention;
use Symfony\Component\Console\Input\ArrayInput;
use Symfony\Component\Console\Output\BufferedOutput;

function retentionCommandCheck(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

if ($argc !== 2) {
    fwrite(STDERR, "Usage: php preview_retention_command_test.php <fresh-evidence-dir>\n");
    exit(2);
}
$parent = realpath(dirname($argv[1]));
retentionCommandCheck(is_string($parent) && is_dir($parent), 'existing evidence parent required');
$name = basename($argv[1]);
retentionCommandCheck($name !== '' && $name !== '.' && $name !== '..', 'invalid evidence name');
$root = $parent.DIRECTORY_SEPARATOR.$name;
retentionCommandCheck(! file_exists($root) && ! is_link($root), 'fresh evidence root required');
retentionCommandCheck(mkdir($root, 0700), 'cannot create evidence root');
$report = ['schema' => 'pliego.preview-retention-command-test', 'version' => 1, 'status' => 'running',
    'scope' => 'Actual Illuminate console command; synthetic filesystem jobs, no native rendering or application boot.'];
try {
    $autoload = getenv('PLIEGO_TEST_AUTOLOAD');
    retentionCommandCheck(is_string($autoload) && is_file($autoload), 'existing full Laravel autoload required');
    require $autoload;
    $source = getenv('PLIEGO_TEST_SOURCE_ROOT');
    if (is_string($source) && $source !== '') {
        $source = realpath($source);
        retentionCommandCheck(is_string($source) && is_dir($source.'/sdk/php/src') && is_dir($source.'/sdk/laravel/src'), 'invalid explicit source root');
        spl_autoload_register(static function (string $class) use ($source): void {
            foreach (['Pliego\\Php\\' => '/sdk/php/src/', 'Pliego\\Laravel\\' => '/sdk/laravel/src/'] as $prefix => $directory) {
                if (str_starts_with($class, $prefix)) {
                    require $source.$directory.str_replace('\\', '/', substr($class, strlen($prefix))).'.php';

                    return;
                }
            }
        }, true, true);
    }
    $report['mode'] = is_string($source) && $source !== '' ? 'explicit-source-mapping-development' : 'installed-consumer';
    $report['laravel_version'] = Application::VERSION;
    foreach ([PruneCommand::class, JobRetention::class, PreviewRetentionLock::class, \Pliego\Php\PreviewRetention::class] as $class) {
        $file = (new ReflectionClass($class))->getFileName();
        retentionCommandCheck(is_string($file), 'cannot locate tested class');
        if (is_string($source) && $source !== '') {
            $expected = str_starts_with($class, 'Pliego\\Laravel\\')
                ? $source.'/sdk/laravel/src/'.str_replace('\\', '/', substr($class, 15)).'.php'
                : $source.'/sdk/php/src/'.str_replace('\\', '/', substr($class, 11)).'.php';
            $normalize = static fn (string $path): string => PHP_OS_FAMILY === 'Windows' ? strtolower(str_replace('\\', '/', $path)) : $path;
            $expected = realpath($expected);
            retentionCommandCheck(is_string($expected) && $normalize($file) === $normalize($expected), 'tested class differs from explicit checkout source');
        }
        $report['sources'][$class] = ['path' => $file, 'bytes' => filesize($file), 'sha256' => 'sha256:'.hash_file('sha256', $file)];
    }
    mkdir($root.'/jobs', 0700);
    mkdir($root.'/previews', 0700);
    $job = $root.'/jobs/'.str_repeat('1', 32);
    mkdir($job, 0700);
    file_put_contents($job.'/document.pdf', '%PDF-synthetic-retained-original');
    JobRetention::mark($job, 'success');
    touch($job.'/'.JobRetention::STATUS_FILE, time() - 1000);
    $pdfHash = hash_file('sha256', $job.'/document.pdf');
    $preview = $root.'/previews/preview-'.str_repeat('2', 32);
    mkdir($preview, 0700);
    mkdir($preview.'/input', 0700);
    file_put_contents($preview.'/input/document.pdf', '%PDF-disposable-preview-copy');
    $record = $root.'/previews/'.PreviewRetentionLock::RECORD_PREFIX.str_repeat('2', 32);
    $lock = PreviewRetentionLock::acquire($root.'/previews', false, true);
    file_put_contents($record, "success\n");
    touch($record, time() - 1000);
    PreviewRetentionLock::release($lock);
    mkdir($root.'/storage', 0700);
    mkdir($root.'/cache', 0700);
    mkdir($root.'/bootstrap', 0700);
    mkdir($root.'/bootstrap/cache', 0700);
    $app = new Application($root);
    $app->useStoragePath($root.'/storage');
    $app->instance('config', new Repository(['app' => ['env' => 'testing'], 'pliego' => [
        'work_dir' => $root.'/jobs', 'preview_work_dir' => $root.'/previews',
        'success_retention_seconds' => 100, 'failure_retention_seconds' => 100,
        'preview_success_retention_seconds' => 100, 'preview_failure_retention_seconds' => 100,
    ]]));
    $run = static function (array $options) use ($app): array {
        $command = new PruneCommand;
        $command->setLaravel($app);
        $output = new BufferedOutput;
        $exit = $command->run(new ArrayInput($options), $output);

        return ['exit' => $exit, 'output' => $output->fetch()];
    };
    $dry = $run(['--previews-only' => true, '--dry-run' => true]);
    retentionCommandCheck($dry['exit'] === 0 && str_contains($dry['output'], 'Would prune 1 previews'), 'actual preview-only dry run failed');
    retentionCommandCheck(is_dir($preview) && is_file($job.'/document.pdf'), 'dry run deleted evidence');
    $busyLease = PreviewRetentionLock::acquire($root.'/previews', false);
    try {
        $busy = $run(['--previews-only' => true]);
        retentionCommandCheck($busy['exit'] === 0 && str_contains($busy['output'], 'cleanup skipped'), 'busy CLI prune must report skipped work');
        retentionCommandCheck(is_dir($preview), 'busy CLI prune deleted preview');
    } finally {
        PreviewRetentionLock::release($busyLease);
    }
    $pruned = $run(['--previews-only' => true]);
    retentionCommandCheck($pruned['exit'] === 0 && str_contains($pruned['output'], 'Pruned 1 previews'), 'actual preview-only prune failed');
    retentionCommandCheck(! is_dir($preview) && ! is_file($record), 'CLI preview expiry did not delete enrolled job');
    retentionCommandCheck(is_file($job.'/document.pdf') && hash_file('sha256', $job.'/document.pdf') === $pdfHash, 'preview-only command deleted or changed expired original PDF');
    // Preserve existing full-command semantics: an expired original job is still
    // eligible only when the application explicitly invokes document cleanup.
    $fullDry = $run(['--dry-run' => true]);
    retentionCommandCheck($fullDry['exit'] === 0 && str_contains($fullDry['output'], 'Would prune 1 jobs') && is_dir($job), 'existing document dry-run semantics changed');
    $report['checks'] = ['preview_only_dry_run' => $dry, 'busy_preview_prune' => $busy,
        'preview_only_pruned' => $pruned, 'existing_document_dry_run' => $fullDry,
        'expired_original_pdf_preserved_sha256' => $pdfHash];
    $report['status'] = 'passed';
} catch (Throwable $error) {
    $report['status'] = 'failed';
    $report['error'] = ['type' => $error::class, 'message' => $error->getMessage()];
} finally {
    $json = json_encode($report, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
    retentionCommandCheck(file_put_contents($root.'/report.json', $json) === strlen($json), 'cannot retain command report');
}
echo json_encode(['status' => $report['status'], 'report' => $root.'/report.json'], JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
exit($report['status'] === 'passed' ? 0 : 1);
