#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Emit unsigned CycloneDX/in-toto inventory sidecars for an existing native archive.

No builds, downloads, keys, signatures or publication. This is a post-build local
inventory, not an attestation of who built the archive or how it was built.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tarfile
import tomllib
import zipfile

from check_pliego_release_archive import check_archive, _read_archive
from package_pliego_release import _plain_directory_path

TARGETS = {
    'windows-x86_64': 'x86_64-pc-windows-msvc',
    'linux-x86_64': 'x86_64-unknown-linux-gnu',
    'macos-x86_64': 'x86_64-apple-darwin',
    'macos-aarch64': 'aarch64-apple-darwin',
}
SERVO_BASE = '313b6d5ecc113b08010ce434140db3ca5abcc71c'


def digest_stream(stream) -> str:
    result = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b''):
        result.update(chunk)
    return result.hexdigest()


def digest(path: Path) -> str:
    with path.open('rb') as stream:
        return digest_stream(stream)


def canonical(value) -> bytes:
    return (json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(',', ':')) + '\n').encode()


def command(argv: list[str], cwd: Path) -> bytes:
    env = dict(os.environ, CARGO_NET_OFFLINE='true', GIT_NO_LAZY_FETCH='1', GIT_TERMINAL_PROMPT='0', GIT_OPTIONAL_LOCKS='0')
    result = subprocess.run(argv, cwd=cwd, env=env, capture_output=True, timeout=120)
    if result.returncode:
        raise ValueError(f'{argv[0]} failed ({result.returncode}): {result.stderr.decode(errors="replace")[-3000:]}')
    return result.stdout


def cargo_components(tree: str, lock: dict, source: Path) -> tuple[list[dict], dict[str, set[str]], str]:
    """Keep Cargo's package-specific normal graph, including repeated DAG edges."""
    components, edges, stack = {}, {}, []
    root = None
    for line in tree.splitlines():
        line = line.removesuffix(' (*)').replace(' (proc-macro)', '')
        match = re.fullmatch(r'(\d+)([A-Za-z0-9_-]+) v([^ ]+)(?: \((.*?)\))?\|(.+)', line)
        if not match:
            raise ValueError(f'Unsupported cargo tree row: {line[:160]}')
        depth, name, version, hint, license_name = match.groups()
        depth = int(depth)
        hint = (hint or '').removesuffix(' (proc-macro)')
        if hint == 'proc-macro':
            hint = ''
        choices = [p for p in lock['package'] if p['name'] == name and p['version'] == version]
        if len(choices) > 1:
            if hint.startswith(('https://', 'http://')):
                choices = [p for p in choices if p.get('source', '').removeprefix('git+').startswith(hint)]
            elif hint:
                choices = [p for p in choices if 'source' not in p]
        if len(choices) != 1:
            raise ValueError(f'Ambiguous or absent lock identity: {name}@{version}')
        package = choices[0]
        origin = package.get('source')
        if origin is None:
            if not hint:
                raise ValueError(f'Path package has no source location: {name}')
            location = Path(hint).resolve().relative_to(source.resolve()).as_posix()
            origin = 'workspace:' + location
        reference = f'cargo:{name}@{version}:{origin}'
        properties = [{'name': 'cargo:source', 'value': origin}]
        if package.get('checksum'):
            checksum = package['checksum']
            if not re.fullmatch('[0-9a-f]{64}', checksum):
                raise ValueError('Invalid registry checksum')
            properties.append({'name': 'cargo:checksum-scope', 'value': 'registry-crate-archive'})
        component = {'type': 'library', 'bom-ref': reference, 'name': name, 'version': version,
                     'purl': f'pkg:cargo/{name}@{version}', 'properties': properties}
        if license_name != 'license unknown':
            component['licenses'] = [{'license': {'name': license_name}}]
        if package.get('checksum'):
            component['hashes'] = [{'alg': 'SHA-256', 'content': package['checksum']}]
        if reference in components and components[reference] != component:
            raise ValueError('Inconsistent repeated component')
        components[reference] = component
        edges.setdefault(reference, set())
        if depth == 0:
            if root is not None or name != 'pliego':
                raise ValueError('Expected one Pliego graph root')
            root = reference
        else:
            if depth > len(stack):
                raise ValueError('Cargo tree depth skips a parent')
            edges[stack[depth - 1]].add(reference)
        stack[depth:] = [reference]
    if root is None:
        raise ValueError('Empty Cargo graph')
    return [components[k] for k in sorted(components)], edges, root


