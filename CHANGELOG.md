# Changelog

## 0.1.17

For the web version. The desktop app is unchanged.

- Ducting forecast, on a tab of its own: how much further radio will reach than
  normal, hour by hour for about two days, as a map with a time slider and for a
  place you pick. It is worked out from NOAA's HRRR weather model.
- Other servers can read the forecast for a place.
- The server downloads about 5 GB a day for this. The admin page can switch it
  off, which also stops the downloads.

Compared with 248 weather balloons it gives a fair idea of how much the air bends
radio waves, but it is poor at saying exactly where a duct forms. It was not
compared with real mesh links, and coverage and link results do not use it.

## 0.1.16

For the web version. The desktop app is unchanged.

- Report a spot: people who are logged in with Discord can say where they were,
  which known node they tried and whether they heard each other. PathLess shows
  what it expected there, with and without measured heights, and saves both.
  Only the author and the site's admin can see a report.
- The admin page lists the reports and how often the predictions were right, and
  shows visitors per day.
- Logins now survive a server restart. Updating to this version still ends the
  logins made before it.

## 0.1.15

For the web version, except the link report.

- Radios are now assumed to hear 5 dB more noise than a quiet receiver, which is
  about what gateways in Northwest Indiana report. Results show fewer links and
  less reach than before. The planner lets you change it; 0 gives the old result.
- The extra noise now counts at every radio in all planner modes. Before, "Nodes
  a site reaches" counted it only at your site, and the best-spot search and
  "Show what my sites add" left it out.
- The link report's LoRa result uses the same 5 dB.
- New `check-accuracy` command compares predictions with measured links and
  reports whether the readings can be trusted.

## 0.1.14

- Works on phones: the map and the menu each get the whole screen, with a switch
  at the bottom. The layer boxes open from a Layers button.
- Touch screens get Undo, Done and Cancel buttons while drawing an area. Before,
  finishing one needed a double-click or a keyboard.
- Fixed: finishing an area with fewer than three points left drawing stuck.

## 0.1.13

For Indiana. Experimental, and on by default.

- Coverage and links use the heights of trees and buildings the state measured
  from the air in 2025, instead of typical heights per land cover class. Results
  show less reach in towns and woods and take a little longer. Plans made before
  this version use them too the next time their data is fetched.
- "Measured trees and buildings" on the Project tab switches this off for a
  plan. The web version's admin page can switch it off for everyone.
- The web version's `prefetch` command also downloads these heights.

Not checked against real signals. In a test with 70 nodes around Portage and 5 m
antennas, the covered area went from 81% to 55%.

## 0.1.12

For the web version. The desktop app is unchanged.

- Registered towers, a map layer that is off until you tick it: the standing
  antenna structures the FCC lists in and around Indiana, about 8,700, with
  height, ground level, type and a link to the registration. A tower can be
  added as a site at a height you confirm.
- The server reads the FCC's file, about 40 MB, once a week. The admin page can
  switch the layer off, which also stops the downloads.

Being listed does not mean the owner allows a node, and smaller structures often
are not listed.

## 0.1.11

For the web version. The desktop app is unchanged.

- My saved plans, on the Project tab: people who are logged in with Discord can
  keep plans on the server and open them in any browser. Other visitors cannot
  see them. A plan that was changed in another tab is never overwritten.
- The admin page sets how many plans a person can keep and how large one can be,
  and shows how much is stored.

Known limit: imported antenna files are not saved with a plan.

## 0.1.10

For the web version. The desktop app is unchanged.

- Combined coverage can show where a node hears you, or where you and the same
  node hear each other, using your own transmit power.
- "Show what my sites add" compares coverage before and after your planned
  sites, in percent and km2, and marks the newly covered land on the map.

## 0.1.9

For the web version. The desktop app is unchanged.

- Best spots for new nodes, the fourth choice on the Planner tab: finds up to
  five places in the current view that would cover the most of what the known
  nodes miss. Each one can be required to link to the network, and the search
  can count built-up areas only. A found place becomes a site with one click.

Known limits: only high ground is tried, coverage is checked at about 5,000
places in the view, and ownership, power and access are not known.

## 0.1.8

- Coax loss: choose the cable, its length in feet and the connectors on the
  Sites tab. The line loss is worked out from the maker's datasheet and counts
  when sending and receiving. Web and desktop.
