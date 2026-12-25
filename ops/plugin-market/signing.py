"""Offline approval key for the Kivio registry. Only the public bytes belong in Git."""
import base64
import json
import os
from pathlib import Path
import subprocess
import tempfile


def encode(data):
    return base64.b64encode(data).decode('ascii')


def openssl(*args, data=None):
    return subprocess.run(['openssl', *args], input=data, stdout=subprocess.PIPE, check=True).stdout


def private_key(directory, *, create=False):
    directory = Path(directory)
    path = directory / 'signing.json'
    if create:
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        if directory.is_symlink() or directory.stat().st_mode & 0o077:
            raise ValueError("Signing directory must be private (0700)")
        if not path.exists():
            key = openssl('genpkey', '-algorithm', 'Ed25519').decode('ascii')
            with tempfile.NamedTemporaryFile(dir=directory) as tmp:
                tmp.write(json.dumps(dict(privateKey=key)).encode())
                tmp.flush()
                os.fsync(tmp.fileno())
                os.link(tmp.name, path)
    if directory.is_symlink() or path.is_symlink() or (directory.stat().st_mode | path.stat().st_mode) & 0o077:
        raise ValueError("Signing key must be private (0700/0600)")
    return json.loads(path.read_text())['privateKey'].encode('ascii')


def public_key(key):
    der = openssl('pkey', '-pubout', '-outform', 'DER', data=key)
    if len(der) != 44 or not der.startswith(bytes.fromhex('302a300506032b6570032100')):
        raise ValueError('Expected Ed25519')
    return encode(der[-32:])


def sign(key, data):
    payload = json.dumps(data, sort_keys=True, separators=(',', ':')).encode()
    with tempfile.NamedTemporaryFile() as tmp:
        tmp.write(payload)
        tmp.flush()
        sig = openssl('pkeyutl', '-sign', '-rawin', '-inkey', '/dev/stdin', '-in', tmp.name, data=key)
    return dict(payload=encode(payload), signature=encode(sig))


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument('key_directory', type=Path)
    parser.add_argument('--create', action='store_true')
    args = parser.parse_args()
    print(public_key(private_key(args.key_directory, create=args.create)))
