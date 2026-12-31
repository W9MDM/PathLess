//! Pure checks on client input: the band lock and everything that drives work.

use pathless_data::{geodesy, BBox, LatLon};
use pathless_engine::dataset;
use pathless_engine::project::{Project, Site};

use crate::settings::Settings;

/// Fixed product rule: this service only does the 902 to 928 MHz ISM band.
pub const FREQ_MIN_MHZ: f64 = 902.0;
pub const FREQ_MAX_MHZ: f64 = 928.0;

pub(crate) const MAX_NAME_CHARS: usize = 200;
const MAX_SHORT_CHARS: usize = 64;
/// Longitude spacing collapses near the poles, and there is no terrain data there.
const MAX_ABS_LAT: f64 = 85.0;
pub(crate) const M_PER_DEG_LAT: f64 = 111_320.0;

type Check = Result<(), String>;

pub fn band(what: &str, f_mhz: f64) -> Check {
    if (FREQ_MIN_MHZ..=FREQ_MAX_MHZ).contains(&f_mhz) {
        Ok(())
    } else {
        Err(format!("{what} must be in the {FREQ_MIN_MHZ} to {FREQ_MAX_MHZ} MHz ISM band"))
    }
}

pub(crate) fn range(what: &str, v: f64, min: f64, max: f64) -> Check {
    if (min..=max).contains(&v) {
        Ok(())
    } else {
        Err(format!("{what} must be from {min} to {max}"))
    }
}

pub(crate) fn count(what: &str, n: usize, max: usize) -> Check {
    if n <= max {
        Ok(())
    } else {
        Err(format!("Too many {what}: {n}, the limit is {max}"))
    }
}

fn text(what: &str, s: &str, max: usize) -> Check {
    if s.chars().count() <= max {
        Ok(())
    } else {
        Err(format!("{what} is longer than {max} characters"))
    }
}

pub fn coordinates(lat: f64, lon: f64) -> Check {
    range("Latitude", lat, -MAX_ABS_LAT, MAX_ABS_LAT)?;
    range("Longitude", lon, -180.0, 180.0)
}

/// Checks that apply to a project whatever is done with it. Frequencies are
/// checked where they are used, so an old project can still be opened and fixed.
pub fn project(p: &Project, s: &Settings) -> Check {
    text("Project name", &p.name, MAX_NAME_CHARS)?;
    count("study area corners", p.area.len(), s.max_polygon_points)?;
    count("sites", p.sites.len(), s.max_sites)?;
    count("links", p.links.len(), s.max_links)?;
    count("legend entries", p.coverage.legend.len(), s.max_legend_entries)?;
    count("clutter classes", p.env.clutter_heights.len(), 256)?;
    if !s.dem_resolutions.contains(&p.data.dem_resolution) {
        return Err("That terrain resolution is not available on this server".into());
    }
    for c in &p.area {
        coordinates(c[1], c[0])?;
    }

    let e = &p.env;
    text("Ground type", &e.ground, MAX_SHORT_CHARS)?;
    range("Surface refractivity", e.n0, 100.0, 500.0)?;
    range("Ground permittivity", e.epsilon, 1.0, 200.0)?;
    range("Ground conductivity", e.sigma, 0.0, 100.0)?;
    range("k-factor", e.k_factor, 0.1, 100.0)?;
    for (what, v) in [("Time", e.time_pct), ("Location", e.location_pct), ("Situation", e.situation_pct)] {
        range(&format!("{what} percentage"), v, 0.0, 100.0)?;
    }
    for (class, h) in &e.clutter_heights {
        text("Clutter class", class, 8)?;
        range("Clutter height", *h, 0.0, 200.0)?;
    }

    for site in &p.sites {
        text("Site id", &site.id, MAX_NAME_CHARS)?;
        text("Site name", &site.name, MAX_NAME_CHARS)?;
        text("Site color", &site.color, MAX_SHORT_CHARS)?;
        text("Antenna id", site.antenna_id.as_deref().unwrap_or_default(), 2 * MAX_NAME_CHARS)?;
        coordinates(site.lat, site.lon)?;
        range("Antenna height", site.antenna_height_m, 0.0, 10_000.0)?;
        range("Azimuth", site.azimuth_deg, -360.0, 360.0)?;
        range("Downtilt", site.downtilt_deg, -90.0, 90.0)?;
        range("Transmit power", site.tx_power_dbm, -100.0, 100.0)?;
        range("Line loss", site.line_loss_db, -100.0, 200.0)?;
        if let Some(coax) = &site.coax {
            coax.check(site.line_loss_db).map_err(|e| format!("Site '{}': {e}", site.name))?;
        }
        range("Other loss", site.other_loss_db, -100.0, 200.0)?;
        range("Receiver sensitivity", site.rx_sensitivity_dbm, -200.0, 50.0)?;
    }
    for link in &p.links {
        for (what, v) in [("Link id", &link.id), ("Link name", &link.name)] {
            text(what, v, MAX_NAME_CHARS)?;
        }
        text("Link site", &link.site_a, MAX_NAME_CHARS)?;
        text("Link site", &link.site_b, MAX_NAME_CHARS)?;
        text("Rain zone", &link.rain_zone, 8)?;
        range("Rain rate", link.custom_r001.unwrap_or(0.0), 0.0, 1_000.0)?;
        range("Refractivity gradient", link.dn1, -5_000.0, 5_000.0)?;
        range("Availability target", link.target_availability_pct, 0.0, 100.0)?;
    }

    let c = &p.coverage;
    text("Coverage site", c.site_id.as_deref().unwrap_or_default(), MAX_NAME_CHARS)?;
    range("Coverage radius (km)", c.max_radius_km, 0.1, s.max_radius_km)?;
    range("Coverage resolution (m)", c.resolution_m, s.min_resolution_m, 100_000.0)?;
    range("Receiver height", c.rx_height_m, 0.0, 10_000.0)?;
    range("Receiver gain", c.rx_gain_dbi, -100.0, 100.0)?;
    range("Receiver line loss", c.rx_line_loss_db, -100.0, 200.0)?;
    for l in &c.legend {
        range("Legend value", l.value, -1_000.0, 1_000.0)?;
        text("Legend color", &l.color, MAX_SHORT_CHARS)?;
    }
    Ok(())
}

