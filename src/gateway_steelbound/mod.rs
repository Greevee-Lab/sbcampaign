// SPDX-License-Identifier: AGPL-3.0-only
//! The Steelbound gateway: public TLS access to the campaign for Steelbound
//! players.
//!
//! The upstream listener trusts the XUID the game reports in `0x2020`. That
//! is fine for a trusted network service in front of it, but not for a
//! public port. The Steelbound gateway is a second listener that
//!
//! 1. accepts **TLS** only (the server key is pinned by the client),
//! 2. reads a short [`prelude`] with the sign-in **ticket** the identity
//!    provider (steelnet) issued, and checks it ([`crate::ticket`]),
//! 3. resolves the identity `(steelbound, <account id>)` through the core
//!    boundary and then speaks the **unchanged original protocol**,
//! 4. ignores the `qwUserID` the game reports in `0x2020`: the session
//!    always belongs to the identity from the ticket.
//!
//! Protection ([`limits`]): rate limits per source address and per identity,
//! connection and time limits, rough plausibility bounds for reported
//! results, an audit row per write command and a ledger of reported results
//! so they can be annulled per identity (`deploy/server/annul.sh`).
//!
//! W824: a prelude with flag bit 0 opens the [`ext`]ension channel instead
//! of the original protocol (bot plan, bot result, side counts for the
//! Steelbound host), on its own connection.
//!
//! Like every gateway it reaches the campaign only through the core boundary
//! ([`CampaignCore`], [`GatewayCore`], [`ExtCore`]); it contains no database code.

pub mod ext;
mod ext_session;
pub mod limits;
pub mod prelude;
mod session;
pub mod tls;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

use crate::{
    core_api::{CampaignCore, ext::ExtCore, gateway::GatewayCore, transport::BoxedTransport},
    ticket::{self, Ticket, TicketConfig},
};
use limits::{KeyedLimiter, Limits, SourceKey, SourceSlot, SourceSlots};
use prelude::Status;
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};
use tokio::{
    io::AsyncWriteExt,
    net::TcpListener,
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use toml::Table;

/// Name of this gateway in audit rows and logs.
pub const SOURCE: &str = "gateway-steelbound";

/// Section `[gateway_steelbound]` of the server configuration.
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub bind: SocketAddr,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub tls13_only: bool,
    pub limits: Limits,
}

impl GatewayConfig {
    /// `Ok(None)` if the section is missing or `enabled = false`.
    ///
    /// Refuses to start the gateway while the upstream listener
    /// (`[network] bind_ip`) is not bound to a loopback address: the upstream
    /// listener believes any reported XUID, so on an instance with public
    /// Steelbound access it must never be reachable from outside.
    pub fn from_root(root: &Table) -> Result<Option<Self>, String> {
        let Some(section) = root.get("gateway_steelbound") else {
            return Ok(None);
        };
        let t = section.as_table().ok_or("gateway_steelbound: not a table")?;
        if t.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
            return Ok(None);
        }
        let text = |name: &str| {
            t.get(name)
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("gateway_steelbound.{name} missing"))
        };
        let bind: SocketAddr = text("bind")?
            .parse()
            .map_err(|e| format!("gateway_steelbound.bind: {e}"))?;
        let tls13_only = match t.get("tls_min").and_then(|v| v.as_str()).unwrap_or("1.2") {
            "1.2" => false,
            "1.3" => true,
            other => return Err(format!("gateway_steelbound.tls_min: {other:?} (use \"1.2\" or \"1.3\")")),
        };
        let mut limits = Limits::from_toml(t.get("limits").and_then(|v| v.as_table()))
            .map_err(|e| format!("gateway_steelbound.{e}"))?;
        // W820 K03: JAR war points, see [server_checks].
        limits.plausibility.jar_mission_points =
            crate::campaign_core::checks::ServerChecks::from_toml(root)?.accept_jar_war_points();
        // W862: the maps of a turn follow [public] map_base (the same value the
        // war tide, the war step and the export use). The former
        // `limits.max_map` is accepted only when it names the same last map.
        let map_base = crate::campaign_core::public::parse_map_base(root)?;
        limits.plausibility.map_base = map_base as u8;
        if let Some(v) = t.get("limits").and_then(|l| l.get("max_map")) {
            let last = i64::from(map_base) + i64::from(limits::MAPS_PER_TURN) - 1;
            if v.as_integer() != Some(last) {
                return Err(format!(
                    "gateway_steelbound.limits.max_map: the maps of a turn are {map_base}..={last} ([public] map_base = {map_base}); remove the key"
                ));
            }
        }

        let upstream_ip = root
            .get("network")
            .and_then(|n| n.get("bind_ip"))
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<IpAddr>().ok());
        if !upstream_ip.is_some_and(|ip| ip.is_loopback()) {
            return Err("gateway_steelbound: network.bind_ip must be a loopback address (127.0.0.1 or ::1) \
                        while the Steelbound gateway is enabled; the upstream listener trusts reported XUIDs"
                .into());
        }
        Ok(Some(GatewayConfig { bind, cert: text("cert")?.into(), key: text("key")?.into(), tls13_only, limits }))
    }
}

