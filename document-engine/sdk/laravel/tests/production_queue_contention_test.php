<?php

declare(strict_types=1);

use Illuminate\Bus\BusServiceProvider;
use Illuminate\Cache\CacheServiceProvider;
use Illuminate\Config\Repository;
use Illuminate\Contracts\Debug\ExceptionHandler;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\DatabaseServiceProvider;
use Illuminate\Filesystem\FilesystemServiceProvider;
use Illuminate\Foundation\Application;
use Illuminate\Foundation\Exceptions\Handler;
use Illuminate\Http\Request;
use Illuminate\Queue\Console\WorkCommand;
use Illuminate\Queue\Events\JobFailed;
use Illuminate\Queue\Events\JobProcessed;
use Illuminate\Queue\Events\JobProcessing;
use Illuminate\Queue\Events\JobAttempted;
use Illuminate\Queue\Events\JobExceptionOccurred;
use Illuminate\Queue\Events\JobReleasedAfterException;
use Illuminate\Queue\Events\JobTimedOut;
use Illuminate\Queue\Events\WorkerStarting;
use Illuminate\Queue\Events\WorkerStopping;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\QueueServiceProvider;
use Illuminate\Support\Facades\Facade;
use Illuminate\View\ViewServiceProvider;
use Pliego\Laravel\DocumentFactory;
use Pliego\Laravel\PliegoServiceProvider;
use Pliego\Php\DocumentEngine;
use Pliego\Php\Exception\RenderFailedException;
use Pliego\Php\Exception\TransportException;
use Pliego\Php\JobRetention;
use Pliego\Php\RenderOptions;
use Symfony\Component\Console\Input\ArrayInput;
use Symfony\Component\Console\Output\ConsoleOutput;
use Symfony\Component\Process\InputStream;
use Symfony\Component\Process\Process;
use Symfony\Component\Process\Exception\ProcessSignaledException;

// Usage: PLIEGO_TEST_AUTOLOAD=/consumer/vendor/autoload.php php this.php native-binary fresh-proof-directory [--phase=contention|retry|alarm|all]
// No consumer application bootstrap, .env, default database, fake native process,
// replacement queue or sleep-based completion oracle is used. Run under an outer watchdog.
// This SQLite IMMEDIATE transaction recipe requires PHP 8.4 or newer in Laravel.
// Pure observation controls stop before the consumer loader or any queue/native actor.
if (($argv[1] ?? '') === '--census-selection-controls') {
    contentionExpect(count($argv) === 2, 'pure census controls accept no runtime arguments');
    echo json_encode(contentionAlarmCensusControls(), JSON_THROW_ON_ERROR | JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES)."\n";
    exit(0);
}
if (($argv[1] ?? '') === '--pcntl-provider-controls') {
    contentionExpect(count($argv) === 2, 'pure provider controls accept no runtime arguments');
    echo json_encode(contentionPcntlProviderControls(), JSON_THROW_ON_ERROR | JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES)."\n";
    exit(0);
}

$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
require is_string($autoload) && $autoload !== '' ? $autoload : dirname(__DIR__).'/vendor/autoload.php';

function contentionExpect(bool $condition, string $message): void
{
    if (! $condition) {
        throw new RuntimeException($message);
    }
}

function contentionJson(string $path, array $data, bool $exclusive = false): void
{
    $bytes = json_encode($data, JSON_THROW_ON_ERROR | JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES)."\n";
    $stream = fopen($path, $exclusive ? 'xb' : 'wb');
    contentionExpect(is_resource($stream), 'cannot retain '.$path);
    try {
        contentionExpect(fwrite($stream, $bytes) === strlen($bytes), 'incomplete evidence write');
    } finally {
        fclose($stream);
    }
}

function contentionRead(string $path): array
{
    return json_decode((string) file_get_contents($path), true, flags: JSON_THROW_ON_ERROR);
}

function contentionApp(string $root, string $binary): Application
{
    contentionExpect(PHP_VERSION_ID >= 80400, 'SQLite IMMEDIATE queue recipe requires PHP 8.4+');
    $database = $root.'/queue.sqlite';
    contentionExpect(realpath($root) === $root && ! is_link($root), 'unsafe proof root');
    contentionExpect(is_file($database) && ! is_link($database) && realpath(dirname($database)) === $root, 'unsafe queue database');
    $app = new Application($root);
    $app->instance('env', 'testing');
    $app->instance('request', Request::create('http://localhost/'));
    $app->instance('config', new Repository([
        'app' => ['name' => 'Pliego native queue proof', 'env' => 'testing', 'locale' => 'en', 'timezone' => 'UTC'],
        'view' => ['paths' => [$root.'/resources/views'], 'compiled' => $root.'/storage/framework/views'],
        'database' => ['default' => 'proof', 'connections' => ['proof' => [
            'driver' => 'sqlite', 'database' => $database, 'prefix' => '', 'foreign_key_constraints' => true,
            'busy_timeout' => 15000, 'journal_mode' => 'WAL', 'synchronous' => 'FULL', 'transaction_mode' => 'IMMEDIATE',
        ]]],
        'queue' => ['default' => 'proof', 'connections' => ['proof' => [
            'driver' => 'database', 'connection' => 'proof', 'table' => 'jobs', 'queue' => 'shared', 'retry_after' => 120,
        ]], 'failed' => ['driver' => 'database-uuids', 'database' => 'proof', 'table' => 'failed_jobs']],
        'cache' => ['default' => 'array', 'stores' => ['array' => ['driver' => 'array']]],
        'logging' => ['default' => 'proof', 'channels' => ['proof' => ['driver' => 'single', 'path' => $root.'/laravel.log']]],
        'filesystems' => ['default' => 'local', 'disks' => ['local' => [
            'driver' => 'local', 'root' => $root.'/storage/app/pdfs', 'throw' => true,
        ]]],
        // Laravel alarm1s must precede this SDK65s caller and native60s host budget.
        'pliego' => ['binary' => $binary, 'work_dir' => $root.'/native-jobs', 'timeout_seconds' => 65],
    ]));
    Facade::setFacadeApplication($app);
    $app->singleton(ExceptionHandler::class, Handler::class);
    foreach ([DatabaseServiceProvider::class, CacheServiceProvider::class, BusServiceProvider::class,
        QueueServiceProvider::class, FilesystemServiceProvider::class, ViewServiceProvider::class, PliegoServiceProvider::class] as $provider) {
        $app->register($provider);
    }
    $app->boot();
    $resolved = $app['db']->connection()->select('pragma database_list');
    contentionExpect(count($resolved) === 1 && realpath($resolved[0]->file) === realpath($database), 'database escaped proof root');

    return $app;
}

// These assertions cover the exercised deliveries and application markers only.
// Laravel remains an at-least-once queue; this fixture makes no universal
// exactly-once, crash-atomic store/marker or descendant-cancellation claim.
final class NativeQueueContentionJob implements ShouldQueue
{
    use InteractsWithQueue;

    public int $timeout = 75;
    public bool $failOnTimeout = false;

    public function __construct(public string $case, public string $behavior = 'valid',
        public int $tries = 1, public bool $barrier = false)
    {
        if ($behavior === 'alarm') {
            $this->timeout = 1;
            $this->failOnTimeout = true;
        }
    }

