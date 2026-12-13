<?php

declare(strict_types=1);

namespace Pliego\Php {
    // This isolated process replaces only the smoke runner. Console parsing,
    // output formatting, configuration and runtime resolution use real classes.
    final class Doctor
    {
        public static array $report = [];
        public static array $calls = [];
        public static ?\Throwable $failure = null;

        public function __construct(private array $command, private int $timeoutSeconds = 60) {}

        public function run(string $workDirectory): array
        {
            self::$calls[] = [$this->command, $this->timeoutSeconds, $workDirectory];
            if (self::$failure !== null) {
                throw self::$failure;
            }

            return self::$report;
        }
    }
}

namespace {
    use Illuminate\Config\Repository;
    use Illuminate\Console\OutputStyle;
    use Illuminate\Container\Container;
    use Illuminate\Http\Client\Factory as HttpFactory;
    use Pliego\Laravel\Console\DoctorCommand;
    use Pliego\Laravel\ManagedRuntime;
    use Pliego\Php\Doctor;
    use Symfony\Component\Console\Input\ArrayInput;
    use Symfony\Component\Console\Output\BufferedOutput;

    $autoload = getenv('PLIEGO_TEST_AUTOLOAD');
    require is_string($autoload) && $autoload !== ''
        ? $autoload
        : dirname(__DIR__).'/vendor/autoload.php';

    $assertions = 0;
    function doctorCommandExpect(bool $condition, string $message): void
    {
        global $assertions;
        $assertions++;
        if (! $condition) {
            throw new RuntimeException($message);
        }
    }

    /** @return array{int, string} */
    function doctorCommandRun(ManagedRuntime $runtime, array $options, bool $decorated = false): array
    {
        $command = new DoctorCommand;
        $input = new ArrayInput($options, $command->getDefinition());
        $output = new BufferedOutput(decorated: $decorated);
        $command->setInput($input);
        $command->setOutput(new OutputStyle($input, $output));

        return [$command->handle($runtime), $output->fetch()];
    }

    /** @return array<string, mixed> */
    function doctorCommandJson(string $output): array
    {
        doctorCommandExpect(str_ends_with($output, "\n"), 'JSON output must end with LF');
        doctorCommandExpect(substr_count($output, "\n") === 1, 'JSON output must contain exactly one physical line');
        doctorCommandExpect(! str_contains($output, "\033"), 'JSON output must not contain ANSI escapes');
        $decoded = json_decode($output, true, flags: JSON_THROW_ON_ERROR);
        doctorCommandExpect(is_array($decoded), 'JSON output must contain an object');
        doctorCommandExpect(
            array_keys($decoded) === ['schema', 'version', 'status', 'report', 'error']
                && $decoded['schema'] === 'pliego.doctor-report' && $decoded['version'] === 1,
            'doctor JSON envelope changed',
        );

        return $decoded;
    }

    $container = new Container;
    Container::setInstance($container);
    $container->instance('config', new Repository(['pliego' => [
        'timeout_seconds' => 7, 'work_dir' => '/application/private/jobs',
    ]]));
    $package = getenv('PLIEGO_TEST_LARAVEL_SOURCE');
    $package = is_string($package) && $package !== '' ? $package : dirname(__DIR__);
    $runtime = new ManagedRuntime('/unused/runtime', $package.'/resources/runtimes.json', new HttpFactory, '/app/pliego');
    $definition = (new DoctorCommand)->getDefinition();
    doctorCommandExpect($definition->hasOption('json'), 'pliego:doctor must offer --json for application health checks');
    doctorCommandExpect(! $definition->getOption('json')->acceptValue(), '--json must be a boolean flag');
    doctorCommandExpect($definition->getOption('json')->getDefault() === false, 'human output must remain the default');

    Doctor::$report = [
        'binary' => '/app/pliego', 'version' => '0.4.0', 'api_version' => 2,
        'platform' => 'Linux 64-bit', 'work_root' => '/application/private/jobs',
        'smoke_pdf' => '/application/private/jobs/café <info>PDF</info>/document.pdf',
        'smoke_scene' => "/application/private/jobs/line\nbreak/scene.json",
        'smoke_bundle' => '/application/private/jobs/bundle.json', 'delivery_identity' => 'sha256:'.str_repeat('a', 64),
    ];
    [$exit, $output] = doctorCommandRun($runtime, ['--json' => true], decorated: true);
    $json = doctorCommandJson($output);
    doctorCommandExpect($exit === 0 && $json['status'] === 'passed', 'successful JSON doctor must exit 0');
    doctorCommandExpect($json['report'] === Doctor::$report && $json['error'] === null, 'JSON must retain the exact existing report');
    doctorCommandExpect(Doctor::$calls === [[['/app/pliego'], 7, '/application/private/jobs']], 'JSON must run the same doctor exactly once');

