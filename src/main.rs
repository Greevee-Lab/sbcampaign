#[cfg(feature = "journal")]
macro_rules! systemd_log {
    ($level:expr, $fmt:expr) => {
        systemd::journal::log($level, file!(), line!(), module_path!(), &format_args!($fmt))
    };
    ($level:expr, $fmt:expr, $($args:tt)*) => {
        systemd::journal::log($level, file!(), line!(), module_path!(), &format_args!($fmt, $($args)*))
    };
}

// Without the journal feature, log to stderr using the "<priority>" prefix
// understood by systemd/syslog style log collectors.
#[cfg(not(feature = "journal"))]
macro_rules! systemd_log {
    ($level:expr, $fmt:expr) => {
        $crate::stderr_log($level, file!(), line!(), module_path!(), &format_args!($fmt))
    };
    ($level:expr, $fmt:expr, $($args:tt)*) => {
        $crate::stderr_log($level, file!(), line!(), module_path!(), &format_args!($fmt, $($args)*))
    };
}

#[cfg(not(feature = "journal"))]
pub fn stderr_log(
    level: usize,
    file: &str,
    line: u32,
    module: &str,
    args: &std::fmt::Arguments<'_>,
) -> std::io::Result<()> {
    use std::io::Write;
    writeln!(std::io::stderr(), "<{level}>{module} ({file}:{line}): {args}")
}

pub mod client;
pub mod command;
pub mod service;

// Fork additions (steelcore): core boundary, its implementation, sign-in tickets.
pub mod admin_http;
pub mod campaign_core;
pub mod core_api;
pub mod gateway_steelbound;
pub mod ticket;

use crate::command::VTID;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::OnceLock,
};
#[cfg(feature = "journal")]
use systemd::daemon::{STATE_READY, STATE_STATUS, STATE_STOPPING, notify};
use tokio::{join, net::TcpListener};
use tokio_util::sync::CancellationToken;
use toml::Table;

#[derive(Debug)]
pub struct CampaignConfig {
    turn_days: u16,
    /// Fork: optional short turn length (campaign_core::turn).
    pub turn_minutes: Option<u32>,
    /// Fork: changing sides at any time (campaign_core::faction_swap).
    pub faction_swap: campaign_core::faction_swap::FactionSwap,
    /// Fork: Steelbound campaign rules (campaign_core::takt, campaign_core::economy).
    pub steelbound_rules: campaign_core::economy::SteelboundRules,

    motd_en: String,
    motd_ja: String,

    round_end_points: u32,

    turn_points: Vec<u32>,
    round_points: Vec<u32>,

    hsd_turn_awards: Vec<VTID>,
    prf_turn_awards: Vec<VTID>,
    rb_turn_awards: Vec<VTID>,
    jar_turn_awards: Vec<VTID>,

    hsd_round_awards: Vec<VTID>,
    prf_round_awards: Vec<VTID>,
    rb_round_awards: Vec<VTID>,
    jar_round_awards: Vec<VTID>,

    shop_drop_count: u32,
}

fn toml_to_vtids(campaign_config: &Table, name: &str) -> Vec<VTID> {
    campaign_config[name]
        .as_array()
        .expect(format!("TOML is missing campaign.{}", name).as_str())
        .iter()
        .map(|v| {
            let id = u16::try_from(
                v.as_integer()
                    .expect(format!("campaign.{} has non-integer value", name).as_str()),
            )
            .expect("campaign.hsd_turn_awards has an invalid VT id");
            assert!(id != 4 && id < 31, "Invalid VT ID {}", id);
            id
        })
        .collect()
}

fn toml_to_points(campaign_config: &Table, name: &str) -> Vec<u32> {
    campaign_config[name]
        .as_array()
        .expect(format!("TOML is missing campaign.{}", name).as_str())
        .iter()
        .map(|v| {
            u32::try_from(
                v.as_integer()
                    .expect(format!("campaign.{} has non-integer value", name).as_str()),
            )
            .expect("campaign.hsd_turn_awards has an invalid VT id")
        })
        .collect()
}

