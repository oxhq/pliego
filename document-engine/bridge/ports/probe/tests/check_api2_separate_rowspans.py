# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""API 2 ownership checks for whole rowspans. Never synthesize a legacy layout trace."""
from pathlib import Path
import subprocess
import sys
import check_table_rowspans as old
from check_api2_native_fragments import render, digest

here = Path(__file__).resolve().parent
fixtures = here / 'fixtures/table-rowspans'
assets = here.parents[3] / 'obscura/crates/obscura-render/assets'
binary = Path(sys.argv[1]).resolve()
out = Path(sys.argv[2]).resolve()
out.mkdir(mode=0o700)
fonts = ['liberation-mono', 'liberation-mono-bold', 'liberation-sans',
         'liberation-sans-bold', 'liberation-serif', 'liberation-serif-bold',
         'dejavu-sans', 'dejavu-sans-bold']
resources = {'fonts/' + f + '.ttf': ('application/octet-stream', (assets / (f + '.ttf')).read_bytes())
             for f in fonts}

def run(name, source, h=140, reject=None):
    job = out / name
    entries = {**resources, 'index.html': ('text/html;charset=utf-8', source)}
    scene, error = render(binary, job, entries, 240 * 60, h * 60, [600] * 4)
    print(name, digest(source), error, flush=True)
    pdf = job / 'delivery/document.pdf'
    if reject:
        old.require(error is not None and 'SCENE_ENCODING_FAILED' in str(error) and reject in str(error),
                    f'{name}: wrong rejection {error}')
        old.require(not pdf.exists(), f'{name}: PDF published after rejection')
        return
    old.require(not error, f'{name}: {error}')
    pages = old.text_pages(scene)
    geometry = old.token_geometry(pages)
    print(name, geometry, flush=True)
    native = subprocess.check_output(['pdftotext', '-raw', str(pdf), '-']).decode().split('\f')
    old.require(len(pages) == len(native) - 1, f'{name}: PDF/scene page count')
    for lines, text in zip(pages, native):
        old.require(''.join(old.text_tokens([lines])) == ''.join(text.split()),
                    f'{name}: PDF differs from source scene: {text}')
    return pages, geometry, scene

src = (fixtures / 'index.html').read_bytes()
forced = (fixtures / 'forced-cross-page.html').read_bytes()
pages, geo, _ = run('contained', src)
old.require(len(pages) == 2 and old.text_tokens(pages) == old.CONTAINED_TEXT,
            'contained page count or text')
old.require([geo[t][0] for t in old.CONTAINED_TEXT] == [0, 0, 0, 1, 1, 1, 1, 1], 'split span')
old.require(len({geo[t][1] for t in ('R0A', 'SPAN', 'TAILA')}) == 1 and
            len({geo[t][1] for t in ('R0B', 'R1B', 'R2B', 'TAILB')}) == 1 and
            geo['R0A'][1] < geo['R0B'][1], 'logical columns drifted')
run('forced', forced, reject='unsupported-table-rowspan-pagination:')
run('collapse', src.replace(b'collapse: separate', b'collapse: collapse'), reject='collapsed-table-borders:')
run('oversize', src, h=80, reject='unsupported-table-rowspan-pagination:')
pages, geo, _ = run('exact-fit', src.replace(b'44px', b'24px'))
old.require(len(pages) == 2 and old.text_tokens(pages) == old.CONTAINED_TEXT and
            [geo[t][0] for t in old.CONTAINED_TEXT] == [0, 0, 0, 0, 0, 0, 1, 1], 'fit moved')
chain = b"""<!doctype html><style>body{margin:0;font:14px/20px sans-serif}div{height:28px}
table{width:210px;border-spacing:0;border-collapse:separate;table-layout:fixed}
tr{height:32px}td{vertical-align:top;padding:0}</style><div>Lead</div>
<table><tbody><tr><td>A</td><td>B</td><td>C</td></tr>
<tr><td rowspan=2>D</td><td>E</td><td>F</td></tr>
<tr><td rowspan=2>G</td><td>H</td></tr>
<tr><td>I</td><td>J</td></tr></tbody></table>"""
pages, geo, _ = run('chain', chain)
old.require([old.text_tokens([p]) for p in pages] == [['Lead','A','B','C'],list('DEFGHIJ')],
            'transitively overlapping span run split')
old.require(geo['A'][1] == geo['D'][1] == geo['I'][1] and
            geo['B'][1] == geo['E'][1] == geo['G'][1] and
            geo['C'][1] == geo['F'][1] == geo['H'][1] == geo['J'][1], 'chain columns drifted')
_, _, painted = run('painted', src.replace(b'vertical-align: top;', b'vertical-align: top; } td[rowspan] { background: #13579b;'))
solid = [(page, op['bounds']) for page, data in enumerate(painted['pages'])
         for op in data['operations'] if op.get('fill') == {'r': 0x13, 'g': 0x57, 'b': 0x9b, 'a': 255}]
old.require(solid == [(1, {'x': 600, 'y': 600, 'width': 4200, 'height': 3840})],
            f'spanning fill detached from its native cell/page: {solid}')
print('API 2 separate rowspans: passed')
