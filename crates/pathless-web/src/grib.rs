//! Reads the GRIB2 messages NOAA's HRRR model is published in: one field on a
//! Lambert conformal grid, packed as WMO data representation template 5.3
//! (complex packing with spatial differencing). Nothing else is understood.
//!
//! The grid is stored from south to north and can only be unpacked from its
//! start, so a message that was cut off gives the southern rows and no more.
//! That saves downloading the rest when the region lies further south.

use anyhow::{bail, ensure, Context as _};
use pathless_data::LatLon;
use serde::{Deserialize, Serialize};

/// The HRRR grid has 1.9 million points.
const MAX_POINTS: usize = 8_000_000;
/// Shape of the earth 6 in the WMO tables.
const EARTH_RADIUS_M: f64 = 6_371_229.0;

/// A Lambert conformal grid touching the earth at one parallel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grid {
    pub nx: usize,
    pub ny: usize,
    step_m: f64,
    /// Cone constant.
    n: f64,
    /// Radius scale of the projection, m.
    f: f64,
    lon0: f64,
    /// Projected position of the first point.
    x0: f64,
    y0: f64,
}

pub struct Message {
    pub grid: Grid,
    /// Year, month, day, hour of the model run, UTC.
    pub run: (i32, u8, u8, u8),
    pub hour: u32,
    pub category: u8,
    pub number: u8,
    pub surface: u8,
    pub level: u32,
    /// Row by row from the south-west corner. Shorter than the grid when the
    /// message was cut off.
    pub values: Vec<f32>,
}

/// Big-endian fields by their octet number in the WMO tables, which start at 1.
struct Section<'a>(&'a [u8]);

impl Section<'_> {
    fn uint(&self, octet: usize, len: usize) -> anyhow::Result<u64> {
        let b = self.0.get(octet - 1..octet - 1 + len).context("a section is too short")?;
        Ok(b.iter().fold(0, |v, x| v << 8 | u64::from(*x)))
    }

    /// The top bit is the sign, the rest the magnitude.
    fn int(&self, octet: usize, len: usize) -> anyhow::Result<i64> {
        Ok(signed(self.uint(octet, len)?, len))
    }
}

fn signed(raw: u64, len: usize) -> i64 {
    let sign = 1u64 << (len * 8 - 1);
    let magnitude = (raw & (sign - 1)) as i64;
    if raw & sign == 0 {
        magnitude
    } else {
        -magnitude
    }
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// `None` at the end of the data.
    fn take(&mut self, bits: usize) -> Option<u64> {
        if bits == 0 {
            return Some(0);
        }
        let (first, end) = (self.at / 8, self.at + bits);
        let bytes = self.data.get(first..end.div_ceil(8))?;
        let v = bytes.iter().fold(0u64, |v, b| v << 8 | u64::from(*b));
        self.at = end;
        Some(v >> (bytes.len() * 8 - (end - first * 8)) & (u64::MAX >> (64 - bits)))
    }

    fn align(&mut self) {
        self.at = self.at.div_ceil(8) * 8;
    }

    fn list(&mut self, count: usize, bits: usize) -> anyhow::Result<Vec<u64>> {
        let v = (0..count).map(|_| self.take(bits)).collect::<Option<_>>().context("the group table is cut off")?;
        self.align();
        Ok(v)
    }
}

impl Grid {
    fn read(s: &Section) -> anyhow::Result<Self> {
        ensure!(s.uint(13, 2)? == 30, "the grid is not Lambert conformal");
        ensure!(s.uint(15, 1)? == 6, "the grid uses another shape of the earth");
        let (nx, ny) = (s.uint(31, 4)? as usize, s.uint(35, 4)? as usize);
        ensure!(nx > 1 && ny > 1 && nx.saturating_mul(ny) <= MAX_POINTS, "the grid size is out of range");
        let degrees = |octet| s.int(octet, 4).map(|v| v as f64 / 1e6);
        let first = LatLon::new(degrees(39)?, degrees(43)?);
        let (lon0, step_m) = (degrees(52)?, s.uint(56, 4)? as f64 / 1e3);
        ensure!(s.uint(60, 4)? as f64 / 1e3 == step_m && step_m > 0.0, "the grid cells are not square");
        ensure!(s.uint(65, 1)? == 0x40, "the grid is stored in another order");
        let (latin1, latin2) = (degrees(66)?, degrees(70)?);
        ensure!(latin1 == latin2 && (10.0..80.0).contains(&latin1), "the grid uses two standard parallels");
        Ok(Grid::new(nx, ny, first, lon0, latin1, step_m))
    }