    Doctor::$report['smoke_pdf'] = '/application/private/jobs/document.pdf';
    Doctor::$report['smoke_scene'] = '/application/private/jobs/scene.json';
    [$exit, $output] = doctorCommandRun($runtime, []);
    doctorCommandExpect($exit === 0 && str_contains($output, 'Pliego 0.4.0: /app/pliego'), 'default human summary changed');
    foreach (['API: 2', 'Platform: Linux 64-bit', 'Writable work root:', 'Offline smoke PDF:',
        'Offline smoke scene:', 'Offline smoke bundle:', 'Delivery identity:'] as $line) {
        doctorCommandExpect(str_contains($output, $line), 'human doctor output lost '.$line);
    }
    doctorCommandExpect(! str_contains($output, 'pliego.doctor-report'), 'human output must not contain a JSON envelope');

    $message = "Fix <info>PLIEGO_BINARY</info>\nthen retry";
    Doctor::$failure = new RuntimeException($message, previous: new RuntimeException('RAW_DIAGNOSTIC_SECRET'));
    [$exit, $output] = doctorCommandRun($runtime, ['--json' => true], decorated: true);
    $json = doctorCommandJson($output);
    doctorCommandExpect($exit === 1 && $json['status'] === 'failed' && $json['report'] === null, 'failed JSON doctor must exit 1 without a report');
    doctorCommandExpect($json['error'] === ['message' => $message], 'failure must retain its actionable message without console formatting');
    doctorCommandExpect(! str_contains($output, 'RAW_DIAGNOSTIC_SECRET'), 'JSON must not export nested exceptions or raw diagnostics');

    Doctor::$failure = new RuntimeException('Install Pliego before retrying.');
    [$exit, $output] = doctorCommandRun($runtime, []);
    doctorCommandExpect($exit === 1 && str_contains($output, 'Install Pliego before retrying.'), 'human failure output changed');
    doctorCommandExpect(! str_contains($output, 'pliego.doctor-report'), 'human failure must not contain JSON');

    Doctor::$failure = new RuntimeException("Unreadable path: \xff");
    [$exit, $output] = doctorCommandRun($runtime, ['--json' => true]);
    $json = doctorCommandJson($output);
    doctorCommandExpect($exit === 1 && $json['error']['message'] === "Unreadable path: \u{fffd}", 'non-UTF-8 diagnostics must remain valid JSON');

    Doctor::$failure = null;
    $calls = count(Doctor::$calls);
    $uninstalled = new ManagedRuntime('/unused/runtime', $package.'/resources/runtimes.json', new HttpFactory);
    $resolutionMessage = null;
    try {
        $uninstalled->binary();
    } catch (RuntimeException $error) {
        $resolutionMessage = $error->getMessage();
    }
    doctorCommandExpect(is_string($resolutionMessage), 'fixture must fail runtime resolution');
    [$exit, $output] = doctorCommandRun($uninstalled, ['--json' => true]);
    $json = doctorCommandJson($output);
    doctorCommandExpect($exit === 1 && $json['status'] === 'failed' && $json['report'] === null, 'runtime resolution errors must use the JSON failure envelope');
    doctorCommandExpect(count(Doctor::$calls) === $calls, 'runtime resolution failure must not invoke the doctor');
    doctorCommandExpect($json['error'] === ['message' => $resolutionMessage], 'runtime resolution error must remain actionable');

    Doctor::$failure = null;
    $calls = count(Doctor::$calls);
    [$exit, $output] = doctorCommandRun($runtime, ['--support-bundle' => true], decorated: true);
    $bundle = json_decode($output, true, flags: JSON_THROW_ON_ERROR);
    doctorCommandExpect($exit === 0 && $bundle['status'] === 'passed', 'support collection exits successfully');
    doctorCommandExpect($bundle['schema'] === 'pliego.support-bundle' && $bundle['version'] === 1, 'versioned support schema');
    doctorCommandExpect($bundle['doctor'] === Doctor::$report, 'support preserves doctor evidence');
    doctorCommandExpect(count(Doctor::$calls) === $calls + 1, 'support runs exactly one smoke');
    doctorCommandExpect(substr_count($output, "\n") === 1 && !str_contains($output, "\033"), 'support is raw one-line JSON');
    [$exit, $output] = doctorCommandRun($uninstalled, ['--support-bundle' => true]);
    $bundle = json_decode($output, true, flags: JSON_THROW_ON_ERROR);
    doctorCommandExpect($exit === 1 && $bundle['status'] === 'failed' && $bundle['doctor'] === null, 'support retains runtime-resolution failure');
    doctorCommandExpect($bundle['error']['message'] === $resolutionMessage, 'support retains actionable configuration diagnostic');

    echo "Pliego doctor command focused self-test passed ({$assertions} assertions); smoke runner stubbed, no native execution.\n";
}
