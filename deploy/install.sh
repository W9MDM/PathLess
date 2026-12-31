#!/usr/bin/env bash
# Prepare a fresh Debian 13 VM, as root. Safe to run again.
#   bash deploy/install.sh
# Then send a release from a workstation with deploy/ship.sh.
#
# Terrain cache on its own disk: set CACHE_DISK to a whole, empty disk the first
# time (for example CACHE_DISK=/dev/disk/by-id/...). It is formatted only when it
# holds nothing. Leave it out to keep the cache on the main disk.
set -euo pipefail
APP=pathless
HOME_DIR=/opt/$APP
DATA_DIR=/var/lib/$APP
BUILD_USER=$APP-build
BUILD_HOME=/var/lib/$BUILD_USER
HERE="$(cd "$(dirname "$0")" && pwd)"

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq curl ca-certificates git nginx build-essential pkg-config \
  sqlite3 unattended-upgrades qemu-guest-agent >/dev/null

# Security updates install themselves.
cat > /etc/apt/apt.conf.d/20auto-upgrades <<'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
EOF

# The service account cannot log in and cannot change the program files. Builds
# run as a different account that cannot read the service's data.
id "$APP" >/dev/null 2>&1 || useradd -r -M -d "$DATA_DIR" -s /usr/sbin/nologin "$APP"
id "$BUILD_USER" >/dev/null 2>&1 || useradd -r -m -d "$BUILD_HOME" -s /bin/bash "$BUILD_USER"
chmod 750 "$BUILD_HOME"
install -d -m 755 "$HOME_DIR" "$HOME_DIR/releases"
install -d -m 700 -o "$APP" -g "$APP" "$DATA_DIR"
install -d -m 700 -o "$APP" -g "$APP" "$DATA_DIR/cache"

if [ -n "${CACHE_DISK:-}" ] && ! mountpoint -q "$DATA_DIR/cache"; then
  disk=$(readlink -f "$CACHE_DISK")
  [ -b "$disk" ] || { echo "$CACHE_DISK is not a disk" >&2; exit 1; }
  if [ "$(blkid -s LABEL -o value "$disk" || true)" != pathless-cache ]; then
    if [ -n "$(wipefs -n "$disk")" ] || [ "$(lsblk -n -o NAME "$disk" | wc -l)" -ne 1 ]; then
      echo "$disk is not empty; refusing to format it" >&2
      exit 1
    fi
    mkfs.ext4 -q -m 0 -L pathless-cache "$disk"
  fi
  grep -q 'LABEL=pathless-cache' /etc/fstab ||
    echo "LABEL=pathless-cache $DATA_DIR/cache ext4 defaults,noatime,nodev,nosuid,noexec 0 2" >> /etc/fstab
  systemctl daemon-reload
  mount "$DATA_DIR/cache"
  chown "$APP:$APP" "$DATA_DIR/cache"
  chmod 700 "$DATA_DIR/cache"
fi

if ! runuser -l "$BUILD_USER" -c 'command -v ~/.cargo/bin/cargo' >/dev/null; then
  runuser -l "$BUILD_USER" -c 'curl --proto "=https" --tlsv1.2 -fsS https://sh.rustup.rs | sh -s -- -y -q --profile minimal' >/dev/null
fi

install -m 755 "$HERE/pathless-admin-password" /usr/local/sbin/
install -m 644 "$HERE/pathless.service" /etc/systemd/system/$APP.service
systemctl daemon-reload
systemctl enable "$APP" >/dev/null 2>&1

install -m 644 "$HERE/nginx.conf" /etc/nginx/sites-available/$APP
ln -sfn /etc/nginx/sites-available/$APP /etc/nginx/sites-enabled/$APP
rm -f /etc/nginx/sites-enabled/default
nginx -t -q
systemctl enable --now nginx qemu-guest-agent >/dev/null 2>&1 || true
systemctl reload nginx

echo "ready: $(runuser -l "$BUILD_USER" -c '~/.cargo/bin/rustc --version'), nginx up."
echo "Send a release with deploy/ship.sh."
