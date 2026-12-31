# Changelog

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
