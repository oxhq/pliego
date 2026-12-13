#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Run the retained API 2 reference oracles against one exact native binary."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

SUITES = {
    "fixed_content": 23,
    "headerless_tables": 20,
    "links": 25,
    "nonpainting_content": 12,
    "table_backgrounds": 11,
}

def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--source-commit', required=True)
    args = parser.parse_args()
    if not (shutil.which('pdftotext') and shutil.which('pdftoppm')):
        parser.error('Poppler pdftotext and pdftoppm are required')
    import pypdf
    if pypdf.__version__ != '6.16.2':
        parser.error('pypdf 6.16.2 is required for the fixed reference evidence')
    root = Path(__file__).resolve().parents[1] / 'verification/reference'
    tests = root / 'ports/pliego/tests'
    binary = args.binary.resolve(strict=True)
    expected = digest(binary)
    probe = json.loads(subprocess.check_output([binary, '--engine-provenance'], timeout=65))
    e = probe['engine']
    if not (e['source_commit'] == args.source_commit
            and e['runtime']['binary_sha256'] == 'sha256:' + expected
            and probe.get('renderer', {}).get('name') == 'obscura' and probe.get('servo_runtime') is False):
        parser.error('binary is not the requested Obscura source revision')
    args.out.mkdir(mode=0o700)
    out = args.out.resolve(strict=True)
    report = {'source_commit': args.source_commit, 'binary_sha256': expected, 'tests': {}}
    def invoke(name, path, argv):
        with (out / f'{name}.log').open('xb') as log:
            proc = subprocess.run([sys.executable, '-B', path, *argv], cwd=root, stdout=log,
                                  stderr=subprocess.STDOUT, timeout=600)
        return proc.returncode

    report['schema_goldens'] = invoke('schema-goldens', root / 'contracts/api2/test_contract.py', [])
    report['wire'] = invoke('wire', tests / 'check_api2_contract.py', [
        '--binary', binary,
        '--expected-version', e['version'],
        '--expected-source-commit', args.source_commit,
        '--expected-target', e['runtime']['target'],
        '--expected-servo-base', e['runtime']['servo_base'],
        '--valid-request', root / 'contracts/api2/goldens/accepted/render-request.a4.json',
        '--proof-output', out / 'wire.json',
    ])

    for suite, expected_count in SUITES.items():
        dest = out / suite
        reference = tests / f'check_api2_{suite}.py'
        flags = ['--binary', binary, '--source-commit', args.source_commit, '--proof-directory', dest]
        if suite in {'fixed_content', 'headerless_tables', 'nonpainting_content'}:
            flags += ['--require-pdf-text']
        code = invoke(suite, reference, flags)
        summary = dest / 'report.json'
        report['tests'][suite] = dict(status='failed', passed=0, expected=expected_count, exit=code)
        if summary.exists():
            cases = json.loads(summary.read_bytes())['cases']
            passed = sum(x.get('passed') is True for x in cases)
            report['tests'][suite].update(
                passed=passed, observed=len(cases),
                status=('passed' if code == 0 and len(cases) == passed == expected_count else 'failed'))
    report['status'] = 'passed' if (not report['wire'] and not report['schema_goldens']
        and digest(binary) == expected and
        all(t['status'] == 'passed' for t in report['tests'].values())) else 'failed'
    (out / 'reference-report.json').write_text(json.dumps(report, indent=2) + '\n')
    print(json.dumps(report))
    return 0 if report['status'] == 'passed' else 1

if __name__ == '__main__':
    sys.exit(run())
