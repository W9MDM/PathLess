#!/usr/bin/env bash
# Build and install one release, as root. deploy/ship.sh runs this from /tmp:
#   update.sh <bundle> <tag> <sha>
# The build happens outside the live folder as an unprivileged account. The
# release then goes in its own folder and `current` is switched to it. If the new
# release does not answer /api/health, the previous one is put back.
set -euo pipefail
APP=pathless
HOME_DIR=/opt/$APP
BUILD_USER=$APP-build
BUILD_HOME=/var/lib/$BUILD_USER
KEEP=5
BUNDLE="${1:?usage: update.sh <bundle> <tag> <sha>}"
TAG="${2:?usage: update.sh <bundle> <tag> <sha>}"
SHA="${3:?usage: update.sh <bundle> <tag> <sha>}"
HERE="$(cd "$(dirname "$0")" && pwd)"

src="$BUILD_HOME/src"
rm -rf "$src"
install -m 644 "$BUNDLE" "$BUILD_HOME/release.bundle"
# Compiled dependencies stay in $BUILD_HOME/target, so later builds are quick.
runuser -l "$BUILD_USER" -c "set -e
  git clone -q -c advice.detachedHead=false -b '$TAG' ~/release.bundle ~/src
  cd ~/src
  [ \"\$(git rev-parse --short=7 HEAD)\" = '$SHA' ] || { echo 'bundle does not match the tag' >&2; exit 1; }
  PATHLESS_COMMIT='$SHA' CARGO_TARGET_DIR=~/target nice ~/.cargo/bin/cargo build --release --locked -q -p pathless-web"

rel="$HOME_DIR/releases/$SHA"
stage="$rel.stage"
rm -rf "$stage"
install -d -m 755 "$stage"
install -m 755 "$BUILD_HOME/target/release/pathless-web" "$stage/pathless-web"
cp -r "$src/app/ui" "$stage/ui"
cp "$src/LICENSE-MIT" "$src/LICENSE-APACHE" "$stage/"
echo "$TAG" > "$stage/VERSION"
chown -R root:root "$stage"
chmod -R u=rwX,go=rX "$stage"
rm -rf "$src" "$BUILD_HOME/release.bundle"

prev=$(readlink -f "$HOME_DIR/current" 2>/dev/null || true)
swap() { ln -sfn "$1" "$HOME_DIR/current.new" && mv -T "$HOME_DIR/current.new" "$HOME_DIR/current"; }
healthy() {
  for _ in $(seq 1 40); do
    curl -fsS http://127.0.0.1:8080/api/health 2>/dev/null | grep -q "\"commit\":\"$1\"" && return 0
    sleep 0.5
  done
  return 1
}

# Reinstalling the running commit: keep the old copy until the new one is in.
if [ -e "$rel" ]; then rm -rf "$rel.old"; mv "$rel" "$rel.old"; fi
mv "$stage" "$rel"
if ! cmp -s "$HERE/pathless.service" /etc/systemd/system/$APP.service; then
  install -m 644 "$HERE/pathless.service" /etc/systemd/system/$APP.service
  systemctl daemon-reload
fi
install -m 755 "$HERE/pathless-admin-password" /usr/local/sbin/
swap "$rel"
systemctl restart "$APP"
if ! healthy "$SHA"; then
  echo "release $TAG ($SHA) failed its health check" >&2
  journalctl -u "$APP" -n 20 --no-pager >&2 || true
  if [ -d "$rel.old" ]; then
    rm -rf "$rel"; mv "$rel.old" "$rel"; systemctl restart "$APP"; echo "put the earlier build back" >&2
  elif [ -n "$prev" ] && [ -d "$prev" ]; then
    swap "$prev"; systemctl restart "$APP"; echo "rolled back to $(basename "$prev")" >&2
  fi
  exit 1
fi
rm -rf "$rel.old"

# The nginx site, if it changed. One that nginx rejects is not used.
site=/etc/nginx/sites-available/$APP
if ! cmp -s "$HERE/nginx.conf" "$site"; then
  cp "$site" "$site.prev"
  install -m 644 "$HERE/nginx.conf" "$site"
  if ! nginx -t -q; then
    echo "nginx rejected the new site file; keeping the previous one" >&2
    mv "$site.prev" "$site"
  fi
  systemctl reload nginx
fi

# Keep the newest few releases, and always the running one.
ls -1dt "$HOME_DIR"/releases/*/ | tail -n +$((KEEP + 1)) | { grep -v "/$SHA/" || true; } | xargs -r rm -rf
echo "live: $TAG $(curl -fsS http://127.0.0.1:8080/api/health)"
