<?php

declare(strict_types=1);

namespace Pliego\Php;

use Pliego\Php\Internal\CanonicalJson;
use RuntimeException;

/**
 * Self-contained native-page view, not approval, PDF accessibility or a renderer.
 * Zoom scales the existing bitmap; it does not generate a higher-DPI preview.
 *
 * The 64 MiB encoded-PNG limit matches native output admission. Base64/HTML and
 * source validation need additional memory (base64 alone adds about one third);
 * this limit is not a process RSS guarantee. Callers own authentication/retention
 * and may apply a stricter HTTP CSP header than the embedded nonce policy.
 */
final class PreviewViewer
{
    public const MAX_INLINE_PNG_BYTES = 64 * 1024 * 1024;

    public static function html(PreviewResult $preview, string $title = 'Document preview'): string
    {
        $pages = $preview->receipt['pages'] ?? null;
        if (! is_array($pages) || ! array_is_list($pages) || count($pages) < 1 || count($pages) > 100) {
            throw new RuntimeException('viewer requires 1 to 100 native pages');
        }
        $total = 0;
        foreach ($pages as $page) {
            $bytes = $page['bytes'] ?? null;
            if (! is_int($bytes) || $bytes < 1 || $bytes > self::MAX_INLINE_PNG_BYTES - $total) {
                throw new RuntimeException('native pages exceed viewer inline byte budget');
            }
            $total += $bytes;
        }
        if (strlen($title) > 4096) {
            throw new RuntimeException('viewer title exceeds byte budget');
        }

        // Validate the entire receipt once. Calling pageBytes() inside this loop
        // would revalidate every page for every page. Each served snapshot below
        // is independently hashed, so no mutable path is trusted after that check.
        $preview->assertCurrent();
        $sceneBytes = PreviewEngine::verifiedBytes($preview->document->scenePath, $preview->document->metadata['delivery']['scene']);
        $scene = CanonicalJson::decodeFrame($sceneBytes, 'viewer scene');
        $nonce = base64_encode(random_bytes(18));
        $escape = static fn (string $text): string => htmlspecialchars($text, ENT_QUOTES | ENT_SUBSTITUTE, 'UTF-8');
        $safeTitle = $escape($title);
        $policy = "default-src 'none'; img-src data:; style-src 'nonce-{$nonce}'; script-src 'nonce-{$nonce}'; base-uri 'none'; form-action 'none'; object-src 'none'";
        $sheets = [];
        $options = [];
        $geometryCss = '';
        $linkCount = 0;
        $linkBytes = 0;
        foreach ($pages as $index => $page) {
            $number = $index + 1;
            $png = PreviewEngine::verifiedBytes($preview->jobPath.'/'.$page['path'], $page);
            $size = getimagesizefromstring($png);
            if ($size === false || ($size[2] ?? null) !== IMAGETYPE_PNG) {
                throw new RuntimeException('viewer page is not PNG');
            }
            [$width, $height] = $size;
            $geometryCss .= "#sheet-{$number}{width:calc({$width}px * var(--zoom))}\n";
            $links = '';
            foreach ($scene['pages'][$index]['operations'] ?? [] as $operation) {
                if (($operation['type'] ?? null) !== 'link') {
                    continue;
                }
                if (++$linkCount > 10000) {
                    throw new RuntimeException('viewer link count exceeds budget');
                }
                $target = $operation['target'] ?? null;
                $rect = $operation['bounds'] ?? null;
                if (! is_string($target) || ! self::safeTarget($target) || ! is_array($rect)) {
                    throw new RuntimeException('viewer link target or bounds are unsupported');
                }
                $linkBytes += strlen($target);
                if ($linkBytes > 1048576) {
                    throw new RuntimeException('viewer link targets exceed byte budget');
                }
                foreach (['x', 'y', 'width', 'height'] as $key) {
                    if (! is_int($rect[$key] ?? null) || abs($rect[$key]) > 2147483647) {
                        throw new RuntimeException('viewer link bounds are unsupported');
                    }
                }
                if ($rect['width'] < 0 || $rect['height'] < 0) {
                    throw new RuntimeException('viewer link extent is negative');
                }
                $box = $scene['pages'][$index]['size_app_units'];
                $left = max(0, $rect['x']);
                $top = max(0, $rect['y']);
                $right = min($box['width'], $rect['x'] + $rect['width']);
                $bottom = min($box['height'], $rect['y'] + $rect['height']);
                if ($right <= $left || $bottom <= $top) {
                    continue;
                }
                $id = 'link-'.$linkCount;
                $percent = static fn (int $value, int $pixels): string => number_format(100 * $value / (60 * $pixels), 8, '.', '');
                $geometryCss .= '#'.$id.'{left:'.$percent($left, $width).'%;top:'.$percent($top, $height).'%;width:'.$percent($right - $left, $width).'%;height:'.$percent($bottom - $top, $height)."%}\n";
                $links .= '<a id="'.$id.'" class="document-link" href="'.$escape($target).'" target="_blank" rel="noopener noreferrer" referrerpolicy="no-referrer" aria-label="Open document link '.$linkCount.' on page '.$number.'"></a>';
            }
            $sheets[] = '<section class="page" id="page-'.$number.'" aria-labelledby="page-title-'.$number.'"><h2 id="page-title-'.$number.'">Page '.$number.'</h2><div class="sheet" id="sheet-'.$number.'"><img width="'.$width.'" height="'.$height.'" alt="Native document page '.$number.'" src="data:image/png;base64,'.base64_encode($png).'">'.$links.'</div></section>';
            $options[] = '<option value="'.$number.'">'.$number.'</option>';
        }
        $count = count($pages);
        $style = <<<'CSS'
:root{color-scheme:light;--zoom:1}.zoom-50{--zoom:.5}.zoom-75{--zoom:.75}.zoom-100{--zoom:1}.zoom-125{--zoom:1.25}.zoom-150{--zoom:1.5}.zoom-200{--zoom:2}*{box-sizing:border-box}body{margin:0;background:#e5e7eb;color:#172033;font:16px system-ui,sans-serif}header{position:sticky;top:0;z-index:2;background:#fff;border-bottom:1px solid #bac2cd;padding:12px 20px}h1{font-size:1.15rem;margin:0 0 8px}h2{font-size:1rem;margin:0 0 8px}nav{display:flex;align-items:center;gap:10px;flex-wrap:wrap}button,select{font:inherit;min-height:36px}button{padding:4px 12px}main{padding:20px;overflow:auto}.page{margin:0 0 24px;scroll-margin-top:160px}.sheet{position:relative;background:white;box-shadow:0 2px 8px #0003}.sheet img{display:block;width:100%;height:auto}.document-link{position:absolute}.document-link:focus-visible{outline:3px solid #2563eb;outline-offset:-3px;background:#2563eb22}p{margin:8px 0 0;font-size:.9rem}.controls{display:none}.enhanced .controls{display:flex}:focus-visible{outline:3px solid #2563eb;outline-offset:2px}@media print{header{position:static}.controls{display:none!important}body{background:white}.sheet{box-shadow:none}.page{break-after:page}}
CSS;
        $script = <<<'JS'
(() => {
  const pages = Array.from(document.querySelectorAll('.page'));
  const picker = document.getElementById('page-picker');
  const previous = document.getElementById('previous-page');
  const next = document.getElementById('next-page');
  const zoom = document.getElementById('zoom');
  const status = document.getElementById('status');
  let current = 1;
  const navigate = (value) => {
    current = Math.max(1, Math.min(pages.length, value));
    picker.value = String(current);
    previous.disabled = current === 1;
    next.disabled = current === pages.length;
    status.textContent = `Page ${current} of ${pages.length}`;
    pages[current - 1].scrollIntoView({block: 'start'});
    pages[current - 1].focus({preventScroll: true});
  };
  for (const page of pages) page.tabIndex = -1;
  previous.addEventListener('click', () => navigate(current - 1));
  next.addEventListener('click', () => navigate(current + 1));
  picker.addEventListener('change', () => navigate(Number(picker.value)));
  zoom.addEventListener('change', () => {
    const scale = Number(zoom.value);
    if ([0.5, 0.75, 1, 1.25, 1.5, 2].includes(scale)) {
      document.documentElement.classList.remove('zoom-50', 'zoom-75', 'zoom-100', 'zoom-125', 'zoom-150', 'zoom-200');
      document.documentElement.classList.add(`zoom-${Math.round(scale * 100)}`);
    }
  });
  previous.disabled = true;
  next.disabled = pages.length === 1;
  document.documentElement.classList.add('enhanced');
})();
JS;

        $html = '<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="'.$escape($policy).'"><meta name="referrer" content="no-referrer"><title>'.$safeTitle.'</title><style nonce="'.$nonce.'">'.$style."\n".$geometryCss.'</style></head><body><header><h1>'.$safeTitle.'</h1><nav class="controls" aria-label="Preview controls"><button id="previous-page" type="button">Previous page</button><label for="page-picker">Page</label><select id="page-picker">'.implode('', $options).'</select><button id="next-page" type="button">Next page</button><label for="zoom">Zoom</label><select id="zoom"><option value="0.5">50%</option><option value="0.75">75%</option><option value="1" selected>100%</option><option value="1.25">125%</option><option value="1.5">150%</option><option value="2">200%</option></select><span id="status" role="status" aria-live="polite">Page 1 of '.$count.'</span></nav><p>Native page images. Viewing does not approve this document. Images do not provide selectable or accessible document text.</p><noscript><p>All pages are shown below. Page controls require JavaScript.</p></noscript></header><main>'.implode('', $sheets).'</main><script nonce="'.$nonce.'">'.$script.'</script></body></html>';
        // Per-page base64 padding plus bounded navigation/link/style overhead.
        $maximum = 4 * intdiv($total + 2, 3) + 4 * $count + 16 * 1024 * 1024;
        if (strlen($html) > $maximum) {
            throw new RuntimeException('viewer HTML overhead exceeds byte budget');
        }

        return $html;
    }

    private static function safeTarget(string $target): bool
    {
        if (strlen($target) > 8192 || preg_match('/[\x00-\x20\x7f<>"\'\\\\]/', $target) === 1 || preg_match('/%0[ad]/i', $target) === 1) {
            return false;
        }
        $url = parse_url($target);
        if ($url === false || ! isset($url['scheme'])) {
            return false;
        }

        return match ($url['scheme']) {
            'http', 'https' => isset($url['host']) && $url['host'] !== '' && ! isset($url['user']) && ! isset($url['pass']),
            'mailto' => isset($url['path']) && $url['path'] !== '',
            default => false,
        };
    }
}
