<?php

/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

declare(strict_types=1);

use Pliego\Php\Internal\Api2InputJob;

function absoluteLocalPath(string $path): bool
{
    if ($path === '' || str_contains($path, "\0")) {
        return false;
    }
    if (PHP_OS_FAMILY !== 'Windows') {
        return $path[0] === '/';
    }
    return strlen($path) >= 3 && ctype_alpha($path[0]) && $path[1] === ':'
        && ($path[2] === '\\' || $path[2] === '/');
}

$bufferLevel = ob_get_level();
ob_start();
try {
    if ($argc !== 3) {
        throw new InvalidArgumentException('usage: php create_private_job.php ABSOLUTE_AUTOLOAD ABSOLUTE_FRESH_JOB');
    }
    $autoload = $argv[1];
    $jobPath = $argv[2];
    if (!absoluteLocalPath($autoload) || !is_file($autoload) || is_link($autoload)) {
        throw new InvalidArgumentException('autoload must be an absolute plain local file');
    }
    if (!absoluteLocalPath($jobPath)) {
        throw new InvalidArgumentException('job must be an absolute local path');
    }
    require $autoload;
    $sdkFile = (new ReflectionClass(Api2InputJob::class))->getFileName();
    if (!is_string($sdkFile) || !is_file($sdkFile) || is_link($sdkFile)) {
        throw new RuntimeException('cannot identify the loaded Api2InputJob source');
    }
    $sdkHash = hash_file('sha256', $sdkFile);
    if (!is_string($sdkHash)) {
        throw new RuntimeException('cannot hash the loaded Api2InputJob source');
    }
    $receipt = json_encode([
        'schema' => 'pliego.preview-resolution-private-job',
        'version' => 1,
        'status' => 'success',
        'job_path' => $jobPath,
        'sdk_file' => $sdkFile,
        'sdk_sha256' => 'sha256:'.$sdkHash,
    ], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES);
    Api2InputJob::createPrivateRuntimeRoot($jobPath);
    while (ob_get_level() > $bufferLevel) {
        ob_end_clean();
    }
    fwrite(STDOUT, $receipt."\n");
} catch (Throwable $error) {
    while (ob_get_level() > $bufferLevel) {
        ob_end_clean();
    }
    fwrite(STDERR, $error->getMessage()."\n");
    exit(1);
}
