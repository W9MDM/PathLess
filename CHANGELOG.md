# Changelog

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