fn outside(what: &str, s: &Settings) -> String {
    let r = &s.region;
    format!("{what} is outside {} and the {} km around it, which is all this server covers", r.name, r.buffer_km)
}

pub fn site_in_region(site: &Site, s: &Settings) -> Check {
    if s.region.enabled && !s.region.outer().contains(LatLon::new(site.lat, site.lon)) {
        return Err(outside(&format!("Site '{}'", site.name), s));
    }
    Ok(())
}

/// The box of terrain a project loads on this server.
pub struct Area {
    pub bbox: BBox,
    /// Part of the coverage circle fell outside the region and was cut off.
    pub clipped: bool,
}

/// Sites and study area corners must be inside the region. The coverage radius
/// and the terrain padding may cross its edge and are cut there: coverage only
/// ever runs where terrain is loaded, so the result just stops at the edge.
pub fn data_area(p: &Project, s: &Settings) -> Result<Area, String> {
    let wanted = dataset::data_area(p).map_err(|e| e.to_string())?;
    let mut area = Area { bbox: wanted, clipped: false };
    if s.region.enabled {
        let outer = s.region.outer();
        for site in &p.sites {
            site_in_region(site, s)?;
        }
        if !dataset::area_polygon(p).iter().all(|c| outer.contains(*c)) {
            return Err(outside("The study area", s));
        }
        area.bbox = wanted.intersection(&outer).ok_or_else(|| outside("The study area", s))?;
        // The 1 km padding alone is not worth telling anyone about.
        let slack = outer.expand_m(1_500.0);
        area.clipped = slack.intersection(&wanted) != Some(wanted);
    }
    let km2 = area.bbox.area_km2();
    if km2 <= s.max_area_km2 {
        Ok(area)
    } else {
        Err(format!(
            "The study area and sites span {km2:.0} km2, the limit is {:.0} km2. Draw a smaller area or move sites closer",
            s.max_area_km2
        ))
    }
}

pub fn clip_warning(s: &Settings) -> String {
    let r = &s.region;
    format!("The coverage radius was cut off at the edge of {} plus {} km", r.name, r.buffer_km)
}

pub fn link(p: &Project, link_id: &str) -> Check {
    let l = p.link(link_id).ok_or("Unknown link")?;
    band("Link frequency", l.frequency_mhz)
}

