#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Build and read back a local unsigned Obscura runtime archive, never publish."""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import tarfile
import tomllib
import zipfile

TARGETS = {
    'x86_64-unknown-linux-gnu': 'linux-x86_64',
    'x86_64-pc-windows-msvc': 'windows-x86_64',
    'x86_64-apple-darwin': 'macos-x86_64',
    'aarch64-apple-darwin': 'macos-aarch64',
}

def sha(data):
    return hashlib.sha256(data).hexdigest()

def json_bytes(data):
    return (json.dumps(data, sort_keys=True, indent=2, ensure_ascii=True) + '\n').encode()

def run(args, cwd):
    return subprocess.check_output(args, cwd=cwd, stderr=subprocess.PIPE, timeout=90)

def package(source, binary, output):
    source, binary = source.resolve(strict=True), binary.resolve(strict=True)
    if not source.is_dir() or not binary.is_file():
        raise ValueError("source must be a checkout and binary a native executable file")
    commit = run(['git', 'rev-parse', '--verify', 'HEAD'], source).decode().strip()
    if run(['git', 'status', '--porcelain', '--untracked-files=all'], source).strip():
        raise ValueError("candidate source must be a clean checkout")
    provenance = json.loads(run([binary, '--engine-provenance'], source))
    contract = json.loads(run([binary, '--contract-probe'], source))
    engine = provenance['engine']
    target = TARGETS[engine['runtime']['target']]
    payload = binary.read_bytes()
    if not (provenance.get('schema') == 'pliego.engine-provenance'
            and provenance.get('renderer', {}).get('name') == 'obscura'
            and provenance.get('servo_runtime') is False and contract.get('engine') == engine
            and engine['source_commit'] == commit
            and engine['runtime']['binary_sha256'] == 'sha256:' + sha(payload)):
        raise ValueError("source, engine, platform and executable identity do not match")
    name = engine['version']
    if re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+-[A-Za-z0-9.]+', name) is None:
        raise ValueError("local candidate needs an explicit prerelease identifier")
    flavour = 'zip' if target.startswith('windows') else 'tar.gz'
    root = f'pliego-{name}-{target}'
    if output.name != f'{root}.{flavour}':
        raise ValueError(f"output filename must be {root}.{flavour}")
    exe = 'pliego.exe' if flavour == 'zip' else 'pliego'
    doc = Path('bridge/ports/probe')
    tree = run(['cargo', 'tree', '--locked', '--offline', '--target',
                engine['runtime']['target'], '--edges', 'normal', '--prefix', 'depth',
                '--format', '{p}|{l}'], source / doc).decode()
    for spelling in {str(source), str(source).replace('\\', '/')}:
        tree = tree.replace(spelling, '<source>')
    if re.search(r' \((?:/|[A-Za-z]:[\\/]|\\\\)', tree):
        raise ValueError("native manifest unexpectedly contains an absolute host path")
    files = {
        exe: payload,
        'LICENSE': (source / 'LICENSE').read_bytes(),
        'licenses/obscura/LICENSE': (source / 'obscura/LICENSE').read_bytes(),
        'BUILD-OBSCURA.md': (source / 'BUILD-OBSCURA.md').read_bytes(),
        'SOURCE.txt': f'Local candidate source commit: {commit}\nNo public tag or signing claimed.\n'.encode(),
        'runtime-contract.json': json_bytes(contract),
        'engine-provenance.json': json_bytes(provenance),
        'cargo-tree.txt': tree.encode(),
    }
    with (source / doc / 'Cargo.lock').open('rb') as f:
        versions = [q['version'] for q in tomllib.load(f)['package'] if q['name'] == 'v8']
    if len(versions) != 1 or re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', versions[0]) is None:
        raise ValueError("no unambiguous Rusty V8 notice version for this package")
    for component in ('krilla-0.8.2', 'rusty-v8-' + versions[0]):
        prefix = f'licenses/{component}/'
        paths = sorted((source / prefix).iterdir())
        for p in paths:
            if not p.is_file() or p.is_symlink() or not re.fullmatch(r'[A-Za-z0-9_.+-]+', p.name):
                raise ValueError("license input is not a safe regular file")
            files[prefix + p.name] = p.read_bytes()
    fonts = source / 'obscura/crates/obscura-render/assets'
    for name in ('FONT-PROVENANCE.md', 'FONT-SHA256SUMS.txt', 'LICENSE-DEJAVU.txt',
                 'LICENSE-LIBERATION.txt', 'LICENSE-NOTO-COLOR-EMOJI.txt'):
        files[f'licenses/fonts/{name}'] = (fonts / name).read_bytes()
    files['RECEIPT.json'] = json_bytes({
        'schema': 'pliego.local-document-candidate', 'version': 1, 'status': 'unsigned-local',
        'target': target, 'source_commit': commit, 'runtime': exe,
        'cargo_lock_sha256': sha((source / doc / 'Cargo.lock').read_bytes()),
        'native_link_inventory_complete': False,
        'public_release_ready': False,
        'files': {p: sha(b) for p, b in sorted(files.items())},
    })
    if binary.read_bytes() != payload:
        raise ValueError("executable changed during packaging")
    with output.open('xb') as f:
        if flavour == 'zip':
            with zipfile.ZipFile(f, 'w') as z:
                for path, data in sorted(files.items()):
                    entry = zipfile.ZipInfo(f'{root}/{path}')
                    entry.create_system = 3
                    entry.external_attr = (0o100755 if path == exe else 0o100644) << 16
                    z.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=6)
        else:
            with gzip.GzipFile(fileobj=f, filename='', mode='wb', mtime=0) as g:
                with tarfile.open(fileobj=g, mode='w|', format=tarfile.USTAR_FORMAT) as t:
                    for path, data in sorted(files.items()):
                        entry = tarfile.TarInfo(f'{root}/{path}')
                        entry.mode = 0o755 if path == exe else 0o644
                        entry.size = len(data)
                        t.addfile(entry, io.BytesIO(data))
    expected = {f'{root}/{p}': sha(b) for p, b in files.items()}
    if flavour == 'zip':
        with zipfile.ZipFile(output) as z:
            observed = [(p, sha(z.read(p))) for p in z.namelist()]
    else:
        with tarfile.open(output, 'r:gz') as t:
            observed = [(p.name, sha(t.extractfile(p).read())) for p in t if p.isfile()]
    if len(observed) != len(expected) or dict(observed) != expected:
        raise ValueError("archive readback did not match the native and staged bytes")
    with output.open('rb') as f:
        return {'archive': output.name, 'sha256': hashlib.file_digest(f, 'sha256').hexdigest(),
                'files_verified': len(observed), 'source_commit': commit, 'target': target}

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--source', type=Path, required=True)
    p.add_argument('--binary', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    args = p.parse_args()
    print(json.dumps(package(args.source, args.binary, args.output), sort_keys=True))

if __name__ == '__main__':
    main()
