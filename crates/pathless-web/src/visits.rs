//! How many different addresses opened the site each day. Today's addresses are
//! kept only as hashes with a random salt; when the day is over the hashes and
//! the salt are deleted and just the number stays.

use std::net::IpAddr;

use rusqlite::{params, OptionalExtension as _, Transaction};
use serde::Serialize;

use crate::random_token;
use crate::settings::Store;

pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS visit_days (day TEXT PRIMARY KEY, visitors INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS visitors_today (visitor BLOB PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS visit_salt (one INTEGER PRIMARY KEY CHECK (one = 1), day TEXT NOT NULL, salt TEXT NOT NULL);";

#[derive(Debug, PartialEq, Serialize)]
pub struct Day {
    /// UTC.
    pub day: String,
    pub visitors: i64,
}

/// One household usually has a whole IPv6 /64, so the rest is left out.
fn network(ip: IpAddr) -> Vec<u8> {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets()[..8].to_vec(),
    }
}

/// Close earlier days and return the salt for `today`.
fn roll(tx: &Transaction, today: &str) -> rusqlite::Result<String> {
    let open: Option<(String, String)> =
        tx.query_row("SELECT day, salt FROM visit_salt", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    if let Some((day, salt)) = open {
        if day == today {
            return Ok(salt);
        }
        tx.execute(
            "INSERT OR REPLACE INTO visit_days (day, visitors) SELECT ?1, count(*) FROM visitors_today",
            params![day],
        )?;
    }
    tx.execute("DELETE FROM visitors_today", [])?;
    let salt = random_token();
    tx.execute("INSERT OR REPLACE INTO visit_salt (one, day, salt) VALUES (1, ?1, ?2)", params![today, salt])?;
    Ok(salt)
}

impl Store {
    fn today(&self) -> rusqlite::Result<String> {
        self.conn().query_row("SELECT date('now')", [], |r| r.get(0))
    }

    pub fn count_visit(&self, ip: IpAddr) -> rusqlite::Result<()> {
        self.count_visit_on(&self.today()?, ip)
    }

    fn count_visit_on(&self, day: &str, ip: IpAddr) -> rusqlite::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let salted = [roll(&tx, day)?.as_bytes(), &network(ip)].concat();
        let hash = ring::digest::digest(&ring::digest::SHA256, &salted);
        tx.execute("INSERT OR IGNORE INTO visitors_today (visitor) VALUES (?1)", params![hash.as_ref()])?;
        tx.commit()
    }

    /// Delete yesterday's hashes even if nobody visits.
    pub fn close_visit_days(&self) -> rusqlite::Result<()> {
        let today = self.today()?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        roll(&tx, &today)?;
        tx.commit()
    }

    /// The latest days, today first. Days without visitors are not stored.
    pub fn visit_days(&self, n: usize) -> rusqlite::Result<Vec<Day>> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT day, (SELECT count(*) FROM visitors_today) FROM visit_salt
             UNION ALL SELECT day, visitors FROM visit_days ORDER BY day DESC LIMIT ?1",
        )?;
        let rows = q.query_map(params![n as i64], |r| Ok(Day { day: r.get(0)?, visitors: r.get(1)? }))?;
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_address_counts_once_a_day_and_is_then_forgotten() {
        let store = Store::in_memory().unwrap();
        let visit = |day: &str, ip: &str| store.count_visit_on(day, ip.parse().unwrap()).unwrap();
        for ip in ["203.0.113.1", "203.0.113.1", "::ffff:203.0.113.1", "203.0.113.2", "2001:db8::1", "2001:db8::2"] {
            visit("2026-01-01", ip);
        }
        let day = |day: &str, visitors| Day { day: day.into(), visitors };
        assert_eq!(store.visit_days(5).unwrap(), [day("2026-01-01", 3)]);
        let hashes = || -> Vec<Vec<u8>> {
            let conn = store.conn();
            let mut q = conn.prepare("SELECT visitor FROM visitors_today").unwrap();
            let rows = q.query_map([], |r| r.get(0)).unwrap();
            rows.collect::<Result<_, _>>().unwrap()
        };
        let first = hashes();
        visit("2026-01-02", "203.0.113.1");
        assert_eq!(hashes().len(), 1);
        assert!(!first.contains(&hashes()[0]), "another day, another salt");
        assert_eq!(store.visit_days(5).unwrap(), [day("2026-01-02", 1), day("2026-01-01", 3)]);
        store.close_visit_days().unwrap();
        assert!(hashes().is_empty());
        assert_eq!(store.visit_days(1).unwrap().len(), 1);
    }
}