    fn new(nx: usize, ny: usize, first: LatLon, lon0: f64, parallel: f64, step_m: f64) -> Self {
        let (phi, n) = (parallel.to_radians(), parallel.to_radians().sin());
        let f = EARTH_RADIUS_M * phi.cos() * (std::f64::consts::FRAC_PI_4 + phi / 2.0).tan().powf(n) / n;
        let mut g = Grid { nx, ny, step_m, n, f, lon0, x0: 0.0, y0: 0.0 };
        (g.x0, g.y0) = g.project(first);
        g
    }

    fn project(&self, p: LatLon) -> (f64, f64) {
        let rho = self.f / (std::f64::consts::FRAC_PI_4 + p.lat.to_radians() / 2.0).tan().powf(self.n);
        let d = (p.lon - self.lon0 + 540.0).rem_euclid(360.0) - 180.0;
        let theta = self.n * d.to_radians();
        (rho * theta.sin(), -rho * theta.cos())
    }

    /// Column and row of a place, in fractions of a cell. It may lie outside.
    pub fn index(&self, p: LatLon) -> (f64, f64) {
        let (x, y) = self.project(p);
        ((x - self.x0) / self.step_m, (y - self.y0) / self.step_m)
    }

    pub fn step_m(&self) -> f64 {
        self.step_m
    }
}

/// Read one message. Only its data may be cut off, not what comes before.
pub fn read(raw: &[u8]) -> anyhow::Result<Message> {
    ensure!(raw.len() > 16 && raw.starts_with(b"GRIB") && raw[7] == 2, "not a GRIB2 message");
    let (mut at, mut run, mut grid, mut product, mut packing) = (16, None, None, None, None);
    loop {
        let rest = &raw[at..];
        let head = Section(rest);
        let (len, number) = (head.uint(1, 4)? as usize, head.uint(5, 1)?);
        ensure!(len > 5, "a section has no length");
        let s = Section(&rest[..len.min(rest.len())]);
        ensure!(number == 7 || rest.len() > len, "the message ends before its data");
        match number {
            1 => {
                run = Some((s.uint(13, 2)? as i32, s.uint(15, 1)? as u8, s.uint(16, 1)? as u8, s.uint(17, 1)? as u8));
            }
            3 => grid = Some(Grid::read(&s)?),
            4 => {
                ensure!(s.uint(8, 2)? == 0, "not a forecast for one moment");
                ensure!(s.uint(18, 1)? == 1, "the forecast time is not in hours");
                ensure!(s.uint(24, 1)? == 0 || s.uint(23, 1)? == 1, "the level is scaled");
                product = Some((
                    s.uint(19, 4)? as u32,
                    s.uint(10, 1)? as u8,
                    s.uint(11, 1)? as u8,
                    s.uint(23, 1)? as u8,
                    s.uint(25, 4)? as u32,
                ));
            }
            5 => packing = Some(s),
            6 => ensure!(s.uint(6, 1)? == 255, "the field has gaps"),
            7 => {
                let grid = grid.context("no grid")?;
                let (hour, category, number, surface, level) = product.context("no product")?;
                let values = unpack(&packing.context("no packing")?, &s.0[5..], grid.nx * grid.ny)?;
                let run = run.context("no time")?;
                return Ok(Message { grid, run, hour, category, number, surface, level, values });
            }
            _ => {}
        }
        at += len;
    }
}