/// Unix time in seconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    })
}

/// W977b: journal lines about refused extension frames per identity: one
/// per minute, burst 3.
pub const EXT_REFUSAL_LOG_RATE: f64 = 1.0 / 60.0;
pub const EXT_REFUSAL_LOG_BURST: f64 = 3.0;

/// Shared state of one gateway listener.
pub struct Gateway<C> {
    pub(crate) core: Arc<C>,
    pub(crate) tickets: TicketConfig,
    pub(crate) limits: Limits,
    pub(crate) clock: Clock,
    source_connects: KeyedLimiter<SourceKey>,
    source_failures: KeyedLimiter<SourceKey>,
    identity_connects: KeyedLimiter<u32>,
    pub(crate) identity_commands: KeyedLimiter<u32>,
    pub(crate) identity_results: KeyedLimiter<u32>,
    pub(crate) identity_ext: KeyedLimiter<u32>,
    /// W835 (review M2): bot plan requests per identity.
    pub(crate) identity_plan: KeyedLimiter<u32>,
    /// W920 (review SOLL 3): lobby key frames per identity.
    pub(crate) identity_key: KeyedLimiter<u32>,
    /// W977b: start quota of plan requests with the start flag.
    pub(crate) identity_plan_start: KeyedLimiter<u32>,
    /// W977b: new plans (computations) per identity.
    pub(crate) identity_new_plan: KeyedLimiter<u32>,
    /// W977b: journal lines of refused extension frames per identity (at 1
    /// plan request per second a flood must not fill the journal; the
    /// refusals in between are counted, not logged).
    pub(crate) ext_refusal_log: KeyedLimiter<u32>,
    source_slots: Arc<SourceSlots>,
    connections: Arc<Semaphore>,
    session_ids: AtomicU32,
}

/// A connection that passed the checks before TLS. Frees its slots on drop.
pub struct Admission {
    _permit: OwnedSemaphorePermit,
    _slot: SourceSlot,
    source: SourceKey,
}

impl<C> Gateway<C> {
    pub fn new(core: Arc<C>, tickets: TicketConfig, limits: Limits, clock: Clock) -> Self {
        let l = &limits;
        Gateway {
            source_connects: KeyedLimiter::new(l.source_connect_rate, l.source_connect_burst),
            source_failures: KeyedLimiter::new(l.source_failure_rate, l.source_failure_burst),
            identity_connects: KeyedLimiter::new(l.identity_connect_rate, l.identity_connect_burst),
            identity_commands: KeyedLimiter::new(l.identity_command_rate, l.identity_command_burst),
            identity_results: KeyedLimiter::new(l.identity_result_rate, l.identity_result_burst),
            identity_ext: KeyedLimiter::new(l.identity_ext_rate, l.identity_ext_burst),
            identity_plan: KeyedLimiter::new(l.identity_plan_rate, l.identity_plan_burst),
            identity_plan_start: KeyedLimiter::new(l.identity_plan_start_rate, l.identity_plan_start_burst),
            identity_new_plan: KeyedLimiter::new(l.identity_new_plan_rate, l.identity_new_plan_burst),
            ext_refusal_log: KeyedLimiter::new(EXT_REFUSAL_LOG_RATE, EXT_REFUSAL_LOG_BURST),
            identity_key: KeyedLimiter::new(l.identity_key_rate, l.identity_key_burst),
            source_slots: Arc::new(SourceSlots::default()),
            connections: Arc::new(Semaphore::new(l.max_connections)),
            session_ids: AtomicU32::new(0),
            core,
            tickets,
            limits,
            clock,
        }
    }

    /// Checks before TLS (cheap, nothing sent): total connections, refused
    /// tickets of the source, open connections and new connections per
    /// source. None = drop the connection.
    pub fn admit(&self, peer: IpAddr) -> Option<Admission> {
        let source = SourceKey::of(peer);
        let permit = self.connections.clone().try_acquire_owned().ok()?;
        if !self.source_failures.has_tokens(&source) {
            return None;
        }
        let slot = self.source_slots.try_take(source, self.limits.max_connections_per_source)?;
        if !self.source_connects.allow(&source) {
            return None;
        }
        Some(Admission { _permit: permit, _slot: slot, source })
    }

    /// Check a ticket. Every failure is the same [`Status::Refused`] to the
    /// client; the reason only goes to the log.
    pub fn check_ticket(&self, bytes: &[u8]) -> Result<Ticket, ticket::TicketError> {
        ticket::verify_at(bytes, &self.tickets, (self.clock)())
    }

    fn refused(&self, source: SourceKey, session_id: u32, reason: &str) {
        let _ = self.source_failures.allow(&source);
        let _ = systemd_log!(5, "gateway {:08x}: ticket refused ({})", session_id, reason);
    }
}

