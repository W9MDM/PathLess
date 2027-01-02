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

- `pathless.db`: settings, admin password hash, Discord users with their logins, saved
  plans and signal reports, visitor counts, known nodes, audit log
- `pathless.key`: encrypts the stored Discord secret; back it up apart from the database
- `cache/`: terrain tiles
- `ducting.dat`: the current ducting forecast, about 75 MB for Indiana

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
end after a set idle time or age, on logout and when the user is blocked. They survive
a server restart: the database holds a hash of each login's cookie, never the cookie.
Loaded terrain, coverage and imported antennas do not survive one.

It also keeps the plans a visitor chooses to save and the signal reports they send (see
below), and nothing else about their projects. Autosaved work and share links are never sent to the server to be kept.

`GET /auth/discord/login?return=<path>` starts a login and `POST /api/logout` ends
one. A failed login returns with `?login=failed` or `?login=blocked`. A refused call
is a 401 with `"loginRequired": true`.

## Saved plans

A visitor who is logged in with Discord can keep plans on the server, from the Project
tab. This works whatever the login policy is, and is off while Discord login is not
set up. For each plan the server stores the project as the page sent it (names, exact
site positions and all settings), its size, a revision number, when it last changed
and the owner's Discord ID.

- Only the owner's login can list, open, change or delete a plan. Another user's plan
  answers exactly like one that does not exist.
- The admin page shows how many plans there are and their size, for each user and in
  all, and never their names or contents. Plans are not encrypted, so whoever can read
  `pathless.db` or a backup of it can read them.
- "Delete all my plans" removes all of a visitor's plans at once. Deleted plans are
  overwritten in the database, but stay in backups made before.
- Blocking a user keeps their plans and denies access to them until they are unblocked.
- Imported antenna patterns are not part of a plan. The page says which sites need theirs
  imported again.

The most plans per user and the largest plan are settings. Lowering them removes
nothing: plans already there can still be opened and deleted.

`list_plans`, `save_plan`, `open_plan`, `rename_plan`, `delete_plan` and
`delete_all_plans` are ordinary API commands. `save_plan` takes `project`, and `id` with
`revision` to replace a plan; without them it adds one. Saving, renaming or deleting with
a revision that is no longer the latest changes nothing and is a 409 whose `conflict`
describes the plan as it is now.

## Signal reports

On the Report tab, a visitor who is logged in with Discord says where they were, which
known node they tried, whether they heard each other and with what radio. The server
works out the prediction for that path at once, with the same settings for everyone, and
stores both. This needs Discord login and the node layers. "Signal reports per Discord user"
in `/admin` limits them, and 0 switches them off; reports already there stay.

- A report shows where someone was, so only its author and the admin can see it. It
  holds the exact place, the radio and antenna, an optional SNR and note, the node as it
  was known then, the prediction and the author's Discord ID. Reports are not encrypted,
  so whoever can read `pathless.db` or a backup of it can read them.
- Authors can delete one or all of their reports, and the admin any. Blocking a user
  keeps theirs.
- `/admin` counts how often each prediction was right. Only reports that test it count:
  outside, not perhaps relayed, and about a node with an exact position that was heard
  within 24 hours. "No" can still mean that the node was off.
- The height of a node's antenna is assumed to be 5 m unless the report gives it.

`submit_report` takes `report` and answers 202 with a job. `list_reports`,
`delete_report` and `delete_all_reports` are the other commands.

## Visitor counts

`/admin` shows how many different addresses opened the site on each of the last 14 days
(UTC). Addresses are kept only as hashes with a random salt, and both are deleted when
the day ends, which leaves the number. An IPv6 /64 counts as one address, and so do
people who share one.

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

## Ducting forecast

Shows how much further radio reaches than normal, for every hour of the next two days.
It uses NOAA's HRRR weather model (3 km grid), read from
<https://noaa-hrrr-bdp-pds.s3.amazonaws.com>. Only the model runs of 00, 06, 12 and 18
UTC look 48 hours ahead. Each comes out about two hours after its start, so a forecast
reaches 40 to 46 hours from now. The server reads temperature and humidity of the
lowest 12 levels: about 1.2 GB per run, **5 GB a day**, spread over at least eight
minutes per run. `/admin` shows the last run and any error, and can switch the forecast
off, which also stops the downloads. If a run fails, the earlier forecast stays and the
download goes on from where it stopped.

