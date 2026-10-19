"""Profile-null checker regression only; no native invocation or conformance proof."""
from __future__ import annotations

import copy
import importlib.util
import json
from pathlib import Path, PurePosixPath
import sys
import types
import unittest
from unittest import mock

HERE = Path(__file__).absolute().parent
spec = importlib.util.spec_from_file_location('semantic_boundary_checker', HERE / 'check_api2_contract.py')
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)


class MemoryJob(PurePosixPath):
    def iterdir(self):
        return iter(PurePosixPath(name) for name in ('input-manifest.json', 'input', 'delivery', 'diagnostics'))


class ProfileNullBoundaryTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.repository = Path(sys.argv[1]).absolute()
        accepted = cls.repository / 'contracts/api2/goldens/accepted'
        cls.scene = json.loads((accepted / 'document-scene.json').read_bytes())
        cls.result = json.loads((accepted / 'render-result.success.json').read_bytes())

    def accepted_render(self, scene):
        """Run the actual production checker path with memory transport/artifacts."""
        result = copy.deepcopy(self.result)
        bundle = {'schema': 'pliego.bundle-manifest', 'version': 1, 'entries': [
            {'path': 'document.pdf'}, {'path': 'scene.json'}]}
        artifacts = {'document.pdf': b'%PDF-1.7\nMEMORY ONLY',
                     'scene.json': checker.canonical_json(scene),
                     'bundle.json': checker.canonical_json(bundle)}
        def verify(root, descriptor, expected=None):
            name = expected or descriptor.get('path')
            return types.SimpleNamespace(read_bytes=lambda: artifacts.get(name, b''))
        completed = types.SimpleNamespace(returncode=0, stdout=checker.canonical_json(result), stderr=b'')
        with mock.patch.object(checker, 'create_private_job_root'), \
             mock.patch.object(checker.shutil, 'copy2'), mock.patch.object(checker.shutil, 'copytree'), \
             mock.patch.object(checker.subprocess, 'run', return_value=completed) as launch, \
             mock.patch.object(checker, 'verify_artifact', side_effect=verify):
            receipt = checker.assert_render_success(PurePosixPath('/never-executed'),
                checker.canonical_json(result['request']), PurePosixPath('/memory-fixture'),
                MemoryJob('/memory-job'), {'engine': result['engine']})
        self.assertEqual(launch.call_count, 1)  # One simulated call, zero OS processes.
        return receipt

    def test_actual_accepted_golden_passes_without_mutation(self):
        original = copy.deepcopy(self.scene)
        checker.assert_profile_null_scene(self.scene)
        self.assertEqual(self.scene, original)

    def test_actual_success_checker_accepts_current_golden(self):
        self.assertEqual(self.accepted_render(copy.deepcopy(self.scene))['exit_code'], 0)

    def test_missing_semantic_layer_is_rejected_by_actual_success_checker(self):
        scene = copy.deepcopy(self.scene)
        scene.pop('semantic_layer')
        with self.assertRaisesRegex(AssertionError, 'explicit null semantic_layer'):
            self.accepted_render(scene)

    def test_nonnull_semantic_layer_is_rejected_by_actual_success_checker(self):
        scene = copy.deepcopy(self.scene)
        scene['semantic_layer'] = {'unaccepted': 'semantic-document reference'}
        with self.assertRaisesRegex(AssertionError, 'explicit null semantic_layer'):
            self.accepted_render(scene)

    def test_every_nonnull_json_kind_fails_closed(self):
        for value in (False, True, 0, 1, '', 'semantic', [], {}, {'version': 1}):
            with self.subTest(value=value):
                scene = dict(self.scene, semantic_layer=value)
                with self.assertRaisesRegex(AssertionError, 'explicit null semantic_layer'):
                    checker.assert_profile_null_scene(scene)

    def test_schema_or_noninteger_version_cannot_pass_the_boundary(self):
        for value in ([], None, dict(self.scene, schema='other'),
                      dict(self.scene, version=1), dict(self.scene, version=2.0)):
            with self.subTest(value=value), self.assertRaisesRegex(AssertionError, 'DocumentScene v2'):
                checker.assert_profile_null_scene(value)


def prohibit_native_operations(event, args):
    if event in ('subprocess.Popen', 'os.system', 'os.fork', 'os.forkpty',
                 'os.exec', 'os.posix_spawn', 'socket.__new__', 'socket.connect',
                 'os.mkdir', 'os.remove', 'os.rmdir', 'os.rename', 'os.chmod', 'os.chown'):
        raise AssertionError('real process/network/filesystem mutation prohibited: ' + event)


if __name__ == '__main__':
    if len(sys.argv) != 2:
        raise SystemExit('Pass the existing clean source checkout as the only argument.')
    sys.addaudithook(prohibit_native_operations)
    result = unittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.loadTestsFromTestCase(ProfileNullBoundaryTests))
    print(json.dumps({'schema': 'pliego.profile-null-semantic-boundary-regression.v1',
        'passed': result.wasSuccessful(), 'tests_run': result.testsRun,
        'native_processes': 0, 'renders': 0, 'new_profile_or_conformance_claim': False,
        'accepted_scene_golden': str(getattr(ProfileNullBoundaryTests, 'repository', Path(sys.argv[1])) / 'contracts/api2/goldens/accepted/document-scene.json'),
        'checker_source': checker.__file__}, sort_keys=True))
    raise SystemExit(0 if result.wasSuccessful() else 1)