impl<C: CampaignCore + GatewayCore + ExtCore> Gateway<C> {
    /// Serve one connection after TLS: prelude, ticket, limits, then the
    /// original protocol (or, W824, the extension channel) for the ticket's
    /// identity.
    pub async fn serve(&self, mut stream: BoxedTransport, admission: Admission) {
        let session_id = self.session_ids.fetch_add(1, Ordering::Relaxed);
        let source = admission.source;
        let (ticket, ext) = match tokio::time::timeout(self.limits.prelude_timeout, prelude::read(&mut stream)).await {
            Err(_) | Ok(Err(prelude::PreludeError::Io)) => return,
            Ok(Err(prelude::PreludeError::Unsupported)) => {
                self.finish(&mut stream, Status::Unsupported).await;
                return;
            }
            Ok(Err(prelude::PreludeError::NoTicket)) => {
                self.refused(source, session_id, "no_ticket");
                self.finish(&mut stream, Status::Refused).await;
                return;
            }
            Ok(Ok(p)) => match self.check_ticket(&p.ticket) {
                Ok(t) => (t, p.is_ext()),
                Err(e) => {
                    self.refused(source, session_id, e.code());
                    self.finish(&mut stream, Status::Refused).await;
                    return;
                }
            },
        };
        if !self.identity_connects.allow(&ticket.account) {
            let _ = systemd_log!(5, "gateway {:08x} account {}: busy (identity connection rate)", session_id, ticket.account);
            self.finish(&mut stream, Status::Busy).await;
            return;
        }
        if stream.write_all(&prelude::reply(Status::Ok)).await.is_err() {
            return;
        }
        let lifetime = self.limits.connection_lifetime;
        let served = if ext {
            tokio::time::timeout(lifetime, ext_session::run(self, stream, session_id, &ticket)).await
        } else {
            tokio::time::timeout(lifetime, session::run(self, stream, session_id, &ticket)).await
        };
        if served.is_err() {
            let _ = systemd_log!(6, "gateway {:08x} account {}: connection lifetime exceeded", session_id, ticket.account);
        }
        drop(admission);
    }

    async fn finish(&self, stream: &mut BoxedTransport, status: Status) {
        let _ = stream.write_all(&prelude::reply(status)).await;
        let _ = stream.shutdown().await;
    }
}

/// Accept TLS connections until `cancel` fires.
pub async fn serve<C: CampaignCore + GatewayCore + ExtCore>(
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    gateway: Arc<Gateway<C>>,
    cancel: CancellationToken,
) {
    let acceptor = TlsAcceptor::from(tls);
    let tracker = TaskTracker::new();
    loop {
        let (tcp, peer) = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            r = listener.accept() => match r {
                Ok(c) => c,
                Err(e) => {
                    let _ = systemd_log!(4, "gateway: accept failed: {}", e);
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let Some(admission) = gateway.admit(peer.ip()) else {
            drop(tcp);
            continue;
        };
        let _ = tcp.set_nodelay(true);
        let (acceptor, gateway, cancel) = (acceptor.clone(), gateway.clone(), cancel.clone());
        tracker.spawn(async move {
            let handshake = gateway.limits.tls_handshake_timeout;
            let Ok(Ok(tls)) = tokio::time::timeout(handshake, acceptor.accept(tcp)).await else {
                return;
            };
            tokio::select! {
                _ = gateway.serve(Box::new(tls), admission) => {}
                _ = cancel.cancelled() => {}
            }
        });
    }
    tracker.close();
    tracker.wait().await;
    let _ = systemd_log!(7, "gateway: stopped");
}

/// Start the gateway if `[gateway_steelbound]` is configured. Called from `main`.
pub async fn start<C: CampaignCore + GatewayCore + ExtCore>(
    root: &Table,
    core: Arc<C>,
    cancel: CancellationToken,
) -> Result<Option<JoinHandle<()>>, Box<dyn std::error::Error>> {
    let Some(cfg) = GatewayConfig::from_root(root)? else {
        return Ok(None);
    };
    let tickets = TicketConfig::from_toml(root)?
        .ok_or("gateway_steelbound: the [ticket] section is missing")?;
    if tickets.key_ids().is_empty() {
        return Err("gateway_steelbound: [ticket] public_keys is empty".into());
    }
    let read = |p: &std::path::Path| std::fs::read(p).map_err(|e| format!("gateway_steelbound: {}: {e}", p.display()));
    let (tls, pin) = tls::server_config(&read(&cfg.cert)?, &read(&cfg.key)?, cfg.tls13_only)?;
    let listener = TcpListener::bind(cfg.bind).await?;
    let _ = systemd_log!(
        6,
        "gateway: Steelbound gateway on {} (TLS {}, campaign {}, issuer {}, key(s) {}, SPKI pin {})",
        cfg.bind,
        if cfg.tls13_only { "1.3" } else { "1.2+" },
        tickets.campaign,
        tickets.issuer,
        tickets.key_ids().join(","),
        pin
    );
    let gateway = Arc::new(Gateway::new(core, tickets, cfg.limits, system_clock()));
    Ok(Some(tokio::spawn(serve(listener, tls, gateway, cancel))))
}
