"""Synchronize a signed Kivio plugin release. No author credentials or plugin code on the web host."""
import argparse
import base64
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

UPSTREAM = 'https://raw.githubusercontent.com/kivio-app/kivio-plugins/registry/v1'
PUBLIC_KEY = 'OUPKRKJ71c6Yo9PUjM51c/nsdepReoWp3jThbmC5p6A='
MAX_ARCHIVE = 32 * 1024 * 1024
MAX_INDEX = 16384


def verified(index, public_key=PUBLIC_KEY):
    if len(index) > MAX_INDEX:
        raise ValueError('Index too large')
    envelope = json.loads(index)
    payload = base64.b64decode(envelope['payload'], validate=True)
    signature = base64.b64decode(envelope['signature'], validate=True)
    public_der = bytes.fromhex('302a300506032b6570032100') + base64.b64decode(public_key, validate=True)
    if len(signature) != 64 or len(public_der) != 44:
        raise ValueError('Invalid Ed25519 signature or key length')
    try:
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    except ImportError:
        # OpenSSL 3 on publishing machines. Debian 11 uses python3-cryptography.
        verify_openssl(payload, signature, public_der)
    else:
        Ed25519PublicKey.from_public_bytes(public_der[-32:]).verify(signature, payload)
    data = json.loads(payload)
    if not (data['schemaVersion'] == 1 and type(data['sequence']) is int and 0 < data['sequence'] < 2**53
            and type(data['size']) is int and 0 < data['size'] <= MAX_ARCHIVE
            and re.fullmatch('[0-9a-f]{64}', data['sha256']) and re.fullmatch('[0-9a-f]{40}', data['commit'])):
        raise ValueError('Invalid registry metadata')
    return data


def verify_openssl(payload, signature, public_der):
    with tempfile.TemporaryDirectory() as work:
        msg, sig, pub = (Path(work) / f for f in ('payload', 'signature', 'key'))
        msg.write_bytes(payload)
        sig.write_bytes(signature)
        pub.write_bytes(public_der)
        subprocess.run(['openssl', 'pkeyutl', '-verify', '-rawin', '-pubin', '-keyform', 'DER',
                        '-inkey', pub, '-in', msg, '-sigfile', sig], check=True, stdout=subprocess.DEVNULL)


def check_archive(data, blob):
    if len(blob) != data['size'] or hashlib.sha256(blob).hexdigest() != data['sha256']:
        raise ValueError('Archive digest mismatch')


def atomic_write(path, blob):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        try:
            tmp.write(blob)
            tmp.flush()
            os.fchmod(tmp.fileno(), 0o644)
            os.fsync(tmp.fileno())
            os.replace(tmp.name, path)
        finally:
            Path(tmp.name).unlink(missing_ok=True)
    fd = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


