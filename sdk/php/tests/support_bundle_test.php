<?php

declare(strict_types=1);

use Pliego\Php\Doctor;
use Pliego\Php\SupportBundle;

$autoload = getenv('PLIEGO_TEST_AUTOLOAD');
require is_string($autoload) && $autoload !== '' ? $autoload : dirname(__DIR__).'/vendor/autoload.php';

function supportExpect(bool $condition, string $message): void
{
    if (!$condition) { throw new RuntimeException($message); }
}

$root = sys_get_temp_dir().'/pliego-support-'.bin2hex(random_bytes(8));
mkdir($root, 0700);
putenv('PLIEGO_SUPPORT_TEST_SECRET=private-test-value-never-export');
$bundle = SupportBundle::collect(new Doctor([PHP_BINARY, __DIR__.'/fake_api2.php'], 3), $root);
supportExpect($bundle['schema'] === 'pliego.support-bundle' && $bundle['version'] === 1, 'Versioned support report');
supportExpect($bundle['status'] === 'passed' && $bundle['error'] === null, 'Real doctor transaction supplies success');
supportExpect($bundle['doctor']['engine']['version'] === '0.3.3', 'Probed engine identity is retained');
supportExpect($bundle['environment']['php_version'] === PHP_VERSION, 'Actual PHP version retained');
$json = json_encode($bundle, JSON_THROW_ON_ERROR);
supportExpect(!str_contains($json, 'private-test-value-never-export'), 'Environment values are not exported');
supportExpect(!str_contains($json, '%PDF-') && !str_contains($json, '<html'), 'Document bytes are not exported');
$failure = SupportBundle::collect(new Doctor([$root.'/missing-pliego'], 3), $root);
supportExpect($failure['status'] === 'failed' && $failure['doctor'] === null, 'Failure cannot become successful smoke');
supportExpect(is_string($failure['error']['message']) && $failure['error']['message'] !== '', 'Actionable error retained');
$bounded = SupportBundle::failure(new RuntimeException(str_repeat('x', 10000)));
supportExpect(strlen($bounded['error']['message']) === 4096, 'Unbounded diagnostic output is not copied');
putenv('PLIEGO_SUPPORT_TEST_SECRET');
$files = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::CHILD_FIRST);
foreach ($files as $file) {
    $file->isDir() && !$file->isLink() ? rmdir($file->getPathname()) : unlink($file->getPathname());
}
rmdir($root);
echo "Support bundle checks passed; one fake API2 doctor transaction, no native runtime.\n";