- The score, 0 to 10, comes from the mean gradient of refractivity (ITU-R P.453) in the
  lowest 1 km. It says how much further the radio horizon is than in normal air: 2
  starts at 6 %, 5 at 18 %, 8 at 30 %.
- A duct is marked where a layer that reaches down to the ground is thick and strong
  enough to trap 915 MHz.

Compared with 248 weather balloons over the central and eastern US on eight mornings
from July 2026 to January 2027, the gradient had a correlation of 0.70 with the measured
one 12 hours ahead and 0.55 at 36 hours. Ducts are thin and local: of 16 places where the
model had one 12 hours ahead, the balloon found one at 4, and it found 10 more the model
did not have. So a duct near a place only means that ducting is possible. Nothing was
compared with real mesh links. Coverage and link results do not use the forecast.

Another server can read it. Unless everything needs a login, this works without one:

- `GET /api/ducting/point?lat=41.5&lon=-87.1`: one row per hour (UTC) with the score,
  `extraPercent` (horizon against normal), `gradient1km`, `steepest` (the strongest
  layer below 1,500 m: gradient, base and top in metres above ground), `inversionC`,
  `ductTopM`, `ductTraps915` and `ductsNearbyPercent` (share of the model's places
  within about 36 km that have a duct). Gradients are in N-units per km. With
  `&levels=true` each row also has height, temperature, humidity and N of each level.
- `GET /api/ducting`: model run, time made, hours, legend, and the address and bounds
  of the images. `<images>/<position in hours>.png` is the map of one hour in Web
  Mercator. The address changes with every run; an old one answers 404.

Both carry `run`, `generatedAt` and `attribution`. Without a current forecast they answer
503, switched off 404, and outside the region the point query answers 400.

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

Its optional `person` object (`direction`, `txPowerDbm`) chooses who has to hear whom:
`hear` (the default) shows the level at the person's radio, `heard` the level a node
gets from the person, and `both` the weaker of the two for the best single node. The
optional `compare` object (`siteIds`, empty for all, `radio`, `marginDb`) shows what the
project's sites add to the known nodes. A place counts as covered from `marginDb` above
the weakest signal the radio decodes. The result's `compare` object has the shares of
land and km2 before and after, and the image marks covered, added and uncovered land.

`find_spots` takes the same area and nodes, plus `radio`, `newNode` (height, gain
with cable loss taken off, power), `count` (1 to 5), `marginDb`, `mustConnect` and
`builtUpOnly`. It returns the places in order, what each adds, their links, and an
image of what is covered now and by each spot.

## Fill the cache ahead of time

```sh
pathless-web prefetch --data-dir /var/lib/pathless --resolution arcSecThird --dry-run
```

Leave out `--dry-run` to download. This also fetches the state's measured heights and
building outlines, unless they are switched off in `/admin`. At 1/3 arc-second those are
891 tiles each; the 1 arc-second ones are then worked out from them, without downloads.
It stops at once when the state's server asks to slow down. Run it again to continue
after a stop. Do not clear the cache in the admin page while it runs.

## Check predictions against real links

```sh
curl -s https://hopwatch.example/api/v1/map > /tmp/map.json
pathless-web check-accuracy --links /tmp/map.json --data-dir /tmp/accuracy --dry-run
```

Leave out `--dry-run` to run it. It predicts each `direct` link with the planner's
code and prints the error by distance, land cover and position quality, how well links
are told from pairs that needed a relay, and the noise at gateways. It first checks
that levels fall with distance; if they do not, the readings are not really direct
and say nothing about the model. `--height`, `--gain`, `--power` and `--situations`
change what is assumed, `--area` the place. Only totals are printed. The saved file
holds real positions, so keep it out of the repository.

## API

Each desktop command is `POST /api/<command>` with the same JSON arguments and
result; failures are `{"error": "..."}`. `fetch_data`, `run_coverage`, `plan_reach`,
`plan_mesh`, `network_coverage`, `find_spots` and `submit_report` answer 202 with `{"jobId"}`; poll `GET /api/jobs/<id>`. `cache_info` and `clear_cache` need an
admin login. Visitors are told apart by a cookie, and their terrain, coverage and
imported antennas live in memory until they go idle or the server restarts.

A site may carry `coax` (`cable`, `lengthFt`, `connectors`, `connectorLossDb`). Its
`lineLossDb` must then be the loss of that cable at 915 MHz, to 0.01 dB, or the
request is refused. Cable ids and limits are in `app/ui/js/coax-data.js`. Without
`coax`, `lineLossDb` is used as given.
