<?php

declare(strict_types=1);

// Protocol fixture only: its colored pixels are not rendering-fidelity evidence.
$engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
$sorted = static function (array $value) use (&$sorted): array {
    foreach ($value as &$item) {
        if (is_array($item)) {
            $item = $sorted($item);
        }
    }
    unset($item);
    if (! array_is_list($value)) {
        ksort($value);
    }

    return $value;
};
$frame = static fn (array $value): string => json_encode($sorted($value), JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
if (end($argv) === '--preview-resolution-contract-probe') {
    $probe = ['schema' => 'pliego.preview-resolution-contract', 'version' => 1, 'engine' => $engine, 'request_version' => 1, 'result_version' => 1, 'renderer' => 'vello-cpu', 'scale_min' => 1, 'scale_max' => 4, 'dpi_per_scale' => 96, 'job_root_transport' => 'cwd-preview-resolution-v1', 'request_max_bytes' => 1048576, 'input_max_bytes' => 134217728, 'page_max_count' => 100, 'page_max_pixels' => 16000000, 'output_max_bytes' => 67108864, 'raster_estimate_max_bytes' => 536870912];
    if (in_array('--wrong-probe', $argv, true)) {
        $probe['scale_max'] = 8;
    }
    $json = $frame($probe);
    echo in_array('--duplicate-probe', $argv, true) ? '{"version":1,'.substr($json, 1) : $json;
    exit;
}
if (end($argv) !== 'preview-resolution-api2') {
    exit(9);
}
foreach ($argv as $argument) {
    if (str_starts_with($argument, '--log=')) {
        file_put_contents(substr($argument, 6), "native-resolution\n", FILE_APPEND | LOCK_EX);
    }
}
if (in_array('--timeout', $argv, true)) {
    sleep(2);
}
if (in_array('--stderr', $argv, true)) {
    fwrite(STDERR, "fixture diagnostic\n");
}
$input = stream_get_contents(STDIN);
$request = json_decode($input, true, flags: JSON_THROW_ON_ERROR);
$bundle = file_get_contents('input/bundle.json');
if (array_keys($request) !== ['bundle_sha256', 'page', 'scale', 'schema', 'version'] || $request['bundle_sha256'] !== 'sha256:'.hash('sha256', $bundle) || $request['schema'] !== 'pliego.preview-resolution-request' || $request['version'] !== 1 || json_encode($request, JSON_UNESCAPED_SLASHES) !== $input) {
    exit(8);
}
$descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
$manifest = json_decode($bundle, true, flags: JSON_THROW_ON_ERROR);
$source = ['bundle' => $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json')];
foreach ($manifest['entries'] as $entry) {
    if ($entry['path'] === 'scene.json') {
        $source['scene'] = $entry;
    }
    if ($entry['path'] === 'document.pdf') {
        $source['pdf'] = $entry;
    }
}
$scene = json_decode(file_get_contents('input/scene.json'), true, flags: JSON_THROW_ON_ERROR);
$geometry = $scene['pages'][$request['page'] - 1]['size_app_units'];
$width = intdiv($geometry['width'] * $request['scale'] + 59, 60);
$height = intdiv($geometry['height'] * $request['scale'] + 59, 60);
$chunk = static fn (string $type, string $bytes): string => pack('N', strlen($bytes)).$type.$bytes.pack('N', crc32($type.$bytes));
$rows = str_repeat("\0".str_repeat("\x40\x80\xc0\xff", $width), $height);
$png = "\x89PNG\r\n\x1a\n".$chunk('IHDR', pack('NNCCCCC', $width, $height, 8, 6, 0, 0, 0)).$chunk('IDAT', gzcompress($rows)).$chunk('IEND', '');
mkdir('output');
$path = sprintf('output/page-%04d.png', $request['page']);
file_put_contents($path, $png);
$result = ['schema' => 'pliego.preview-resolution-result', 'version' => 1, 'engine' => $engine, 'source' => $source, 'renderer' => 'vello-cpu', 'page' => $request['page'], 'scale' => $request['scale'], 'dpi' => 96 * $request['scale'], 'width' => $width, 'height' => $height, 'output' => $descriptor($path, $png, 'image/png')];
if (in_array('--wrong-dimensions', $argv, true)) {
    $result['width']++;
}
if (in_array('--wrong-generation', $argv, true)) {
    $result['source']['bundle']['sha256'] = 'sha256:'.str_repeat('f', 64);
}
if (in_array('--wrong-page', $argv, true)) {
    $result['page']++;
}
if (in_array('--extra-output', $argv, true)) {
    file_put_contents('output/uninventoried.png', $png);
}
$json = $frame($result);
echo in_array('--duplicate-result', $argv, true) ? '{"version":1,'.substr($json, 1) : $json;
