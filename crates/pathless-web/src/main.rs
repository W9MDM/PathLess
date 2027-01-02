use std::io::{IsTerminal as _, Read as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _};
use clap::{Parser, Subcommand, ValueEnum};
use pathless_engine::project::DemChoice;
use pathless_engine::DataManager;
use pathless_web::settings::Store;
use pathless_web::{accuracy, admin, ducting, nodes, prefetch, router, towers, AppState};

/// PathLess web server for the 902 to 928 MHz ISM band.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the web server.
    Serve {
        /// Address to listen on. Keep it local and put a proxy or tunnel in front.
        #[arg(long, default_value = "127.0.0.1:8080")]
        listen: SocketAddr,
        /// Folder for the settings database and the terrain cache.
        #[arg(long)]
        data_dir: PathBuf,
        /// Folder with the web interface (app/ui in the source tree).
        #[arg(long)]
        ui_dir: PathBuf,
    },
    /// Read a new admin password from standard input. Works while the server runs.
    SetAdminPassword {
        #[arg(long)]
        data_dir: PathBuf,
    },
    /// Download terrain and land cover for the whole region. Run it again to continue.
    Prefetch {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long, value_enum)]
        resolution: Resolution,
        /// Only print how many tiles are needed and how big they are.
        #[arg(long)]
        dry_run: bool,
    },
    /// Compare predictions with measured links from a saved HopWatch /api/v1/map answer. Prints totals only.
    CheckAccuracy {
        /// The saved answer. Keep it out of the repository: it holds real positions.
        #[arg(long)]
        links: PathBuf,
        /// Folder with a terrain cache; missing tiles are downloaded.
        #[arg(long)]
        data_dir: PathBuf,
        /// West, south, east, north. The default is Northwest Indiana.
        #[arg(long, value_delimiter = ',', allow_negative_numbers = true, default_values_t = [-87.7, 41.0, -86.4, 41.9])]
        area: Vec<f64>,
        #[arg(long, value_enum, default_value = "arcSec1")]
        resolution: Resolution,
        /// Antenna height assumed for every node, m.
        #[arg(long, default_value_t = 5.0)]
        height: f64,
        /// Antenna gain where the hardware is unknown, dBi.
        #[arg(long, default_value_t = 2.0)]
        gain: f64,
        /// Transmit power where the hardware is unknown, dBm.
        #[arg(long, default_value_t = 22.0)]
        power: f64,
        /// Share of situations the prediction should hold for, percent.
        #[arg(long, default_value_t = 90.0)]
        situations: f64,
        /// Only print how much terrain is needed.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Resolution {
    #[value(name = "arcSec1")]
    ArcSec1,
    #[value(name = "arcSecThird")]
    ArcSecThird,
    #[value(name = "arcSecNinth")]
    ArcSecNinth,
    #[value(name = "meter1")]
    Meter1,
}

impl From<Resolution> for DemChoice {
    fn from(r: Resolution) -> Self {
        match r {
            Resolution::ArcSec1 => DemChoice::ArcSec1,
            Resolution::ArcSecThird => DemChoice::ArcSecThird,
            Resolution::ArcSecNinth => DemChoice::ArcSecNinth,
            Resolution::Meter1 => DemChoice::Meter1,
        }
    }
}

fn open_store(data_dir: &Path) -> anyhow::Result<Store> {
    std::fs::create_dir_all(data_dir).with_context(|| format!("Creating {}", data_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Store::open(&data_dir.join("pathless.db"))
}

fn cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("cache")
}

fn set_admin_password(data_dir: &Path) -> anyhow::Result<()> {
    let mut input = String::new();
    std::io::stdin().take(4096).read_to_string(&mut input).context("Reading the password")?;
    let password = input.trim_end_matches(['\r', '\n']);
    open_store(data_dir)?.set_password_hash(&admin::hash_password(password)?)?;
    println!("Admin password set.");
    Ok(())
}

async fn prefetch_region(data_dir: &Path, choice: DemChoice, dry_run: bool) -> anyhow::Result<()> {
    let settings = open_store(data_dir)?.get();
    let dm = DataManager::new(Some(cache_dir(data_dir)))?;
    let plan = prefetch::Plan::new(&dm, &settings, choice)?;
    println!("{}", plan.describe(&settings));
    if dry_run {
        return Ok(());
    }
    prefetch::run(&dm, &settings, plan).await
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
    tracing::info!("stopping");
}

async fn serve(listen: SocketAddr, data_dir: &Path, ui_dir: PathBuf) -> anyhow::Result<()> {
    if !ui_dir.join("index.html").is_file() {
        bail!("No index.html in {}", ui_dir.display());
    }
    let state = AppState::new(open_store(data_dir)?, cache_dir(data_dir), ui_dir)?;
    if state.store.password_hash()?.is_none() {
        tracing::warn!("admin page disabled: no password set (see set-admin-password)");
    }
    tokio::spawn(state.clone().housekeeping());
    tokio::spawn(nodes::poll_forever(state.clone()));
    tokio::spawn(towers::refresh_forever(state.clone()));
    tokio::spawn(ducting::refresh_forever(state.clone()));
    let listener = tokio::net::TcpListener::bind(listen).await.with_context(|| format!("Listening on {listen}"))?;
    tracing::info!("PathLess {} on http://{}", env!("CARGO_PKG_VERSION"), listener.local_addr()?);
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).with_ansi(std::io::stdout().is_terminal()).init();
    match Cli::parse().command {
        Command::SetAdminPassword { data_dir } => set_admin_password(&data_dir),
        Command::Prefetch { data_dir, resolution, dry_run } => {
            tokio::runtime::Runtime::new()?.block_on(prefetch_region(&data_dir, resolution.into(), dry_run))
        }
        Command::CheckAccuracy { links, data_dir, area, resolution, height, gain, power, situations, dry_run } => {
            let options = accuracy::Options {
                area: area.try_into().map_err(|_| anyhow::anyhow!("Area: give west, south, east and north"))?,
                resolution: resolution.into(),
                antenna_height_m: height,
                antenna_gain_dbi: gain,
                tx_power_dbm: power,
                situation_pct: situations,
            };
            let cache = cache_dir(&data_dir);
            tokio::runtime::Runtime::new()?.block_on(accuracy::run(&links, &cache, options, dry_run))
        }
        Command::Serve { listen, data_dir, ui_dir } => {
            // One core stays free so pages load while coverage is computed.
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            rayon::ThreadPoolBuilder::new().num_threads(cores.saturating_sub(1).max(1)).build_global()?;
            let rt = tokio::runtime::Runtime::new()?;
            let result = rt.block_on(serve(listen, &data_dir, ui_dir));
            // Do not wait for a coverage run that nobody can collect any more.
            rt.shutdown_background();
            result
        }
    }
}
