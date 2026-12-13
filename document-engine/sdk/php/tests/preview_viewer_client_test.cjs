'use strict';

// Run: PHP_BINARY=/path/to/php node sdk/php/tests/preview_viewer_client_test.cjs
// An optional first argument supplies an already generated native-viewer HTML.
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const {createHash, webcrypto} = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const zlib = require('node:zlib');

let ownedDirectory = null;
function viewerHtml() {
  if (process.argv[2]) return fs.readFileSync(process.argv[2], 'utf8');
  const temporaryRoot = fs.realpathSync(os.tmpdir());
  ownedDirectory = fs.mkdtempSync(path.join(temporaryRoot, 'pliego-viewer-client-'));
  const nativePath = path.join(ownedDirectory, 'native.html');
  execFileSync(process.env.PHP_BINARY || 'php', [
    path.join(__dirname, 'preview_viewer_test.php'),
    path.join(ownedDirectory, 'static.html'),
    nativePath,
  ], {encoding: 'utf8', maxBuffer: 2 * 1024 * 1024});
  return fs.readFileSync(nativePath, 'utf8');
}

const pngs = new Map();
function png(width, height) {
  const key = `${width}:${height}`;
  if (pngs.has(key)) return pngs.get(key);
  const crc = data => {
    let value = 0xffffffff;
    for (const byte of data) {
      value ^= byte;
      for (let i = 0; i < 8; i++) value = (value >>> 1) ^ ((value & 1) ? 0xedb88320 : 0);
    }
    return (value ^ 0xffffffff) >>> 0;
  };
  const chunk = (type, data) => {
    const head = Buffer.alloc(4);
    const tail = Buffer.alloc(4);
    const body = Buffer.concat([Buffer.from(type), data]);
    head.writeUInt32BE(data.length);
    tail.writeUInt32BE(crc(body));
    return Buffer.concat([head, body, tail]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = 6;
  const bytes = Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', header),
    chunk('IDAT', zlib.deflateSync(Buffer.alloc((width * 4 + 1) * height))),
    chunk('IEND', Buffer.alloc(0)),
  ]);
  pngs.set(key, bytes);
  return bytes;
}