    public function handle(DocumentFactory $factory): void
    {
        $app = Application::getInstance();
        $root = $app->basePath();
        $attempt = $this->attempts();
        $uuid = $this->job->uuid();
        $record = ['case' => $this->case, 'attempt' => $attempt, 'uuid' => $uuid,
            'queue_id' => $this->job->getJobId(), 'queue' => $this->job->getQueue(),
            'pid' => getmypid(), 'started_ns' => hrtime(true), 'outcome' => 'started'];
        $app['db']->table('attempt_records')->insert($record);
        contentionJson($root.'/cases/'.$this->case.'.attempt-'.$attempt.'.started.json', $record, true);
        if ($this->barrier || ($this->behavior === 'retry-once' && $attempt === 2)) {
            echo 'HANDLE_WAIT '.$this->case.' '.$attempt."\n";
            flush();
            contentionExpect(fgets(STDIN) === "GO\n", 'coordinator did not release handler barrier');
        }
        try {
            if ($this->behavior === 'exhaust' || ($this->behavior === 'retry-once' && $attempt === 1)) {
                throw new RuntimeException('AUTHORED_RETRY_FAILURE '.$this->case.' attempt '.$attempt);
            }
            $record['store_started_ns'] = hrtime(true);
            $app['db']->table('attempt_records')->where('case', $this->case)->where('attempt', $attempt)
                ->update(['store_started_ns' => $record['store_started_ns']]);
            $stored = $factory->view('invoice', ['number' => $this->case, 'alarm' => $this->behavior === 'alarm'])
                ->asset('proof.woff2', $root.'/proof.woff2')
                ->store('shared queue documents Ω/'.$this->case.'.pdf', 'local', ['visibility' => 'private']);
            $record['store_finished_ns'] = hrtime(true);
            $result = $stored->renderResult;
            $path = $app['filesystem']->disk('local')->path($stored->path);
            contentionExpect(is_file($path) && hash_file('sha256', $path) === hash_file('sha256', $result->pdfPath),
                'stored PDF readback mismatch');
            $text = '';
            foreach (contentionRead($result->scenePath)['pages'] as $page) {
                foreach ($page['operations'] as $operation) {
                    if ($operation['type'] === 'text') { $text .= $operation['text']; }
                }
            }
            contentionExpect($text === 'PLIEGO QUEUE '.$this->case, 'real Blade/native scene identity mismatch');
            $record += ['job_path' => $result->jobPath, 'runtime_job_path' => $result->runtimeJobPath,
                'path' => $stored->path, 'pdf_sha256' => hash_file('sha256', $path),
                'pdf_bytes' => filesize($path), 'scene_text' => $text,
                'delivery_identity' => $result->deliveryIdentity];
            // An application success marker follows the actual store and readback.
            // Unique keys detect duplicate markers in this bounded experiment.
            $app['db']->table('success_records')->insert(['case_name' => $this->case, 'queue_uuid' => $uuid,
                'path' => $stored->path, 'pdf_sha256' => $record['pdf_sha256'],
                'native_job_path' => $result->jobPath]);
            $record['outcome'] = 'stored';
        } catch (Throwable $error) {
            $record['outcome'] = 'failed';
            $record['exception'] = $error::class;
            $record['message'] = $error->getMessage();
            throw $error;
        } finally {
            // An actual Laravel POSIX SIGKILL bypasses this block. The alarm
            // phase records that absence instead of fabricating a failure row.
            $record['finished_ns'] = hrtime(true);
            $app['db']->table('attempt_records')->where('case', $this->case)->where('attempt', $attempt)
                ->update(['outcome' => $record['outcome'], 'finished_ns' => $record['finished_ns']]);
            contentionJson($root.'/cases/'.$this->case.'.attempt-'.$attempt.'.json', $record, true);
        }
    }
}

function contentionAppend(string $path, array $record): void
{
    $bytes = json_encode($record, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES)."\n";
    contentionExpect(file_put_contents($path, $bytes, FILE_APPEND | LOCK_EX) === strlen($bytes), 'incomplete event write');
}

function contentionEvents(string $root): array
{
    $records = [];
    foreach (glob($root.'/workers/*.events.jsonl') as $path) {
        foreach (file($path, FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES) as $line) {
            $records[] = json_decode($line, true, flags: JSON_THROW_ON_ERROR);
        }
    }
    return $records;
}

function contentionCase($job): string
{
    $payload = $job->payload();
    contentionExpect(($payload['data']['commandName'] ?? null) === NativeQueueContentionJob::class,
        'unexpected real queue command class');
    $command = unserialize($payload['data']['command'], ['allowed_classes' => [NativeQueueContentionJob::class]]);
    contentionExpect($command instanceof NativeQueueContentionJob, 'invalid serialized queue command');
    return $command->case;
}

function contentionMappedPcntlProviders(array $maps): array
{
    $providers = [];
    foreach ($maps as $line) {
        if (preg_match('~\s(/[^\n]+/pcntl\.so)$~D', $line, $match) === 1) {
            $providers[$match[1]] = true;
        }
    }
    $paths = array_keys($providers);
    sort($paths);
    return $paths;
}

function contentionPcntlProviderControls(): array
{
    $prefix = '7f000000-7f001000 r-xp 00000000 08:01 1234 ';
    $path = '/private/sdk3f/pcntl/pcntl.so';
    contentionExpect(contentionMappedPcntlProviders([$prefix.$path, $prefix.$path]) === [$path],
        'repeated mappings must describe one provider');
    contentionExpect(contentionMappedPcntlProviders([$prefix.'/usr/lib/php/pcntl.so', $prefix.$path])
        === [$path, '/usr/lib/php/pcntl.so'], 'distinct mapped providers must remain distinct');
    foreach (['/tmp/not-pcntl.so', '/tmp/pcntl.so (deleted)', '/tmp/pcntl.so/other', '[heap]'] as $other) {
        contentionExpect(contentionMappedPcntlProviders([$prefix.$other]) === [],
            'unqualified provider mapping accepted: '.$other);
    }
    contentionExpect(contentionMappedPcntlProviders([]) === [], 'absent mapping is not dynamic-provider proof');
    return ['schema' => 'pliego.pcntl-provider-selection-controls.v1', 'status' => 'passed',
        'scope' => 'Pure mapping-path controls only; absence does not prove built-in PCNTL.',
        'cases' => ['repeated_mapping', 'distinct_providers', 'wrong_basename', 'deleted_mapping',
            'path_suffix', 'anonymous_mapping', 'no_mapping']];
}