impl CampaignConfig {
    fn new(campaign_config: &Table) -> Self {
        Self {
            turn_days: campaign_config
                .get("turn_days")
                .and_then(|v| v.as_integer())
                .and_then(|v| u16::try_from(v).ok())
                .unwrap_or(7),
            turn_minutes: campaign_core::turn::parse_turn_minutes(campaign_config),
            faction_swap: campaign_core::faction_swap::parse(campaign_config),
            steelbound_rules: campaign_core::economy::parse_rules(campaign_config),

            motd_en: campaign_config
                .get("motd_en")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
            motd_ja: campaign_config
                .get("motd_ja")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),

            round_end_points: campaign_config["round_end_points"]
                .as_integer()
                .and_then(|v| u32::try_from(v).ok())
                .expect("TOML is missing campaign.round_end_points"),

            turn_points: toml_to_points(campaign_config, "turn_points"),
            round_points: toml_to_points(campaign_config, "round_points"),

            hsd_turn_awards: toml_to_vtids(campaign_config, "hsd_turn_awards"),
            prf_turn_awards: toml_to_vtids(campaign_config, "prf_turn_awards"),
            rb_turn_awards: toml_to_vtids(campaign_config, "rb_turn_awards"),
            jar_turn_awards: toml_to_vtids(campaign_config, "jar_turn_awards"),

            hsd_round_awards: toml_to_vtids(campaign_config, "hsd_round_awards"),
            prf_round_awards: toml_to_vtids(campaign_config, "prf_round_awards"),
            rb_round_awards: toml_to_vtids(campaign_config, "rb_round_awards"),
            jar_round_awards: toml_to_vtids(campaign_config, "jar_round_awards"),

            shop_drop_count: campaign_config["shop_drop_count"]
                .as_integer()
                .and_then(|v| u32::try_from(v).ok())
                .expect("TOML is missing campaign.shop_drop_count"),
        }
    }
}

static CONFIG: OnceLock<CampaignConfig> = OnceLock::new();
pub fn get_config() -> &'static CampaignConfig {
    CONFIG.get().unwrap()
}

static PG_POOL: OnceLock<PgPool> = OnceLock::new();
pub fn get_pool() -> &'static PgPool {
    PG_POOL.get().unwrap()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() <= 1 {
        let _ = systemd_log!(1, "usage: {} <config.toml>", args[0]);
        return Ok(());
    }

    let root_config: Table = {
        let _ = systemd_log!(7, "Loading config from: {}", args[1]);
        let config_str = std::fs::read_to_string(&args[1])?;
        config_str.parse()?
    };

    let campaign_config = root_config["campaign"]
        .as_table()
        .expect("TOML is missing campaign section")
        .to_owned();

    CONFIG.set(CampaignConfig::new(&campaign_config)).unwrap();
    // Fork (W820): [server_checks] (pairing, supply point account, JAR war points).
    campaign_core::checks::init(&root_config)?;
    // Fork (W830): hangar places = VT values of [server_checks] vt (game data, not in the repository).
    campaign_core::hangar::init(&root_config)?;
    // Fork (W835): map base of the war step in the turn change ([public] map_base, like the export).
    campaign_core::meta_store::init(&root_config)?;

    let database_config = root_config["database"]
        .as_table()
        .expect("TOML is missing database section");

    PG_POOL
        .set(database_connect(database_config).await?)
        .unwrap();

    // Fork (W919 S2): never on the target of an unfinished campaign reset.
    if let Some(why) = campaign_core::unfinished_reset(&mut *get_pool().acquire().await?).await? {
        let _ = systemd_log!(2, "{}", why);
        return Err(why.into());
    }

    // Fork: bot strength table of the campaign (K18), loaded once; a broken table stops the start.
    let strength = campaign_core::bot_strength::init(&root_config)?;
    let _ = systemd_log!(6, "Bot strength table {}", strength.version);
    #[cfg(feature = "test-hooks")]
    let _ = systemd_log!(4, "TEST BUILD (feature test-hooks): test switches from the environment are read - never for production");

    // Fork: one-shot export of the public campaign data (steelcore-public.service), no listeners.
    if args.get(2).is_some_and(|a| a == "--public-export") {
        return campaign_core::public::run(get_pool(), &root_config).await;
    }
    // Fork: one-shot weekly calibration report of the bot plans (K19, admin only).
    if args.get(2).is_some_and(|a| a == "--calibration-report") {
        return campaign_core::calibration::run(get_pool(), &root_config).await;
    }

    let network_config = root_config["network"]
        .as_table()
        .expect("TOML is missing network section");

    let listener = network_listen(network_config).await?;

    let cancel_token = CancellationToken::new();

    // Launch the service task
    let service_handle = tokio::spawn(service::main(cancel_token.clone()));

    // Fork: the core (players, identities, display names) in its own schema.
    let core_pool = campaign_core::connect_core(get_pool()).await?;

    // Fork (W820, W829): settle the battles of the gateway, then the Elo of the scored ones.
    let battle_handle =
        tokio::spawn(campaign_core::battle::settle_loop(get_pool().clone(), core_pool.clone(), cancel_token.clone()));

    // Launch the listener task to accept new clients
    let client_listener_handle = tokio::spawn(client::listener(listener, cancel_token.clone()));

    // Fork: network Core API (steelcore.v1), only if [core_api] is configured.
    let core_api_handle = core_api::net::server::start(
        &root_config,
        std::sync::Arc::new(campaign_core::SbCampaignCore::new(get_pool().clone(), core_pool.clone())),
        cancel_token.clone(),
    )
    .await?;

    // Fork: Steelbound gateway (TLS + ticket), only if [gateway_steelbound] is configured.
    let gateway_handle = gateway_steelbound::start(
        &root_config,
        std::sync::Arc::new(campaign_core::SbCampaignCore::new(get_pool().clone(), core_pool.clone())),
        cancel_token.clone(),
    )
    .await?;

    // Fork (W923): admin page, only if [admin] is configured (loopback only, token file).
    let admin_handle = admin_http::start(
        &root_config,
        std::sync::Arc::new(campaign_core::SbCampaignCore::new(get_pool().clone(), core_pool)),
        cancel_token.clone(),
    )
    .await?;

    #[cfg(feature = "journal")]
    if !notify([(STATE_READY, "1"), (STATE_STATUS, "Running")].iter())? {
        eprintln!("Failed to contact SystemD service for Ready");
    }

    wait_for_shutdown().await?;

    #[cfg(feature = "journal")]
    if !notify([(STATE_STOPPING, "1"), (STATE_STATUS, "Stopping")].iter())? {
        eprintln!("Failed to contact SystemD service for Stopping");
    }

    cancel_token.cancel();

    let _ = join!(service_handle, client_listener_handle, battle_handle);
    if let Some(handle) = core_api_handle {
        let _ = handle.await;
    }
    if let Some(handle) = gateway_handle {
        let _ = handle.await;
    }
    if let Some(handle) = admin_handle {
        let _ = handle.await;
    }
    return Ok(());
}

