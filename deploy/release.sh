#!/usr/bin/env bash
# Runs on the VPS as the deploy user, sent by CI after it uploads
# /opt/pact/incoming.tar.gz: unpacks the release, switches to it, restarts the
# server and checks that the new version answers. If it doesn't, goes back to
# the previous release.
set -euo pipefail

commit=${1:?usage: release.sh <commit>}
root=/opt/pact
release="$root/releases/$commit"

rm -rf "$release"
mkdir -p "$release"
tar -xzf "$root/incoming.tar.gz" -C "$release"
rm -f "$root/incoming.tar.gz"

previous=$(readlink "$root/current" || true)

switch_to() {
    ln -sfn "$1" "$root/current.new"
    mv -T "$root/current.new" "$root/current"
}

# Whether the server answers as built from commit $1, within 30 seconds.
answers() {
    for _ in $(seq 1 30); do
        if curl -fsS --max-time 2 http://127.0.0.1:8080/api/health 2>/dev/null |
            grep -q "\"commit\":\"$1\""; then
            return 0
        fi
        sleep 1
    done
    return 1
}

switch_to "$release"
sudo /usr/bin/systemctl restart pact-server
if answers "$commit"; then
    echo "release $commit is live"
else
    echo "release $commit didn't answer within 30 seconds" >&2
    echo "on the VPS, see: journalctl -u pact-server -n 50 (is /var/lib/pact/config.key there?)" >&2
    if [[ -n $previous && $previous != "$release" ]]; then
        echo "going back to $previous" >&2
        switch_to "$previous"
        sudo /usr/bin/systemctl restart pact-server
        if answers "$(basename "$previous")"; then
            echo "the previous release is running again" >&2
        else
            echo "the previous release doesn't answer either: the server is down" >&2
        fi
    fi
    exit 1
fi

# Keep the five most recent releases.
find "$root/releases" -mindepth 1 -maxdepth 1 -type d -printf '%T@ %p\n' |
    sort -rn | tail -n +6 | cut -d' ' -f2- | xargs -r rm -rf