function contentionPcntlProvider(): array
{
    contentionExpect(extension_loaded('pcntl'), 'worker/coordinator requires actual PCNTL');
    foreach (['pcntl_alarm', 'pcntl_signal', 'pcntl_sigprocmask', 'pcntl_async_signals', 'pcntl_fork'] as $function) {
        contentionExpect(function_exists($function) && (new ReflectionFunction($function))->getExtensionName() === 'pcntl',
            'actual PCNTL function missing: '.$function);
    }
    $selfMaps = file('/proc/self/maps', FILE_IGNORE_NEW_LINES);
    contentionExpect(is_array($selfMaps), 'cannot read actual process mappings');
    $scannedIni = php_ini_scanned_files();
    $iniPaths = is_string($scannedIni) ? array_values(array_filter(array_map('trim', explode(',', $scannedIni)))) : [];
    $loadedIni = php_ini_loaded_file();
    if (is_string($loadedIni) && $loadedIni !== '') { array_unshift($iniPaths, $loadedIni); }
    $iniFiles = [];
    foreach (array_unique($iniPaths) as $ini) {
        contentionExpect(is_file($ini), 'loaded/scanned INI no longer exists');
        $iniFiles[$ini] = ['bytes' => filesize($ini), 'sha256' => hash_file('sha256', $ini)];
    }
    ksort($iniFiles);
    $explicitProvider = getenv('PLIEGO_TEST_PCNTL_PROVIDER');
    $explicitIni = getenv('PLIEGO_TEST_PCNTL_INI');
    $providers = contentionMappedPcntlProviders($selfMaps);
    contentionExpect(count($providers) <= 1, 'multiple PCNTL provider paths mapped');
    if (is_string($explicitProvider) && $explicitProvider !== '') {
        contentionExpect(realpath($explicitProvider) === $explicitProvider && is_file($explicitProvider),
            'explicit PCNTL provider must be an existing canonical file');
        contentionExpect($providers === [] || $providers === [$explicitProvider],
            'explicit PCNTL provider differs from the mapped pcntl.so');
        $providers = [$explicitProvider];
    }
    contentionExpect(count($providers) <= 1, 'multiple PCNTL provider paths mapped');
    if ($providers !== []) {
        $path = $providers[0];
        $mappings = array_values(array_filter($selfMaps, static fn ($line) => str_ends_with($line, ' '.$path)));
        contentionExpect(is_file($path) && $mappings !== [], 'dynamic PCNTL provider is not actually mapped');
        $iniPath = null;
        if (is_string($explicitIni) && $explicitIni !== '') {
            contentionExpect(isset($iniFiles[$explicitIni]) && file_get_contents($explicitIni) === 'extension='.$path."\n",
                'explicit PCNTL INI must be scanned/loaded and select the exact provider');
            $iniPath = $explicitIni;
        } else {
            foreach (array_keys($iniFiles) as $ini) {
                if (file_get_contents($ini) === 'extension='.$path."\n") { $iniPath = $ini; }
            }
        }
        $identity = ['mode' => 'mapped-extension', 'path' => $path,
            'bytes' => filesize($path), 'sha256' => hash_file('sha256', $path)];
        return [...$identity, 'identity' => $identity, 'loaded_maps' => $mappings,
            'ini_path' => $iniPath, 'ini_sha256' => $iniPath === null ? null : $iniFiles[$iniPath]['sha256'],
            'ini_files' => $iniFiles];
    }
    contentionExpect(! (is_string($explicitIni) && $explicitIni !== ''), 'explicit dynamic INI requires mapped provider');
    // An absent pcntl.so mapping alone does not establish a built-in provider.
    // Probe this same PHP binary with all INI loading disabled before reservation.
    $probeCode = <<<'PHP'
$functions = [];
foreach (['pcntl_alarm', 'pcntl_signal', 'pcntl_sigprocmask', 'pcntl_async_signals', 'pcntl_fork'] as $name) {
    $functions[$name] = function_exists($name) && (new ReflectionFunction($name))->getExtensionName() === 'pcntl';
}
echo json_encode(['pcntl' => extension_loaded('pcntl'), 'functions' => $functions,
    'php_binary' => PHP_BINARY, 'php_binary_sha256' => hash_file('sha256', PHP_BINARY), 'php' => PHP_VERSION], JSON_THROW_ON_ERROR);
PHP;
    $probe = new Process([PHP_BINARY, '-n', '-r', $probeCode], timeout: 5);
    $probe->mustRun();
    $observed = json_decode($probe->getOutput(), true, flags: JSON_THROW_ON_ERROR);
    contentionExpect($probe->getErrorOutput() === '' && $observed['pcntl'] === true
        && count($observed['functions']) === 5 && ! in_array(false, $observed['functions'], true)
        && realpath($observed['php_binary']) === realpath(PHP_BINARY)
        && $observed['php_binary_sha256'] === hash_file('sha256', PHP_BINARY) && $observed['php'] === PHP_VERSION,
        'built-in PCNTL must be proven by the exact PHP binary with INI disabled');
    $identity = ['mode' => 'built-in', 'path' => PHP_BINARY, 'bytes' => filesize(PHP_BINARY),
        'sha256' => hash_file('sha256', PHP_BINARY)];
    return [...$identity, 'identity' => $identity, 'loaded_maps' => [], 'ini_path' => null,
        'ini_sha256' => null, 'ini_files' => $iniFiles, 'without_ini_probe' => $observed];
}

function contentionWorker(string $root, string $name, string $queue, int $maxJobs): never
{
    $settings = contentionRead($root.'/settings.json');
    $app = contentionApp($root, $settings['binary']);
    // Warm only the real provider-backed factory/contract before reservation.
    // The one-second job alarm does not include a fixture readiness barrier.
    $app->make(DocumentFactory::class);
    contentionExpect($app->make(DocumentEngine::class)->contract()->toArray() === $settings['contract'],
        'worker native contract changed');
    $consumerAutoload = realpath((string) getenv('PLIEGO_TEST_AUTOLOAD'));
    contentionExpect(is_string($consumerAutoload), 'worker consumer autoload must resolve');
    $reflectionSources = [];
    foreach ([Application::class, DocumentFactory::class, DocumentEngine::class,
        Pliego\Php\Internal\NativeProcesses::class, PliegoServiceProvider::class] as $class) {
        $file = (new ReflectionClass($class))->getFileName();
        contentionExpect(is_string($file) && is_file($file), 'worker loaded class source missing: '.$class);
        $reflectionSources[$class] = ['path' => $file, 'bytes' => filesize($file), 'sha256' => hash_file('sha256', $file)];
    }
    $pdo = $app['db']->connection()->getPdo();
    $sqliteVersion = $pdo->query('SELECT sqlite_version()')->fetchColumn();
    $pcntlProvider = contentionPcntlProvider();
    contentionExpect($pcntlProvider['identity'] === $settings['pcntl_provider']['identity'],
        'worker PCNTL provider differs from the coordinator');
    $scannedIni = php_ini_scanned_files();
    contentionJson($root.'/workers/'.$name.'.identity.json', ['pid' => getmypid(), 'name' => $name,
        'queue' => $queue, 'contract' => $settings['contract'], 'pcntl' => extension_loaded('pcntl'),
        'posix' => extension_loaded('posix'), 'pdo_sqlite' => extension_loaded('pdo_sqlite'),
        'pdo_driver' => $pdo->getAttribute(PDO::ATTR_DRIVER_NAME), 'sqlite_version' => $sqliteVersion,
        'framework_version' => Application::VERSION, 'reflection_sources' => $reflectionSources,
        'consumer_autoload_file' => $consumerAutoload, 'consumer_root' => dirname($consumerAutoload, 2),
        'pcntl_extension' => $pcntlProvider,
        'php_ini_loaded_file' => php_ini_loaded_file(), 'php_ini_scanned_files' => $scannedIni,
        'php_ini_scan_dir' => getenv('PHP_INI_SCAN_DIR'),
        'php' => PHP_VERSION, 'php_binary' => PHP_BINARY, 'php_binary_sha256' => hash_file('sha256', PHP_BINARY)], true);
    $app['events']->listen(WorkerStarting::class, static function () use ($name): void {
        echo 'WORKER_STARTING '.$name."\n"; flush();
        contentionExpect(fgets(STDIN) === "START\n", 'coordinator did not release pre-pop worker barrier');
    });
    foreach ([JobProcessing::class, JobProcessed::class, JobExceptionOccurred::class,
        JobReleasedAfterException::class, JobFailed::class, JobTimedOut::class, JobAttempted::class] as $eventClass) {
        $app['events']->listen($eventClass, static function ($event) use ($root, $name, $app): void {
            // Observers must not throw out of Laravel's SIGALRM handler before
            // its own JobTimedOut/WorkerStopping/SIGKILL sequence can finish.
            try {
                $record = ['event' => $event::class, 'case' => contentionCase($event->job),
                    'uuid' => $event->job->uuid(), 'queue_id' => $event->job->getJobId(),
                    'queue' => $event->job->getQueue(), 'attempt' => $event->job->attempts(),
                    'pid' => getmypid(), 'worker' => $name, 'at_ns' => hrtime(true)];
                if (isset($event->exception)) { $record['exception'] = $event->exception::class; }
                if ($event instanceof JobProcessing || $event instanceof JobReleasedAfterException) {
                    $record['jobs_snapshot'] = array_map(static fn ($row) => (array) $row,
                        $app['db']->table('jobs')->orderBy('id')->get()->all());
                    $record['success_count'] = $app['db']->table('success_records')->count();
                }
                contentionAppend($root.'/workers/'.$name.'.events.jsonl', $record);
                if ($event instanceof JobFailed && $record['case'] === 'retry-exhaust') {
                    // A real application failure listener schedules the next
                    // job through the original database queue, on the same lane.
                    $app['queue']->connection('proof')->push(new NativeQueueContentionJob('retry-recovery'), '', 'retry');
                }
            } catch (Throwable $error) {
                @file_put_contents($root.'/observer-errors.jsonl', json_encode([
                    'worker' => $name, 'event' => $event::class, 'error' => $error::class,
                    'message' => $error->getMessage()])."\n", FILE_APPEND | LOCK_EX);
            }
        });
    }
    $app['events']->listen(WorkerStopping::class, static function ($event) use ($root, $name): void {
        try {
            contentionJson($root.'/workers/'.$name.'.stopping.json', ['pid' => getmypid(),
                'at_ns' => hrtime(true), 'status' => $event->status, 'reason' => $event->reason?->value], true);
        } catch (Throwable $error) {
            @file_put_contents($root.'/observer-errors.jsonl', $error->getMessage()."\n", FILE_APPEND | LOCK_EX);
        }
    });
    $command = new WorkCommand($app['queue.worker'], $app['cache.store']);
    $command->setLaravel($app);
    exit($command->run(new ArrayInput(['connection' => 'proof', '--queue' => $queue, '--name' => $name,
        '--stop-when-empty' => true, '--max-jobs' => $maxJobs, '--max-time' => 90, '--timeout' => 75,
        '--tries' => 2, '--backoff' => 0, '--sleep' => 0, '--rest' => 0, '--force' => true,
        '--json' => true], $command->getDefinition()), new ConsoleOutput));
}

