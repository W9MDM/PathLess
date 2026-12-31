# pathless-web

Serves PathLess to many visitors in a browser. It only works in the 902 to 928 MHz
ISM band, which is fixed in the code, and by default only in and around Indiana,
which is a setting.

## Run

```sh
cargo build --release -p pathless-web
pathless-web serve --data-dir /var/lib/pathless --ui-dir /opt/pathless/ui --listen 127.0.0.1:8080
```

`--ui-dir` is a copy of `app/ui`. The data folder holds `pathless.db` (settings,
admin password hash, audit log) and `cache/` (terrain tiles). Keep the listener on
localhost with a proxy or tunnel in front that sets `X-Forwarded-Proto` and the
visitor's address.

The binary needs only glibc. Build it for the machine that runs it (same CPU type,
same or older glibc). Set `PATHLESS_COMMIT` while building to show the commit in
`/api/health`.

## Admin

`/admin` stays off until a password is set. This works while the server runs, and
ends existing admin logins:

```sh
read -rs P; printf %s "$P" | pathless-web set-admin-password --data-dir /var/lib/pathless; unset P
```

All limits and the region are edited there and apply to new requests at once.

## Fill the cache ahead of time

```sh
pathless-web prefetch --data-dir /var/lib/pathless --resolution arcSecThird --dry-run
```

Leave out `--dry-run` to download. Run it again to continue after a stop. Do not
clear the cache in the admin page while it runs.

## API

Each desktop command is `POST /api/<command>` with the same JSON arguments and
result; failures are `{"error": "..."}`. `fetch_data` and `run_coverage` answer 202
with `{"jobId"}`; poll `GET /api/jobs/<id>`. `cache_info` and `clear_cache` need an
admin login. Visitors are told apart by a cookie, and their terrain, coverage and
imported antennas live in memory until they go idle or the server restarts.
