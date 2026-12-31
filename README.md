<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/pathless-logo-dark.svg">
    <img src="docs/brand/pathless-logo-light.svg" alt="PathLess — RF path &amp; coverage analysis" width="440">
  </picture>
</h1>

<p align="center">
  <a href="https://github.com/n9tax/PathLess/actions/workflows/ci.yml"><img src="https://github.com/n9tax/PathLess/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/n9tax/PathLess/releases"><img src="https://img.shields.io/github/v/release/n9tax/PathLess?include_prereleases" alt="Release"></a>
</p>

RF path and coverage analysis for Linux that finds its own data. Draw a
polygon on the map and PathLess works out which USGS 3DEP elevation and NLCD
land-cover data you need, downloads it, caches it, and runs point-to-point
link and area coverage analysis on top. No hunting for tiles.

Covers VHF/UHF (LMR, broadcast), unlicensed / WISP, cellular / CBRS and
licensed microwave backhaul.

![PathLess: UHF coverage around a site with the path profile to a second site](docs/screenshot.png)

## Features

- **Automatic data**: polygon → tile plan (with download size) → download →
  mosaic. USGS 3DEP elevation from 1 arc-second (~30 m) down to 1 m lidar, and
  NLCD land cover for clutter, fetched straight from the USGS / MRLC web
  services and cached under `~/.cache/pathless`. In Indiana, also the measured
  height of trees and buildings from the state's 2025 surface model
  (experimental, can be switched off per project).
- **Point-to-point links**: earth-curvature path profile with clutter, first
  Fresnel zone and clearance; Longley-Rice (ITM) loss; free space + ITU-R
  P.526 delta-Bullington diffraction; P.676 gaseous absorption; two-way link
  budget and field strength; ITU-R P.530 multipath and rain (P.838 / P.837)
  availability for microwave.
- **Area coverage**: per-cell terrain profiles from a site, ITM or microwave
  model, 3-D antenna pattern gain (azimuth and mechanical tilt), NLCD land
  cover with ITU-R P.2108 end losses and P.833 woodland loss. Shown as
  received level, field strength or path loss with an editable legend.
- **Antennas**: 97 built-in generic omnis, sectors, panels, yagis and dishes
  from VHF to 86 GHz (patterns from ITU-R F.1336 / F.699 / F.1245), plus
  MSI / Planet pattern file import for vendor antennas.
- **Coax loss**: pick the cable, its length in feet and the connectors, and the
  line loss is worked out for 915 MHz from the maker's datasheet. It counts when
  sending and when receiving. Figures and their sources are in
  `app/ui/js/coax-data.js`. For other bands, type the loss yourself.
- **Projects**: save and open projects as JSON; the current project autosaves.

## Install

