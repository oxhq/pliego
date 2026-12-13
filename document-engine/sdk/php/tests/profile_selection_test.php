<?php
declare(strict_types=1);

$sdkRoot = dirname(__DIR__);
$sourceSdk = is_file($sdkRoot.'/tests/fake_api2.php') ? $sdkRoot : dirname($sdkRoot, 4).'/pliego-fixture-security-001/sdk/php';
spl_autoload_register(static function (string $class) use ($sdkRoot, $sourceSdk): void {
    $prefix = 'Pliego\\Php\\';
    if (str_starts_with($class, $prefix)) {
        $path = $sdkRoot.'/src/'.str_replace('\\', '/', substr($class, strlen($prefix))).'.php';
        if (!is_file($path)) { $path = $sourceSdk.'/src/'.str_replace('\\', '/', substr($class, strlen($prefix))).'.php'; }
        if (is_file($path)) { require $path; }
    }
}, true, true);

use Pliego\Php\RenderOptions;
use Pliego\Php\CliRenderer;
use Pliego\Php\DocumentEngine;
use Pliego\Php\Exception\UnsupportedContractException;

$checks = 0;
function expect(bool $value): void { global $checks; if (!$value) { throw new RuntimeException('assertion failed'); } ++$checks; }
expect((new RenderOptions())->profile === null);
expect((new RenderOptions(profile: RenderOptions::PDFUA2_2024))->profile === RenderOptions::PDFUA2_2024);
foreach ([[], ['schema'=>'pliego.profile.pdfua2-2024','version'=>2], ['schema'=>'pliego.profile.pdfua1','version'=>1], ['schema'=>'pliego.profile.pdfua2-2024','version'=>1,'extra'=>true]] as $bad) {
    try { new RenderOptions(profile: $bad); throw new RuntimeException('invalid profile accepted'); }
    catch (InvalidArgumentException) { ++$checks; }
}
$selected = new RenderOptions(profile: RenderOptions::PDFUA2_2024);
try { (new CliRenderer(['does-not-exist']))->render('', '', '', '', $selected); throw new RuntimeException('API1 accepted profile'); }
catch (InvalidArgumentException $e) { expect(str_contains($e->getMessage(), 'API 1')); }
$root = sys_get_temp_dir().'/pliego-profile-selection-'.bin2hex(random_bytes(6));
$engine = new DocumentEngine([PHP_BINARY, $sourceSdk.'/tests/fake_api2.php'], $root);
try { $engine->render('<p>test</p>', $selected); throw new RuntimeException('unadvertised profile accepted'); }
catch (UnsupportedContractException) { ++$checks; }
expect(!is_dir($root) || count(scandir($root)) === 2);
if (is_dir($root)) { rmdir($root); }
putenv('PLIEGO_API2_PROBE_FAKE_MODE=profile');
try {
    $profileEngine = new DocumentEngine([PHP_BINARY, __DIR__.'/fake_profile_probe.php'], $root);
    $contract = $profileEngine->contract();
    expect($contract->select(DocumentEngine::requiredProtocol(), RenderOptions::PDFUA2_2024) !== null);
    expect($contract->select(DocumentEngine::requiredProtocol())['profile'] === null);
} finally { putenv('PLIEGO_API2_PROBE_FAKE_MODE'); if (is_dir($root)) { rmdir($root); } }
echo "PASS {$checks} profile selection checks (fake probe; no native render)\n";
