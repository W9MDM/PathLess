# pathless-web

Serves PathLess to many visitors in a browser. It only works in the 902 to 928 MHz
ISM band, which is fixed in the code, and by default only in and around Indiana,
which is a setting.

## Run

```sh
cargo build --release -p pathless-web
pathless-web serve --data-dir /var/lib/pathless --ui-dir /opt/pathless/ui --listen 127.0.0.1:8080
```

`--ui-dir` is a copy of `app/ui`. The data folder holds:

- `pathless.db`: settings, admin password hash, Discord users, known nodes, audit log
- `pathless.key`: encrypts the stored Discord secret; back it up apart from the database
- `cache/`: terrain tiles

Keep the listener on localhost with a proxy or tunnel in front that sets
`X-Forwarded-Proto` and the visitor's address.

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

## Discord login

1. Create an application at <https://discord.com/developers/applications>.
2. In `/admin`, save the site's public address, the client ID and the client secret.
3. Add the redirect address shown there to the application's OAuth2 page.

Until all three are saved, nothing needs a login. After that, by default the map is
open and calculations, terrain downloads and antenna imports need a login, with one
job at a time per person. The policy can also cover everything or nothing. Visitors
must use the site at exactly the public address, because the login is tied to a
cookie there.

The server keeps each visitor's Discord ID, display name, first and last login and
whether they are blocked. It asks for no email and keeps no Discord tokens. Logins
end after a set idle time or age, on logout, when the user is blocked, and when the
server restarts.

`GET /auth/discord/login?return=<path>` starts a login and `POST /api/logout` ends
one. A failed login returns with `?login=failed` or `?login=blocked`. A refused call
is a 401 with `"loginRequired": true`.

## Known mesh nodes

`node_layers` returns known Meshtastic and MeshCore nodes in the region. Set the
address of a HopWatch server in `/admin`; it must be a
public https address. The server reads `/api/v1/map` and `/api/v1/mc/nodes` there
every few minutes and remembers each node with a position until it has been silent
for the retention time. If a feed fails, its earlier nodes stay and the network
carries an error.

`positionApproximate` is true when a node hides its exact position, when the feed
says it is an estimate, or when the admin rounds all positions.

## Registered towers

`towers` returns the antenna structures in the region that are registered with the
FCC and standing, as possible places for a node. Being listed does not mean the owner
allows one. The server reads the FCC's weekly file
(<https://data.fcc.gov/download/pub/uls/complete/r_tower.zip>, about 40 MB) once a
week, and again when the region changes. If that fails, the earlier list stays and
the reply carries an error; `/admin` shows the cause and the last update, and can
switch the layer off, which also stops the downloads.

Heights are metres above ground with everything on top. Structures that were only
planned, or were dismantled or cancelled, are left out. `changeApproved` marks a
standing structure with an approved change, whose height may be the planned one.
Positions and heights are what the owner filed, and a few are wrong. Owner and
contact details are never stored. Smaller structures often need no registration, so
the list is not complete.

## Planning

`plan_reach` checks one site against the known nodes near it, and `plan_mesh` checks
a set of sites against each other. Each job loads its own terrain, no finer than the
project's, and coarser when the area is large; the result's warnings say which was
used. A node's transmit power and antenna gain come from the node catalog when its
hardware is known there. Everything else about it comes from the request's
`defaults`, and each node lists those fields under `assumed`. The optional `devices`
object maps node ids to catalog ids and replaces what those nodes report. Each
result's `hardware` says which device and power were used.

`network_coverage` maps the strongest signal from every known node in or near `bbox`
(west, south, east, north), and from the project's sites when `includeSites` is true.
It takes `networks`, `maxAgeDays`, `defaults` and `devices` like `plan_reach`, and the
receiver, frequency, radius, resolution and legend from the project's coverage
settings, whose output must be `rxDbm`. Large jobs get a coarser grid; the result's
`network` object says how many nodes were used and the cell size.

## Fill the cache ahead of time

```sh
pathless-web prefetch --data-dir /var/lib/pathless --resolution arcSecThird --dry-run
```

Leave out `--dry-run` to download. Run it again to continue after a stop. Do not
clear the cache in the admin page while it runs.

## API

Each desktop command is `POST /api/<command>` with the same JSON arguments and
result; failures are `{"error": "..."}`. `fetch_data`, `run_coverage`, `plan_reach`,
`plan_mesh` and `network_coverage` answer 202 with `{"jobId"}`; poll `GET /api/jobs/<id>`. `cache_info` and `clear_cache` need an
admin login. Visitors are told apart by a cookie, and their terrain, coverage and
imported antennas live in memory until they go idle or the server restarts.

A site may carry `coax` (`cable`, `lengthFt`, `connectors`, `connectorLossDb`). Its
`lineLossDb` must then be the loss of that cable at 915 MHz, to 0.01 dB, or the
request is refused. Cable ids and limits are in `app/ui/js/coax-data.js`. Without
`coax`, `lineLossDb` is used as given.