fn unpack(s: &Section, data: &[u8], points: usize) -> anyhow::Result<Vec<f32>> {
    ensure!(s.uint(6, 4)? as usize == points, "the number of values does not match the grid");
    ensure!(s.uint(10, 2)? == 3, "packed in another way");
    let reference = f64::from(f32::from_bits(s.uint(12, 4)? as u32));
    let scale = 2f64.powi(s.int(16, 2)? as i32);
    let decimal = 10f64.powi(-s.int(18, 2)? as i32);
    ensure!(s.uint(22, 1)? == 1 && s.uint(23, 1)? == 0, "the field has missing values");
    let width = |octet| s.uint(octet, 1).map(|v| v as usize);
    let (ref_bits, width_bits, length_bits) = (width(20)?, width(37)?, width(47)?);
    ensure!(ref_bits.max(width_bits).max(length_bits) <= 32, "a group table is too wide");
    let groups = s.uint(32, 4)? as usize;
    ensure!((1..=points).contains(&groups), "the number of groups is out of range");
    let (width_ref, length_ref, length_step) = (s.uint(36, 1)?, s.uint(38, 4)?, s.uint(42, 1)?);
    let last_length = s.uint(43, 4)?;
    let (order, octets) = (width(48)?, width(49)?);
    ensure!((1..=2).contains(&order) && (1..=4).contains(&octets), "differenced in another way");

    let mut bits = Bits { data, at: 0 };
    let mut extra = || bits.take(octets * 8).map(|v| signed(v, octets)).context("the data is cut off at its start");
    let first = (0..order).map(|_| extra()).collect::<anyhow::Result<Vec<_>>>()?;
    let lowest = extra()?;
    let refs = bits.list(groups, ref_bits)?;
    let widths = bits.list(groups, width_bits)?;
    let lengths = bits.list(groups, length_bits)?;

    let mut out = Vec::with_capacity(points);
    let (mut before, mut last) = (0i64, 0i64);
    'groups: for g in 0..groups {
        let bits_each = (width_ref + widths[g]) as usize;
        let length = if g + 1 == groups { last_length } else { length_ref + length_step * lengths[g] } as usize;
        if bits_each > 32 || length > points - out.len() {
            bail!("a group is out of range");
        }
        for _ in 0..length {
            let Some(raw) = bits.take(bits_each) else { break 'groups };
            let difference = (refs[g] + raw) as i64 + lowest;
            let value = match (out.len(), order) {
                (i, _) if i < order => first[i],
                (_, 1) => difference.wrapping_add(last),
                _ => difference.wrapping_add(last.wrapping_mul(2)).wrapping_sub(before),
            };
            (before, last) = (last, value);
            out.push(((reference + value as f64 * scale) * decimal) as f32);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hrrr_grid_ends_where_noaa_says() {
        let g = Grid::new(1799, 1059, LatLon::new(21.138123, -122.719528), -97.5, 38.5, 3_000.0);
        for (p, at) in
            [(LatLon::new(21.138123, 237.280472), (0.0, 0.0)), (LatLon::new(47.842195, -60.917193), (1_798.0, 1_058.0))]
        {
            let (col, row) = g.index(p);
            assert!((col - at.0).abs() < 0.01 && (row - at.1).abs() < 0.01, "{col} {row}");
        }
    }

    #[test]
    fn bits_cross_bytes_and_end() {
        let mut b = Bits { data: &[0b1010_0101, 0b1100_0011, 0xff], at: 0 };
        assert_eq!([3, 0, 7].map(|n| b.take(n)), [Some(0b101), Some(0), Some(0b0010111)]);
        b.align();
        assert_eq!((b.take(8), b.take(1)), (Some(0xff), None));
        assert_eq!([signed(0x8005, 2), signed(5, 2)], [-5, 5]);
    }

    #[test]
    fn other_files_are_refused() {
        for bad in [
            &b""[..],
            b"<html>Access denied</html>",
            b"GRIB\0\0\0\x01aaaaaaaaaaaaaa",
            b"GRIB\0\0\0\x02aaaaaaaa\0\0\0\0\x01",
        ] {
            assert!(read(bad).is_err());
        }
    }
}
