#!/usr/bin/env bash
# One-time setup of a Debian 12+ or Ubuntu 24.04+ VPS for the Pact server.
# Copy this folder over and run it as root:
#
#   scp -r deploy root@VPS:
#   ssh root@VPS bash deploy/setup-vps.sh pact.example.org "ssh-ed25519 AAAA… pact-deploy"
#
# The domain must already point at the VPS, so Caddy can get a certificate.
# Running it again is safe: it updates what it installed.
set -euo pipefail

domain=${1:?usage: setup-vps.sh <domain> <deploy public key>}
deploy_key=${2:?usage: setup-vps.sh <domain> <deploy public key>}
here=$(cd "$(dirname "$0")" && pwd)

if [[ $EUID -ne 0 ]]; then
    echo "run this as root" >&2
    exit 1
fi

apt-get update
apt-get install -y caddy curl

# pact runs the server and alone can read its data, including the signing key.
if ! id pact >/dev/null 2>&1; then
    useradd --system --home-dir /var/lib/pact --shell /usr/sbin/nologin pact
fi
install -d -o pact -g pact -m 0700 /var/lib/pact

# deploy is what CI logs in as: it uploads releases and restarts the server,
# nothing more. It can't read /var/lib/pact.
if ! id deploy >/dev/null 2>&1; then
    useradd --create-home --shell /bin/bash deploy
fi
install -d -o deploy -g deploy -m 0700 /home/deploy/.ssh
printf '%s\n' "$deploy_key" >/home/deploy/.ssh/authorized_keys
chown deploy:deploy /home/deploy/.ssh/authorized_keys
chmod 0600 /home/deploy/.ssh/authorized_keys
install -d -o deploy -g deploy -m 0755 /opt/pact /opt/pact/releases

sudoers=/etc/sudoers.d/pact-deploy
printf '%s\n' 'deploy ALL=(root) NOPASSWD: /usr/bin/systemctl restart pact-server' >"$sudoers.tmp"
chmod 0440 "$sudoers.tmp"
visudo -cf "$sudoers.tmp"
mv "$sudoers.tmp" "$sudoers"

install -m 0644 "$here/pact-server.service" /etc/systemd/system/pact-server.service
systemctl daemon-reload
systemctl enable pact-server

cat >/etc/caddy/Caddyfile <<EOF
$domain {
    encode zstd gzip
    reverse_proxy 127.0.0.1:8080
}
EOF
systemctl reload caddy || systemctl restart caddy

cat <<EOF

Done. Next:
  1. From your machine, copy the config key (never into the repository):
       scp keys/pact.key root@$domain:/var/lib/pact/config.key
       ssh root@$domain 'chown pact:pact /var/lib/pact/config.key && chmod 0600 /var/lib/pact/config.key'
  2. Push to main: CI deploys the server to /opt/pact/current.
  3. Create the first account:
       ssh root@$domain 'sudo -u pact /opt/pact/current/pact-server add-user /var/lib/pact/pact.db NAME approver'
     (it reads the password from the next line you type)
EOF
