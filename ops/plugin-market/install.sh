#!/bin/sh
# Run on the web host as root, from a directory containing only the mirror deployment files.
set -eu
cd "$(dirname "$0")"
test "$(id -u)" = 0
python3 -c 'from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey'
if ! id kivio-market >/dev/null 2>&1; then
    useradd --system --user-group --no-create-home --home-dir /var/lib/kivio-plugin-market --shell /usr/sbin/nologin kivio-market
fi
install -d -o root -g root -m 0755 /opt/kivio-plugin-market
install -m 0644 mirror.py /opt/kivio-plugin-market/
route="/opt/kivio-plugin-market/routes-$(sha256sum routes.caddy | cut -d' ' -f1).caddy"
install -m 0644 routes.caddy "$route"
install -m 0644 kivio-plugin-market.service kivio-plugin-market.timer /etc/systemd/system/
systemctl daemon-reload
systemctl start kivio-plugin-market.service
test -s /var/lib/kivio-plugin-market/v1/index.json
test -s /var/lib/kivio-plugin-market/v1/catalog.json
# Add only the market subpath to the existing website. Keep Link untouched.
config=/etc/caddy/Caddyfile
backup=$(mktemp /etc/caddy/market-backup.XXXXXXXX)
cp -p "$config" "$backup"
candidate=$(mktemp /etc/caddy/market-candidate.XXXXXXXX)
trap 'rm -f "$candidate"' EXIT
cp -p "$config" "$candidate"
python3 - "$candidate" "$route" <<'PY'
from pathlib import Path
import sys, re
p = Path(sys.argv[1])
text = p.read_text()
anchor = '\nkivio-desktop.xyz {\n'
directive = '\timport ' + sys.argv[2] + '\n'
pattern = r'(?m)^[ \t]*import /opt/kivio-plugin-market/routes-[a-f0-9]{64}\.caddy\n'
if text.count(anchor) != 1 or '/plugin-market/' in text:
    sys.exit('Unexpected website configuration')
updated, n = re.subn(pattern, lambda m: directive, text)
if n > 1:
    sys.exit('Duplicate market imports')
p.write_text(updated if n else text.replace(anchor, anchor + directive))
PY
caddy validate --config "$candidate" --adapter caddyfile
cmp "$config" "$backup"
mv "$candidate" "$config"
if ! systemctl reload caddy; then
    cp -p "$backup" "$config"
    systemctl reload caddy
    exit 1
fi
systemctl enable --now kivio-plugin-market.timer
printf 'Caddy backup: %s\n' "$backup"
