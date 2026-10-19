<?php

declare(strict_types=1);

/** @return array<string, mixed> */
function fakeApi2Engine(): array
{
    return [
        'name' => 'pliego',
        'version' => '0.3.3',
        'api' => 2,
        'source_commit' => str_repeat('1', 40),
        'runtime' => [
            'mode' => 'one-shot',
            'target' => 'x86_64-unknown-linux-gnu',
            'binary_sha256' => 'sha256:'.str_repeat('2', 64),
            'servo_base' => str_repeat('3', 40),
        ],
    ];
}

/** @param array<string, mixed> $value */
function fakeApi2Json(array $value): string
{
    return json_encode($value, JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
}

/** @return array{path: string, media_type: string, sha256: string, bytes: int} */
function fakeApi2Descriptor(string $root, string $path, string $mediaType): array
{
    $file = $root.DIRECTORY_SEPARATOR.str_replace('/', DIRECTORY_SEPARATOR, $path);
    $bytes = filesize($file);
    $sha256 = hash_file('sha256', $file);
    if (!is_int($bytes) || !is_string($sha256)) {
        throw new RuntimeException("cannot describe fake API 2 artifact {$file}");
    }

    return [
        'path' => $path,
        'media_type' => $mediaType,
        'sha256' => 'sha256:'.$sha256,
        'bytes' => $bytes,
    ];
}

if (($argv[1] ?? null) === '--contract-probe') {
    $probeMode = getenv('PLIEGO_API2_PROBE_FAKE_MODE') ?: 'available';
    if ($probeMode === 'invalid') {
        fwrite(STDOUT, "not json\n");
        exit(0);
    }
    fwrite(STDOUT, fakeApi2Json([
        'schema' => 'pliego.runtime-contract',
        'version' => 1,
        'engine' => fakeApi2Engine(),
        'contracts' => $probeMode === 'empty' ? [] : [[
            'api' => 2,
            'input_manifest' => ['schema' => 'pliego.input-manifest', 'version' => 1],
            'request' => ['schema' => 'pliego.render-request', 'version' => 1],
            'result' => ['schema' => 'pliego.render-result', 'version' => 1],
            'document_scene' => ['schema' => 'pliego.document-scene', 'version' => 2],
            'bundle_manifest' => ['schema' => 'pliego.bundle-manifest', 'version' => 1],
            'profiles' => $probeMode === 'profile'
                ? [['schema' => 'pliego.profile.pdfua2-2024', 'version' => 1]]
                : [],
        ]],
        'invocation' => [
            'request_transport' => 'stdin-single-json',
            'request_max_bytes' => 1_048_576,
            'job_root_transport' => 'cwd-v1',
            'input_manifest_max_bytes' => 16_777_216,
            'input_content_max_bytes' => 67_108_864,
            'result_transport' => 'stdout-single-json',
            'invocation_error_transport' => 'stderr-utf8-line',
            'transport_error_transport' => 'stderr-utf8-line',
            'success_exit_code' => 0,
            'failed_exit_code' => 1,
            'invocation_error_exit_code' => 64,
            'transport_error_exit_code' => 74,
        ],
    ]));
    exit(0);
}

if (($argv[1] ?? null) !== 'render-api2' || count($argv) !== 2) {
    fwrite(STDERR, "invalid fake API 2 command\n");
    exit(64);
}

$mode = getenv('PLIEGO_API2_RENDER_FAKE_MODE') ?: 'success';
if (in_array($mode, [
    'stdout-overflow',
    'stderr-overflow',
    'stdout-overflow-stall',
    'stderr-overflow-stall',
], true)) {
    $isStdout = str_starts_with($mode, 'stdout-');
    $stream = $isStdout ? STDOUT : STDERR;
    $bytes = str_repeat('x', ($isStdout ? 16_777_216 : 1_048_576) + 1);
    if (fwrite($stream, $bytes) !== strlen($bytes) || !fflush($stream)) {
        exit(75);
    }
    if (str_ends_with($mode, '-stall')) {
        sleep(5);
    }
    exit(0);
}
if ($mode === 'timeout') {
    sleep(3);
}
if ($mode === 'exit64') {
    fwrite(STDERR, "invalid API 2 fixture request\n");
    exit(64);
}
if ($mode === 'exit74') {
    fwrite(STDOUT, '{"schema":"pliego.render-');
    fwrite(STDERR, "pliego: API2_TRANSPORT_ERROR: fixture terminal write failed\n");
    exit(74);
}
if ($mode === 'malformed-exit74') {
    fwrite(STDERR, 'transport diagnostic without newline');
    exit(74);
}
if ($mode === 'missing-ca') {
    fwrite(
        STDERR,
        "thread 'ResourceManager' panicked at components/net/connector.rs:430:27:\n"
            .'Could not initialize platform certificate verifier: General("No CA certificates were loaded from the system")'."\n",
    );
    exit(1);
}
if ($mode === 'missing-ca-near-match') {
    fwrite(STDERR, "No CA certificates were loaded from the system\n");
    exit(1);
}
if ($mode === 'unrelated-startup-stderr') {
    fwrite(STDERR, "capture preparation failed closed [MultipleFullyActivePipelines]\n");
    exit(1);
}

$root = getcwd();
$stdin = stream_get_contents(STDIN);
$request = is_string($stdin) ? json_decode(trim($stdin), true) : null;
$topLevel = array_values(array_filter(
    scandir($root) ?: [],
    static fn (string $entry): bool => $entry !== '.' && $entry !== '..',
));
sort($topLevel, SORT_STRING);
if (
    !is_array($request)
    || $topLevel !== ['input', 'input-manifest.json']
    || isset($request['settlement']['limits']['post_readiness_resources'])
    || isset($request['settlement']['limits']['process_cpu_ms'])
    || !isset($request['settlement']['limits']['host_wall_ms'])
) {
    fwrite(STDERR, "invalid canonical API 2 fixture request\n");
    exit(64);
}

$manifestPath = $root.DIRECTORY_SEPARATOR.'input-manifest.json';
$manifestBytes = file_get_contents($manifestPath);
if (
    !is_string($manifestBytes)
    || ($request['input']['manifest']['bytes'] ?? null) !== strlen($manifestBytes)
    || ($request['input']['manifest']['sha256'] ?? null) !== 'sha256:'.hash('sha256', $manifestBytes)
) {
    fwrite(STDERR, "input manifest descriptor mismatch\n");
    exit(64);
}

$failed = $mode === 'failed';
$retention = $request['diagnostics']['retention'] ?? 'always';
$retainDiagnostics = $retention === 'always' || ($retention === 'on-failure' && $failed);
$diagnostics = ['retained' => false, 'artifacts' => []];
if ($retainDiagnostics) {
    $diagnosticsRoot = $root.DIRECTORY_SEPARATOR.'diagnostics';
    mkdir($diagnosticsRoot, 0700);
    $diagnosticName = $failed ? 'failure.json' : 'environment.json';
    file_put_contents(
        $diagnosticsRoot.DIRECTORY_SEPARATOR.$diagnosticName,
        fakeApi2Json($failed ? ['kind' => 'resource'] : ['runtime' => 'fake-api2']),
    );
    $diagnostics = [
        'retained' => true,
        'artifacts' => [fakeApi2Descriptor(
            $root,
            'diagnostics/'.$diagnosticName,
            'application/json',
        )],
    ];
}

$delivery = null;
if (!$failed) {
    $deliveryRoot = $root.DIRECTORY_SEPARATOR.'delivery';
    mkdir($deliveryRoot, 0700);
    file_put_contents($deliveryRoot.DIRECTORY_SEPARATOR.'document.pdf', "%PDF-1.7\n% fake api2\n");
    $requestedSize = $request['page']['size'];
    $pageSize = isset($requestedSize['name'])
        ? ['width' => 47_622, 'height' => 67_351]
        : [
            'width' => $requestedSize['width_app_units'],
            'height' => $requestedSize['height_app_units'],
        ];
    file_put_contents($deliveryRoot.DIRECTORY_SEPARATOR.'scene.json', fakeApi2Json([
        'schema' => 'pliego.document-scene',
        'version' => 2,
        'app_units_per_css_px' => 60,
        'request_page' => $request['page'],
        'semantic_layer' => null,
        'pages' => [[
            'number' => 1,
            'style_source' => 'request-defaults',
            'size_app_units' => $pageSize,
            'margins_app_units' => $request['page']['margins_app_units'],
            'operations' => [],
        ]],
    ]));
    $pdf = fakeApi2Descriptor($deliveryRoot, 'document.pdf', 'application/pdf');
    $scene = fakeApi2Descriptor(
        $deliveryRoot,
        'scene.json',
        'application/vnd.pliego.document-scene+json',
    );
    file_put_contents($deliveryRoot.DIRECTORY_SEPARATOR.'bundle.json', fakeApi2Json([
        'schema' => 'pliego.bundle-manifest',
        'version' => 1,
        'entries' => [$pdf, $scene],
    ]));
    $bundle = fakeApi2Descriptor(
        $deliveryRoot,
        'bundle.json',
        'application/vnd.pliego.bundle-manifest+json',
    );
    $delivery = ['pdf' => $pdf, 'scene' => $scene, 'bundle' => $bundle];

    if ($mode === 'tamper-pdf') {
        file_put_contents($deliveryRoot.DIRECTORY_SEPARATOR.'document.pdf', 'tampered', FILE_APPEND);
    } elseif ($mode === 'tamper-bundle') {
        file_put_contents($deliveryRoot.DIRECTORY_SEPARATOR.'bundle.json', "\n", FILE_APPEND);
    } elseif ($mode === 'extra-delivery') {
        file_put_contents($deliveryRoot.DIRECTORY_SEPARATOR.'extra.txt', 'unmanifested');
    }
}

$engine = fakeApi2Engine();
if ($mode === 'engine-mismatch') {
    $engine['version'] = '0.3.2';
}
$conformance = ['requested' => null, 'status' => 'not-requested', 'evidence' => null];
if ($request['profile'] !== null && $failed) {
    $conformance = ['requested'=>$request['profile'],'status'=>'failed','evidence'=>null];
}
if ($request['profile'] !== null && !$failed) {
    mkdir($deliveryRoot.'/resources', 0700);
    $profile = $request['profile'];
    // Synthetic transport fixture: matching wire references do not prove DOM
    // capture, font validity, a real PDF, or official conformance validation.
    $target = 'https://example.test/reports/2024';
    $fontBytes = "OTTO\0synthetic-profile-font";
    $fontHash = hash('sha256', $fontBytes);
    file_put_contents($deliveryRoot.'/resources/'.$fontHash, $fontBytes);
    $semanticDocument = [
        'schema' => 'pliego.document-semantics.pdfua2-2024',
        'version' => 1,
        'profile' => $profile,
        'document' => [
            'title' => 'Synthetic contract document', 'language' => 'en',
            'nodes' => [
                ['id' => 0, 'parent' => null, 'role' => ['type' => 'section'],
                    'items' => [['type' => 'child', 'value' => 1]]],
                ['id' => 1, 'parent' => 0, 'role' => ['type' => 'paragraph'],
                    'items' => [['type' => 'child', 'value' => 2]]],
                ['id' => 2, 'parent' => 1, 'role' => ['type' => 'link', 'target' => $target],
                    'items' => [
                        ['type' => 'content', 'value' => ['page_index' => 0, 'operation_index' => 0]],
                        ['type' => 'annotation', 'value' => ['page_index' => 0, 'operation_index' => 1]],
                    ]],
            ],
            'artifacts' => [],
        ],
    ];
    $semanticTamper = getenv('PLIEGO_PROFILE_TAMPER') ?: '';
    if ($semanticTamper === 'semantic-extra') { $semanticDocument['ignored'] = true; }
    $semanticBytes = $semanticTamper === 'semantic-noncanonical'
        ? json_encode($semanticDocument, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n"
        : fakeApi2Json($semanticDocument);
    $semanticHash = hash('sha256', $semanticBytes);
    file_put_contents($deliveryRoot.'/resources/'.$semanticHash, $semanticBytes);
    $ref = ['schema'=>'pliego.document-semantics.pdfua2-2024','version'=>1,'profile'=>$profile,'resource'=>'sha256:'.$semanticHash,'media_type'=>'application/vnd.pliego.document-semantics+json'];
    $sceneDoc = json_decode(file_get_contents($deliveryRoot.'/scene.json'), true, flags:JSON_THROW_ON_ERROR);
    $sceneDoc['semantic_layer'] = $ref;
    $sceneDoc['pages'][0]['operations'] = [
        ['type' => 'text', 'text' => 'Read',
            'font' => ['resource' => 'sha256:'.$fontHash, 'face_index' => 0,
                'variations' => [], 'synthetic_bold' => false],
            'font_size_app_units' => 720, 'color' => ['r' => 0, 'g' => 0, 'b' => 0, 'a' => 255],
            'glyphs' => [['id' => 1, 'x' => 2_880, 'y' => 3_600, 'advance' => 2_400,
                'text_range' => ['start' => 0, 'end' => 4]]]],
        ['type' => 'link', 'bounds' => ['x' => 2_880, 'y' => 2_880, 'width' => 2_400, 'height' => 720],
            'target' => $target],
    ];
    file_put_contents($deliveryRoot.'/scene.json', fakeApi2Json($sceneDoc));
    $scene = fakeApi2Descriptor($deliveryRoot, 'scene.json', 'application/vnd.pliego.document-scene+json');
    $validation = ['schema'=>'pliego.ua2-validation','version'=>1,'validator'=>'veraPDF','validator_version'=>'1.30.3','profile'=>'ua2','java_sha256'=>str_repeat('a',64),'jar_sha256'=>'19f6edd5c92841a38d9b3b018a555b7ba173b13e4e0d29edecc232e5ba6c1d70','pdf_sha256'=>substr($pdf['sha256'],7),'pdf_bytes'=>$pdf['bytes'],'report'=>['passed_rules'=>1728,'passed_checks'=>300]];
    $evidence = ['schema'=>'pliego.conformance-evidence.pdfua2-2024','version'=>1,'profile'=>$profile,'pdf_sha256'=>$pdf['sha256'],'scene_sha256'=>$scene['sha256'],'semantics_sha256'=>'sha256:'.$semanticHash,'engine'=>$engine,'validation'=>$validation];
    $tamper = getenv('PLIEGO_PROFILE_TAMPER') ?: '';
    if ($tamper === 'pdf') { $evidence['pdf_sha256'] = 'sha256:'.str_repeat('0',64); }
    if ($tamper === 'scene') { $evidence['scene_sha256'] = 'sha256:'.str_repeat('0',64); }
    if ($tamper === 'semantics') { $evidence['semantics_sha256'] = 'sha256:'.str_repeat('0',64); }
    if ($tamper === 'engine') { $evidence['engine']['version'] = 'wrong'; }
    if ($tamper === 'validator') { $evidence['validation']['validator'] = 'fake'; }
    if ($tamper === 'jar') { $evidence['validation']['jar_sha256'] = str_repeat('0',64); }
    if ($tamper === 'report') { $evidence['validation']['report']['passed_checks'] = 0; }
    if ($tamper === 'extra') { $evidence['validation']['ignored'] = true; }
    $evidenceBytes = fakeApi2Json($evidence);
    $evidenceHash = hash('sha256', $evidenceBytes);
    file_put_contents($deliveryRoot.'/resources/'.$evidenceHash, $evidenceBytes);
    $evidenceRef = ['schema'=>'pliego.conformance-evidence.pdfua2-2024','version'=>1,'profile'=>$profile,'resource'=>'sha256:'.$evidenceHash,'media_type'=>'application/vnd.pliego.conformance-evidence+json'];
    $entries = [$pdf, $scene, fakeApi2Descriptor($deliveryRoot,'resources/'.$semanticHash,$ref['media_type']),fakeApi2Descriptor($deliveryRoot,'resources/'.$evidenceHash,$evidenceRef['media_type']),fakeApi2Descriptor($deliveryRoot,'resources/'.$fontHash,'application/octet-stream')];
    usort($entries, static fn($a,$b)=>strcmp($a['path'],$b['path']));
    file_put_contents($deliveryRoot.'/bundle.json', fakeApi2Json(['schema'=>'pliego.bundle-manifest','version'=>1,'entries'=>$entries]));
    $delivery = ['pdf'=>$pdf,'scene'=>$scene,'bundle'=>fakeApi2Descriptor($deliveryRoot,'bundle.json','application/vnd.pliego.bundle-manifest+json')];
    $conformance = ['requested'=>$profile,'status'=>'satisfied','evidence'=>$evidenceRef];
    if ($semanticTamper === 'semantic-bytes') { file_put_contents($deliveryRoot.'/resources/'.$semanticHash, ' ', FILE_APPEND); }
    if ($tamper === 'requested') { $conformance['requested'] = null; }
    if ($tamper === 'status') { $conformance['status'] = 'not-requested'; }
}
$result = [
    'schema' => 'pliego.render-result',
    'version' => 1,
    'api' => 2,
    'status' => $failed ? 'failed' : 'success',
    'request' => $request,
    'engine' => $engine,
    'delivery' => $delivery,
    'conformance' => $conformance,
    'diagnostics' => $diagnostics,
    'error' => $failed ? ['kind' => 'resource'] : null,
];
if ($mode === 'unknown-result-member') {
    $result['pid'] = getmypid();
}

if ($mode === 'noncanonical-result') {
    fwrite(STDOUT, json_encode($result, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES)."\n");
} else {
    fwrite(STDOUT, fakeApi2Json($result));
}
if ($mode === 'stderr-success') {
    fwrite(STDERR, "unexpected render diagnostic\n");
}
exit($mode === 'wrong-exit' ? 2 : ($failed ? 1 : 0));