function contentionPrepare(string $root, string $binary): Application
{
    contentionExpect(! file_exists($root) && ! is_link($root) && mkdir($root, 0700), 'fresh phase directory required');
    foreach (['cases', 'workers', 'resources/views', 'storage/framework/views', 'storage/app/pdfs', 'native-jobs'] as $path) {
        contentionExpect(mkdir($root.'/'.$path, 0700, true), 'cannot create phase '.$path);
    }
    contentionExpect(touch($root.'/queue.sqlite'), 'cannot create isolated SQLite database');
    $font = dirname((new ReflectionClass(DocumentEngine::class))->getFileName(), 2).'/resources/HasubiMono-Regular.woff2';
    contentionExpect(copy($font, $root.'/proof.woff2'), 'cannot copy installed SDK font');
    $html = '<!doctype html><meta charset="utf-8"><style>@font-face{font-family:Proof;src:url("proof.woff2") format("woff2")}body{font:12px Proof;margin:0}</style>'
        .'<p>PLIEGO QUEUE {{ $number }}</p>'
        .'@if($alarm)<script>console.info("PLIEGO_QUEUE_ALARM_ENTERED"); while (true) {}</script>@endif';
    contentionExpect(file_put_contents($root.'/resources/views/invoice.blade.php', $html) === strlen($html), 'cannot write authored Blade input');
    $app = contentionApp($root, $binary);
    $db = $app['db']->connection();
    $db->statement('CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL, reserved_at INTEGER NULL, available_at INTEGER NOT NULL, created_at INTEGER NOT NULL)');
    $db->statement('CREATE INDEX jobs_queue_index ON jobs (queue)');
    $db->statement('CREATE TABLE failed_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, uuid VARCHAR(255) NOT NULL UNIQUE, connection TEXT NOT NULL, queue TEXT NOT NULL, payload TEXT NOT NULL, exception TEXT NOT NULL, failed_at DATETIME NOT NULL)');
    $db->statement('CREATE TABLE success_records (case_name TEXT PRIMARY KEY, queue_uuid TEXT NOT NULL UNIQUE, path TEXT NOT NULL UNIQUE, pdf_sha256 TEXT NOT NULL, native_job_path TEXT NOT NULL UNIQUE)');
    $db->statement('CREATE TABLE attempt_records ("case" TEXT NOT NULL, attempt INTEGER NOT NULL, uuid TEXT NOT NULL, queue_id TEXT NOT NULL, queue TEXT NOT NULL, pid INTEGER NOT NULL, started_ns INTEGER NOT NULL, outcome TEXT NOT NULL, store_started_ns INTEGER NULL, finished_ns INTEGER NULL, PRIMARY KEY ("case", attempt))');
    $contract = $app->make(DocumentEngine::class)->contract()->toArray();
    contentionExpect($contract['engine']['api'] === 2
        && $contract['engine']['runtime']['binary_sha256'] === 'sha256:'.hash_file('sha256', $binary), 'native identity mismatch');
    contentionExpect($app->make(RenderOptions::class)->hostWallMilliseconds === 60000
        && $app['config']->get('pliego.timeout_seconds') === 65, 'native60/SDK65 fixture budgets changed');
    contentionJson($root.'/settings.json', ['binary' => $binary, 'contract' => $contract,
        'pcntl_provider' => contentionPcntlProvider(),
        'sdk_caller_seconds' => 65, 'native_host_milliseconds' => 60000], true);
    return $app;
}

function contentionSnapshot(Application $app): array
{
    $db = $app['db']->connection();
    $snapshot = [];
    foreach (['jobs', 'failed_jobs', 'success_records', 'attempt_records'] as $table) {
        $snapshot[$table] = array_map(static fn ($row) => (array) $row, $db->table($table)->get()->all());
    }
    return $snapshot;
}

function contentionStart(string $root, string $name, string $queue, int $maxJobs, array &$processes, array &$inputs): Process
{
    $inputs[$name] = new InputStream;
    $process = new Process([PHP_BINARY, __FILE__, '--worker', $root, $name, $queue, (string) $maxJobs],
        $root, null, $inputs[$name], 110);
    $processes[$name] = $process;
    $process->start();
    return $process;
}

function contentionAwait(Process $process, string $marker): void
{
    $output = $process->getOutput();
    if (str_contains($output, $marker)) { return; }
    foreach ($process->getIterator(Process::ITER_KEEP_OUTPUT) as $data) {
        $output .= $data;
        if (str_contains($output, $marker)) { return; }
    }
    throw new RuntimeException('worker exited before observable marker '.$marker);
}

function contentionSend(array $names, string $line, array $processes, array $inputs): void
{
    foreach ($names as $name) { $inputs[$name]->write($line."\n"); }
    // Standard Symfony Process pumping delivers both inputs before either wait.
    foreach ([1, 2] as $_) {
        foreach ($names as $name) { $processes[$name]->isRunning(); }
    }
}

function contentionFinish(Process $process, bool $alarm = false): array
{
    try { $process->wait(); }
    catch (ProcessSignaledException $error) { if (! $alarm) { throw $error; } }
    $record = ['pid' => $process->getPid(), 'exit_code' => $process->getExitCode(),
        'signaled' => $process->hasBeenSignaled(),
        'signal' => $process->hasBeenSignaled() ? $process->getTermSignal() : null];
    contentionExpect($alarm ? ($record['signaled'] && $record['signal'] === SIGKILL) : $record['exit_code'] === 0,
        $alarm ? 'Laravel alarm worker did not terminate by real SIGKILL' : 'standard worker failed');
    return $record;
}

function contentionAssertStored(string $root, Application $app, string $case, int $attempt): array
{
    $record = contentionRead($root.'/cases/'.$case.'.attempt-'.$attempt.'.json');
    $stored = $app['db']->table('success_records')->where('case_name', $case)->get()->all();
    contentionExpect($record['outcome'] === 'stored' && count($stored) === 1
        && $stored[0]->queue_uuid === $record['uuid'] && $stored[0]->pdf_sha256 === $record['pdf_sha256']
        && hash_file('sha256', $root.'/storage/app/pdfs/'.$stored[0]->path) === $record['pdf_sha256']
        && trim(file_get_contents($record['job_path'].'/'.JobRetention::STATUS_FILE)) === 'success',
        'actual native PDF/application marker mismatch for '.$case);
    return $record;
}