function fixture(script, originalConfig, options = {}) {
  const {count = 5, box = {width: 90, height: 150}, transform = null,
    hold = false, decodeFail = false, fetchFail = false, status = 200} = options;
  const config = {...originalConfig, pages: Array.from({length: count}, () => ({...box}))};
  const requests = [];
  const revoked = [];
  const blobs = new Map();
  const frames = [];
  const windowEvents = new Map();
  let serial = 0;
  let shown = [1];
  const element = () => ({
    listeners: new Map(), value: '', textContent: '', disabled: false,
    addEventListener(event, callback) { this.listeners.set(event, callback); },
    dispatch(event) { this.listeners.get(event)?.(); },
  });
  const controls = Object.fromEntries([
    'page-picker', 'previous-page', 'next-page', 'zoom', 'status', 'resolution-status', 'retry-native-detail',
  ].map(id => [id, element()]));
  controls['retry-native-detail'].hidden = true;
  const images = Array.from({length: count}, (_, i) => ({src: `data:base-${i + 1}`, className: 'source-scale-1'}));
  const pageNodes = images.map((image, i) => ({
    ...element(),
    querySelector: () => image,
    scrollIntoView() { shown = [i + 1]; },
    focus() {},
    getBoundingClientRect() {
      const index = shown.indexOf(i + 1);
      return index >= 0 ? {top: 200 + index * 100, bottom: 300 + index * 100}
        : {top: 1200 + i * 100, bottom: 1400 + i * 100};
    },
  }));
  const main = element();
  const classes = new Set();
  class FixtureURL extends URL {
    static createObjectURL(blob) {
      const url = `blob:test-${++serial}`;
      blobs.set(url, blob);
      return url;
    }
    static revokeObjectURL(url) {
      revoked.push(url);
      blobs.delete(url);
    }
  }
  const envelope = url => {
    const page = Number(url.searchParams.get('page'));
    const scale = Number(url.searchParams.get('scale'));
    const width = Math.ceil(box.width * scale / 60);
    const height = Math.ceil(box.height * scale / 60);
    const bytes = png(width, height);
    return {
      schema: 'pliego.preview-resolution-response', version: 1,
      bundle_sha256: config.bundle_sha256, base_preview_sha256: config.base_preview_sha256,
      receipt_sha256: 'sha256:' + 'a'.repeat(64), page, scale, dpi: 96 * scale,
      width, height, media_type: 'image/png',
      sha256: 'sha256:' + createHash('sha256').update(bytes).digest('hex'),
      bytes: bytes.length, png_base64: bytes.toString('base64'),
    };
  };
  const context = {
    console, Blob, URL: FixtureURL, URLSearchParams, AbortController,
    Uint8Array, DataView, TextDecoder, crypto: webcrypto, atob,
    requestAnimationFrame: callback => frames.push(callback),
    window: {
      innerHeight: 800,
      location: {href: 'https://viewer.test/document', origin: 'https://viewer.test'},
      addEventListener: (event, callback) => windowEvents.set(event, callback),
    },
    document: {
      querySelectorAll: () => pageNodes,
      getElementById: id => controls[id],
      querySelector: () => main,
      documentElement: {classList: {
        add: value => classes.add(value),
        remove: (...values) => values.forEach(value => classes.delete(value)),
      }},
    },
    // Image decoding is a controlled seam; real browser decoding is a separate smoke check.
    Image: class {
      set src(value) { this.source = value; }
      async decode() {
        if (decodeFail) throw new Error('decode failed');
        const bytes = Buffer.from(await blobs.get(this.source).arrayBuffer());
        this.naturalWidth = bytes.readUInt32BE(16);
        this.naturalHeight = bytes.readUInt32BE(20);
      }
    },
    fetch(input, fetchOptions) {
      const url = new URL(input);
      const request = {url, options: fetchOptions};
      requests.push(request);
      if (fetchFail) return Promise.reject(new Error('connection failed'));
      const result = envelope(url);
      if (transform) transform(result);
      const response = () => new Response(JSON.stringify(result), {
        status, headers: {'Content-Type': 'application/json'},
      });
      if (!hold) return Promise.resolve(response());
      // Ignore abort deliberately: an old server response must still be rejected.
      return new Promise(resolve => { request.resolve = () => resolve(response()); });
    },
  };
  vm.createContext(context);
  const instrumented = script.replace(/const config = .*;/, `const config = ${JSON.stringify(config)};`)
    .replace("document.documentElement.classList.add('enhanced');", `
      globalThis.state = {cache, get memory() {return memory}, get pending() {return pending}, get suspended() {return suspended}};
      document.documentElement.classList.add('enhanced');`);
  vm.runInContext(instrumented, context);
  const flushFrames = () => { while (frames.length) frames.shift()(); };
  const scroll = numbers => {
    shown = numbers;
    windowEvents.get('scroll')();
    flushFrames();
  };
  flushFrames();
  return {
    context, controls, images, requests, revoked, blobs, classes, windowEvents,
    setZoom(value) { controls.zoom.value = String(value); controls.zoom.dispatch('change'); },
    go(page) {
      controls['page-picker'].value = String(page);
      controls['page-picker'].dispatch('change');
      scroll([page]);
    },
    scroll,
  };
}

async function until(condition, message) {
  const deadline = Date.now() + 5000;
  while (!condition() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 5));
  assert.ok(condition(), message);
}
const settle = viewer => until(() => !viewer.context.state.pending, 'viewer request did not settle');

