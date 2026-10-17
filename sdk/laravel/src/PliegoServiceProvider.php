<?php

declare(strict_types=1);

namespace Pliego\Laravel;

use Illuminate\Contracts\View\Factory as ViewFactory;
use Illuminate\Http\Client\Factory as HttpFactory;
use Illuminate\Queue\Events\JobTimedOut;
use Illuminate\Queue\Events\WorkerStopping;
use Illuminate\Support\ServiceProvider;
use Pliego\Laravel\Console\DoctorCommand;
use Pliego\Laravel\Console\InstallCommand;
use Pliego\Laravel\Console\PruneCommand;
use Pliego\Php\DocumentEngine;
use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\Internal\NativeProcesses;
use Pliego\Php\PreviewEngine;
use Pliego\Php\RenderOptions;
use RuntimeException;

final class PliegoServiceProvider extends ServiceProvider
{
    public function boot(): void
    {
        foreach ([JobTimedOut::class, WorkerStopping::class] as $event) {
            $this->app['events']->listen($event, static function (): void {
                NativeProcesses::cancelOwned();
            });
        }
        if ($this->app->runningInConsole()) {
            $this->commands([InstallCommand::class, DoctorCommand::class, PruneCommand::class]);
        }
    }

    public function register(): void
    {
        $this->mergeConfigFrom(dirname(__DIR__).'/config/pliego.php', 'pliego');

        $this->app->singleton(ManagedRuntime::class, function ($app): ManagedRuntime {
            $override = $app['config']->get('pliego.binary');

            return new ManagedRuntime(
                (string) $app['config']->get('pliego.runtime_dir'),
                dirname(__DIR__).'/resources/runtimes.json',
                $app->make(HttpFactory::class),
                is_string($override) ? $override : null,
            );
        });
        $this->app->singleton(DocumentEngine::class, function ($app): DocumentEngine {
            $runtimeStartedAt = hrtime(true);
            $binary = $app->make(ManagedRuntime::class)->binary();

            return new DocumentEngine(
                [$binary],
                (string) $app['config']->get('pliego.work_dir'),
                timeoutSeconds: (int) $app['config']->get('pliego.timeout_seconds'),
                runtimeResolutionNanoseconds: (int) (hrtime(true) - $runtimeStartedAt),
            );
        });
        $this->app->singleton(PreviewEngine::class, function ($app): PreviewEngine {
            $path = (string) $app['config']->get('pliego.preview_work_dir');
            if ($path === '' || str_contains($path, "\0")
                || preg_match('~^(?:/|[A-Za-z]:[/\\\\]|\\\\\\\\)~', $path) !== 1
                || is_link($path) || is_link(rtrim($path, '/\\'))
            ) {
                throw new RuntimeException('Pliego preview work directory must be absolute and non-symlink');
            }
            if (! file_exists($path)) {
                // Do not change permissions on an existing application directory.
                // The application provisions the parent; jobs use the SDK's
                // exclusive owner-private root policy, including Windows ACLs.
                Api2InputJob::createPrivateRuntimeRoot($path);
            }
            $root = realpath($path);
            if ($root === false || ! is_dir($root) || dirname($root) === $root || ! is_writable($root)
                || (PHP_OS_FAMILY !== 'Windows' && (fileperms($root) & 0077) !== 0)
            ) {
                throw new RuntimeException('Pliego preview work directory must be private and writable');
            }

            return new PreviewEngine(
                [$app->make(ManagedRuntime::class)->binary()],
                $root,
                (int) $app['config']->get('pliego.preview_timeout_seconds'),
            );
        });
        $this->app->singleton(DocumentFactory::class, function ($app): DocumentFactory {
            $defaultStorageDisk = $app['config']->get('filesystems.default');

            return new DocumentFactory(
                $app->make(ViewFactory::class),
                $app->make(DocumentEngine::class),
                new RenderOptions(
                    locale: (string) $app['config']->get('pliego.locale'),
                    timezone: (string) $app['config']->get('pliego.timezone'),
                    pageSize: (string) $app['config']->get('pliego.page_size'),
                    pageMargins: (string) $app['config']->get('pliego.page_margins'),
                ),
                $app->make('filesystem'),
                is_string($defaultStorageDisk) ? $defaultStorageDisk : null,
                static fn (): PreviewEngine => $app->make(PreviewEngine::class),
            );
        });
    }
}