function contentionRunShared(string $root, string $binary, array &$processes, array &$inputs): array
{
    $app = contentionPrepare($root, $binary);
    foreach (range(1, 8) as $number) {
        $app['queue']->connection('proof')->push(new NativeQueueContentionJob(
            sprintf('shared-%02d', $number), barrier: $number <= 2), '', 'shared');
    }
    $before = contentionSnapshot($app);
    contentionExpect(count($before['jobs']) === 8 && count($before['success_records']) === 0, 'eight jobs were not persisted');
    contentionJson($root.'/queued-before-workers.json', $before, true);
    foreach (['shared-a', 'shared-b'] as $name) {
        contentionStart($root, $name, 'shared', 4, $processes, $inputs);
        contentionAwait($processes[$name], 'WORKER_STARTING '.$name);
    }
    contentionSend(['shared-a', 'shared-b'], 'START', $processes, $inputs);
    foreach (['shared-a', 'shared-b'] as $name) { contentionAwait($processes[$name], 'HANDLE_WAIT '); }
    $reserved = contentionSnapshot($app);
    $reservedRows = array_values(array_filter($reserved['jobs'], static fn ($row) => $row['reserved_at'] !== null));
    contentionExpect(count($reservedRows) === 2 && count($reserved['success_records']) === 0
        && count(array_unique(array_column($reservedRows, 'id'))) === 2, 'two same-queue reservations were not simultaneous');
    contentionJson($root.'/two-reserved-before-release.json', $reserved, true);
    contentionSend(['shared-a', 'shared-b'], 'GO', $processes, $inputs);
    foreach (['shared-a', 'shared-b'] as $name) { contentionFinish($processes[$name]); }
    $after = contentionSnapshot($app);
    contentionExpect(count($after['jobs']) === 0 && count($after['failed_jobs']) === 0
        && count($after['success_records']) === 8 && count($after['attempt_records']) === 8, 'shared queue outcome denominator mismatch');
    $records = [];
    foreach (range(1, 8) as $number) {
        $case = sprintf('shared-%02d', $number);
        $records[$case] = contentionAssertStored($root, $app, $case, 1);
        contentionExpect($records[$case]['queue'] === 'shared', 'job escaped shared queue');
    }
    foreach (['uuid', 'job_path', 'pdf_sha256', 'delivery_identity'] as $key) {
        contentionExpect(count(array_unique(array_column($records, $key))) === 8, 'duplicate shared delivery '.$key);
    }
    $first = $records['shared-01']; $second = $records['shared-02'];
    $overlap = min($first['store_finished_ns'], $second['store_finished_ns']) - max($first['store_started_ns'], $second['store_started_ns']);
    contentionExpect($first['pid'] !== $second['pid'] && $overlap > 0, 'same-queue actual API2 store calls did not overlap');
    $perWorker = array_count_values(array_column($records, 'pid'));
    contentionExpect(count($perWorker) === 2 && array_values($perWorker) === [4, 4], 'two persistent workers did not each deliver four jobs');
    contentionExpect(count($app['filesystem']->disk('local')->allFiles()) === 8
        && count(glob($root.'/native-jobs/*', GLOB_ONLYDIR)) === 8, 'unexpected shared artifact/job count');
    $events = contentionEvents($root);
    foreach ([JobProcessing::class, JobProcessed::class] as $eventClass) {
        $matching = array_values(array_filter($events, static fn ($event) => $event['event'] === $eventClass));
        contentionExpect(count($matching) === 8 && count(array_unique(array_column($matching, 'uuid'))) === 8
            && array_unique(array_column($matching, 'attempt')) === [1], 'shared real Laravel event denominator mismatch');
    }
    contentionExpect(array_filter($events, static fn ($event) => in_array($event['event'],
        [JobFailed::class, JobReleasedAfterException::class, JobTimedOut::class], true)) === [], 'unexpected shared failure/release');
    contentionJson($root.'/database-after.json', $after, true);
    return ['outcome' => 'passed', 'queue' => 'shared', 'counts' => ['jobs' => 8, 'workers' => 2, 'stored' => 8, 'pending' => 0],
        'store_call_overlap_ns' => $overlap, 'deliveries' => $records, 'worker_delivery_counts' => $perWorker, 'events' => $events,
        'delivery_model' => 'at-least-once; no duplicate delivery occurred in these eight exercised jobs'];
}

function contentionRunRetry(string $root, string $binary, array &$processes, array &$inputs): array
{
    $app = contentionPrepare($root, $binary);
    $app['queue']->connection('proof')->push(new NativeQueueContentionJob('retry-once', 'retry-once', 2), '', 'retry');
    $app['queue']->connection('proof')->push(new NativeQueueContentionJob('retry-exhaust', 'exhaust', 2), '', 'retry');
    contentionJson($root.'/queued-before-worker.json', contentionSnapshot($app), true);
    contentionStart($root, 'retry-worker', 'retry', 5, $processes, $inputs);
    contentionAwait($processes['retry-worker'], 'WORKER_STARTING retry-worker');
    contentionSend(['retry-worker'], 'START', $processes, $inputs);
    contentionAwait($processes['retry-worker'], 'HANDLE_WAIT retry-once 2');
    $second = contentionSnapshot($app);
    $attempts = array_values(array_filter($second['attempt_records'], static fn ($row) => $row['case'] === 'retry-once'));
    usort($attempts, static fn ($a, $b) => $a['attempt'] <=> $b['attempt']);
    contentionExpect(count($attempts) === 2 && array_column($attempts, 'attempt') === [1, 2]
        && $attempts[0]['uuid'] === $attempts[1]['uuid'] && $attempts[0]['queue_id'] !== $attempts[1]['queue_id']
        && $attempts[0]['outcome'] === 'failed' && count($second['success_records']) === 0,
        'retry did not reserve attempt2 with the original UUID and no phantom success');
    contentionJson($root.'/retry-attempt2-before-store.json', $second, true);
    contentionSend(['retry-worker'], 'GO', $processes, $inputs);
    contentionFinish($processes['retry-worker']);
    $after = contentionSnapshot($app);
    $retry = contentionAssertStored($root, $app, 'retry-once', 2);
    $recovery = contentionAssertStored($root, $app, 'retry-recovery', 1);
    $exhaust = contentionRead($root.'/cases/retry-exhaust.attempt-2.json');
    contentionExpect(count($after['jobs']) === 0 && count($after['failed_jobs']) === 1
        && count($after['success_records']) === 2 && count($after['attempt_records']) === 5
        && $after['failed_jobs'][0]['uuid'] === $exhaust['uuid']
        && $retry['uuid'] === $attempts[0]['uuid'] && $recovery['pid'] === $exhaust['pid']
        && $recovery['store_started_ns'] > $exhaust['finished_ns'], 'retry/max-attempt failure/recovery outcome mismatch');
    $events = contentionEvents($root);
    foreach (['retry-once', 'retry-exhaust'] as $case) {
        $releases = array_values(array_filter($events, static fn ($event) => $event['case'] === $case
            && $event['event'] === JobReleasedAfterException::class));
        contentionExpect(count($releases) === 1 && $releases[0]['attempt'] === 1, 'missing standard Laravel exception release');
        $matching = array_values(array_filter($releases[0]['jobs_snapshot'], static function ($row) use ($releases): bool {
            return json_decode($row['payload'], true, flags: JSON_THROW_ON_ERROR)['uuid'] === $releases[0]['uuid'];
        }));
        contentionExpect(count($matching) === 1 && $matching[0]['attempts'] === 1 && $matching[0]['reserved_at'] === null,
            'released same-UUID database row not observable');
    }
    $exhaustedEvents = array_values(array_filter($events, static fn ($event) => $event['event'] === JobFailed::class));
    contentionExpect(count($exhaustedEvents) === 1 && $exhaustedEvents[0]['case'] === 'retry-exhaust'
        && $exhaustedEvents[0]['attempt'] === 2 && $exhaustedEvents[0]['uuid'] === $exhaust['uuid'],
        'bounded tries=2 must fail the exhausted original UUID exactly once');
    contentionExpect(count($app['filesystem']->disk('local')->allFiles()) === 2
        && count(glob($root.'/native-jobs/*', GLOB_ONLYDIR)) === 2, 'failed pre-render retry published a phantom native/PDF job');
    contentionJson($root.'/database-after.json', $after, true);
    return ['outcome' => 'passed', 'attempts' => [1, 2], 'retry' => $retry, 'max_attempt_failure' => $exhaust,
        'same_worker_recovery' => $recovery, 'events' => $events,
        'delivery_model' => 'at-least-once; stable payload UUID across released database-row replacement'];
}