#[cfg(unix)]
async fn wait_for_shutdown() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut sigterm = signal(SignalKind::terminate())?;
    sigterm.recv().await;
    Ok(())
}

// Platforms without Unix signals (e.g. local testing on Windows): stop on Ctrl+C
#[cfg(not(unix))]
async fn wait_for_shutdown() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

async fn database_connect(database_config: &Table) -> Result<PgPool, sqlx::Error> {
    let connect = PgConnectOptions::new().username(
        database_config["username"]
            .as_str()
            .expect("TOML is missing database.username"),
    );

    // Optional TCP connection (database.host / database.port / database.password),
    // e.g. for local testing. Without database.host the Unix socket is used as before.
    let connect = match database_config.get("host").and_then(|host| host.as_str()) {
        Some(host) => {
            let port = database_config
                .get("port")
                .and_then(|port| port.as_integer())
                .map(|port| u16::try_from(port).expect("database.port is out of range"))
                .unwrap_or(5432);
            let connect = connect.host(host).port(port);
            match database_config.get("password").and_then(|pw| pw.as_str()) {
                Some(password) => connect.password(password),
                None => connect,
            }
        }
        None => connect.socket(Path::new(
            &database_config
                .get("socket")
                .and_then(|socket| socket.as_str())
                .unwrap_or("/var/run/postgresql"),
        )),
    };

    let connect = connect
        .application_name(
            database_config["app_name"]
                .as_str()
                .expect("TOML is missing database.app_name"),
        )
        .database(
            database_config["database"]
                .as_str()
                .expect("TOML is missing database.database"),
        );

    return PgPoolOptions::new().connect_with(connect).await;
}

async fn network_listen(network_config: &Table) -> Result<TcpListener, Box<dyn std::error::Error>> {
    let bind_ip = {
        let bind_ip_str = network_config
            .get("bind_ip")
            .and_then(|v| v.as_str())
            .unwrap_or("::");
        bind_ip_str.parse::<IpAddr>()?
    };
    let bind_port = {
        let bind_port_int = network_config["bind_port"]
            .as_integer()
            .expect("TOML is missing network.bind_port");
        u16::try_from(bind_port_int)?
    };

    Ok(TcpListener::bind(SocketAddr::new(bind_ip, bind_port)).await?)
}
