# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
import tempfile
from pathlib import Path
import unittest
import zipfile

from pliego_artifact_inventory import cargo_components, package_hashes


class InventoryTests(unittest.TestCase):
    def test_repeated_dependency_edges_survive_and_paths_are_portable(self):
        root = Path.cwd().resolve()
        lock = {'package': [{'name':'pliego','version':'0.4.0'},
                            {'name':'a','version':'1.0.0','source':'registry+example','checksum':'a'*64},
                            {'name':'b','version':'2.0.0','source':'registry+example'}]}
        tree = f'0pliego v0.4.0 ({root / "ports/pliego"})|MPL-2.0\n1a v1.0.0|MIT\n2b v2.0.0 (proc-macro)|Apache-2.0\n1b v2.0.0|Apache-2.0 (*)\n'
        components, edges, reference = cargo_components(tree, lock, root)
        self.assertEqual(len(components), 3)
        self.assertEqual(len(edges[reference]), 2)
        self.assertEqual(sum(len(v) for v in edges.values()), 3)
        self.assertNotIn(str(root), str(components))
        self.assertEqual(next(c for c in components if c['name']=='a')['hashes'][0]['content'], 'a'*64)

    def test_ambiguous_lock_and_skipped_parent_reject(self):
        root = Path.cwd().resolve()
        lock = {'package':[{'name':'pliego','version':'0.4.0'}, {'name':'a','version':'1','source':'registry+a'}, {'name':'a','version':'1','source':'registry+b'}]}
        prefix = f'0pliego v0.4.0 ({root})|MIT\n'
        with self.assertRaisesRegex(ValueError, 'Ambiguous'):
            cargo_components(prefix+'1a v1|MIT\n', lock, root)
        with self.assertRaisesRegex(ValueError, 'depth'):
            cargo_components(prefix+f'2pliego v0.4.0 ({root})|MIT\n', lock, root)

    def test_archive_and_unpacked_bytes_must_match(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            unpacked = root/'package'
            unpacked.mkdir()
            (unpacked/'pliego').write_bytes(b'engine')
            archive = root/'package.zip'
            with zipfile.ZipFile(archive, 'w') as writer:
                writer.writestr('package/pliego', b'engine')
            self.assertEqual(len(package_hashes(archive, unpacked)), 1)
            (unpacked/'pliego').write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'differ'):
                package_hashes(archive, unpacked)

    def test_unpacked_extra_file_reject(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            unpacked = root/'package'
            unpacked.mkdir()
            archive = root/'package.zip'
            with zipfile.ZipFile(archive, 'w') as writer:
                writer.writestr('package/pliego', b'engine')
            (unpacked/'pliego').write_bytes(b'engine')
            (unpacked/'extra').write_bytes(b'not in archive')
            with self.assertRaisesRegex(ValueError, 'inventory'):
                package_hashes(archive, unpacked)


if __name__ == '__main__':
    unittest.main()
