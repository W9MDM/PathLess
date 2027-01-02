//! PathLess as a multi-user web service for the 902 to 928 MHz ISM band.

pub mod accuracy;
pub mod admin;
pub mod discord;
pub mod ducting;
mod grib;
pub mod jobs;
pub mod logins;
pub mod nodes;
mod plan;
pub mod prefetch;
mod refraction;
pub mod reports;
pub mod routes;
pub mod saved;
mod secrets;
pub mod session;
pub mod settings;
pub mod state;
pub mod towers;
pub mod validate;
pub mod visits;

pub use routes::router;
pub use state::AppState;

/// 256 random bits as hex, for cookies, job ids and CSRF tokens.
pub(crate) fn random_token() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("the operating system random source is available");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A panic while a lock is held must not take the whole service down with it.
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