Download the latest installer from the
[Releases page](https://github.com/n9tax/PathLess/releases):

| Distribution | File | Install |
|---|---|---|
| Debian, Ubuntu, Mint, Pop!_OS | `pathless_<version>_amd64.deb` | `sudo apt install ./pathless_<version>_amd64.deb` |
| Fedora, RHEL, openSUSE | `pathless-<version>-1.x86_64.rpm` | `sudo dnf install ./pathless-<version>-1.x86_64.rpm` |
| Arch, CachyOS, Manjaro | `packaging/arch/PKGBUILD` | `cd packaging/arch && makepkg -si` |
| Anything else | `pathless_<version>_amd64.AppImage` | `chmod +x pathless_*.AppImage && ./pathless_*.AppImage` |

PathLess needs an internet connection to download terrain and clutter the
first time an area is used; after that the cached data works offline.

## Quick start

1. **Draw area**: click the corners of your study area, double-click to finish.
2. **Fetch data**: check what's needed (tile count and size), then download.
3. **Add site**: click the map; set the antenna, height, azimuth, power and losses.
4. **Add link** between two sites to get the path profile and link budget, or
   open **Coverage** to map a site's coverage over the study area.
5. **Environment** holds climate, ground constants, reliability percentages
   and the clutter height used for each land-cover class.

## Building from source

Requirements: Rust (stable) and the WebKitGTK 4.1 stack Tauri uses.

```sh
# Arch / CachyOS
sudo pacman -S --needed webkit2gtk-4.1 base-devel
# Debian / Ubuntu
sudo apt install libwebkit2gtk-4.1-dev libsoup-3.0-dev librsvg2-dev build-essential
# Fedora
sudo dnf install webkit2gtk4.1-devel libsoup3-devel librsvg2-devel
```

```sh
cargo run -p pathless --release            # run the app
cargo test --workspace                     # unit + reference-vector tests
cargo test -p pathless-data -- --ignored   # live download tests (network)
```

To build the `.deb`, `.rpm` and AppImage installers:

```sh
cargo install tauri-cli --version "^2" --locked
cd app/src-tauri && cargo tauri build
# output: target/release/bundle/{deb,rpm,appimage}/
```

If `cargo install tauri-cli` fails with rustc crashing (`SIGSEGV`, "you can
increase rustc's stack size") while compiling the `rpm` crate, retry with a
bigger compiler stack:
`RUST_MIN_STACK=33554432 cargo install tauri-cli --version "^2" --locked`.

Installers built on a rolling-release distribution link against its newer
glibc and won't install on older systems; release builds are made on
Ubuntu 22.04 by the [release workflow](.github/workflows/release.yml), which
runs when a `v*` tag is pushed.

## Running in a browser

`crates/pathless-web` serves the same UI and engine to many visitors at once. It
is for planning 900 MHz LoRa mesh sites: only 902 to 928 MHz is accepted, and by
default only sites in and around Indiana, which an admin page can change. See
[its README](crates/pathless-web/README.md) to run it, and
[deploy](deploy/README.md) to put it on a server.

## Project layout

| Path | What |
|---|---|
| `crates/pathless-itm` | Pure-Rust port of the NTIA/ITS Irregular Terrain Model (Longley-Rice) |
| `crates/pathless-rf` | ITU-R models, diffraction, link budget, antenna patterns and catalog |
| `crates/pathless-data` | Data sources (3DEP, NLCD), tile planning, cache, GeoTIFF decode, profiles |
| `crates/pathless-engine` | Project model, link analysis, coverage engine, rendering |
| `crates/pathless-web` | Web server for 900 MHz LoRa mesh planning in a browser |
| `app/src-tauri` | Tauri desktop shell (IPC commands) |
| `app/ui` | Map UI: plain ES modules + vendored MapLibre GL JS (no Node build step) |
| `deploy` | Install and release scripts for running the web server on a VM |
| `packaging/arch` | PKGBUILD for Arch-based distributions |
| `docs/brand` | Logo, icon and brand sheet |

## Accuracy notes

- The ITM port reproduces the NTIA reference test vectors to within 0.05 dB.
  The ITU-R rain and gas models are checked against ITU validation data.
- ITM and the free space + diffraction method can differ substantially on
  obstructed paths. In **Auto** mode, links at 3 GHz and above use the
  microwave method and everything else (including all coverage) uses ITM;
  the link results show which model was used.
- With ITM at 3 GHz and below, land cover adds loss in two places. An antenna
  standing below the houses or trees around it gets the ITU-R P.2108-2 end loss,
  and the main path is then calculated from the clutter height, as that
  recommendation asks. Woodland along the path costs its depth times the ITU-R
  P.833-10 attenuation, but never more than going over the canopy. Buildings
  between the two ends add nothing, so long paths across towns read too good.
- Where measured tree and building heights are loaded they replace the typical
  heights per land cover class, and buildings along the path cost diffraction
  over their roofs, up to about 25 dB. The model name in the results then ends in
  "with measured trees and buildings". On made-up scenes with 2 to 5 m antennas
  this adds about 20 dB in a suburb. That is close to the ITU-R P.1411-12 median
  at 0.5 km and still below it by 14 dB at 3 km. The method and its limits are
  described in `crates/pathless-engine/src/surface.rs`. None of it has been
  compared with field measurements.
- PathLess 0.1.4 and earlier treated all land cover as solid ground at full
  height, which made low antennas look far worse than they are. Projects saved
  by those versions now use the new method and show less loss. Set
  `"clutterModel": "solid"` under `env` in the project file to get the old
  numbers back in the desktop app; the browser version does not offer it yet.
  The microwave method still uses solid clutter, and so do the
  clearance figures and the profile chart.
- Checked at 907 MHz near Portage, Indiana, against the Okumura-Hata suburban
  curves (30 and 50 m base, 1.5 to 10 m mobile, 1 to 10 km, 1,796 paths, median
  settings): median error -4 dB, 10 dB rms. The old method gave +16 dB and
  20 dB rms. This compares two models and is not a field test of PathLess.
- The default 90% situation setting adds about 13 to 16 dB of safety margin over the
  median. Set it to 50% to predict what a typical link will measure.
- Microwave multipath uses ITU-R P.530-17 with a user-entered refractivity
  gradient (dN1). Rain uses the P.837-1 rain zones or a custom R0.01.
- NLCD 2021 is used for the contiguous US, 2016 for Alaska, and 2001 for
  Hawaii and Puerto Rico. Coverage outside the US is not available yet.

## Data sources and credits

- [USGS 3D Elevation Program](https://www.usgs.gov/3d-elevation-program):
  terrain, via the `elevation.nationalmap.gov` ImageServer (public domain).
- [NLCD](https://www.mrlc.gov/) (Multi-Resolution Land Characteristics
  Consortium): land cover, via the MRLC GeoServer WCS (public domain).
- [Indiana Geographic Information Office](https://www.indianamap.org): the 2025
  leaf-on surface model (CC0) and the 2025 building outlines (CC0, with Marion
  County / City of Indianapolis). Building outlines of 2016 to 2020 by the Polis
  Center at IUPUI, provided as is and for reference only.
- Basemaps: USGS The National Map and © OpenStreetMap contributors.
- Logo and icon: `docs/brand/` (the wordmark uses
  [Space Grotesk](https://github.com/floriankarsten/space-grotesk), SIL OFL 1.1,
  converted to outlines).
- [MapLibre GL JS](https://maplibre.org/) is vendored under
  `app/ui/vendor/maplibre` (BSD-3-Clause, see its `LICENSE.txt`).
- The ITM implementation follows the
  [NTIA/ITS reference code](https://github.com/NTIA/itm).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
