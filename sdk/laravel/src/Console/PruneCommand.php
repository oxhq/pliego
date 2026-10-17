<?php

declare(strict_types=1);

namespace Pliego\Laravel\Console;

use Illuminate\Console\Command;
use InvalidArgumentException;
use Pliego\Php\JobRetention;
use Pliego\Php\PreviewRetention;
use RuntimeException;

final class PruneCommand extends Command
{
    protected $signature = 'pliego:prune {--dry-run : Report eligible jobs without deleting them} {--previews-only : Preserve document jobs and prune only enrolled previews}';

    protected $description = 'Delete expired retained Pliego jobs';

    public function handle(): int
    {
        try {
            $result = $this->option('previews-only')
                ? ['jobs' => 0, 'success_jobs' => 0, 'failure_jobs' => 0, 'bytes' => 0]
                : (new JobRetention)->prune(
                (string) config('pliego.work_dir'),
                (int) config('pliego.success_retention_seconds'),
                (int) config('pliego.failure_retention_seconds'),
                (bool) $this->option('dry-run'),
            );
            $previewRoot = (string) config('pliego.preview_work_dir');
            $previews = file_exists($previewRoot) || is_link($previewRoot)
                ? (new PreviewRetention)->prune(
                    $previewRoot,
                    (int) config('pliego.preview_success_retention_seconds', 86400),
                    (int) config('pliego.preview_failure_retention_seconds', 604800),
                    (bool) $this->option('dry-run'),
                )
                : ['jobs' => 0, 'success_jobs' => 0, 'failure_jobs' => 0, 'bytes' => 0, 'busy' => false];
        } catch (InvalidArgumentException|RuntimeException $error) {
            $this->error($error->getMessage());

            return self::FAILURE;
        }

        $action = $this->option('dry-run') ? 'Would prune' : 'Pruned';
        $this->info(sprintf(
            '%s %d jobs (%d successful, %d failed), %d bytes.',
            $action,
            $result['jobs'],
            $result['success_jobs'],
            $result['failure_jobs'],
            $result['bytes'],
        ));
        $this->info(sprintf(
            '%s %d previews (%d successful, %d incomplete or failed), %d bytes.',
            $action,
            $previews['jobs'],
            $previews['success_jobs'],
            $previews['failure_jobs'],
            $previews['bytes'],
        ));
        if ($previews['busy']) {
            $this->warn('Preview cleanup skipped while generation or reading is active; retry on the next scheduled prune.');
        }

        return self::SUCCESS;
    }
}
