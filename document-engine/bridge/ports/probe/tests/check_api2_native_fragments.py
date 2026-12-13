#!/usr/bin/env python3
"""Run the native document engine through its actual API2 command, with no host fonts."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import shutil
import tempfile


def digest(data):
    return 'sha256:' + hashlib.sha256(data).hexdigest()


def encode(value):
    return json.dumps(value, separators=(',', ':')).encode() + b'\n'


def entry(path, media, data):
    return dict(path=path, media_type=media, sha256=digest(data), bytes=len(data))


def render(binary, job, files, width, height, margins):
    job.mkdir(mode=0o700)
    entries = []
    for name, (media, data) in sorted(files.items()):
        target = job / 'input' / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        entries.append(entry(name, media, data))
    manifest = encode(dict(schema='pliego.input-manifest', version=1,
                           url_root='pliego-input:///', entries=entries))
    (job / 'input-manifest.json').write_bytes(manifest)
    page = dict(size=dict(width_app_units=width, height_app_units=height),
                margins_app_units=dict(zip(('top', 'right', 'bottom', 'left'), margins)),
                geometry_authority='request-only-v1')
    request = dict(
        schema='pliego.render-request', version=1, api=2, profile=None,
        input=dict(entrypoint='index.html', manifest=entry(
            'input-manifest.json', 'application/vnd.pliego.input-manifest+json', manifest)),
        environment=dict(locale='en-US', timezone='UTC'), page=page,
        resources=dict(network='deny', host_fonts='deny'),
        time=dict(policy_version=1, epoch_unix_ms=946684800000, initial_offset_ns=0),
        settlement=dict(policy_version=1, infinite_source_policy='fail', empty_checkpoints=2,
                        limits=dict(virtual_span_ms=86400000, ordinary_tasks=100000,
                                    microtasks=1000000, rendering_opportunities=10000,
                                    mutations=1000000, host_wall_ms=60000)),
        diagnostics=dict(retention='always'))
    proc = subprocess.run([binary, 'render-api2'], cwd=job, input=encode(request),
                          capture_output=True, timeout=65)
    assert not proc.stderr, proc.stderr[-500:]
    reply = json.loads(proc.stdout)
    assert reply['request'] == request, reply
    delivery = job / 'delivery'
    if reply['status'] == 'failed':
        assert proc.returncode != 0 and reply['delivery'] is None and not delivery.exists()
        return None, json.loads((job / 'diagnostics/failure.json').read_bytes())
    assert proc.returncode == 0 and reply['status'] == 'success', reply
    entries = json.loads((delivery / 'bundle.json').read_bytes())['entries']
    assert {e['path'] for e in entries} >= {'scene.json', 'document.pdf'}
    for item in entries:
        data = (delivery / item['path']).read_bytes()
        assert len(data) == item['bytes'] and digest(data) == item['sha256']
    assert (delivery / 'document.pdf').read_bytes().startswith(b'%PDF-')
    scene = json.loads((delivery / 'scene.json').read_bytes())
    assert scene['request_page'] == page
    for i, leaf in enumerate(scene['pages'], 1):
        assert leaf['number'] == i
        assert leaf['size_app_units'] == dict(width=width, height=height)
        assert leaf['margins_app_units'] == page['margins_app_units']
    return scene, None


def run(binary, root):
    font = (Path(__file__).parent / 'fixtures/text-scene/Ahem.ttf').read_bytes()
    assert digest(font) == 'sha256:b719ecb31c5b21fc573c03f6421c74ac63c271a5a3ff841e34f9705fb94b8448'
    margins = (1223, 99, 789, 885)
    def case(name, body, expected=None, *, width=60, height=80, css='', omit=None, denial=None):
        markup = '<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="styles/sheet.css"><body>' + body
        style = ("@font-face{font-family:Ahem;src:url('../fonts/Ahem.ttf')} "
                 "html,body,p{margin:0;font:12px/20px Ahem} table{border-spacing:0}"
                 "td,th{font:12px/20px Ahem;padding:0;border:0;text-align:left}" + css)
        files = {'index.html': ('text/html;charset=utf-8', markup.encode()),
                 'fonts/Ahem.ttf': ('application/octet-stream', font),
                 'styles/sheet.css': ('text/css;charset=utf-8', style.encode())}
        if omit:
            del files[omit]
        top, right, bottom, left = margins
        scene, error = render(binary, root / name, files, width * 60 + left + right,
                              height * 60 + top + bottom, margins)
        if denial is not None:
            assert scene is None and error['code'] == denial, (name, error)
            print(name, 'rejected', denial)
            return
        assert not error and expected, (name, error)
        assert len(scene['pages']) == len(expected), name
        for page, lines in zip(scene['pages'], expected):
            ops = page['operations']
            assert [op['text'] for op in ops] == lines, (name, lines, ops)
            for idx, op in enumerate(ops):
                assert op['font']['resource'] == digest(font)
                # A soft wrap carries one collapsed source byte on the next
                # cluster, not a synthetic glyph. Each visible letter is 12px.
                offset = int(op['text'].startswith(' '))
                glyphs = op['glyphs']
                assert len(glyphs) == len(op['text']) - offset
                for col, glyph in enumerate(glyphs):
                    assert glyph['x'] == left + 720 * col
                    assert glyph['y'] == top + 816 + 1200 * idx
                    assert glyph['advance'] == 720
                    assert glyph['text_range'] == dict(start=0 if not col else col + offset,
                                                       end=col + 1 + offset)
        if shutil.which('pdftotext'):
            data = subprocess.check_output(
                ['pdftotext', '-raw', root / name / 'delivery/document.pdf', '-']).decode()
            assert [p.split() for p in data.split('\f') if p] == [
                [line.strip() for line in lines] for lines in expected], (name, data)
        print(name, 'accepted', len(expected), 'page(s)')

    rows = ['R%02d' % i for i in range(13)]
    wrapped = ['R00'] + [' ' + item for item in rows[1:]]
    pages = [wrapped[:4], wrapped[4:8], wrapped[8:11], wrapped[11:]]
    case('natural', '<p>' + ' '.join(rows) + '</p>', pages)
    case('oversized-avoid', '<p style="break-inside:avoid-page">' + ' '.join(rows) + '</p>', pages)
    case('before', '<div>ONE</div><div style="break-before:page">TWO</div>', [['ONE'], ['TWO']])
    case('after', '<div style="break-after:page">ONE</div><div>TWO</div>', [['ONE'], ['TWO']])
    lead = '<div>ONE</div><div>TWO</div><div>END</div>'
    case('avoid', lead + '<p style="break-inside:avoid">FIT ALL</p>',
         [['ONE', 'TWO', 'END'], ['FIT', ' ALL']])
    case('control', lead + '<p>FIT ALL</p>', [['ONE', 'TWO', 'END', 'FIT'], [' ALL']])
    table = ('<div style="height:60px">ONE</div><table><thead><tr><th>HDR</th></tr></thead>'
             '<tbody>' + ''.join('<tr><td>' + r + '</td></tr>' for r in rows[:5]) + '</tbody></table>')
    case('headers', table, [['ONE'], ['HDR'] + rows[:3], ['HDR'] + rows[3:5]], width=90)
    # The outer avoid rule yields only when the table cannot fit an entire
    # page: repeat the header on each part but emit the terminal footer once.
    keep = 'table{break-inside:avoid}'
    oversized = table.replace('</table>', '<tfoot><tr><td>SUM</td></tr></tfoot></table>')
    case('table-oversized', oversized,
         [['ONE'], ['HDR'] + rows[:3], ['HDR'] + rows[3:5] + ['SUM']], width=90, css=keep)
    fits = ('<div>ONE</div><div>TWO</div><table><thead><tr><th>HDR</th></tr></thead>'
            '<tbody><tr><td>AAA</td></tr><tr><td>BBB</td></tr></tbody></table>')
    case('table-fit', fits, [['ONE', 'TWO'], ['HDR', 'AAA', 'BBB']], width=90, css=keep)
    case('table-control', fits, [['ONE', 'TWO', 'HDR', 'AAA'], ['HDR', 'BBB']], width=90)
    case('no-sheet', 'ONE', omit='styles/sheet.css', denial='RESOURCE_DENIED')
    case('no-font', 'ONE', omit='fonts/Ahem.ttf', denial='RESOURCE_DENIED')
    case('late', '<div>ONE</div><div style="break-before:page;height:300px;background:red">TWO</div>',
         denial='CAPTURE_FAILED')


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('this test requires Python assertions')
    with tempfile.TemporaryDirectory() as temp:
        run(Path(sys.argv[1]).resolve(), Path(temp))