def package_hashes(archive: Path, unpacked: Path) -> dict[str, str]:
    _plain_directory_path(unpacked)
    archived = {}
    if archive.name.endswith('.zip'):
        with zipfile.ZipFile(archive) as reader:
            for member in reader.infolist():
                if not member.is_dir():
                    relative = member.filename.split('/', 1)[1]
                    with reader.open(member) as stream:
                        archived[relative] = digest_stream(stream)
    else:
        with tarfile.open(archive, 'r:gz') as reader:
            for member in reader:
                if member.isfile():
                    relative = member.name.split('/', 1)[1]
                    with reader.extractfile(member) as stream:
                        archived[relative] = digest_stream(stream)
    actual = {}
    for path in unpacked.rglob('*'):
        mode = path.lstat()
        if stat.S_ISLNK(mode.st_mode) or getattr(mode, 'st_file_attributes', 0) & getattr(stat, 'FILE_ATTRIBUTE_REPARSE_POINT', 0x400):
            raise ValueError('Links/reparse points are not an unpacked release')
        if path.is_file():
            actual[path.relative_to(unpacked).as_posix()] = digest(path)
    if actual != archived:
        raise ValueError('Unpacked files differ from archive bytes or inventory')
    return dict(sorted(actual.items()))


def generate(args) -> dict:
    source = args.source.resolve(strict=True)
    archive = args.archive.resolve(strict=True)
    unpacked = args.unpacked.resolve(strict=True)
    if args.out.exists():
        raise ValueError('Output must be a fresh directory')
    head = command(['git', 'rev-parse', 'HEAD'], source).decode().strip()
    if not re.fullmatch('[0-9a-f]{40}', head):
        raise ValueError('Invalid source commit')
    dirty_native = command(['git', 'diff', 'HEAD', '--name-only', '--', 'Cargo.toml', 'Cargo.lock', '.cargo', 'components', 'ports/pliego', 'resources', 'licenses', 'third_party'], source)
    if dirty_native:
        raise ValueError('Native build inputs differ from the archive source commit')
    untracked_native = command(['git', 'ls-files', '--others', '--exclude-standard', '--', 'components', 'ports/pliego', 'resources', 'licenses', 'third_party'], source)
    if untracked_native:
        raise ValueError('Untracked native build inputs cannot be source-bound')
    workspace = tomllib.loads((source / 'Cargo.toml').read_text(encoding='utf-8'))
    version = tomllib.loads((source / 'ports/pliego/Cargo.toml').read_text(encoding='utf-8'))['package']['version']
    _, _, payloads = _read_archive(archive)
    version_lines = payloads['VERSION.txt'].decode('utf-8').splitlines()
    servo_version = workspace['workspace']['package']['version']
    revision = version_lines[2].removeprefix(f'Servo {servo_version}-') if len(version_lines) == 4 else ''
    if not re.fullmatch('[0-9a-f]{7,40}', revision) or not head.startswith(revision) or command(['git', 'rev-parse', revision + '^{commit}'], source).decode().strip() != head:
        raise ValueError('Archive revision is not a unique abbreviation of the source commit')
    errors = check_archive(archive, version=version, bundle=args.bundle,
                           repository_url='https://github.com/oxhq/pliego',
                           servo_version=servo_version,
                           git_sha=revision, servo_base_sha=args.servo_base)
    if errors:
        raise ValueError('Archive contract: ' + '; '.join(errors))
    files = package_hashes(archive, unpacked)
    binary = unpacked / ('pliego.exe' if args.bundle.startswith('windows-') else 'pliego')
    contract = json.loads(command([str(binary), '--contract-probe'], source))
    engine = contract['engine']
    target = TARGETS[args.bundle]
    if contract.get('schema') != 'pliego.runtime-contract' or engine['source_commit'] != head or engine['version'] != version or engine['runtime']['target'] != target or engine['runtime']['binary_sha256'] != 'sha256:' + digest(binary):
        raise ValueError('Executable identity differs from source/target/archive')
    tree_command = [args.cargo, 'tree', '--offline', '--locked', '--target', target, '-p', 'pliego', '--edges', 'normal', '--prefix', 'depth', '--format', '{p}|{l}']
    tree = command(tree_command, source)
    lock = tomllib.loads((source / 'Cargo.lock').read_text(encoding='utf-8'))
    components, edges, root = cargo_components(tree.decode(), lock, source)
    application = next(c for c in components if c['bom-ref'] == root)
    application['type'] = 'application'
    application['hashes'] = [{'alg': 'SHA-256', 'content': digest(binary)}]
    application['properties'].extend([{'name': 'pliego:source-commit', 'value': head}, {'name': 'pliego:target', 'value': target}])
    bundled_files = [{'type': 'file', 'bom-ref': 'file:' + name, 'name': name,
                      'hashes': [{'alg': 'SHA-256', 'content': checksum}]} for name, checksum in files.items()]
    edges[root].update(item['bom-ref'] for item in bundled_files)
    bom = {'bomFormat': 'CycloneDX', 'specVersion': '1.6', 'version': 1,
           'metadata': {'lifecycles': [{'phase': 'post-build'}], 'component': application,
                        'properties': [{'name': 'pliego:inventory-scope', 'value': 'Cargo normal dependency graph and all bundled files. Vendored native subcomponents are not expanded; external OS libraries remain in NATIVE-LIBRARIES.txt. Not build-origin attestation.'}]},
           'components': [c for c in components if c['bom-ref'] != root] + bundled_files,
           'dependencies': [{'ref': reference, 'dependsOn': sorted(children)} for reference, children in sorted(edges.items())],
           'compositions': [{'aggregate': 'incomplete', 'assemblies': [root]}]}
    bom_raw = canonical(bom)
    provenance = {'_type': 'https://in-toto.io/Statement/v1',
                  'subject': [{'name': archive.name, 'digest': {'sha256': digest(archive)}},
                              {'name': 'bom.cdx.json', 'digest': {'sha256': hashlib.sha256(bom_raw).hexdigest()}}],
                  'predicateType': 'https://github.com/oxhq/pliego/artifact-inventory/v1',
                  'predicate': {'classification': 'unsigned-local-artifact-inventory', 'source_commit': head,
                                'engine': engine, 'cargo_lock_sha256': digest(source / 'Cargo.lock'),
                                'cargo_tree_sha256': hashlib.sha256(tree).hexdigest(),
                                'generator_sha256': digest(Path(__file__)), 'archive_files': files,
                                'signature': None, 'build_origin_verified': False}}
    # No output appears until archive, graph and executable checks have passed.
    args.out.mkdir()
    (args.out / 'bom.cdx.json').write_bytes(bom_raw)
    (args.out / 'inventory.intoto.json').write_bytes(canonical(provenance))
    (args.out / 'cargo-tree.txt').write_bytes(tree)
    return {'status': 'passed-unsigned-local-inventory', 'cargo_components': len(components),
            'bundled_files': len(files), 'archive_sha256': digest(archive),
            'sbom_sha256': hashlib.sha256(bom_raw).hexdigest(), 'signed': False,
            'build_origin_verified': False}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', type=Path, default=Path.cwd())
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--unpacked', type=Path, required=True)
    parser.add_argument('--bundle', choices=TARGETS, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--cargo', default='cargo')
    parser.add_argument('--servo-base', default=SERVO_BASE)
    args = parser.parse_args()
    try:
        print(json.dumps(generate(args), sort_keys=True))
        return 0
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f'pliego artifact inventory: {error}', file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
