<?php

declare(strict_types=1);

namespace Pliego\Laravel\Console;

use Illuminate\Console\Command;
use Pliego\Laravel\ManagedRuntime;
use Throwable;

final class InstallCommand extends Command
{
    protected $signature = 'pliego:install
        {--archive= : Use this local archive, verified against the bundled release manifest}
        {--verify : Verify an existing managed installation without downloading}';

    protected $description = 'Install the verified native Pliego runtime for this platform';

    public function handle(ManagedRuntime $runtime): int
    {
        try {
            $archive = $this->option('archive');
            $verify = (bool) $this->option('verify');
            if ($archive !== null && ! is_string($archive)) {
                throw new \RuntimeException('The local Pliego archive option must be a file path.');
            }
            if ($verify && $archive !== null) {
                throw new \RuntimeException('Use --verify or --archive, not both.');
            }
            $binary = $verify ? $runtime->verify() : $runtime->install(archivePath: $archive);
        } catch (Throwable $error) {
            $this->error($error->getMessage());

            return self::FAILURE;
        }

        $action = $verify ? 'verified' : 'installed';
        $this->info("Pliego {$runtime->version()} {$action}: {$binary}");

        return self::SUCCESS;
    }
}