@contextmanager
def locked(directory):
    directory.mkdir(parents=True, exist_ok=True)
    fd = os.open(directory, os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def fetch(name, limit):
    req = urllib.request.Request(f'{UPSTREAM}/{name}', headers={'User-Agent': 'Kivio-Market-Mirror/1'})
    with urllib.request.urlopen(req, timeout=30) as response:
        blob = response.read(limit + 1)
        if len(blob) > limit or response.status != 200:
            raise ValueError(f'Unexpected download: {name}')
        return blob


def replace_changed(path, blob):
    if not path.is_file() or path.stat().st_size != len(blob) or path.read_bytes() != blob:
        atomic_write(path, blob)


def cached_archive(directory, release, download):
    name = 'archives/' + release['sha256'] + '.zip'
    path = directory / name
    if (not path.is_file() or path.stat().st_size != release['size']
            or hashlib.sha256(path.read_bytes()).hexdigest() != release['sha256']):
        blob = download(name, release['size'])
        check_archive(release, blob)
        atomic_write(path, blob)
    return path


def member(archive, name, limit=1024 * 1024):
    info = archive.getinfo(name)
    if not 0 < info.file_size <= limit:
        raise ValueError(f'Invalid size for {name}')
    return archive.read(info)


SVG = 'http://www.w3.org/2000/svg'
SVG_TAGS = {f'{{{SVG}}}{tag}' for tag in (
    'svg g path rect circle ellipse line polyline polygon defs clipPath linearGradient radialGradient stop title desc'
).split()}
SVG_ATTRS = set(('id viewBox width height x y x1 x2 y1 y2 cx cy r rx ry fx fy points d transform '
                 'fill fill-rule fill-opacity stroke stroke-width stroke-linecap stroke-linejoin '
                 'stroke-miterlimit stroke-opacity opacity clip-rule clip-path gradientTransform '
                 'gradientUnits offset stop-color stop-opacity preserveAspectRatio').split())
ET.register_namespace('', SVG)


def safe_icon(archive, item):
    path = item['icon']
    if path not in {f"icons/{item['id']}.{ext}" for ext in ('svg', 'png')}:
        raise ValueError('Unexpected icon path')
    blob = member(archive, path, 512 * 1024)
    if path.endswith('.png'):
        if (not blob.startswith(b'\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR')
                or len(blob) < 33 or not all(0 < n <= 2048 for n in struct.unpack('>2I', blob[16:24]))):
            raise ValueError('Invalid PNG icon')
        return blob

    # Never serve source XML. Keep only static geometry and local paint references.
    # The rclone logo carries the SVG 1.1 public doctype. Strip it without resolution.
    text = blob.decode('utf-8').replace(
        '<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">', '')
    if re.search('<!(?:DOCTYPE|ENTITY)', text, re.I):
        raise ValueError('Unsupported SVG declaration')
    root = ET.fromstring(text)
    if root.tag != f'{{{SVG}}}svg':
        raise ValueError('Invalid SVG')
    for i, node in enumerate(root.iter()):
        if i >= 2048 or node.tag not in SVG_TAGS:
            raise ValueError('Unsupported SVG element')
        # Convert simple inline presentation declarations to attributes for strict CSP.
        for declaration in node.attrib.pop('style', '').split(';'):
            if declaration.strip():
                key, value = declaration.split(':', 1)
                node.set(key.strip(), value.strip())
        for key in ('class', 'version', '{http://www.w3.org/XML/1998/namespace}space'):
            node.attrib.pop(key, None)
        for key, value in node.attrib.items():
            if key not in SVG_ATTRS or not re.fullmatch(r'[a-zA-Z0-9_,.()%#+\s-]+', value):
                raise ValueError('Unsupported SVG attribute')
            if re.search(r'url\s*\(', value, re.I) and not re.fullmatch(r'url\(#[a-zA-Z0-9_-]+\)', value):
                raise ValueError('External SVG reference')
    return ET.tostring(root, encoding='utf-8')


def components_for(archive, manifest, root):
    defaults = dict(skills='skills/', commands='commands/', agents='agents/',
                    mcpServers='.mcp.json', hooks='hooks/hooks.json')
    components = []
    for key, default in defaults.items():
        path = root + '/' + default
        if key in manifest:
            enabled = bool(manifest[key])
        elif default.endswith('/'):
            enabled = any(n.startswith(path) for n in archive.namelist())
        else:
            enabled = path in archive.namelist()
        if enabled:
            components.append(key)
    return components


def web_catalog(path, directory=None):
    with zipfile.ZipFile(path) as archive:
        data = json.loads(member(archive, 'catalog.json', 8 * 1024 * 1024))
        categories = [dict(id=c['id'], name=c['name']) for c in data['categories']]
        plugins = []
        for item in data['plugins']:
            entry = {k: item[k] for k in ('id', 'name', 'summary', 'categoryIds', 'channel', 'version',
                                          'minHostVersion', 'inputHint', 'repository')}
            key = item['id']
            if not re.fullmatch('[a-z0-9]+(?:-[a-z0-9]+)*', key):
                raise ValueError('Invalid plugin id')
            icon = safe_icon(archive, item)
            name = 'icons/' + hashlib.sha256(icon).hexdigest() + Path(item['icon']).suffix
            if directory is not None:
                replace_changed(directory / name, icon)
            root = item.get('bundled')
            metadata = {}
            components = ['skills']
            if root is not None:
                if root != f'bundled/{key}':
                    raise ValueError('Unexpected package root')
                manifest = json.loads(member(archive, root + '/.kivio-plugin/plugin.json'))
                if manifest['name'] != key or manifest['version'] != item['version']:
                    raise ValueError('Manifest and market entry disagree')
                metadata = manifest.get('metadata', {})
                if not all(isinstance(metadata.get(k, ''), str) for k in ('author', 'license')):
                    raise ValueError('Invalid website metadata')
                components = components_for(archive, manifest, root)
            entry.update(icon='/plugin-market/v1/' + name, bundled=root, components=components,
                         dependencies=[k for k in ('archive', 'npm', 'binaries') if item.get('official', {}).get(k)],
                         author=metadata.get('author') or '', license=metadata.get('license') or '')
            plugins.append(entry)
    return dict(categories=categories, plugins=plugins)


def release_fields(release):
    return {k: release[k] for k in ('sequence', 'publishedAt', 'commit')}


def history_release(directory, seq, download, public_key):
    # Resume a long backfill across timer runs without re-downloading every index.
    name = f'history/{seq}.json'
    path = directory / name
    if path.is_file() and path.stat().st_size <= MAX_INDEX:
        try:
            cached = verified(path.read_bytes(), public_key)
            if cached['sequence'] == seq:
                return cached
        except Exception:
            pass  # Corrupt local copy. Require the remote one to verify below.
    index = download(name, MAX_INDEX)
    release = verified(index, public_key)
    if release['sequence'] != seq:
        raise ValueError('Unexpected signed history sequence')
    atomic_write(path, index)
    return release


def timeline(directory, previous, release, catalog, download, public_key):
    # Private derived cache. Only signed history and matching archives may fill a gap.
    cache = directory / 'timeline'
    state = dict(release=None, active={}, versions={})
    if previous and cache.is_file():
        digest, _, blob = cache.read_bytes().partition(b'\n')
        if digest == hashlib.sha256(blob).hexdigest().encode():
            saved = json.loads(blob)
            if saved['release'] == previous:
                state = saved
    start = state['release']['sequence'] if state['release'] else 0
    for seq in range(start + 1, release['sequence'] + 1):
        if seq == release['sequence']:
            current, data = release, catalog
        else:
            current = history_release(directory, seq, download, public_key)
            with zipfile.ZipFile(cached_archive(directory, current, download)) as archive:
                data = json.loads(member(archive, 'catalog.json', 8 * 1024 * 1024))
        active = {p['id']: p['version'] for p in data['plugins']}
        for key, version in active.items():
            if state['active'].get(key) != version:
                state['versions'].setdefault(key, []).append(dict(version=version, **release_fields(current)))
        state.update(active=active, release=current)
    for item in catalog['plugins']:
        item['history'] = state['versions'][item['id']][::-1]
    blob = json.dumps(state, separators=(',', ':')).encode()
    replace_changed(cache, hashlib.sha256(blob).hexdigest().encode() + b'\n' + blob)


def sync(directory, download=fetch, public_key=PUBLIC_KEY):
    with locked(directory):
        index = download('index.json', MAX_INDEX)
        release = verified(index, public_key)
        head = directory / 'index.json'
        previous = verified(head.read_bytes(), public_key) if head.exists() else None
        if previous and previous != release and previous['sequence'] >= release['sequence']:
            raise ValueError('Refusing stale or conflicting release')
        if previous:
            replace_changed(directory / f"history/{previous['sequence']}.json", head.read_bytes())
        archive = cached_archive(directory, release, download)
        catalog = web_catalog(archive, directory)
        catalog.update(release_fields(release))
        timeline(directory, previous, release, catalog, download, public_key)
        blob = json.dumps(catalog, ensure_ascii=False, separators=(',', ':')).encode()
        if not head.exists() or head.read_bytes() != index:
            atomic_write(head, index)
            print(f"Published {release['sequence']} at {release['commit']}")
        replace_changed(directory / 'catalog.json', blob)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    sync(parser.parse_args().directory)
