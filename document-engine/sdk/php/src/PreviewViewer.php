<?php

declare(strict_types=1);

namespace Pliego\Php;

use Pliego\Php\Internal\CanonicalJson;
use Pliego\Php\Internal\PreviewRetentionLock;
use RuntimeException;

/**
 * Self-contained native-page view, not approval, PDF accessibility or a renderer.
 * An optional same-origin endpoint supplies hash-bound higher-DPI native pages.
 * An optional download link hands off to an application route, which owns
 * approval and access checks before delivering the retained original PDF.
 *
 * The 64 MiB encoded-PNG limit matches native output admission. Base64/HTML and
 * source validation need additional memory (base64 alone adds about one third);
 * this limit is not a process RSS guarantee. Callers own authentication/retention
 * and may apply a stricter HTTP CSP header than the embedded nonce policy.
 * The native cache charges PNG bytes plus decoded pixels against 64 MiB; JSON,
 * base64 and verification/decoder temporaries are outside that retained budget.
 */
final class PreviewViewer
{
    public const MAX_INLINE_PNG_BYTES = 64 * 1024 * 1024;

    public static function html(PreviewResult $preview, string $title = 'Document preview', ?string $resolutionEndpoint = null, ?string $downloadEndpoint = null): string
    {
        return PreviewRetentionLock::read($preview->jobPath, static fn (): string => self::htmlUnlocked($preview, $title, $resolutionEndpoint, $downloadEndpoint));
    }

    private static function htmlUnlocked(PreviewResult $preview, string $title, ?string $resolutionEndpoint, ?string $downloadEndpoint): string
    {
        if ($resolutionEndpoint !== null && ! self::safeEndpoint($resolutionEndpoint)) {
            throw new RuntimeException('viewer resolution endpoint must be a root-relative path without query or fragment');
        }
        if ($downloadEndpoint !== null && ! self::safeEndpoint($downloadEndpoint)) {
            throw new RuntimeException('viewer download endpoint must be a root-relative path without query or fragment');
        }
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
        $native = $resolutionEndpoint !== null;
        $imageSources = $native ? 'data: blob:' : 'data:';
        $connections = $native ? " connect-src 'self';" : '';
        $policy = "default-src 'none'; img-src {$imageSources};{$connections} style-src 'nonce-{$nonce}'; script-src 'nonce-{$nonce}'; base-uri 'none'; form-action 'none'; object-src 'none'";
        $sheets = [];
        $options = [];
        $geometryCss = '';
        $geometry = [];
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
            $box = $scene['pages'][$index]['size_app_units'];
            $geometry[] = $box;
            $geometryCss .= "#sheet-{$number}{width:calc({$box['width']}px / 60 * var(--zoom));height:calc({$box['height']}px / 60 * var(--zoom))}\n";
            for ($sourceScale = 1; $sourceScale <= ($native ? 4 : 1); $sourceScale++) {
                $rasterWidth = intdiv($box['width'] * $sourceScale + 59, 60);
                $rasterHeight = intdiv($box['height'] * $sourceScale + 59, 60);
                $geometryCss .= "#sheet-{$number} .source-scale-{$sourceScale}{width:calc({$rasterWidth}px / {$sourceScale} * var(--zoom));height:calc({$rasterHeight}px / {$sourceScale} * var(--zoom))}\n";
            }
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
                $left = max(0, $rect['x']);
                $top = max(0, $rect['y']);
                $right = min($box['width'], $rect['x'] + $rect['width']);
                $bottom = min($box['height'], $rect['y'] + $rect['height']);
                if ($right <= $left || $bottom <= $top) {
                    continue;
                }
                $id = 'link-'.$linkCount;
                $percent = static fn (int $value, int $extent): string => number_format(100 * $value / $extent, 8, '.', '');
                $geometryCss .= '#'.$id.'{left:'.$percent($left, $box['width']).'%;top:'.$percent($top, $box['height']).'%;width:'.$percent($right - $left, $box['width']).'%;height:'.$percent($bottom - $top, $box['height'])."%}\n";
                $links .= '<a id="'.$id.'" class="document-link" href="'.$escape($target).'" target="_blank" rel="noopener noreferrer" referrerpolicy="no-referrer" aria-label="Open document link '.$linkCount.' on page '.$number.'"></a>';
            }
            $sheets[] = '<section class="page" id="page-'.$number.'" aria-labelledby="page-title-'.$number.'"><h2 id="page-title-'.$number.'">Page '.$number.'</h2><div class="sheet" id="sheet-'.$number.'"><img class="source-scale-1" width="'.$width.'" height="'.$height.'" alt="Native document page '.$number.'" src="data:image/png;base64,'.base64_encode($png).'">'.$links.'</div></section>';
            $options[] = '<option value="'.$number.'">'.$number.'</option>';
        }
        $count = count($pages);
        $style = <<<'CSS'
