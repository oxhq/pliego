<?php

declare(strict_types=1);

// Protocol fixture only; deliberately not a renderer.
$engine = ['name' => 'pliego', 'version' => 'test', 'api' => 2, 'source_commit' => 'fixture', 'runtime' => ['mode' => 'native', 'target' => 'fixture', 'binary_sha256' => 'sha256:'.str_repeat('a', 64), 'servo_base' => 'fixture']];
if (end($argv) === '--preview-contract-probe') {
    $json = json_encode(['schema' => 'pliego.preview-contract', 'version' => 1, 'engine' => $engine, 'request_version' => 1, 'result_version' => 1, 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96, 'job_root_transport' => 'cwd-preview-v1', 'request_max_bytes' => 1048576, 'input_max_bytes' => 134217728, 'page_max_count' => 100, 'page_max_pixels' => 4000000, 'total_max_pixels' => 100000000, 'output_max_bytes' => 67108864], JSON_UNESCAPED_SLASHES);
    if (in_array('--duplicate-probe', $argv, true)) {
        $json = '{"version":1,'.substr($json, 1);
    }
    echo $json."\n";
    exit;
}
if (end($argv) !== 'preview-api2') {
    exit(9);
}
if (in_array('--timeout', $argv, true)) {
    sleep(2);
}
if (in_array('--oversize', $argv, true)) {
    echo str_repeat('x', 1048577);
    exit;
}
if (in_array('--stderr', $argv, true)) {
    fwrite(STDERR, "fake preview diagnostic\n");
}
$request = stream_get_contents(STDIN);
$parsed = json_decode($request, true, flags: JSON_THROW_ON_ERROR);
$bundle = file_get_contents('input/bundle.json');
if ($parsed !== ['bundle_sha256' => 'sha256:'.hash('sha256', $bundle), 'schema' => 'pliego.preview-request', 'version' => 1]) {
    exit(8);
}
$descriptor = static fn (string $path, string $bytes, string $media): array => ['path' => $path, 'media_type' => $media, 'sha256' => 'sha256:'.hash('sha256', $bytes), 'bytes' => strlen($bytes)];
$manifest = json_decode($bundle, true, flags: JSON_THROW_ON_ERROR);
$source = ['bundle' => $descriptor('bundle.json', $bundle, 'application/vnd.pliego.bundle-manifest+json')];
foreach ($manifest['entries'] as $entry) {
    if ($entry['path'] === 'scene.json') {
        $source['scene'] = $entry;
    } if ($entry['path'] === 'document.pdf') {
        $source['pdf'] = $entry;
    }
}
mkdir('output');
$png = base64_decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jT9kAAAAASUVORK5CYII=');
file_put_contents('output/page-0001.png', $png);
$json = json_encode(['schema' => 'pliego.preview-result', 'version' => 1, 'engine' => $engine, 'source' => $source, 'renderer' => 'vello-cpu', 'scale' => 1, 'dpi' => 96, 'pages' => [$descriptor('output/page-0001.png', $png, 'image/png')]], JSON_UNESCAPED_SLASHES);
if (in_array('--duplicate-result', $argv, true)) {
    $json = '{"version":1,'.substr($json,1);
}
echo $json."\n";
