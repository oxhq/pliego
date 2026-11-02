<?php

declare(strict_types=1);

namespace Pliego\Laravel\Console;

use Illuminate\Console\Command;
use Pliego\Laravel\ManagedRuntime;
use Pliego\Php\Doctor;
use Pliego\Php\SupportBundle;
use Symfony\Component\Console\Output\OutputInterface;
use Throwable;

final class DoctorCommand extends Command
{
    protected $signature = 'pliego:doctor {--json : Write one machine-readable diagnostic report} {--support-bundle : Write PHP, runtime and offline-smoke diagnostics as JSON}';

    protected $description = 'Check the Pliego binary, work root, and one offline render';

    public function handle(ManagedRuntime $runtime): int
    {
        $json = (bool) $this->option('json');
        $support = (bool) $this->option('support-bundle');
        try {
            $doctor = new Doctor(
                [$runtime->binary()],
                (int) config('pliego.timeout_seconds'),
            );
            if ($support) {
                $bundle = SupportBundle::collect($doctor, (string) config('pliego.work_dir'));
                $this->writeSupportBundle($bundle);

                return $bundle['status'] === 'passed' ? self::SUCCESS : self::FAILURE;
            }
            $report = $doctor->run((string) config('pliego.work_dir'));
        } catch (Throwable $error) {
            if ($support) {
                $this->writeSupportBundle(SupportBundle::failure($error));
            } elseif ($json) {
                $this->writeJson('failed', null, $error->getMessage());
            } else {
                $this->error($error->getMessage());
            }

            return self::FAILURE;
        }

        if ($json) {
            $this->writeJson('passed', $report, null);

            return self::SUCCESS;
        }

        $this->info("Pliego {$report['version']}: {$report['binary']}");
        $this->info("API: {$report['api_version']}");
        $this->info("Platform: {$report['platform']}");
        $this->info("Writable work root: {$report['work_root']}");
        $this->info("Offline smoke PDF: {$report['smoke_pdf']}");
        $this->info("Offline smoke scene: {$report['smoke_scene']}");
        $this->info("Offline smoke bundle: {$report['smoke_bundle']}");
        $this->info("Delivery identity: {$report['delivery_identity']}");

        return self::SUCCESS;
    }

    /** @param array<string, mixed> $bundle */
    private function writeSupportBundle(array $bundle): void
    {
        $this->output->writeln(json_encode($bundle,
            JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE | JSON_THROW_ON_ERROR,
        ), OutputInterface::OUTPUT_RAW);
    }

    /** @param array<string, mixed>|null $report */
    private function writeJson(string $status, ?array $report, ?string $message): void
    {
        $this->output->writeln(json_encode([
            'schema' => 'pliego.doctor-report',
            'version' => 1,
            'status' => $status,
            'report' => $report,
            'error' => $message === null ? null : ['message' => $message],
        ], JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE | JSON_THROW_ON_ERROR), OutputInterface::OUTPUT_RAW);
    }
}