:root{color-scheme:light;--zoom:1}.zoom-50{--zoom:.5}.zoom-75{--zoom:.75}.zoom-100{--zoom:1}.zoom-125{--zoom:1.25}.zoom-150{--zoom:1.5}.zoom-200{--zoom:2}.zoom-250{--zoom:2.5}.zoom-300{--zoom:3}.zoom-350{--zoom:3.5}.zoom-400{--zoom:4}*{box-sizing:border-box}body{margin:0;background:#e5e7eb;color:#172033;font:16px system-ui,sans-serif}header{position:sticky;top:0;z-index:2;background:#fff;border-bottom:1px solid #bac2cd;padding:12px 20px}h1{font-size:1.15rem;margin:0 0 8px}h2{font-size:1rem;margin:0 0 8px}nav{display:flex;align-items:center;gap:10px;flex-wrap:wrap}button,select{font:inherit;min-height:36px}button{padding:4px 12px}main{padding:20px;overflow:auto}.page{margin:0 0 24px;scroll-margin-top:180px}.sheet{position:relative;overflow:hidden;background:white;box-shadow:0 2px 8px #0003}.sheet img{display:block}.document-link{position:absolute}.document-link:focus-visible{outline:3px solid #2563eb;outline-offset:-3px;background:#2563eb22}p{margin:8px 0 0;font-size:.9rem}.controls{display:none}.enhanced .controls{display:flex}:focus-visible{outline:3px solid #2563eb;outline-offset:2px}@media print{header{position:static}.controls{display:none!important}body{background:white}.sheet{box-shadow:none}.page{break-after:page}}
CSS;
        $config = $native ? ['endpoint' => $resolutionEndpoint, 'bundle_sha256' => $preview->document->deliveryIdentity, 'base_preview_sha256' => $preview->receiptIdentity, 'pages' => $geometry] : null;
        $configJson = json_encode($config, JSON_HEX_TAG | JSON_HEX_AMP | JSON_HEX_APOS | JSON_HEX_QUOT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR);
        $script = <<<'JS'
(() => {
  const config = __PLIEGO_RESOLUTION_CONFIG__;
  const pages = Array.from(document.querySelectorAll('.page'));
  const picker = document.getElementById('page-picker');
  const previous = document.getElementById('previous-page');
  const next = document.getElementById('next-page');
  const zoom = document.getElementById('zoom');
  const status = document.getElementById('status');
  const detail = document.getElementById('resolution-status');
  const retry = document.getElementById('retry-native-detail');
  const images = pages.map(page => page.querySelector('img'));
  const baseImages = images.map(image => image.src);
  const scales = config ? [0.5, 0.75, 1, 1.25, 1.5, 2, 2.5, 3, 3.5, 4] : [0.5, 0.75, 1];
  const cache = new Map();
  const visible = new Set([1]);
  const attempted = new Set();
  const maxMemory = 64 * 1024 * 1024;
  const maxPngBytes = 64 * 1024 * 1024;
  const maxResponseBytes = 4 * Math.ceil(maxPngBytes / 3) + 8192;
  let memory = 0;
  let generation = 0;
  let sourceScale = 1;
  let pending = null;
  let suspended = false;
  let current = 1;
  const assignImage = (index, entry = null) => {
    images[index].src = entry?.ready ? entry.url : baseImages[index];
    images[index].className = `source-scale-${entry?.ready ? entry.scale : 1}`;
  };
  const keyFor = (page, scale = sourceScale) => `${page}:${scale}`;
  const touch = (key) => {
    const entry = cache.get(key);
    if (entry) {
      cache.delete(key);
      cache.set(key, entry);
    }
    return entry;
  };
  const remove = (key) => {
    const entry = cache.get(key);
    if (!entry) return;
    for (let i = 0; i < images.length; i++) {
      if (images[i].src === entry.url) assignImage(i);
    }
    cache.delete(key);
    memory -= entry.memory;
    URL.revokeObjectURL(entry.url);
  };
  const setCurrent = (value) => {
    current = Math.max(1, Math.min(pages.length, value));
    picker.value = String(current);
    previous.disabled = current === 1;
    next.disabled = current === pages.length;
    status.textContent = `Page ${current} of ${pages.length}`;
  };
  const demand = () => {
    const candidates = [current, ...Array.from(visible).filter(page => page !== current).sort((a, b) => Math.abs(a - current) - Math.abs(b - current))];
    let pixels = 0;
    return candidates.filter(page => {
      const box = config?.pages[page - 1];
      const cost = box ? Math.ceil(box.width * sourceScale / 60) * Math.ceil(box.height * sourceScale / 60) * 4 : 0;
      if (page !== current && pixels + cost > maxMemory) return false;
      pixels += cost;
      return true;
    }).slice(0, 3);
  };
  const describe = () => {
    if (!config) return;
    const entry = cache.get(keyFor(current));
    detail.textContent = sourceScale === 1 ? 'Base native preview: 96 DPI.' : entry?.ready ? `Native detail for page ${current}: ${sourceScale * 96} DPI.` : pending?.page === current && !pending.controller.signal.aborted ? `Loading native detail for page ${current} (${sourceScale * 96} DPI)…` : `Showing the base preview; native detail for page ${current} loads on demand.`;
  };
  const responseText = async (response) => {
    const length = response.headers.get('content-length');
    if (length !== null && (!/^\d+$/.test(length) || Number(length) > maxResponseBytes)) throw new Error('response size');
    if (!response.body?.getReader) {
      const text = await response.text();
      if (text.length > maxResponseBytes) throw new Error('response size');
      return text;
    }
    const reader = response.body.getReader();
    const decoder = new TextDecoder('utf-8', {fatal: true});
    let lengthRead = 0;
    let text = '';
    try {
      while (true) {
        const {done, value} = await reader.read();
        if (done) break;
        lengthRead += value.byteLength;
        if (lengthRead > maxResponseBytes) throw new Error('response size');
        text += decoder.decode(value, {stream: true});
      }
      return text + decoder.decode();
    } finally {
      await reader.cancel().catch(() => {});
    }
  };
  const verifiedPng = async (result, page, scale) => {
    const keys = ['schema', 'version', 'bundle_sha256', 'base_preview_sha256', 'receipt_sha256', 'page', 'scale', 'dpi', 'width', 'height', 'media_type', 'sha256', 'bytes', 'png_base64'];
    const hash = value => typeof value === 'string' && /^sha256:[0-9a-f]{64}$/.test(value);
    const box = config.pages[page - 1];
    const width = Math.ceil(box.width * scale / 60);
    const height = Math.ceil(box.height * scale / 60);
    if (!result || Array.isArray(result) || Object.keys(result).sort().join(',') !== keys.sort().join(',') || result.schema !== 'pliego.preview-resolution-response' || result.version !== 1 || result.bundle_sha256 !== config.bundle_sha256 || result.base_preview_sha256 !== config.base_preview_sha256 || !hash(result.receipt_sha256) || result.page !== page || result.scale !== scale || result.dpi !== 96 * scale || result.width !== width || result.height !== height || width * height > 16000000 || result.media_type !== 'image/png' || !hash(result.sha256) || !Number.isInteger(result.bytes) || result.bytes < 1 || result.bytes > maxPngBytes || typeof result.png_base64 !== 'string' || result.png_base64.length !== 4 * Math.ceil(result.bytes / 3) || !/^[A-Za-z0-9+/]*={0,2}$/.test(result.png_base64)) throw new Error('response identity');
    const raw = atob(result.png_base64);
    if (raw.length !== result.bytes) throw new Error('PNG length');
    const bytes = Uint8Array.from(raw, character => character.charCodeAt(0));
    const header = new DataView(bytes.buffer);
    if (bytes.length < 33 || [137, 80, 78, 71, 13, 10, 26, 10].some((byte, i) => bytes[i] !== byte) || header.getUint32(8) !== 13 || header.getUint32(12) !== 0x49484452 || header.getUint32(16) !== width || header.getUint32(20) !== height) throw new Error('PNG dimensions');
    if (!globalThis.crypto?.subtle) throw new Error('secure context required');
    const digest = Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)), byte => byte.toString(16).padStart(2, '0')).join('');
    if (`sha256:${digest}` !== result.sha256) throw new Error('PNG hash');
    return {bytes, width, height, memory: width * height * 4 + bytes.byteLength};
  };
  const pump = async () => {
    if (!config || sourceScale === 1 || pending || suspended) return;
    const page = demand().find(number => !cache.get(keyFor(number))?.ready && !attempted.has(keyFor(number)));
    if (page === undefined) return;
    const scale = sourceScale;
    const key = keyFor(page, scale);
    const request = {page, scale, generation, controller: new AbortController()};
    const active = () => !suspended && pending === request && generation === request.generation && sourceScale === scale && demand().includes(page) && !request.controller.signal.aborted;
    pending = request;
    attempted.add(key);
    if (page === current) retry.hidden = true;
    if (page === current) detail.textContent = `Loading native detail for page ${page} (${scale * 96} DPI)…`;
    let entry = null;
    let probe = null;
    try {
      const url = new URL(config.endpoint, window.location.href);
      if (url.origin !== window.location.origin) throw new Error('endpoint origin');
      url.search = new URLSearchParams({bundle_sha256: config.bundle_sha256, base_preview_sha256: config.base_preview_sha256, page: String(page), scale: String(scale)}).toString();
      const response = await fetch(url, {method: 'GET', mode: 'same-origin', credentials: 'same-origin', redirect: 'error', cache: 'no-store', headers: {Accept: 'application/json'}, signal: request.controller.signal});
      if (!active()) return;
      if (!response.ok || !/^application\/json(?:\s*;|$)/i.test(response.headers.get('content-type') || '')) throw new Error('native detail unavailable');
      const png = await verifiedPng(JSON.parse(await responseText(response)), page, scale);
      if (!active()) return;
      if (png.memory > maxMemory) throw new Error('native detail exceeds retained cache budget');
      while (cache.size >= 3 || memory + png.memory > maxMemory) remove(cache.keys().next().value);
      entry = {url: URL.createObjectURL(new Blob([png.bytes], {type: 'image/png'})), memory: png.memory, scale, ready: false};
      cache.set(key, entry);
      memory += entry.memory;
      probe = new Image();
      probe.src = entry.url;
      await probe.decode();
      if (!active()) return;
      if (probe.naturalWidth !== png.width || probe.naturalHeight !== png.height) throw new Error('decoded PNG dimensions');
      entry.ready = true;
      assignImage(page - 1, entry);
      if (page === current) describe();
    } catch (error) {
      if (active() && error.name !== 'AbortError' && page === current) {
        retry.hidden = false;
        detail.textContent = `Native detail unavailable for page ${page}. The base preview is still available. Use Retry native detail to try again at this page and zoom.`;
      }
    } finally {
      if (probe) probe.src = '';
      if (entry && !entry.ready && cache.get(key) === entry) remove(key);
      if (pending === request) {
        pending = null;
        if (!suspended) void pump();
      }
    }
  };
  const refresh = (invalidate = true) => {
    if (suspended) return;
    retry.hidden = true;
    if (invalidate || (pending && (!demand().includes(pending.page) || pending.scale !== sourceScale))) {
      generation++;
      if (pending) pending.controller.abort();
    }
    attempted.clear();
    for (let i = 0; i < images.length; i++) {
      const entry = sourceScale === 1 ? null : cache.get(keyFor(i + 1));
      assignImage(i, entry);
    }
    for (const page of demand().reverse()) touch(keyFor(page));
    describe();
    void pump();
  };
  const navigate = (value) => {
    setCurrent(value);
    pages[current - 1].scrollIntoView({block: 'start'});
    pages[current - 1].focus({preventScroll: true});
    refresh();
  };
  for (const page of pages) page.tabIndex = -1;
  previous.addEventListener('click', () => navigate(current - 1));
  next.addEventListener('click', () => navigate(current + 1));
  picker.addEventListener('change', () => navigate(Number(picker.value)));
  retry.addEventListener('click', () => {
    if (!config || retry.hidden || suspended || sourceScale === 1) return;
    retry.hidden = true;
    attempted.delete(keyFor(current));
    if (pending) {
      generation++;
      pending.controller.abort();
    }
    describe();
    void pump();
  });
  zoom.addEventListener('change', () => {
    const scale = Number(zoom.value);
    if (scales.includes(scale)) {
      document.documentElement.classList.remove(...scales.map(value => `zoom-${Math.round(value * 100)}`));
      document.documentElement.classList.add(`zoom-${Math.round(scale * 100)}`);
      sourceScale = Math.max(1, Math.ceil(scale));
      refresh();
    }
  });
  if (config) {
    const updateVisible = () => {
      const shown = pages.map((page, i) => ({number: i + 1, rect: page.getBoundingClientRect()})).filter(page => page.rect.bottom > 0 && page.rect.top < window.innerHeight);
      const numbers = shown.map(page => page.number);
      const nearest = shown.slice().sort((a, b) => Math.abs(a.rect.top - 180) - Math.abs(b.rect.top - 180))[0];
      const changed = numbers.length !== visible.size || numbers.some(number => !visible.has(number));
      if (nearest && current !== nearest.number) {
        setCurrent(nearest.number);
        visible.clear();
        for (const number of numbers) visible.add(number);
        refresh(false);
      } else if (changed) {
        visible.clear();
        for (const number of numbers) visible.add(number);
        refresh(false);
      }
    };
    let scheduled = false;
    const scheduleVisibility = () => {
      if (scheduled) return;
      scheduled = true;
      requestAnimationFrame(() => { scheduled = false; updateVisible(); });
    };
    window.addEventListener('scroll', scheduleVisibility, {passive: true});
    document.querySelector('main').addEventListener('scroll', scheduleVisibility, {passive: true});
    window.addEventListener('resize', scheduleVisibility);
    scheduleVisibility();
    window.addEventListener('pagehide', () => {
      suspended = true;
      generation++;
      if (pending) pending.controller.abort();
      for (const key of Array.from(cache.keys())) remove(key);
    });
    window.addEventListener('pageshow', event => {
      if (!event.persisted) return;
      suspended = false;
      refresh();
      scheduleVisibility();
    });
  }
  setCurrent(1);
  document.documentElement.classList.add('enhanced');
})();
JS;

        $script = str_replace('__PLIEGO_RESOLUTION_CONFIG__', $configJson, $script);
        $zoomOptions = '<option value="0.5">50%</option><option value="0.75">75%</option><option value="1" selected>100%</option>';
        if ($native) {
            $zoomOptions .= '<option value="1.25">125%</option><option value="1.5">150%</option><option value="2">200%</option><option value="2.5">250%</option><option value="3">300%</option><option value="3.5">350%</option><option value="4">400%</option>';
        }
        $resolutionStatus = $native ? 'Base native preview: 96 DPI. Native detail loads on demand up to 400%.' : 'Bitmap zoom uses the embedded 96 DPI preview, up to 100%.';
        $downloadLink = $downloadEndpoint === null ? '' : '<p><a href="'.$escape($downloadEndpoint).'">Download original PDF</a></p>';

        $html = '<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="'.$escape($policy).'"><meta name="referrer" content="no-referrer"><title>'.$safeTitle.'</title><style nonce="'.$nonce.'">'.$style."\n".$geometryCss.'</style></head><body><header><h1>'.$safeTitle.'</h1><nav class="controls" aria-label="Preview controls"><button id="previous-page" type="button">Previous page</button><label for="page-picker">Page</label><select id="page-picker">'.implode('', $options).'</select><button id="next-page" type="button">Next page</button><label for="zoom">Zoom</label><select id="zoom">'.$zoomOptions.'</select><span id="status" role="status" aria-live="polite">Page 1 of '.$count.'</span><button id="retry-native-detail" type="button" hidden>Retry native detail</button></nav>'.$downloadLink.'<p id="resolution-status" role="status" aria-live="polite">'.$resolutionStatus.'</p><p>Native page images. Viewing does not approve this document. Images do not provide selectable or accessible document text.</p><noscript><p>All pages are shown below. Page controls require JavaScript.</p></noscript></header><main>'.implode('', $sheets).'</main><script nonce="'.$nonce.'">'.$script.'</script></body></html>';
        // Per-page base64 padding plus bounded navigation/link/style overhead.
        $maximum = 4 * intdiv($total + 2, 3) + 4 * $count + 16 * 1024 * 1024;
        if (strlen($html) > $maximum) {
            throw new RuntimeException('viewer HTML overhead exceeds byte budget');
        }

        return $html;
    }

    private static function safeEndpoint(string $endpoint): bool
    {
        if ($endpoint === '' || strlen($endpoint) > 4096 || ! str_starts_with($endpoint, '/') || str_starts_with($endpoint, '//') || preg_match('/[\x00-\x20\x7f?#\\\\]/', $endpoint) === 1 || preg_match('/[\p{C}\p{Z}]/u', $endpoint) !== 0 || preg_match('/%(?:0[0-9a-f]|1[0-9a-f]|20|7f|5c)/i', $endpoint) === 1) {
            return false;
        }
        $url = parse_url($endpoint);

        return $url !== false && array_keys($url) === ['path'] && $url['path'] === $endpoint;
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
