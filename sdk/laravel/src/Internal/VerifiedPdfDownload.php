<?php

declare(strict_types=1);

namespace Pliego\Laravel\Internal;

use InvalidArgumentException;
use Pliego\Php\RenderResult;
use RuntimeException;
use Symfony\Component\HttpFoundation\HeaderUtils;
use Symfony\Component\HttpFoundation\StreamedResponse;

/** One snapshot-backed sender shared by the factory and pending builder. */
final class VerifiedPdfDownload
{
    public static function response(RenderResult $result, string $filename = 'document.pdf'): StreamedResponse
    {
        if ($filename === '' || $filename === '.' || $filename === '..'
            || str_contains($filename, '/') || str_contains($filename, '\\')
            || preg_match('/[\x00-\x1f\x7f]/', $filename) === 1
        ) {
            throw new InvalidArgumentException('PDF filename must be a plain file name');
        }
        $fallback = preg_match('/^[\x20-\x7e]+$/D', $filename) === 1 && ! str_contains($filename, '%')
            ? $filename
            : 'document.pdf';
        $disposition = HeaderUtils::makeDisposition('attachment', $filename, $fallback);

        // Own the snapshot in the callback object so discarded responses also
        // release spill files, without waiting for process shutdown.
        $sender = new class($result->verifiedPdfStream())
        {
            /** @param resource $stream */
            public function __construct(private mixed $stream) {}

            public function __invoke(): void
            {
                if (! is_resource($this->stream)) {
                    throw new \LogicException('verified PDF download has already been sent');
                }
                try {
                    while (! feof($this->stream)) {
                        $chunk = fread($this->stream, 65536);
                        if ($chunk === false || ($chunk === '' && ! feof($this->stream))) {
                            throw new RuntimeException('cannot send verified PDF download');
                        }
                        echo $chunk;
                    }
                } finally {
                    $this->close();
                }
            }

            public function __destruct()
            {
                $this->close();
            }

            private function close(): void
            {
                if (is_resource($this->stream)) {
                    fclose($this->stream);
                }
            }
        };

        return new StreamedResponse($sender, 200, [
            'Content-Type' => 'application/pdf',
            'Content-Length' => (string) $result->metadata['delivery']['pdf']['bytes'],
            'Content-Disposition' => $disposition,
        ]);
    }
}
