<?php
declare(strict_types=1);
require __DIR__.'/profile_selection_test.php';
use Pliego\Php\DocumentEngine;
use Pliego\Php\RenderOptions;
use Pliego\Php\Exception\TransportException;
use Pliego\Php\Exception\RenderFailedException;
use Pliego\Php\Internal\CanonicalJson;

$work = sys_get_temp_dir().DIRECTORY_SEPARATOR.'pliego-profile-evidence-'.bin2hex(random_bytes(4));
putenv('PLIEGO_API2_PROBE_FAKE_MODE=profile');
try {
    $engine = new DocumentEngine([PHP_BINARY, __DIR__.'/fake_profile_probe.php'], $work);
    $plain = $engine->render('<p>profile-null remains default</p>');
    expect($plain->metadata['conformance']['requested'] === null);
    $result = $engine->render('<p>contract-only</p>', new RenderOptions(profile: RenderOptions::PDFUA2_2024));
    expect(is_file($result->pdfPath));
    $deliveryRoot = dirname($result->pdfPath);
    $scene = CanonicalJson::decodeFrame(file_get_contents($deliveryRoot.'/scene.json'), 'synthetic scene');
    $semanticReference = $scene['semantic_layer']['resource'];
    $semanticBytes = file_get_contents($deliveryRoot.'/resources/'.substr($semanticReference, 7));
    $semantics = CanonicalJson::decodeFrame($semanticBytes, 'synthetic semantics');
    expect('sha256:'.hash('sha256', $semanticBytes) === $semanticReference);
    expect(CanonicalJson::encodeFrame($semantics, 'synthetic semantics') === $semanticBytes);
    $nodes = $semantics['document']['nodes'];
    expect($nodes[0]['role'] === ['type' => 'section']);
    expect($nodes[0]['items'] === [['type' => 'child', 'value' => 1]]);
    expect($nodes[1]['role'] === ['type' => 'paragraph'] && $nodes[1]['parent'] === 0);
    expect($nodes[2]['role'] === ['type' => 'link', 'target' => $scene['pages'][0]['operations'][1]['target']]);
    expect($nodes[2]['items'] === [
        ['type' => 'content', 'value' => ['page_index' => 0, 'operation_index' => 0]],
        ['type' => 'annotation', 'value' => ['page_index' => 0, 'operation_index' => 1]],
    ]);
    // The SDK transports the typed graph and verifies its resource closure. The
    // native model remains responsible for annotation ownership and semantics.
    foreach (['pdf','scene','semantics','engine','validator','jar','report','extra','requested','status',
        'semantic-bytes','semantic-noncanonical','semantic-extra'] as $tamper) {
        putenv('PLIEGO_PROFILE_TAMPER='.$tamper);
        try { $engine->render('<p>contract-only</p>', new RenderOptions(profile: RenderOptions::PDFUA2_2024)); throw new RuntimeException('tampered evidence accepted: '.$tamper); }
        catch (TransportException) { ++$checks; }
    }
    putenv('PLIEGO_PROFILE_TAMPER');
    putenv('PLIEGO_API2_RENDER_FAKE_MODE=failed');
    try { $engine->render('<p>failure</p>', new RenderOptions(profile: RenderOptions::PDFUA2_2024)); throw new RuntimeException('failure accepted'); }
    catch (RenderFailedException) { ++$checks; }
} finally { putenv('PLIEGO_API2_PROBE_FAKE_MODE'); putenv('PLIEGO_PROFILE_TAMPER'); putenv('PLIEGO_API2_RENDER_FAKE_MODE'); }
echo "PASS {$checks} total profile/evidence checks; fake backend is not semantic or veraPDF proof\n";