- Combined coverage (web): one map of the strongest signal from every known node
  in view, so gaps show. It is the third choice on the Planner tab, and the
  Coverage tab has a button for it. Uses the same assumed values and device
  corrections as the planner.

Known limits: heights of existing nodes are assumed, their cable loss is not
counted, and large views get a coarser grid.

## 0.1.7

For the web version. The desktop app is unchanged.

- Device picker in the planner, for your own sites and for the existing nodes.
  Choosing a typical device fills in the power assumed for nodes that do not
  report their hardware.
- Planner results show each node's device and transmit power, and whether the
  power was assumed. A wrong or unknown device can be corrected there, and the
  check runs again.
- "Coverage from here" on a node's popup adds it as a site, loads the terrain
  and runs coverage.
- `deploy/`: `pathless-admin-password` sets the admin password.

## 0.1.6

For the web version. The desktop app is unchanged.

- Discord login. Once it is set up in the admin page, calculations, terrain
  downloads and antenna imports need a login by default; the map stays open.
  Only the Discord ID, display name and login times are stored. Admins can block
  a user, and each user runs one job at a time.
- Known Meshtastic and MeshCore nodes on the map, from a HopWatch server that an
  admin names. Off until then.
- Planner tab: which known nodes a new site would reach, and how a group of sites
  connects.
- LoRa signal figures (SNR and margin) in link results.
- Links that carry a whole project in the address, to share a plan.
- `deploy/`: keep the public out while a tunnel is already connected, with a
  preview list for testing.

## 0.1.5

Real node specs and more realistic predictions.

- Node catalog: 136 Meshtastic and MeshCore devices with transmit power, chip,
  band and antenna details, each with its sources. A value that could not be
  confirmed is shown as unknown (50 devices have no confirmed transmit power).
- Land cover no longer counts as solid ground at 3 GHz and below. Low antennas
  near houses and trees get the ITU-R P.2108 end loss, and woodland along the
  path gets the P.833 loss. **Existing projects show less loss than before.**
  `"clutterModel": "solid"` under `env` in a project file restores the old
  numbers in the desktop app.
- `deploy/`: scripts to install the web server on a Debian VM and send releases
  to it, with a health check and rollback.

Known limits: buildings between the two ends add no loss, so paths of 5 to 10 km
across towns can read about 6 to 7 dB too good. The new method was compared with
published curves, not with field measurements.

## 0.1.4

PathLess now runs in a browser. The desktop app keeps working as before.

- Web server (`crates/pathless-web`) with separate visitor sessions, a job queue
  for downloads and coverage, and limits on area, resolution and memory.
- The web version accepts 902 to 928 MHz only, enforced by the server.
- It covers Indiana and 50 km around it by default. An admin page changes the
  region and the limits, and stays off until a password is set.
- `prefetch` command to download terrain for the whole region ahead of time.
- Projects are saved to and opened from the visitor's own computer.
- Mesh node picker for sites. The node catalog is still empty in this version.
- New generic 900 MHz omnis: 0, 2, 5 and 8 dBi.

Known limitation: predictions through trees and towns are too pessimistic,
because land cover is treated as solid. See the accuracy notes in the README.

## 0.1.3

First step toward a browser version for 900 MHz LoRa mesh planning. These are
engine features only; the screens for them come in a later version.

- LoRa signal prediction: noise floor, SNR and margin from the spreading factor
  and bandwidth.
- Site planner engine: which known nodes a new site would reach, in both
  directions, with a reason for every node that could not be checked.
- Mesh engine: every link among up to 40 sites, which sites end up connected,
  and which single site would split the network if it failed.

## 0.1.2

First release.

- Polygon-driven download and caching of USGS 3DEP elevation (1 arc-second to
  1 m) and NLCD land cover.
- Point-to-point link analysis: path profile, Fresnel clearance, Longley-Rice
  (ITM), free space + delta-Bullington diffraction, gaseous absorption, two-way
  link budget, P.530 microwave availability.
- Area coverage with 3-D antenna patterns, clutter heights and P.2108 terminal
  clutter loss.
- 93 built-in antenna profiles and MSI / Planet pattern import.
- Linux installers: .deb, .rpm, AppImage, and an Arch PKGBUILD.
- PathLess logo and app icon.