function contentionProcess(int $pid): ?array
{
    $raw = @file_get_contents('/proc/'.$pid.'/stat');
    if (! is_string($raw) || ! preg_match('/^\d+ \(.*\) (.*)$/s', trim($raw), $match)) { return null; }
    $fields = explode(' ', $match[1]);
    return ['pid' => $pid, 'state' => $fields[0], 'ppid' => (int) $fields[1], 'pgid' => (int) $fields[2],
        'start_ticks' => (int) $fields[19], 'stat' => $raw,
        'exe' => @readlink('/proc/'.$pid.'/exe'), 'cwd' => @readlink('/proc/'.$pid.'/cwd'),
        'argv' => explode("\0", rtrim((string) @file_get_contents('/proc/'.$pid.'/cmdline'), "\0"))];
}

function contentionSameLiveWorker(?array $sample, array $expected): bool
{
    return $sample !== null && $sample['pid'] === $expected['pid']
        && $sample['start_ticks'] === $expected['start_ticks']
        && $sample['exe'] === $expected['exe'] && $sample['state'] !== 'Z';
}

/** Keep raw-first observation separate from first qualified direct API2 ownership. */
function contentionSelectAlarmNative(array &$firstSamples, array &$qualified, array $sample,
    array $workerIdentity, string $binary, string $nativeRoot): void
{
    $key = $sample['pid'].':'.$sample['start_ticks'];
    $firstSamples[$key] ??= $sample;
    if (isset($qualified[$key])) { return; }
    $first = $firstSamples[$key];
    if ($sample['pid'] === $first['pid'] && $sample['start_ticks'] === $first['start_ticks']
        && $sample['exe'] === $first['exe'] && $sample['cwd'] === $first['cwd']
        && $sample['exe'] === $binary && is_string($sample['cwd'])
        && str_starts_with($sample['cwd'], $nativeRoot.'/') && $sample['state'] !== 'Z'
        && $sample['argv'] === [$binary, 'render-api2'] && $sample['ppid'] === $workerIdentity['pid']
        && contentionSameLiveWorker($sample['worker_identity_before_census'], $workerIdentity)
        && contentionSameLiveWorker($sample['worker_identity_after_census'], $workerIdentity)) {
        $qualified[$key] = $sample;
    }
}

/** Synthetic records exercise only selection, with no process, loader, queue or renderer. */
function contentionAlarmCensusControls(): array
{
    $binary = '/proof/native/pliego'; $nativeRoot = '/proof/nonce/native-jobs';
    $worker = ['pid' => 100, 'start_ticks' => 50, 'exe' => '/usr/local/bin/php', 'state' => 'S'];
    $raw = ['pid' => 200, 'start_ticks' => 75, 'exe' => $binary, 'cwd' => $nativeRoot.'/job/runtime',
        'state' => 'R', 'ppid' => 100, 'argv' => [''], 'observed_ns' => 1,
        'worker_identity_before_census' => $worker, 'worker_identity_after_census' => $worker,
        'worker_live_across_census' => true];
    $complete = [...$raw, 'argv' => [$binary, 'render-api2'], 'observed_ns' => 2];
    $first = $qualified = [];
    contentionSelectAlarmNative($first, $qualified, $raw, $worker, $binary, $nativeRoot);
    contentionExpect($first === ['200:75' => $raw] && $qualified === [], 'partial argv qualified or raw first sample changed');
    $cases = ['partial_argv_retained_without_qualification' => 'passed'];
    $mutations = [
        'empty_argv' => ['argv' => []],
        'missing_binary_argv' => ['argv' => ['render-api2']],
        'extra_argument' => ['argv' => [$binary, 'render-api2', 'extra']],
        'different_executable' => ['exe' => '/proof/native/other'],
        'different_cwd' => ['cwd' => $nativeRoot.'/other/runtime'],
        'reparented_direct_process' => ['ppid' => 1],
        'dead_native_sample' => ['state' => 'Z'],
        'different_worker_before' => ['worker_identity_before_census' => [...$worker, 'start_ticks' => 51]],
        'different_worker_after' => ['worker_identity_after_census' => [...$worker, 'exe' => '/other/php']],
        'dead_worker_after' => ['worker_identity_after_census' => [...$worker, 'state' => 'Z']],
    ];
    foreach ($mutations as $name => $changes) {
        $trialFirst = ['200:75' => $raw]; $trialQualified = [];
        contentionSelectAlarmNative($trialFirst, $trialQualified, [...$complete, ...$changes], $worker, $binary, $nativeRoot);
        contentionExpect($trialFirst === ['200:75' => $raw] && $trialQualified === [], 'invalid sample qualified: '.$name);
        $cases[$name.'_rejected'] = 'passed';
    }
    contentionSelectAlarmNative($first, $qualified, $complete, $worker, $binary, $nativeRoot);
    contentionExpect($first === ['200:75' => $raw] && $qualified === ['200:75' => $complete], 'complete same-identity sample was not independently selected');
    $cases['same_identity_complete_sample_selected'] = 'passed';
    $later = [...$complete, 'ppid' => 1, 'observed_ns' => 3,
        'worker_identity_after_census' => [...$worker, 'state' => 'Z'], 'worker_live_across_census' => false];
    contentionSelectAlarmNative($first, $qualified, $later, $worker, $binary, $nativeRoot);
    contentionExpect($first === ['200:75' => $raw] && $qualified === ['200:75' => $complete], 'later reparented sample overwrote original qualified ownership');
    $cases['qualified_first_and_raw_first_never_overwritten'] = 'passed';
    return ['schema' => 'pliego.alarm-census-selection-controls.v1', 'status' => 'passed', 'cases' => $cases,
        'scope' => 'pure synthetic census selection; no native, child process, framework or queue behavior claim'];
}

function contentionNative(string $binary, string $nativeRoot, int $workerPid): array
{
    $table = [];
    foreach (glob('/proc/[0-9]*/stat') as $path) {
        $pid = (int) basename(dirname($path));
        $record = contentionProcess($pid);
        if ($record !== null) { $table[$pid] = $record; }
    }
    $owned = [$workerPid => true];
    do {
        $added = false;
        foreach ($table as $pid => $record) {
            if (! isset($owned[$pid]) && isset($owned[$record['ppid']])) { $owned[$pid] = true; $added = true; }
        }
    } while ($added);
    return array_values(array_filter($table, static fn ($record) => $record['exe'] === $binary
        && (isset($owned[$record['pid']]) || (is_string($record['cwd']) && str_starts_with($record['cwd'], $nativeRoot.'/')))));
}

function contentionLiveIdentities(array $identities): array
{
    $alive = [];
    foreach ($identities as $identity) {
        $current = contentionProcess($identity['pid']);
        if ($current !== null && $current['start_ticks'] === $identity['start_ticks']
            && $current['exe'] === $identity['exe'] && $current['state'] !== 'Z') { $alive[] = $current; }
    }
    return $alive;
}

function contentionLoopMarker(string $root): array
{
    $observed = [];
    foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root.'/native-jobs', FilesystemIterator::SKIP_DOTS)) as $file) {
        if ($file->isFile() && ! $file->isLink() && $file->getFilename() === 'console.jsonl' && $file->getSize() <= 1048576) {
            foreach (file($file->getPathname(), FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES) as $line) {
                if (str_contains($line, 'PLIEGO_QUEUE_ALARM_ENTERED')) {
                    $observed[] = ['path' => $file->getPathname(), 'record' => json_decode($line, true, flags: JSON_THROW_ON_ERROR)];
                }
            }
        }
    }
    return $observed;
}

