//! Discord logins that outlive a restart. Only a hash of each cookie value is
//! stored, so the database does not hold anything that could be used to log in.

use std::time::{Duration, Instant};

use rusqlite::{params, OptionalExtension as _};

use crate::nodes::now;
use crate::session::Login;
use crate::settings::Store;

pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS logins (
        token BLOB PRIMARY KEY,
        user_id TEXT NOT NULL,
        until INTEGER NOT NULL,
        idle INTEGER NOT NULL,
        seen INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS logins_by_user ON logins (user_id);";

fn hash(token: &str) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref().to_vec()
}

impl Store {
    pub fn keep_login(&self, token: &str, login: &Login) -> rusqlite::Result<()> {
        let left = login.until.saturating_duration_since(Instant::now()).as_secs() as i64;
        self.conn().execute(
            "INSERT OR REPLACE INTO logins (token, user_id, until, idle, seen) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![hash(token), login.user_id, now() + left, login.idle.as_secs() as i64, now()],
        )?;
        Ok(())
    }

    /// The login of a cookie value, unless it has ended or its user is blocked.
    pub fn kept_login(&self, token: &str) -> rusqlite::Result<Option<Login>> {
        let now = now();
        self.conn()
            .query_row(
                "SELECT user_id, name, until, idle FROM logins JOIN users ON users.id = user_id
                 WHERE token = ?1 AND until > ?2 AND seen + idle > ?2 AND blocked = 0",
                params![hash(token), now],
                |r| {
                    Ok(Login {
                        user_id: r.get(0)?,
                        name: r.get(1)?,
                        until: Instant::now() + Duration::from_secs((r.get::<_, i64>(2)? - now).max(0) as u64),
                        idle: Duration::from_secs(r.get::<_, i64>(3)?.max(0) as u64),
                    })
                },
            )
            .optional()
    }

    pub fn forget_login(&self, token: &str) -> rusqlite::Result<()> {
        self.conn().execute("DELETE FROM logins WHERE token = ?1", params![hash(token)])?;
        Ok(())
    }

    pub fn forget_logins(&self, user: &str) -> rusqlite::Result<()> {
        self.conn().execute("DELETE FROM logins WHERE user_id = ?1", params![user])?;
        Ok(())
    }

    /// Note when each of these cookies was last used, and drop logins that have ended.
    pub fn refresh_logins(&self, used: &[(String, Duration)]) -> rusqlite::Result<()> {
        let now = now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for (token, ago) in used {
            tx.execute(
                "UPDATE logins SET seen = max(seen, ?2) WHERE token = ?1",
                params![hash(token), now - ago.as_secs() as i64],
            )?;
        }
        tx.execute("DELETE FROM logins WHERE until <= ?1 OR seen + idle <= ?1", params![now])?;
        tx.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins_are_kept_until_they_end() {
        let store = Store::in_memory().unwrap();
        store.record_login("1", "Ann").unwrap();
        let hour = Duration::from_secs(3600);
        let login =
            |until, idle| Login { user_id: "1".into(), name: "Ann".into(), until: Instant::now() + until, idle };
        store.keep_login("good", &login(hour, hour)).unwrap();
        store.keep_login("over", &login(Duration::ZERO, hour)).unwrap();
        store.keep_login("idle", &login(hour, Duration::ZERO)).unwrap();
        let kept = |t: &str| store.kept_login(t).unwrap();
        let back = kept("good").unwrap();
        assert_eq!((back.user_id.as_str(), back.name.as_str(), back.idle), ("1", "Ann", hour));
        assert!(back.until > Instant::now() + hour - Duration::from_secs(5));
        assert!(kept("over").is_none() && kept("idle").is_none() && kept("other").is_none());

        // The cookie value itself is not in the database.
        let found: i64 = store
            .conn()
            .query_row("SELECT count(*) FROM logins WHERE instr(token, CAST('good' AS BLOB)) > 0", [], |r| r.get(0))
            .unwrap();
        assert_eq!(found, 0);
        store.refresh_logins(&[("good".into(), Duration::ZERO)]).unwrap();
        let left: i64 = store.conn().query_row("SELECT count(*) FROM logins", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 1);

        store.set_blocked("1", true).unwrap();
        store.set_blocked("1", false).unwrap();
        assert!(kept("good").is_none(), "blocking ends kept logins for good");
    }
}