pub fn coverage(p: &Project, s: &Settings) -> Check {
    let c = &p.coverage;
    band("Coverage frequency", c.frequency_mhz)?;
    coverage_site(p).ok_or("Choose a transmitting site")?;
    let cells = coverage_cells(p, s);
    if cells > s.max_coverage_cells as f64 {
        return Err(format!(
            "The coverage grid would have {:.1} million cells, the limit is {:.1} million. Use a coarser resolution or a smaller radius",
            cells / 1e6,
            s.max_coverage_cells as f64 / 1e6
        ));
    }
    Ok(())
}

fn coverage_site(p: &Project) -> Option<&Site> {
    p.site(p.coverage.site_id.as_deref()?)
}

/// Grid size for the box the engine uses: the radius cut by the region and the
/// study area.
pub fn coverage_cells(p: &Project, s: &Settings) -> f64 {
    let c = &p.coverage;
    let Some(tx) = coverage_site(p).map(|s| LatLon::new(s.lat, s.lon)) else { return 0.0 };
    let r = c.max_radius_km * 1000.0;
    let corners = [0.0, 90.0, 180.0, 270.0].map(|b| geodesy::destination(tx, b, r));
    let Some(mut region) = BBox::from_polygon(&corners) else { return f64::INFINITY };
    let poly = dataset::area_polygon(p);
    let study = if poly.len() >= 3 { BBox::from_polygon(&poly) } else { None };
    for cut in study.into_iter().chain(s.region.enabled.then(|| s.region.outer())) {
        match region.intersection(&cut) {
            Some(b) => region = b,
            None => return 0.0,
        }
    }
    let w = region.width_deg() * M_PER_DEG_LAT * region.center().lat.to_radians().cos() / c.resolution_m;
    let h = region.height_deg() * M_PER_DEG_LAT / c.resolution_m;
    w.ceil().max(1.0) * h.ceil().max(1.0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::settings::Region;
    use pathless_engine::coax::CoaxRun;
    use pathless_engine::project::DemChoice;
    use serde_json::json;

    pub fn sample() -> Project {
        let site = |id: &str, lat: f64, lon: f64| {
            json!({"id": id, "name": id, "lat": lat, "lon": lon, "antennaHeightM": 10, "antennaId": "omni-900-5dbi",
                   "azimuthDeg": 0, "downtiltDeg": 0, "txPowerDbm": 22, "lineLossDb": 0.5, "otherLossDb": 0,
                   "rxSensitivityDbm": -129})
        };
        serde_json::from_value(json!({
            "name": "t", "area": [],
            "data": {"demResolution": "arcSec1", "useClutter": true},
            "env": {"climate": "continentalTemperate", "n0": 301, "ground": "average", "epsilon": 15, "sigma": 0.005,
                    "kFactor": 1.3333, "timePct": 50, "locationPct": 50, "situationPct": 90,
                    "variability": "accidental", "model": "auto", "clutterHeights": {"41": 15}},
            "sites": [site("a", 41.60, -87.20), site("b", 41.62, -87.17)],
            "links": [{"id": "l", "name": "l", "siteA": "a", "siteB": "b", "frequencyMhz": 906.875,
                       "polarization": "vertical", "rainZone": "K", "customR001": null, "dn1": -200,
                       "targetAvailabilityPct": 99.9}],
            "coverage": {"siteId": "a", "frequencyMhz": 906.875, "polarization": "vertical", "rxHeightM": 1.5,
                         "rxGainDbi": 0, "rxLineLossDb": 0, "resolutionM": 100, "maxRadiusKm": 3,
                         "output": "rxDbm", "legend": [{"value": -120, "color": "#1a9850"}]}
        }))
        .unwrap()
    }

    fn anywhere() -> Settings {
        Settings { region: Region { enabled: false, ..Region::default() }, ..Settings::default() }
    }

    fn all(p: &Project) -> Check {
        let s = anywhere();
        project(p, &s)?;
        data_area(p, &s)?;
        coverage(p, &s)
    }

    fn lmr400(length_ft: f64) -> CoaxRun {
        CoaxRun { cable: "lmr-400".into(), length_ft, connectors: 2, connector_loss_db: 0.1 }
    }

    #[test]
    fn coax_with_its_own_line_loss_passes() {
        let mut p = sample();
        p.sites[0].coax = Some(lmr400(50.0));
        p.sites[0].line_loss_db = 2.17;
        all(&p).unwrap();
    }

    #[test]
    fn band_edges() {
        for ok in [902.0, 906.875, 915.0, 928.0] {
            band("f", ok).unwrap();
        }
        for bad in [901.999, 928.001, 450.0, 2_400.0, 0.0, -915.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(band("f", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sample_passes_and_each_limit_bites() {
        all(&sample()).unwrap();
        type Change = fn(&mut Project);
        let bad: &[(&str, Change)] = &[
            ("coverage band", |p| p.coverage.frequency_mhz = 450.0),
            ("far-apart sites", |p| (p.sites[1].lat, p.sites[1].lon) = (39.0, -80.0)),
            ("huge polygon", |p| p.area = vec![[-100.0, 30.0], [-80.0, 30.0], [-80.0, 45.0]]),
            ("radius", |p| p.coverage.max_radius_km = 61.0),
            ("NaN radius", |p| p.coverage.max_radius_km = f64::NAN),
            ("resolution", |p| p.coverage.resolution_m = 9.0),
            ("cells", |p| {
                p.coverage.max_radius_km = 50.0;
                p.coverage.resolution_m = 10.0;
            }),
            ("sites", |p| p.sites = vec![p.sites[0].clone(); 101]),
            ("links", |p| p.links = vec![p.links[0].clone(); 201]),
            ("corners", |p| p.area = vec![[-87.2, 41.6]; 501]),
            ("legend", |p| p.coverage.legend = vec![p.coverage.legend[0].clone(); 17]),
            ("name", |p| p.sites[0].name = "x".repeat(201)),
            ("latitude", |p| p.sites[0].lat = 91.0),
            ("infinite longitude", |p| p.sites[0].lon = f64::INFINITY),
            ("NaN corner", |p| p.area = vec![[f64::NAN, 41.6]; 3]),
            ("line loss other than the cable's", |p| p.sites[0].coax = Some(lmr400(50.0))),
            ("cable length", |p| p.sites[0].coax = Some(lmr400(-50.0))),
            ("power", |p| p.sites[0].tx_power_dbm = f64::NAN),
        ];
        for (name, change) in bad {
            let mut p = sample();
            change(&mut p);
            assert!(all(&p).is_err(), "{name}");
        }
        let s = Settings { dem_resolutions: vec![DemChoice::ArcSecThird], ..Settings::default() };
        assert!(project(&sample(), &s).is_err());
    }

    #[test]
    fn only_the_link_being_analysed_must_be_in_band() {
        let mut p = sample();
        let mut other = p.links[0].clone();
        other.id = "old".into();
        other.frequency_mhz = 5_800.0;
        p.links.push(other);
        link(&p, "l").unwrap();
        assert!(link(&p, "old").is_err());
        assert!(link(&p, "missing").is_err());
    }

    #[test]
    fn region_inside_buffer_outside_and_disabled() {
        let on = Settings::default();
        let at = |lat: f64, lon: f64| {
            let mut p = sample();
            p.sites.truncate(1);
            (p.sites[0].lat, p.sites[0].lon) = (lat, lon);
            p
        };
        // Indianapolis, then Chicago, Louisville and Cincinnati in the margin.
        for (lat, lon) in [(39.77, -86.16), (41.88, -87.63), (38.25, -85.76), (39.10, -84.51)] {
            let a = data_area(&at(lat, lon), &on).unwrap();
            assert!(!a.clipped, "{lat} {lon}");
        }
        // St. Louis, Detroit, and just past the margin to the north.
        for (lat, lon) in [(38.63, -90.20), (42.33, -83.05), (42.22, -86.5)] {
            let e = data_area(&at(lat, lon), &on).err().unwrap();
            assert!(e.contains("Indiana") && e.contains("Site 'a'"), "{e}");
            data_area(&at(lat, lon), &anywhere()).unwrap();
        }
        let mut p = sample();
        p.area = vec![[-87.0, 41.0], [-83.0, 41.0], [-87.0, 41.5]];
        assert!(data_area(&p, &on).err().unwrap().contains("study area"));
    }

    #[test]
    fn coverage_radius_is_cut_at_the_region_edge() {
        let on = Settings::default();
        let mut p = sample();
        p.sites[0].lat = 42.0;
        p.coverage.max_radius_km = 40.0;
        let a = data_area(&p, &on).unwrap();
        assert!(a.clipped);
        assert_eq!(a.bbox.max_lat, on.region.outer().max_lat);
        assert!(coverage_cells(&p, &on) < coverage_cells(&p, &anywhere()));
        assert!(!data_area(&p, &anywhere()).unwrap().clipped);
    }
}
