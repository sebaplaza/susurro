#!/usr/bin/env bash
# Builds the web version and installs it in the Alpine LXC container on a Proxmox host.
# Usage: deploy/deploy.sh [--ui-only]
# Settings come from deploy/deploy.env (see deploy/deploy.env.example).
set -euo pipefail

cd "$(dirname "$0")/.."
[[ -f deploy/deploy.env ]] && source deploy/deploy.env
: "${PROXMOX:?set PROXMOX (user@host of the Proxmox node) in deploy/deploy.env}"
: "${CT:?set CT (container id) in deploy/deploy.env}"
: "${URL:?set URL (public address of the web version) in deploy/deploy.env}"
SSH_KEY="${SSH_KEY:-$HOME/.ssh/id_ed25519}"
ui_only=false
[[ "${1:-}" == "--ui-only" ]] && ui_only=true

ssh_opts=(-i "$SSH_KEY" -o BatchMode=yes)
remote() { ssh "${ssh_opts[@]}" "$PROXMOX" "$@"; }
step() { printf '\n==> %s\n' "$*"; }

step "Build the UI"
pnpm build

files=(ui.tgz)
if ! $ui_only; then
  step "Build the static gateway (Docker, musl)"
  docker run --rm -v "$PWD:/src" -w /src -e CARGO_TARGET_DIR=/src/target/alpine rust:1-alpine \
    sh -c "apk add -q musl-dev gcc g++ make cmake perl && cargo build -q --release -p susurro-gateway"
  files+=(gw)
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar czf "$work/ui.tgz" ui-dist
$ui_only || cp target/alpine/release/susurro-gateway "$work/gw"

step "Copy to $PROXMOX, container $CT"
remote_dir=/tmp/susurro-deploy
remote "rm -rf $remote_dir && mkdir -p $remote_dir"
for f in "${files[@]}"; do scp -q "${ssh_opts[@]}" "$work/$f" "$PROXMOX:$remote_dir/$f"; done
for f in "${files[@]}"; do remote "sudo pct push $CT $remote_dir/$f /tmp/susurro-$f"; done
remote "rm -rf $remote_dir"

step "Install and restart"
install='cd /opt/susurro && rm -rf ui-dist && tar xzf /tmp/susurro-ui.tgz && rm /tmp/susurro-ui.tgz'
if ! $ui_only; then
  # The old binary stays running until the new one is in place.
  install="rc-service susurro stop && install -m755 /tmp/susurro-gw /opt/susurro/susurro-gateway && rm /tmp/susurro-gw && $install && rc-service susurro start"
fi
remote "sudo pct exec $CT -- sh -c '$install'"

step "Check $URL"
# The served page must be the page just built (its script names carry a content hash).
for _ in 1 2 3 4 5; do
  if curl -fsS "$URL" | cmp -s - ui-dist/index.html; then
    echo "OK: $URL serves the new version."
    exit 0
  fi
  sleep 2
done
echo "FAIL: $URL does not serve the new version." >&2
exit 1
