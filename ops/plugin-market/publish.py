"""Approve an audited catalog.zip, or re-publish a previously approved release at a new sequence."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import zipfile

import mirror
import signing


def publish(directory, key_dir, *, commit=None, digest=None, archive=None, rollback=None,
            public_key=mirror.PUBLIC_KEY):
    key = signing.private_key(key_dir)
    if signing.public_key(key) != public_key:
        raise ValueError('Wrong release key')
    with mirror.locked(directory):
        head = directory / 'index.json'
        previous = mirror.verified(head.read_bytes(), public_key) if head.exists() else None
        sequence = previous['sequence'] + 1 if previous else 1
        if rollback is None and archive is not None:
            candidate = json.loads((archive.parent / 'candidate.json').read_bytes())
            if (candidate['commit'], candidate['sha256'], candidate['baseline']) != (commit, digest, previous):
                raise ValueError('Stale release or incorrect candidate. Review again against the current registry')
        if rollback is not None:
            if not 0 < rollback < sequence - 1:
                raise ValueError('Choose an earlier release')
            src = mirror.verified((directory / f'history/{rollback}.json').read_bytes(), public_key)
            if src['sequence'] != rollback:
                raise ValueError('Wrong historical index')
            commit, digest = src['commit'], src['sha256']
            archive = directory / f'archives/{digest}.zip'
        if not commit or not re.fullmatch('[0-9a-f]{40}', commit) or not digest or not archive:
            raise ValueError('Approve a specific source commit and reviewed SHA-256')
        if not 0 < archive.stat().st_size <= mirror.MAX_ARCHIVE:
            raise ValueError('Invalid archive size')
        blob = archive.read_bytes()
        if digest != hashlib.sha256(blob).hexdigest():
            raise ValueError('Reviewed digest does not match candidate')
        if previous and previous['sha256'] == digest:
            raise ValueError('Release already current')
        with zipfile.ZipFile(archive) as z:
            if 'catalog.json' not in z.namelist() or sum(entry.file_size for entry in z.infolist()) > 100 * 1024**2 or z.testzip():
                raise ValueError('Invalid market snapshot')
        release = dict(schemaVersion=1, sequence=sequence, sha256=digest, commit=commit, size=len(blob),
                       publishedAt=datetime.now(timezone.utc).isoformat(timespec='seconds').replace('+00:00', 'Z'))
        index = json.dumps(signing.sign(key, release), separators=(',', ':')).encode() + b'\n'
        mirror.verified(index, public_key)
        mirror.atomic_write(directory / f'archives/{digest}.zip', blob)
        mirror.atomic_write(directory / f'history/{sequence}.json', index)
        mirror.atomic_write(head, index)
        return release


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--directory', type=Path, required=True)
    p.add_argument('--key-dir', type=Path, required=True)
    action = p.add_mutually_exclusive_group(required=True)
    action.add_argument('--archive', type=Path)
    action.add_argument('--rollback', type=int)
    p.add_argument('--commit')
    p.add_argument('--digest')
    print(json.dumps(publish(**vars(p.parse_args()))))