function contentionRunAlarm(string $root, string $binary, array &$processes, array &$inputs): array
{
    contentionExpect(PHP_OS_FAMILY === 'Linux' && extension_loaded('pcntl') && extension_loaded('posix')
        && function_exists('pcntl_async_signals') && function_exists('pcntl_alarm')
        && function_exists('pcntl_signal') && function_exists('posix_kill'), 'real Linux PCNTL/POSIX runtime required');
    $app = contentionPrepare($root, $binary);
    $app['queue']->connection('proof')->push(new NativeQueueContentionJob('alarm-infinite', 'alarm', 2), '', 'alarm');
    $app['queue']->connection('proof')->push(new NativeQueueContentionJob('alarm-recovery'), '', 'alarm');
    $before = contentionSnapshot($app);
    $payload = json_decode($before['jobs'][0]['payload'], true, flags: JSON_THROW_ON_ERROR);
    contentionExpect($payload['timeout'] === 1 && $payload['failOnTimeout'] === true && $payload['maxTries'] === 2
        && $payload['maxExceptions'] === null && $payload['retryUntil'] === null,
        'alarm must isolate real failOnTimeout before max-attempt failure');
    contentionJson($root.'/queued-before-alarm.json', $before, true);
    $worker = contentionStart($root, 'alarm-original', 'alarm', 2, $processes, $inputs);
    contentionAwait($worker, 'WORKER_STARTING alarm-original');
    $workerPid = $worker->getPid();
    contentionExpect(is_int($workerPid), 'missing live alarm worker PID');
    $workerIdentity = contentionProcess($workerPid);
    contentionExpect($workerIdentity !== null && $workerIdentity['state'] !== 'Z', 'missing live alarm worker start identity');
    contentionSend(['alarm-original'], 'START', $processes, $inputs);
    $started = hrtime(true); $until = $started + 8_000_000_000;
    $identities = []; $allObserved = []; $reserved = null;
    // Keep the first raw sample, including transient empty argv during exec.
    // Separately freeze the first COMPLETE direct render-api2 sample for the
    // same PID/start/exe/cwd, while the original worker is live on BOTH sides.
    while ($worker->isRunning() && hrtime(true) < $until) {
        $workerBefore = contentionProcess($workerPid);
        $census = contentionNative($binary, $root.'/native-jobs', $workerPid);
        $workerAfter = contentionProcess($workerPid);
        $observedNs = hrtime(true);
        $workerLiveAcrossCensus = contentionSameLiveWorker($workerBefore, $workerIdentity)
            && contentionSameLiveWorker($workerAfter, $workerIdentity);
        foreach ($census as $identity) {
            $identity['observed_ns'] = $observedNs;
            $identity['worker_identity_before_census'] = $workerBefore;
            $identity['worker_identity_after_census'] = $workerAfter;
            $identity['worker_live_across_census'] = $workerLiveAcrossCensus;
            contentionSelectAlarmNative($allObserved, $identities, $identity, $workerIdentity,
                $binary, $root.'/native-jobs');
        }
        if ($identities !== [] && $reserved === null) {
            $reserved = contentionSnapshot($app);
            contentionJson($root.'/reserved-with-observed-native.json', ['database' => $reserved,
                'native' => array_values($identities), 'native_first_raw' => array_values($allObserved),
                'at_ns' => hrtime(true)], true);
        }
    }
    contentionExpect(! $worker->isRunning(), 'Laravel one-second alarm did not terminate the worker within8s observation bound');
    $termination = contentionFinish($worker, true);
    $termination['live_pid_before_wait'] = $workerPid;
    $termination['observed_elapsed_seconds'] = (hrtime(true) - $started) / 1_000_000_000;
    $identities = array_values($identities);
    $selectionEvidence = ['worker_identity_before_start' => $workerIdentity,
        'first_raw_samples' => array_values($allObserved), 'first_qualified_direct_api2_samples' => $identities,
        'worker_termination' => $termination];
    if ($identities === [] || $reserved === null) {
        contentionJson($root.'/native-census-selection-before-worker-death.json', $selectionEvidence, true);
    }
    contentionExpect($identities !== [] && $reserved !== null, 'alarm did not expose a complete direct render-api2 process before killing PHP');
    $api2 = array_values(array_filter($identities, static fn ($identity) => in_array('render-api2', $identity['argv'], true)));
    contentionExpect($api2 !== [], 'observed native census did not include the direct render-api2 process');
    $reservedRows = array_values(array_filter($reserved['jobs'], static fn ($row) => $row['reserved_at'] !== null));
    contentionExpect(count($reservedRows) === 1 && $reservedRows[0]['attempts'] === 1, 'native was not linked to a reserved first attempt');
    // Continue fresh exact-exe/cwd census after reparenting. A descendant that
    // appeared after the last live-PHP sample must not escape this criterion.
    $observed = $allObserved;
    foreach ($identities as $identity) { $observed[$identity['pid'].':'.$identity['start_ticks']] ??= $identity; }
    foreach (contentionNative($binary, $root.'/native-jobs', $workerPid) as $identity) {
        $identity['observed_ns'] = hrtime(true);
        $identity['worker_identity_before_census'] = contentionProcess($workerPid);
        $identity['worker_identity_after_census'] = contentionProcess($workerPid);
        $identity['worker_live_across_census'] = false;
        $observed[$identity['pid'].':'.$identity['start_ticks']] ??= $identity;
    }
    $immediate = contentionLiveIdentities(array_values($observed));
    $cleanupUntil = hrtime(true) + 2_000_000_000;
    do {
        foreach (contentionNative($binary, $root.'/native-jobs', $workerPid) as $identity) {
            $identity['observed_ns'] = hrtime(true);
            $identity['worker_identity_before_census'] = contentionProcess($workerPid);
            $identity['worker_identity_after_census'] = contentionProcess($workerPid);
            $identity['worker_live_across_census'] = false;
            $observed[$identity['pid'].':'.$identity['start_ticks']] ??= $identity;
        }
        $remaining = contentionLiveIdentities(array_values($observed));
    } while ($remaining !== [] && hrtime(true) < $cleanupUntil);
    // Selection diagnostics must not add I/O before the unchanged two-second census.
    contentionJson($root.'/native-census-selection-before-worker-death.json', $selectionEvidence, true);
    $afterKill = contentionSnapshot($app);
    $events = contentionEvents($root);
    $timedOut = array_values(array_filter($events, static fn ($event) => $event['event'] === JobTimedOut::class));
    $failed = array_values(array_filter($events, static fn ($event) => $event['event'] === JobFailed::class));
    $processing = array_values(array_filter($events, static fn ($event) => $event['event'] === JobProcessing::class));
    $stopping = contentionRead($root.'/workers/alarm-original.stopping.json');
    contentionExpect(count($timedOut) === 1 && count($failed) === 1 && $timedOut[0]['attempt'] === 1
        && $failed[0]['exception'] === Illuminate\Queue\TimeoutExceededException::class
        && count($afterKill['failed_jobs']) === 1 && $afterKill['failed_jobs'][0]['uuid'] === $timedOut[0]['uuid']
        && count($afterKill['jobs']) === 1 && $afterKill['jobs'][0]['attempts'] === 0
        && $afterKill['jobs'][0]['reserved_at'] === null && count($afterKill['success_records']) === 0,
        'real JobTimedOut/failOnTimeout persisted state mismatch');
    contentionExpect(! is_file($root.'/cases/alarm-infinite.attempt-1.json')
        && count($app['filesystem']->disk('local')->allFiles()) === 0,
        'SIGKILL must not fabricate PHP finally completion or publish an alarm PDF');
    contentionExpect(count($processing) === 1 && $processing[0]['case'] === 'alarm-infinite'
        && $processing[0]['pid'] === $workerPid && $failed[0]['pid'] === $workerPid && $timedOut[0]['pid'] === $workerPid
        && $processing[0]['uuid'] === $failed[0]['uuid'] && $failed[0]['uuid'] === $timedOut[0]['uuid']
        && $processing[0]['at_ns'] <= $failed[0]['at_ns'] && $failed[0]['at_ns'] <= $timedOut[0]['at_ns']
        && $stopping['pid'] === $workerPid && $stopping['status'] === 1 && $stopping['reason'] === 'timed_out'
        && $timedOut[0]['at_ns'] <= $stopping['at_ns'], 'Laravel timeout event/PID/UUID/termination ordering mismatch');
    $alarmElapsed = ($timedOut[0]['at_ns'] - $processing[0]['at_ns']) / 1_000_000_000;
    contentionExpect($alarmElapsed >= 0 && $alarmElapsed < 8, 'one-second Laravel alarm did not precede native60/SDK65 budgets');
    try { $loopRecords = contentionLoopMarker($root); $loopError = null; }
    catch (Throwable $error) { $loopRecords = []; $loopError = $error::class.': '.$error->getMessage(); }
    $alarmEvidence = ['worker_identity_before_start' => $workerIdentity,
        'native_identities_before_worker_death' => $identities, 'worker_termination' => $termination,
        'direct_api2_processes_before_worker_death' => $api2,
        'all_native_identities_observed_through_postdeath_census' => array_values($observed),
        'native_alive_immediately_after_worker_death' => $immediate,
        'native_alive_after_automatic_cleanup_budget' => $remaining, 'automatic_cleanup_budget_seconds' => 2,
        'identity_sampling' => 'Raw first sample retained separately. First qualified direct render-api2 requires complete exact argv, unchanged PID/start_ticks/exe/cwd, direct original-worker PPID and that worker live before and after census; qualified ownership is never overwritten.',
        'snapshot_before_any_outer_cleanup' => true, 'fixture_signaled_native' => false,
        'database_after_alarm' => $afterKill, 'events' => $events, 'worker_stopping' => $stopping,
        'processing_to_job_timed_out_seconds' => $alarmElapsed,
        'loop_entry_observed_records' => $loopRecords, 'optional_console_observation_error' => $loopError,
        'loop_entry_boundary' => 'Authored infinite JavaScript is retained in the native job input. Console evidence may remain in memory until capture/error returns; no durable marker is required or inferred.' ];
    contentionJson($root.'/alarm-before-outer-cleanup.json', $alarmEvidence, true);
    // Queue recovery and native cancellation are separate criteria. Preserve
    // real recovery even when the first worker left an orphan for the root.
    contentionStart($root, 'alarm-restarted', 'alarm', 1, $processes, $inputs);
    contentionAwait($processes['alarm-restarted'], 'WORKER_STARTING alarm-restarted');
    contentionSend(['alarm-restarted'], 'START', $processes, $inputs);
    contentionFinish($processes['alarm-restarted']);
    $recovery = contentionAssertStored($root, $app, 'alarm-recovery', 1);
    $after = contentionSnapshot($app);
    contentionExpect($recovery['pid'] !== $workerPid && count($after['jobs']) === 0
        && count($after['failed_jobs']) === 1 && count($after['success_records']) === 1,
        'replacement Laravel worker did not recover the remaining actual queue job');
    contentionJson($root.'/database-after-restart.json', $after, true);
    return ['outcome' => $remaining === [] ? 'passed' : 'failed-native-cancellation',
        'job_timed_out_observed' => true, 'fail_on_timeout_persisted' => true,
        'worker_sigkill_observed' => true, 'replacement_worker_recovery' => $recovery,
        'native_cancelled_within_budget' => $remaining === [], 'alarm_evidence' => $alarmEvidence,
        'boundary' => 'Outer harness cleanup cannot count as product native cancellation. At-least-once queue recovery is a separate bounded observation.'];
}

