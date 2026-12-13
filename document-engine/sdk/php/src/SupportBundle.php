<?php

declare(strict_types=1);

namespace Pliego\Php;

use Throwable;

/** A shareable diagnostic report; never copies document inputs or delivery bytes. */
final class SupportBundle
{
    /** @return array<string, mixed> */
    public static function collect(Doctor $doctor, string $workDirectory): array
    {
        try {
            return self::report('passed', $doctor->run($workDirectory), null);
        } catch (Throwable $error) {
            return self::failure($error);
        }
    }

    /** Also reports configuration failures that occur before a doctor can run.
     * @return array<string, mixed>
     */
    public static function failure(Throwable $error): array
    {
        return self::report('failed', null, [
            'class' => get_class($error),
            'message' => substr($error->getMessage(), 0, 4096),
        ]);
    }

    /** @param array<string, mixed>|null $doctor
     * @param array<string, string>|null $error
     * @return array<string, mixed>
     */
    private static function report(string $status, ?array $doctor, ?array $error): array
    {
        $extensions = [];
        foreach (get_loaded_extensions() as $name) {
            $extensions[$name] = phpversion($name) ?: null;
        }
        ksort($extensions, SORT_STRING);
        $version = @file_get_contents(dirname(__DIR__).'/VERSION');

        return [
            'schema' => 'pliego.support-bundle',
            'version' => 1,
            'status' => $status,
            'sdk_version' => is_string($version) ? trim($version) : null,
            'environment' => [
                'php_version' => PHP_VERSION,
                'php_sapi' => PHP_SAPI,
                'os_family' => PHP_OS_FAMILY,
                'word_bits' => PHP_INT_SIZE * 8,
                'extensions' => $extensions,
            ],
            'doctor' => $doctor,
            'error' => $error,
        ];
    }
}
