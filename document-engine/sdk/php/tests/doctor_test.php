<?php

declare(strict_types=1);

use Pliego\Php\Doctor;
use Pliego\Php\Exception\TransportException;

$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
require is_string($autoload) && $autoload !== ''
    ? $autoload
    : dirname(__DIR__).'/vendor/autoload.php';

function doctorExpect(bool $condition, string $message): void
{
    if (!$condition) {
        throw new RuntimeException($message);
    }
}

function doctorFailure(Doctor $doctor, string $root, string $message): RuntimeException
{
    try {
        $doctor->run($root);
    } catch (RuntimeException $error) {
        doctorExpect(str_contains($error->getMessage(), $message), "actionable failure contains {$message}");

        return $error;
    }

    throw new RuntimeException("expected doctor failure: {$message}");
}

$root = sys_get_temp_dir().'/pliego-doctor-test-'.getmypid().'-'.bin2hex(random_bytes(4));
mkdir($root, 0700);
$doctor = new Doctor([PHP_BINARY, __DIR__.'/fake_api2.php'], 3);

try {
    $report = $doctor->run($root);
    doctorExpect($report['version'] === '0.3.3', 'probed engine version is reported');
    doctorExpect($report['api_version'] === 2, 'Pliego API v2 is reported');
    doctorExpect($report['platform'] !== '', 'platform is reported');
    doctorExpect(str_starts_with((string) file_get_contents($report['smoke_pdf']), '%PDF-'), 'offline PDF smoke passes');
    doctorExpect(is_file($report['smoke_scene']), 'offline scene smoke passes');
    doctorExpect(is_file($report['smoke_bundle']), 'offline bundle smoke passes');
    doctorExpect(
        $report['delivery_identity'] === 'sha256:'.hash_file('sha256', $report['smoke_bundle']),
        'doctor reports the validated bundle identity',
    );
    $resultRoot = dirname(dirname($report['smoke_pdf']));
    $manifest = json_decode(
        (string) file_get_contents($resultRoot.'/input-manifest.json'),
        true,
        flags: JSON_THROW_ON_ERROR,
    );
    doctorExpect(
        array_column($manifest['entries'], 'path') === [
            'assets/doctor.css',
            'assets/doctor.woff2',
            'document.html',
        ],
        'doctor uses a canonical offline input closure',
    );
    doctorExpect(
        ($manifest['entries'][1]['sha256'] ?? null)
            === 'sha256:'.hash_file('sha256', dirname(__DIR__).'/resources/HasubiMono-Regular.woff2'),
        'doctor binds its licensed font bytes',
    );
    doctorExpect(
        (glob($root.'/.doctor-*') ?: []) === [],
        'doctor removes host-side staging without touching retained evidence',
    );

    putenv('PLIEGO_API2_RENDER_FAKE_MODE=failed');
    $renderFailure = doctorFailure($doctor, $root, 'offline smoke failed');
    doctorExpect(!str_contains($renderFailure->getMessage(), 'SSL_CERT_FILE'), 'ordinary render failure has no CA hint');
    putenv('PLIEGO_API2_RENDER_FAKE_MODE=tamper-pdf');
    doctorFailure($doctor, $root, 'does not match retained bytes');

    putenv('PLIEGO_API2_RENDER_FAKE_MODE=missing-ca');
    $caFailure = doctorFailure($doctor, $root, 'SSL_CERT_FILE');
    $caTransport = $caFailure->getPrevious();
    doctorExpect($caTransport instanceof TransportException, 'CA hint preserves the transport exception');
    doctorExpect($caTransport->exitCode === 1, 'CA startup failure retains its actual exit code');
    doctorExpect($caTransport->stdout === '', 'CA startup failure retains its raw stdout');
    doctorExpect(
        $caTransport->stderr === "thread 'ResourceManager' panicked at components/net/connector.rs:430:27:\n"
            .'Could not initialize platform certificate verifier: General("No CA certificates were loaded from the system")'."\n",
        'CA startup failure retains its complete raw stderr',
    );
    doctorExpect(
        $caTransport->getMessage() === 'Pliego returned an unsupported API 2 exit/stderr combination',
        'CA hint does not relax strict API 2 framing',
    );
    doctorExpect(!str_contains($caFailure->getMessage(), 'connector.rs'), 'doctor hint does not print the raw panic');

    foreach (['missing-ca-near-match', 'unrelated-startup-stderr'] as $mode) {
        putenv('PLIEGO_API2_RENDER_FAKE_MODE='.$mode);
        $unrelatedFailure = doctorFailure($doctor, $root, 'offline smoke failed');
        doctorExpect(!str_contains($unrelatedFailure->getMessage(), 'SSL_CERT_FILE'), 'unrecognized stderr has no CA hint');
        doctorExpect($unrelatedFailure->getPrevious() instanceof TransportException, 'unrecognized stderr remains a transport failure');
    }
    putenv('PLIEGO_API2_RENDER_FAKE_MODE');

    putenv('PLIEGO_API2_PROBE_FAKE_MODE=empty');
    doctorFailure($doctor, $root, 'compatible API 2 contract');
    putenv('PLIEGO_API2_PROBE_FAKE_MODE=invalid');
    doctorFailure($doctor, $root, 'compatible API 2 contract');
    putenv('PLIEGO_API2_PROBE_FAKE_MODE');

    doctorFailure(new Doctor([$root.'/missing-pliego']), $root, 'not found');
    $notExecutable = $root.'/not-executable.txt';
    file_put_contents($notExecutable, "not executable\n");
    doctorFailure(new Doctor([$notExecutable]), $root, 'not executable');

    $filesystemRoot = DIRECTORY_SEPARATOR === '\\'
        ? substr((string) realpath($root), 0, 3)
        : DIRECTORY_SEPARATOR;
    $rootFailure = doctorFailure($doctor, $filesystemRoot, 'filesystem root');
    doctorExpect(
        str_starts_with($rootFailure->getMessage(), 'Pliego doctor cannot initialize its configuration or work root:'),
        'unsafe work root is diagnosed before binary compatibility',
    );
    doctorExpect($rootFailure->getPrevious() instanceof InvalidArgumentException, 'unsafe root cause is preserved');
    $notDirectory = $root.'/not-a-directory';
    file_put_contents($notDirectory, "file\n");
    $directoryFailure = doctorFailure($doctor, $notDirectory, 'cannot create');
    doctorExpect(
        str_starts_with($directoryFailure->getMessage(), 'Pliego doctor cannot initialize its configuration or work root:'),
        'uncreatable work root is not diagnosed as an incompatible executable',
    );
    doctorExpect($directoryFailure->getPrevious() instanceof RuntimeException, 'work-root filesystem cause is preserved');
} finally {
    putenv('PLIEGO_API2_RENDER_FAKE_MODE');
    putenv('PLIEGO_API2_PROBE_FAKE_MODE');
}

echo "Pliego API 2 doctor focused self-test passed; evidence retained at {$root}\n";
