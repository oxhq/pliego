<?php

declare(strict_types=1);

return [
    // One-shot binary path; this is not a daemon endpoint.
    'binary' => env('PLIEGO_BINARY'),
    'runtime_dir' => env('PLIEGO_RUNTIME_DIR', storage_path('app/pliego-runtime')),
    // Must remain above API 2's default 60-second host wall limit.
    'timeout_seconds' => env('PLIEGO_TIMEOUT_SECONDS', 65),
    'success_retention_seconds' => env('PLIEGO_SUCCESS_RETENTION_SECONDS', 86400),
    'failure_retention_seconds' => env('PLIEGO_FAILURE_RETENTION_SECONDS', 604800),
    'work_dir' => env('PLIEGO_WORK_DIR', storage_path('app/pliego')),
    // Application provisions the parent directory; provider creates an exclusive
    // owner-private preview root if absent. Existing roots must be private.
    'preview_work_dir' => env('PLIEGO_PREVIEW_WORK_DIR', storage_path('app/pliego-previews')),
    'preview_timeout_seconds' => env('PLIEGO_PREVIEW_TIMEOUT_SECONDS', 180),
    'preview_success_retention_seconds' => env('PLIEGO_PREVIEW_SUCCESS_RETENTION_SECONDS', 86400),
    'preview_failure_retention_seconds' => env('PLIEGO_PREVIEW_FAILURE_RETENTION_SECONDS', 604800),
    'locale' => env('PLIEGO_LOCALE', 'en-US'),
    'timezone' => env('PLIEGO_TIMEZONE', 'UTC'),
    'page_size' => env('PLIEGO_PAGE_SIZE', '816x1056'),
    'page_margins' => env('PLIEGO_PAGE_MARGINS', '48,48,48,48'),
];