if (($argv[1] ?? '') === '--worker') {
    $root = realpath($argv[2] ?? ''); $name = $argv[3] ?? ''; $queue = $argv[4] ?? '';
    $maxJobs = filter_var($argv[5] ?? '', FILTER_VALIDATE_INT);
    contentionExpect(count($argv) === 6 && is_string($root) && preg_match('/^[a-z][a-z0-9-]{0,31}$/D', $name)
        && in_array($queue, ['shared', 'retry', 'alarm'], true) && is_int($maxJobs) && $maxJobs >= 1 && $maxJobs <= 8,
        'invalid standard worker arguments');
    contentionWorker($root, $name, $queue, $maxJobs);
}

$binary = isset($argv[1]) ? realpath($argv[1]) : false;
$requestedRoot = $argv[2] ?? '';
$phase = isset($argv[3]) && str_starts_with($argv[3], '--phase=') ? substr($argv[3], 8) : 'all';
contentionExpect((count($argv) === 3 || count($argv) === 4) && is_string($binary) && is_file($binary)
    && (! isset($argv[3]) || str_starts_with($argv[3], '--phase='))
    && in_array($phase, ['contention', 'retry', 'alarm', 'all'], true), 'supply native, fresh absolute proof directory and optional --phase=...');
contentionExpect(PHP_VERSION_ID >= 80400 && PHP_INT_SIZE === 8 && extension_loaded('pdo_sqlite'), '64-bit PHP8.4+ with PDO SQLite required');
contentionExpect(str_starts_with($requestedRoot, '/') && realpath(dirname($requestedRoot)) === dirname($requestedRoot)
    && ! file_exists($requestedRoot) && ! is_link($requestedRoot) && mkdir($requestedRoot, 0700), 'fresh canonical absolute proof root required');
$root = realpath($requestedRoot);
contentionExpect(is_string($root) && file_get_contents($binary, false, null, 0, 4) === "\x7fELF", 'real Linux native ELF required');
$processes = $inputs = [];
$report = ['schema' => 'pliego.real-queue-contention-retry-alarm.v1', 'outcome' => 'running', 'phase' => $phase,
    'binary' => $binary, 'binary_sha256' => 'sha256:'.hash_file('sha256', $binary), 'php' => PHP_VERSION,
    'test_sha256' => hash_file('sha256', __FILE__), 'phases' => [],
    'boundary' => 'Real isolated SQLite and standard Laravel daemon workers with actual native API2 stores. At-least-once delivery; assertions describe only these exercised jobs. Outer watchdog, subreaper/pidfd cleanup and evidence export remain required.' ];
try {
    foreach ($phase === 'all' ? ['contention', 'retry', 'alarm'] : [$phase] as $selected) {
        $report['phases'][$selected] = match ($selected) {
            'contention' => contentionRunShared($root.'/contention', $binary, $processes, $inputs),
            'retry' => contentionRunRetry($root.'/retry', $binary, $processes, $inputs),
            'alarm' => contentionRunAlarm($root.'/alarm', $binary, $processes, $inputs),
        };
        contentionJson($root.'/'.$selected.'/phase-report.json', $report['phases'][$selected], true);
        contentionExpect(! is_file($root.'/'.$selected.'/observer-errors.jsonl'), 'phase observer errors taint event evidence: '.$selected);
    }
    foreach ($report['phases'] as $result) { contentionExpect($result['outcome'] === 'passed', 'phase criterion failed: '.$result['outcome']); }
    $report['outcome'] = 'passed';
} catch (Throwable $error) {
    $report['outcome'] = 'failed';
    $report['failure'] = ['class' => $error::class, 'message' => $error->getMessage()];
} finally {
    foreach ($inputs as $input) { $input->close(); }
    foreach ($processes as $name => $process) {
        try {
            if ($process->isRunning()) { $process->stop(1); }
            foreach (['stdout' => $process->getOutput(), 'stderr' => $process->getErrorOutput()] as $suffix => $bytes) {
                contentionExpect(file_put_contents($root.'/'.$name.'.'.$suffix, $bytes) === strlen($bytes), 'cannot retain worker output');
            }
            $report['worker_exit_codes'][$name] = $process->getExitCode();
        } catch (Throwable $error) { $report['cleanup_errors'][$name] = $error->getMessage(); $report['outcome'] = 'failed'; }
    }
    // No native PID is signaled here. Reparented descendants are retained for
    // the root-owned outer actor to bind, stop, reap and export after this report.
    contentionJson($root.'/report.json', $report);
}
echo json_encode(['outcome' => $report['outcome'], 'report' => $root.'/report.json'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES).PHP_EOL;
exit($report['outcome'] === 'passed' ? 0 : 1);
