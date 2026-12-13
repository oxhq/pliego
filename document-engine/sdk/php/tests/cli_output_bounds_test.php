<?php

declare(strict_types=1);

use Pliego\Php\CliRenderer;
use Pliego\Php\Exception\EngineRenderException;
use Pliego\Php\JobRetention;
use Pliego\Php\RenderResult;

require dirname(__DIR__).'/vendor/autoload.php';

function cliBoundsExpect(bool $condition, string $message): void
{
    if (!$condition) {
        throw new RuntimeException($message);
    }
}

function cliBoundsRender(CliRenderer $renderer, string $root, string $name, string $html): RenderResult
{
    $job = $root.'/'.$name;
    mkdir($job, 0700);

    return $renderer->render(
        $html,
        $job.'/input',
        $job.'/document.pdf',
        $job.'/artifacts',
        assets: ['assets/test.txt' => $root.'/asset.txt'],
    );
}

// Exercise capture and noisy-line parsing under a modest, per-process PHP budget.
cliBoundsExpect(ini_set('memory_limit', '64M') !== false, 'the parser memory budget can be set');
$root = sys_get_temp_dir().'/pliego-cli-bounds-'.getmypid().'-'.bin2hex(random_bytes(4));
mkdir($root, 0700);
file_put_contents($root.'/asset.txt', "rooted asset\n");
$renderer = new CliRenderer([PHP_BINARY, __DIR__.'/fake_pliego.php'], timeoutSeconds: 1);

foreach (['stdout' => 16_777_216, 'stderr' => 1_048_576] as $stream => $maximum) {
    foreach (['finite', 'stall'] as $behavior) {
        $name = "{$stream}-{$behavior}";
        $marker = 'CLI_'.strtoupper($stream).'_OVERFLOW'.($behavior === 'stall' ? '_STALL' : '');
        $streamsBefore = count(get_resources('stream'));
        $started = hrtime(true);
        try {
            cliBoundsRender($renderer, $root, $name, $marker);
            throw new RuntimeException("{$name} returned a successful RenderResult");
        } catch (EngineRenderException $error) {
            cliBoundsExpect($error->errorCode === 'PLIEGO_PROCESS_FAILED', "{$name} retains the existing error code");
            cliBoundsExpect(
                $error->getMessage() === "Pliego render {$stream} exceeded the SDK output transport limit of {$maximum} bytes",
                "{$name} identifies the breached stream limit before timeout or metadata parsing",
            );
            cliBoundsExpect(
                strlen($error->stderr) === ($stream === 'stderr' ? $maximum : 0),
                "{$name} retains bounded stderr",
            );
            cliBoundsExpect($error->jobPath === $root.'/'.$name, "{$name} retains its job identity");
            cliBoundsExpect(
                trim((string) file_get_contents($error->jobPath.'/'.JobRetention::STATUS_FILE)) === 'failure',
                "{$name} marks its retained job failed",
            );
            cliBoundsExpect(
                ($error->bridgeTimings['schema'] ?? null) === 'pliego.php-bridge-timings'
                    && ($error->bridgeTimings['version'] ?? null) === 1
                    && ($error->bridgeTimings['diagnostics']['retained'] ?? false) === true,
                "{$name} retains API 1 bridge timing diagnostics",
            );
            cliBoundsExpect(
                ($error->bridgeTimings['unavailable']['native_engine'] ?? null) === 'engine-total-not-reported',
                "{$name} does not trust metadata from oversized output",
            );
            cliBoundsExpect(hrtime(true) - $started < 3_000_000_000, "{$name} closes its child promptly");
            cliBoundsExpect(
                is_file($error->jobPath.'/document.pdf') === ($behavior === 'finite'),
                "{$name} preserves already published evidence without claiming rollback",
            );
        }
        cliBoundsExpect(count(get_resources('stream')) === $streamsBefore, "{$name} closes transport streams");
        $recovered = cliBoundsRender($renderer, $root, $name.'-recovery', '<p>recovered</p>');
        cliBoundsExpect(str_starts_with($recovered->bytes(), '%PDF-'), "{$name} permits the next render");
    }
}

foreach ([
    'stdout-at-limit' => 'CLI_STDOUT_AT_LIMIT',
    'stderr-at-limit' => 'FILL_STDERR',
    'many-noise-lines' => 'CLI_MANY_NOISE_LINES',
] as $name => $html) {
    $streamsBefore = count(get_resources('stream'));
    $result = cliBoundsRender($renderer, $root, $name, $html);
    cliBoundsExpect(str_starts_with($result->bytes(), '%PDF-'), "{$name} preserves successful API 1 output");
    cliBoundsExpect(count(get_resources('stream')) === $streamsBefore, "{$name} closes transport streams");
}

$parser = new ReflectionMethod(CliRenderer::class, 'lastJsonObject');
foreach (["\r\n", "\n", "\v", "\f", "\r", "\x85"] as $separator) {
    cliBoundsExpect(
        $parser->invoke($renderer, '{"old":1}'.$separator.'[2,3]'.$separator.'42'.$separator.'noise') === [2, 3],
        'API 1 preserves the old byte-based regex line separators and ignores scalar/noisy tails',
    );
}
foreach ([
    ['{"old":1}' ."\n".'[]', []],
    ['{"old":1}' ."\n".'{}', []],
    ["\0\t ".'{"trimmed":1}'."\0", ['trimmed' => 1]],
    ['{"old":1}'."\n\0".'{"new":2}'."\nnoise", ['old' => 1]],
    ['{"old":1}'."\u{2028}".'{"new":2}', []],
    ['{"old":1}'."\u{2029}".'{"new":2}', []],
] as [$stdout, $expected]) {
    cliBoundsExpect($parser->invoke($renderer, $stdout) === $expected, 'API 1 preserves last-array and trim semantics');
}

echo "Pliego legacy CLI output bounds self-test passed under 64 MiB; evidence retained at {$root}\n";
