# Running the web server on a VM

For a fresh Debian 13 VM (tested on amd64 with 8 cores and 8 GB of memory). The server listens on
localhost, nginx is in front of it, and nothing here opens it to the internet.

| File | Runs on | What it does |
|---|---|---|
| `install.sh` | the VM, as root, once | Packages, accounts, Rust, systemd unit, nginx |
| `ship.sh` | your computer, per release | Sends a tagged release to the VM and installs it |
| `update.sh` | the VM, started by `ship.sh` | Builds, switches over, checks health, rolls back on failure |
| `pathless-admin-password` | the VM, with sudo | Sets the admin page password |
| `pathless.service` | | systemd unit |
| `nginx.conf` | | nginx site |

## First install

```sh
scp -r deploy user@vm:/tmp/pathless-deploy
ssh user@vm sudo bash /tmp/pathless-deploy/install.sh
bash deploy/ship.sh user@vm v0.1.4
```

The terrain cache can be downloaded again, so it is worth keeping out of backups.
Give the VM a second, empty disk and name it the first time:
`sudo CACHE_DISK=/dev/disk/by-id/... bash /tmp/pathless-deploy/install.sh`. The
script refuses a disk that already holds something.

Then, on the VM, set the admin password and download the region's terrain and
measured heights (about 17 GB of downloads for the default region at 1/3
arc-second, at most 16 GB on disk). Run it again after an update that adds data;
it only fetches what is missing:

```sh
sudo pathless-admin-password
sudo systemd-run --unit pathless-prefetch --uid pathless --gid pathless \
  /opt/pathless/current/pathless-web prefetch --data-dir /var/lib/pathless --resolution arcSecThird
journalctl -fu pathless-prefetch
```

## Where things are

| Path | |
|---|---|
| `/opt/pathless/current` | Link to the running release in `/opt/pathless/releases/<commit>` |
| `/var/lib/pathless` | `pathless.db` (back this up) and `cache/` |
| `/var/lib/pathless-build` | Build account's files; safe to empty |

Logs: `journalctl -u pathless`. Health: `curl http://127.0.0.1:8080/api/health`.
To go back to an earlier release, ship its tag again.

## Public address

Use a Cloudflare tunnel that points at `http://127.0.0.1:80`, so no port is opened.
The admin page then stays private: nginx answers 404 to `/admin` and its API for
any request that came through Cloudflare, and allows only private networks
otherwise.

To keep the public out while the tunnel is already connected, create
`/etc/pathless/closed` on the VM (`sudo install -D /dev/null /etc/pathless/closed`).
Visitors through Cloudflare then get "not open yet", and private networks still get
in. Delete the file to open the site. nginx needs no reload either way.

To test the closed site through its public address, for example a Discord login,
list your own public address in `/etc/pathless/preview.conf` as `203.0.113.4 1;` and
run `sudo systemctl reload nginx`. The admin page stays private all the same.

## Backups

Back up `/var/lib/pathless/pathless.db`. `pathless.key` in the same folder encrypts
the stored Discord secret: keep a copy of it somewhere else, or type the secret in
again after a restore.