async function main() {
  const html = viewerHtml();
  const script = /<script nonce="[^"]+">([\s\S]*)<\/script>/.exec(html)?.[1];
  assert.ok(script, 'native viewer script missing');
  const originalConfig = JSON.parse(/const config = (.*);/.exec(script)[1]);
  assert.ok(originalConfig?.endpoint, 'native endpoint configuration missing');
  assert.match(html, /<button id="retry-native-detail" type="button" hidden>Retry native detail<\/button>/);
  assert.match(html, /\.sheet\{position:relative;overflow:hidden;/);
  for (const [scale, width, height] of [[1, 2, 3], [2, 3, 5], [3, 5, 8]]) {
    const selector = `#sheet-1 .source-scale-${scale}{width:calc(${width}px / ${scale} * var(--zoom));height:calc(${height}px / ${scale} * var(--zoom))}`;
    assert.ok(html.includes(selector), `fractional raster preset missing for scale ${scale}`);
    // A painted point must keep AU/60 coordinates; ceil padding is clipped.
    for (const zoom of [0.5, 1, 1.25, 2.5, 3]) {
      const imageWidth = width / scale * zoom;
      const paintedX = (30 / 60 * scale) / width * imageWidth;
      assert.ok(Math.abs(paintedX - 30 / 60 * zoom) < 1e-12);
      const imageHeight = height / scale * zoom;
      const paintedY = (60 / 60 * scale) / height * imageHeight;
      assert.ok(Math.abs(paintedY - 60 / 60 * zoom) < 1e-12);
    }
  }
  const create = options => fixture(script, originalConfig, options);

  let unavailable = true;
  const retried = create({transform() { if (unavailable) throw new Error('temporary native detail outage'); }});
  const retry = retried.controls['retry-native-detail'];
  assert.ok(retry.hidden, 'retry action shown without an error');
  retried.go(3);
  retried.setZoom(2.5);
  await settle(retried);
  assert.equal(retried.requests.length, 1, 'failed detail retried automatically');
  assert.equal(retried.images[2].src, 'data:base-3');
  assert.ok(!retry.hidden, 'detail failure does not offer retry');
  unavailable = false;
  retry.dispatch('click');
  retry.dispatch('click');
  assert.ok(retry.hidden, 'retry action remains available during the request');
  await settle(retried);
  assert.equal(retried.requests.length, 2, 'retry duplicated or omitted the current detail request');
  assert.equal(retried.requests[1].url.href, retried.requests[0].url.href, 'retry changed generation, page or scale');
  assert.equal(retried.controls['page-picker'].value, '3', 'retry moved to another page');
  assert.equal(retried.controls.zoom.value, '2.5', 'retry changed zoom');
  assert.ok(retried.classes.has('zoom-250'));
  assert.equal(retried.images[2].className, 'source-scale-3');
  assert.match(retried.images[2].src, /^blob:/);
  assert.ok(retry.hidden, 'successful retry still offers an error action');
  assert.match(retried.controls['resolution-status'].textContent, /288 DPI/);
  retried.setZoom(1);
  retry.dispatch('click');
  assert.equal(retried.requests.length, 2, 'base preview accepted a detail retry');

  let prefetchOutage = true;
  const prefetched = create({hold: true, transform(result) {
    if (prefetchOutage && result.page === 3) throw new Error('temporary current-page outage');
  }});
  prefetched.go(3);
  prefetched.scroll([3, 4]);
  prefetched.setZoom(2);
  await until(() => prefetched.requests.length === 2, 'visible-page prefetch did not start after current-page failure');
  assert.equal(prefetched.context.state.pending.page, 4);
  assert.ok(!prefetched.controls['retry-native-detail'].hidden);
  prefetchOutage = false;
  prefetched.controls['retry-native-detail'].dispatch('click');
  assert.ok(prefetched.requests[1].options.signal.aborted, 'retry did not supersede neighboring-page prefetch');
  assert.equal(prefetched.requests.length, 2, 'retry bypassed the single pending request');
  prefetched.requests[1].resolve();
  await until(() => prefetched.requests.length === 3, 'retry did not resume the current page after aborted prefetch');
  assert.equal(prefetched.requests[2].url.href, prefetched.requests[0].url.href);
  assert.equal(prefetched.images[3].src, 'data:base-4', 'stale prefetch changed a page after retry');
  prefetched.requests[2].resolve();
  await settle(prefetched);
  assert.equal(prefetched.requests.length, 3, 'retry restarted an unbounded prefetch queue');
  assert.equal(prefetched.controls['page-picker'].value, '3');
  assert.equal(prefetched.controls.zoom.value, '2');
  assert.equal(prefetched.images[2].className, 'source-scale-2');
  assert.ok(prefetched.controls['retry-native-detail'].hidden);

  const viewer = create();
  assert.equal(viewer.requests.length, 0, 'eager native request at base zoom');
  assert.equal(viewer.images[0].className, 'source-scale-1');
  viewer.setZoom(1.25);
  await settle(viewer);
  assert.equal(viewer.requests.length, 1, 'offscreen page requested');
  const first = viewer.requests[0];
  assert.equal(first.url.searchParams.get('scale'), '2');
  assert.equal(first.url.searchParams.get('page'), '1');
  assert.deepEqual([...first.url.searchParams.keys()].sort(), [
    'base_preview_sha256', 'bundle_sha256', 'page', 'scale',
  ]);
  assert.equal(first.options.method, 'GET');
  assert.equal(first.options.credentials, 'same-origin');
  assert.equal(first.options.redirect, 'error');
  assert.match(viewer.images[0].src, /^blob:/);
  assert.equal(viewer.images[0].className, 'source-scale-2');
  assert.match(viewer.controls['resolution-status'].textContent, /192 DPI/);
  for (const page of [2, 3, 4, 5]) {
    viewer.go(page);
    await settle(viewer);
    assert.ok(viewer.context.state.cache.size <= 3);
    assert.ok(viewer.context.state.memory <= 64 * 1024 * 1024);
  }
  assert.ok(viewer.revoked.length >= 2, 'evicted URLs retained');
  assert.equal(viewer.images[0].src, 'data:base-1', 'evicted image did not restore its base');
  assert.equal(viewer.images[0].className, 'source-scale-1');
  const beforeHit = viewer.requests.length;
  viewer.go(4);
  await settle(viewer);
  assert.equal(viewer.requests.length, beforeHit, 'retained native image was requested again');
  viewer.setZoom(0.75);
  await settle(viewer);
  assert.equal(viewer.requests.length, beforeHit, 'bitmap downscale requested native output');
  assert.ok(viewer.images.every((image, i) => image.src === `data:base-${i + 1}`));
  assert.ok(viewer.images.every(image => image.className === 'source-scale-1'));
  viewer.windowEvents.get('pagehide')();
  assert.equal(viewer.context.state.cache.size, 0);
  assert.equal(viewer.context.state.memory, 0);
  assert.equal(viewer.blobs.size, 0);

  const fractional = create();
  fractional.setZoom(2.5);
  await settle(fractional);
  assert.equal(fractional.requests[0].url.searchParams.get('scale'), '3');
  assert.equal(fractional.images[0].className, 'source-scale-3');

  const visible = create();
  visible.scroll([1, 2, 3, 4]);
  visible.setZoom(2);
  await settle(visible);
  assert.deepEqual(visible.requests.map(request => request.url.searchParams.get('page')), ['1', '2', '3']);

  const hidden = create({hold: true});
  hidden.scroll([1, 2, 3]);
  hidden.setZoom(2);
  assert.equal(hidden.requests.length, 1);
  hidden.windowEvents.get('pagehide')();
  assert.ok(hidden.context.state.suspended);
  assert.ok(hidden.requests[0].options.signal.aborted);
  hidden.requests[0].resolve();
  await settle(hidden);
  hidden.scroll([2, 3]);
  assert.equal(hidden.requests.length, 1, 'hidden viewer restarted its pending queue');
  assert.equal(hidden.context.state.cache.size, 0);
  assert.equal(hidden.blobs.size, 0);
  hidden.windowEvents.get('pageshow')({persisted: false});
  assert.equal(hidden.requests.length, 1, 'ordinary pageshow resumed a hidden instance');
  hidden.windowEvents.get('pageshow')({persisted: true});
  assert.ok(!hidden.context.state.suspended);
  assert.equal(hidden.requests.length, 2, 'BFcache restore did not resume the current page');
  hidden.requests[1].resolve();
  await until(() => hidden.requests.length === 3, 'BFcache restore did not resume the visible queue');
  hidden.requests[2].resolve();
  await settle(hidden);
  assert.ok(hidden.context.state.cache.size > 0);

  for (const transform of [
    result => { result.bundle_sha256 = 'sha256:' + 'b'.repeat(64); },
    result => { result.base_preview_sha256 = 'sha256:' + 'b'.repeat(64); },
    result => { result.page++; }, result => { result.scale = 4; },
    result => { result.dpi = 999; }, result => { result.width++; },
    result => { result.sha256 = 'sha256:' + 'b'.repeat(64); },
    result => { result.extra = true; },
    result => { result.png_base64 = 'a'.repeat(result.png_base64.length); },
  ]) {
    const invalid = create({transform});
    invalid.setZoom(2);
    await settle(invalid);
    assert.equal(invalid.images[0].src, 'data:base-1');
    assert.match(invalid.controls['resolution-status'].textContent, /unavailable/);
    assert.equal(invalid.context.state.cache.size, 0);
  }
  for (const options of [{decodeFail: true}, {fetchFail: true}, {status: 503}]) {
    const failed = create(options);
    failed.setZoom(2);
    await settle(failed);
    assert.equal(failed.images[0].src, 'data:base-1');
    assert.match(failed.controls['resolution-status'].textContent, /unavailable/);
    assert.equal(failed.blobs.size, 0);
    assert.equal(failed.context.state.memory, 0);
  }

  const staleScale = create({hold: true});
  staleScale.setZoom(2);
  staleScale.setZoom(4);
  assert.ok(staleScale.requests[0].options.signal.aborted);
  staleScale.requests[0].resolve();
  await until(() => staleScale.requests.length === 2, 'replacement zoom request missing');
  assert.equal(staleScale.images[0].src, 'data:base-1');
  assert.equal(staleScale.requests[1].url.searchParams.get('scale'), '4');
  staleScale.requests[1].resolve();
  await settle(staleScale);
  assert.match(staleScale.controls['resolution-status'].textContent, /384 DPI/);

  const stalePage = create({hold: true});
  stalePage.setZoom(2);
  stalePage.go(2);
  assert.ok(stalePage.requests[0].options.signal.aborted);
  stalePage.requests[0].resolve();
  await until(() => stalePage.requests.length === 2, 'replacement page request missing');
  assert.equal(stalePage.images[0].src, 'data:base-1');
  assert.equal(stalePage.requests[1].url.searchParams.get('page'), '2');
  stalePage.requests[1].resolve();
  await settle(stalePage);
  assert.match(stalePage.images[1].src, /^blob:/);

  const large = create({box: {width: 60000, height: 60000}});
  const largeCost = 64000000 + png(4000, 4000).byteLength;
  large.setZoom(4);
  await settle(large);
  assert.equal(large.context.state.memory, largeCost);
  large.go(2);
  await settle(large);
  assert.equal(large.context.state.cache.size, 1);
  assert.equal(large.context.state.memory, largeCost);
  assert.equal(large.images[0].src, 'data:base-1');
  assert.match(large.images[1].src, /^blob:/);

  const oversized = create({box: {width: 60000, height: 60000}, transform(result) {
    if (result.page !== 2) return;
    const bytes = Buffer.concat([Buffer.from(result.png_base64, 'base64'), Buffer.alloc(4 * 1024 * 1024)]);
    result.bytes = bytes.length;
    result.png_base64 = bytes.toString('base64');
    result.sha256 = 'sha256:' + createHash('sha256').update(bytes).digest('hex');
  }});
  oversized.setZoom(4);
  await settle(oversized);
  const retained = oversized.images[0].src;
  oversized.go(2);
  await settle(oversized);
  assert.equal(oversized.images[1].src, 'data:base-2');
  assert.equal(oversized.images[0].src, retained, 'oversized entry evicted a valid image');
  assert.equal(oversized.context.state.cache.size, 1);
  assert.equal(oversized.context.state.memory, largeCost);
  assert.match(oversized.controls['resolution-status'].textContent, /unavailable/);
  console.log('Viewer client: fractional raster presets, lazy GET, identity/hash, failure fallback, stale abort, pagehide/BFcache, cache hit/eviction, 3 entries, 64MiB PNG/pixel budget and oversized rejection passed (controlled DOM/decoder; no render/approval).');
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
}).finally(() => {
  if (ownedDirectory === null) return;
  const resolved = fs.realpathSync(ownedDirectory);
  const temporaryRoot = fs.realpathSync(os.tmpdir());
  assert.equal(path.dirname(resolved), temporaryRoot, 'cleanup escaped temporary root');
  assert.ok(path.basename(resolved).startsWith('pliego-viewer-client-'), 'unexpected cleanup target');
  fs.rmSync(resolved, {recursive: true, force: true});
});
