"""Check a pending main build against an independently built, pinned source snapshot."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import zipfile

import mirror

REPO = 'kivio-app/kivio-plugins'
VALIDATOR_SHA256 = '1ab1fc5ae50a7fa6e87fe8acc68f7a67f94e334fcbb2221cca21bdc7907efa84'


def baseline(directory, output, public_key=mirror.PUBLIC_KEY):
    head = mirror.verified((directory / 'index.json').read_bytes(), public_key)
    archive = directory / 'archives' / (head['sha256'] + '.zip')
    mirror.check_archive(head, archive.read_bytes())
    with zipfile.ZipFile(archive) as z:
        for entry in z.infolist():
            if (not entry.filename or any(part in ('', '.', '..') for part in entry.filename.split('/'))
                    or ':' in entry.filename or chr(92) in entry.filename):
                raise ValueError('Unexpected snapshot path')
        z.extractall(output)
    return head


def review(run, destination, directory=None, initial=False, checkout=None):
    if initial == bool(directory):
        raise ValueError('Specify either the current signed registry or --initial')
    if destination.exists():
        raise ValueError('Pick a new review directory')
    meta = json.loads(subprocess.check_output(
        ['gh', 'api', f'repos/{REPO}/actions/runs/{run}']))
    commit = meta['head_sha']
    if not (meta['path'] == '.github/workflows/registry.yml' and meta['event'] in ('push', 'workflow_dispatch')
            and meta['head_branch'] == 'main' and meta['conclusion'] == 'success'
            and meta['head_repository']['full_name'] == REPO and re.fullmatch('[0-9a-f]{40}', commit)):
        raise ValueError('Expected a successful Registry run on main')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        source = root / 'source'
        origin = f'https://github.com/{REPO}.git'
        if checkout is not None:
            remote_head = subprocess.check_output(['gh', 'api', f'repos/{REPO}/git/ref/heads/main', '--jq', '.object.sha'])
            if remote_head.decode().strip() != commit:
                raise ValueError('Branch moved. Review the latest build')
            origin = checkout.resolve().as_uri()
        # No contributor scripts, hooks, local plugins or dependencies run on the approval machine.
        subprocess.run(['git', '-c', f'core.hooksPath={os.devnull}', 'clone', '--single-branch',
                        '--branch', 'main', '--no-tags', '--depth', '1',
                        origin, source], check=True)
        if subprocess.check_output(['git', '-C', source, 'rev-parse', 'HEAD']).decode().strip() != commit:
            raise ValueError('Branch moved. Review the latest build')
        builder = source / 'scripts/build.py'
        if builder.is_symlink() or hashlib.sha256(builder.read_bytes()).hexdigest() != VALIDATOR_SHA256:
            raise ValueError('Review builder changes independently before updating its pinned digest')
        # gh may put a temporary, signed asset URL in its error output.
        for attempt in range(3):
            ci = root / f'ci-{attempt}'
            result = subprocess.run(['gh', 'run', 'download', str(run), '-R', REPO,
                                     '-n', f'registry-{commit}', '--dir', ci], stderr=subprocess.PIPE)
            if result.returncode == 0:
                break
        else:
            raise RuntimeError(f'Could not fetch registry artifact for run {run}')
        previous = baseline(directory, root / 'previous') if directory else None
        args = ['--baseline', root / 'previous'] if previous else []
        subprocess.run([sys.executable, '-I', builder, '--source', source / 'plugins',
                        '--output', destination, *args], check=True)
        for blob in [destination / 'catalog.zip', *(destination / 'packages').glob('*.zip')]:
            candidate = ci / blob.relative_to(destination)
            if candidate.is_symlink() or blob.read_bytes() != candidate.read_bytes():
                raise ValueError(f'Artifact mismatch: {blob.name}')
        report = json.loads((ci / 'report.json').read_bytes())
        actual = json.loads((destination / 'report.json').read_bytes())
        if any(report[k] != actual[k] for k in ('sha256', 'plugins')):
            raise ValueError('Review metadata mismatch')
        # Check that the approved bytes can also produce the website catalog.
        mirror.web_catalog(destination / 'catalog.zip')
        (destination / 'ci-review.json').write_bytes((ci / 'report.json').read_bytes())
        binding = dict(commit=commit, sha256=actual['sha256'], baseline=previous, run=run)
        (destination / 'candidate.json').write_text(json.dumps(binding))
        link = ('compare/' + previous['commit'] + '...' + commit) if previous else ('tree/' + commit)
        print(f"Check {destination}/report.json and https://github.com/{REPO}/{link}")
        print(f"Matched. Approval arguments: --commit {commit} --digest {actual['sha256']}")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('run', type=int)
    parser.add_argument('destination', type=Path)
    parser.add_argument('--directory', type=Path, help='Current signed registry/v1 directory')
    parser.add_argument('--checkout', type=Path, help="Optional local clone to source the exact main commit")
    parser.add_argument('--initial', action='store_true', help='Only for the first signed release')
    review(**vars(parser.parse_args()))
