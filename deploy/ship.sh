#!/usr/bin/env bash
# From a workstation: send one tagged release to the server and install it.
#   bash deploy/ship.sh user@host v0.1.4
# The code travels as a git bundle, so the server needs no git credentials. The
# scripts used are the ones in this checkout, so an older tag can be sent too.
set -euo pipefail
HOST="${1:?usage: ship.sh user@host tag}"
TAG="${2:?usage: ship.sh user@host tag}"
cd "$(git rev-parse --show-toplevel)"
sha=$(git rev-parse --verify --short=7 "refs/tags/$TAG^{commit}")
[ -z "$(git status --porcelain -- deploy)" ] || { echo "deploy/ has uncommitted changes; commit first" >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git bundle create -q "$tmp/release.bundle" "refs/tags/$TAG"
git archive HEAD deploy | tar -x -C "$tmp"

remote=$(ssh "$HOST" 'mktemp -d /tmp/pathless-ship.XXXXXX')
scp -qr "$tmp/release.bundle" "$tmp/deploy" "$HOST:$remote/"
ssh "$HOST" "sudo bash $remote/deploy/update.sh $remote/release.bundle $TAG $sha; rc=\$?; rm -rf $remote; exit \$rc"
