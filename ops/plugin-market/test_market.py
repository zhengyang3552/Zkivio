from pathlib import Path
import hashlib
import io
import json
import subprocess
import tempfile
import unittest
import zipfile

import mirror
import publish
import signing
import review


class RegistryTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.keys = self.root / 'private'
        self.key = signing.public_key(signing.private_key(self.keys, create=True))
        self.source = self.root / 'source'
        self.target = self.root / 'mirror'

    def approve(self, n, version=None, present=True, svg='<path style="fill:#f00" d="M0 0"/>'):
        archive = self.root / 'bundle.zip'
        entry = dict(id='notes', name='Notes', summary='Test', categoryIds=['writing'],
                     inputHint='Write', version=version or f'{n}.0.0', minHostVersion='4.0.7',
                     channel='community', icon='icons/notes.svg', repository='',
                     bundled='bundled/notes', startPrompt='Not published to the web')
        catalog = dict(categories=[dict(id='writing', name='Writing')], plugins=[entry] if present else [])
        manifest = dict(name='notes', version=entry['version'], metadata=dict(author='Test', license='MIT'),
                        skills=['./skills/'])
        with zipfile.ZipFile(archive, 'w') as z:
            z.writestr('catalog.json', json.dumps(catalog))
            if present:
                z.writestr('icons/notes.svg', f'<svg xmlns="{mirror.SVG}">{svg}</svg>')
                z.writestr('bundled/notes/.kivio-plugin/plugin.json', json.dumps(manifest))
                z.writestr('bundled/notes/.mcp.json', '{}')
            z.writestr('test.txt', str(n))
        current = self.source / 'index.json'
        previous = mirror.verified(current.read_bytes(), self.key) if current.exists() else None
        (self.root / 'candidate.json').write_text(json.dumps(dict(commit=str(n)*40,
            sha256=hashlib.sha256(archive.read_bytes()).hexdigest(), baseline=previous)))
        return publish.publish(self.source, self.keys, commit=str(n) * 40,
                               digest=hashlib.sha256(archive.read_bytes()).hexdigest(),
                               archive=archive, public_key=self.key)

    def sync(self):
        mirror.sync(self.target, lambda path, limit: (self.source / path).read_bytes(), self.key)
        return json.loads((self.target / 'catalog.json').read_bytes())

    def test_repair_and_signed_rollback(self):
        original = self.approve(1)
        self.sync()
        archive = self.target / 'archives' / (original['sha256'] + '.zip')
        archive.write_bytes(b'incomplete')
        self.sync()
        mirror.check_archive(original, archive.read_bytes())
        self.approve(2)
        page = self.sync()
        self.assertEqual([r['version'] for r in page['plugins'][0]['history']], ['2.0.0', '1.0.0'])
        publish.publish(self.source, self.keys, rollback=1, public_key=self.key)
        page = self.sync()
        self.assertEqual([r['version'] for r in page['plugins'][0]['history']], ['1.0.0', '2.0.0', '1.0.0'])
        current = mirror.verified((self.target / 'index.json').read_bytes(), self.key)
        self.assertEqual((current['sequence'], current['commit']), (3, original['commit']))

    def test_public_projection_and_upgrade_from_archive_only_mirror(self):
        self.approve(1)
        self.approve(2)
        self.target.mkdir()
        (self.target / 'index.json').write_bytes((self.source / 'index.json').read_bytes())
        page = self.sync()
        entry = page['plugins'][0]
        self.assertEqual([h['sequence'] for h in entry['history']], [2, 1])
        self.assertNotIn('startPrompt', entry)
        self.assertEqual((entry['author'], entry['license']), ('Test', 'MIT'))
        self.assertEqual(entry['components'], ['skills', 'mcpServers'])
        self.assertRegex(entry['icon'], '^/plugin-market/v1/icons/[0-9a-f]{64}[.]svg$')
        icon = self.target / entry['icon'].removeprefix('/plugin-market/v1/')
        expected = icon.read_bytes()
        self.assertEqual(icon.stem, hashlib.sha256(expected).hexdigest())
        self.assertNotIn(b'style=', expected)
        self.assertIn(b'fill="#f00"', expected)
        icon.write_bytes(b'bad')
        (self.target / 'catalog.json').write_bytes(b'bad')
        (self.target / 'timeline').write_bytes(b'bad')
        self.assertEqual(self.sync(), page)
        self.assertEqual(icon.read_bytes(), expected)
        stamp = icon.stat().st_mtime_ns
        (self.source / 'history/1.json').unlink()
        self.assertEqual(self.sync(), page)
        self.assertEqual(icon.stat().st_mtime_ns, stamp)

    def test_history_skips_unrelated_releases_and_records_relisting(self):
        self.approve(1)
        self.sync()
        self.approve(2, version='1.0.0')
        self.approve(3, present=False)
        self.assertEqual(self.sync()['plugins'], [])
        self.approve(4, version='1.0.0')
        history = self.sync()['plugins'][0]['history']
        self.assertEqual([h['sequence'] for h in history], [4, 1])

    def test_wrong_history_keeps_previous_publication(self):
        self.approve(1)
        page = self.sync()
        self.approve(2)
        self.approve(3)
        (self.source / 'history/2.json').write_bytes((self.source / 'history/1.json').read_bytes())
        with self.assertRaisesRegex(ValueError, 'sequence'):
            self.sync()
        self.assertEqual(page, json.loads((self.target / 'catalog.json').read_bytes()))
        self.assertEqual((self.target / 'index.json').read_bytes(), (self.source / 'history/1.json').read_bytes())

    def test_unsafe_icons_never_replace_good_publication(self):
        self.approve(1)
        page = self.sync()
        for n, content in enumerate(['<script/>', '<path onload="x"/>', '<path fill="url(https://example.org)"/>',
                                     '<path style="fill:url(//example.org)"/>', '<foreignObject/>', 'x'*524288], 2):
            with self.subTest(n=n):
                self.approve(n, svg=content)
                with self.assertRaises(ValueError):
                    self.sync()
                self.assertEqual(json.loads((self.target / 'catalog.json').read_bytes()), page)
                self.assertEqual(len(list((self.target / 'icons').glob('*'))), 1)
                self.assertEqual((self.target / 'index.json').read_bytes(), (self.source / 'history/1.json').read_bytes())

    def test_reject_oversized_png_and_unexpected_icon_paths(self):
        with zipfile.ZipFile(io.BytesIO(), 'w') as z:
            z.writestr('icons/notes.png', b'\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR'
                       + (2049).to_bytes(4, 'big') + (1).to_bytes(4, 'big') + bytes(9))
            with self.assertRaisesRegex(ValueError, 'PNG'):
                mirror.safe_icon(z, dict(id='notes', icon='icons/notes.png'))
            with self.assertRaisesRegex(ValueError, 'path'):
                mirror.safe_icon(z, dict(id='notes', icon='../notes.png'))

    def test_interrupted_backfill_reuses_verified_history(self):
        self.approve(1)
        self.approve(2)
        self.approve(3)
        def interrupted(path, limit):
            if path == 'history/2.json':
                raise TimeoutError
            return (self.source / path).read_bytes()
        with self.assertRaises(TimeoutError):
            mirror.sync(self.target, interrupted, self.key)
        self.assertFalse((self.target / 'index.json').exists())
        self.assertFalse((self.target / 'catalog.json').exists())
        (self.source / 'history/1.json').unlink()
        self.assertEqual([h['sequence'] for h in self.sync()['plugins'][0]['history']], [3, 2, 1])

    def test_reject_stale_and_damaged_archive(self):
        self.approve(1)
        second = self.approve(2)
        self.sync()
        head = self.source / 'index.json'
        head.write_bytes((self.source / 'history/1.json').read_bytes())
        with self.assertRaisesRegex(ValueError, 'stale'):
            self.sync()
        head.write_bytes((self.source / 'history/2.json').read_bytes())
        new = self.approve(3)
        (self.source / 'archives' / (new['sha256'] + '.zip')).write_bytes(b'bad')
        with self.assertRaisesRegex(ValueError, 'digest'):
            self.sync()
        self.assertEqual(second, mirror.verified((self.target / 'index.json').read_bytes(), self.key))

    def test_forged_index_cannot_replace_current(self):
        self.approve(1)
        self.sync()
        old = (self.target / 'index.json').read_bytes()
        self.approve(2)
        path = self.source / 'index.json'
        candidate = json.loads(path.read_bytes())
        candidate['signature'] = json.loads(old)['signature']
        path.write_text(json.dumps(candidate))
        try:
            from cryptography.exceptions import InvalidSignature
        except ImportError:
            InvalidSignature = subprocess.CalledProcessError
        with self.assertRaises(InvalidSignature):
            self.sync()
        self.assertEqual(old, (self.target / 'index.json').read_bytes())

    def test_baseline_uses_approved_bytes(self):
        current = self.approve(1)
        path = self.root / 'baseline'
        self.assertEqual(review.baseline(self.source, path, self.key), current)
        self.assertEqual(json.loads((path / 'catalog.json').read_bytes())['plugins'][0]['version'], '1.0.0')
        (self.source / 'archives' / (current['sha256'] + '.zip')).write_bytes(b'bad')
        with self.assertRaisesRegex(ValueError, 'digest'):
            review.baseline(self.source, path, self.key)

    def test_wrong_approval(self):
        self.approve(1)
        with self.assertRaisesRegex(ValueError, 'incorrect candidate'):
            publish.publish(self.source, self.keys, commit='c'*40, digest='0'*64,
                            archive=self.root / 'bundle.zip', public_key=self.key)
        self.assertEqual((self.keys / 'signing.json').stat().st_mode & 0o777, 0o600)
