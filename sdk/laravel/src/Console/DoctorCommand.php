<?php

declare(strict_types=1);

namespace Pliego\Laravel\Console;

use Illuminate\Console\Command;
use Pliego\Laravel\ManagedRuntime;
use Pliego\Php\Doctor;
use Symfony\Component\Console\Output\OutputInterface;
use Throwable;

final class DoctorCommand extends Command
{
    protected $signature = 'pliego:doctor {--json : Write one machine-readable diagnostic report}';

    protected $description = 'Check the Pliego binary, work root, and one offline render';

    public function handle(ManagedRuntime $runtime): int
    {
        $json = (bool) $this->option('json');
        try {
            $report = (new Doctor(
                [$runtime->binary()],
                (int) config('pliego.timeout_seconds'),
            ))->run((string) config('pliego.work_dir'));
        } catch (Throwable $error) {
            if ($json) {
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
