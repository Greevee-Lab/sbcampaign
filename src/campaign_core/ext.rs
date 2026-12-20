// SPDX-License-Identifier: AGPL-3.0-only
//! W824 (K04), W835: campaign side of the extension channel ([`ExtCore`]).
//!
//! Everything here works only under `[campaign] steelbound_rules`; without
//! them (upstream) there are no plans (`bot_plan` answers `None`, the host
//! uses its fallback) and bot results are "not counted".
//!
//! - `bot_plan` (K16, W823): the plan module [`bot_plan::bot_plan_linked`].
//!   **Only the host's Elo** is used (review H1): the host is the identity of
//!   the ticket; every other account of the lobby is an unconfirmed claim of
//!   the host and enters as a placeholder (Elo of the veteran, like account
//!   0). Nothing is looked up for foreign accounts, so the answer can tell
//!   nothing about them (no Elo oracle, no existence check). The plan id on
//!   the wire is the low 64 bits of the random plan uuid ([`wire_plan`]),
//!   the table version a 16-bit tag of the version string. The same lobby
//!   shape and map of the same host ([`request_key`], W837) gets the same plan while it is
//!   open ([`bot_plan::REUSE_SECS`]); at most one open plan per host and turn
//!   (review M2 and follow-up).
//! - `bot_result` (K17): [`bot_result::take`]: looked up by wire id and host,
//!   once per plan, turn/map/sides from the plan, bots = plan VTs, time
//!   window; fallback results never count; refusals with an audit row.
//! - `side_counts` (K14, #209): pilots per side with an accepted game write
//!   (audit rows of the gateways, without the extension channel's own rows,
//!   review N1) in the last 15 minutes, today (UTC) and in the current turn,
//!   counted by the pilot's current faction. Counts only, no names. One
//!   answer for every client for [`SIDE_COUNTS_CACHE_SECS`] (review M1).

use super::{SbCampaignCore, bot_plan, bot_result};
use crate::{
    client::Faction,
    core_api::{
        ResolvedIdentity,
        ext::{
            BotPlan, BotPlanRequest, BotResultOutcome, BotResultReport, ExtCore, ItemRollOutcome, LobbyKeyClaim, LobbyKeyOutcome, PlanAnswer, PlanAsk, PlanSide,
            SideActivity, SideCounts, SideFaction,
        },
        profile::StoreError,
    },
};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Veteran on the bot strength scale (concept §12.1): the host's fallback.
pub const FALLBACK_POWER: u16 = 100;

/// Gen-1 VT of a side for the host's fallback plan: HSD Vitzh (0), PRF
/// Decider (7), RB Colt (27); the same table the Steelbound host uses
/// (`loc_campext.c`, `lce_gen1_vt`).
pub fn gen1_vt(side: SideFaction) -> u16 {
    match side {
        SideFaction::Hsd => 0,
        SideFaction::Prf => 7,
        SideFaction::Rb => 27,
    }
}

fn plan_side(s: SideFaction) -> bot_plan::PlanSide {
    match s {
        SideFaction::Hsd => bot_plan::PlanSide::Hsd,
        SideFaction::Prf => bot_plan::PlanSide::Prf,
        SideFaction::Rb => bot_plan::PlanSide::Rb,
    }
}

/// W852: the faction of a plan side on the wire.
fn side_faction(s: bot_plan::PlanSide) -> SideFaction {
    match s {
        bot_plan::PlanSide::Hsd => SideFaction::Hsd,
        bot_plan::PlanSide::Prf => SideFaction::Prf,
        bot_plan::PlanSide::Rb => SideFaction::Rb,
    }
}

/// Placeholder id of a lobby member who is not the host (review H1): never a
/// real player id (real ones are `(0, xuid)` or random v4 uuids; this one has
/// the high word "SBPH" and version nibble 0), unique per place.
pub fn placeholder_player(side: usize, index: usize) -> Uuid {
    Uuid::from_u64_pair(0x5342_5048_0000_0000 | side as u64, index as u64)
}

/// The host's account: the external id of the ticket's identity.
fn host_account(host: &ResolvedIdentity) -> Option<u32> {
    host.external_id.parse::<u32>().ok().filter(|&a| a != 0)
}

/// The plan module's request: the host (the identity of the ticket, once)
/// with his player id and VT, every other human as a placeholder flying the
/// Gen-1 VT of his side (W835 review: unconfirmed claims of the host, so
/// neither their accounts nor their VTs can steer the plan).
pub fn plan_request(host: &ResolvedIdentity, req: &BotPlanRequest) -> Option<bot_plan::BotPlanRequest> {
    let account = host_account(host)?;
    let mut host_used = false;
    let mut side = |i: usize| bot_plan::PlanSideRequest {
        side: plan_side(req.sides[i].faction),
        bot_slots: req.sides[i].bot_slots,
        humans: req.sides[i]
            .humans
            .iter()
            .enumerate()
            .map(|(j, h)| {
                if i == 0 && !host_used && h.account == account {
                    host_used = true;
                    bot_plan::PlanHuman { player_id: host.player_id, vt_type: h.vt_type }
                } else {
                    bot_plan::PlanHuman { player_id: placeholder_player(i, j), vt_type: gen1_vt(req.sides[i].faction) }
                }
            })
            .collect(),
    };
    let sides = [side(0), side(1)];
    host_used.then_some(bot_plan::BotPlanRequest { turn: req.turn, sides })
}

/// Key of a lobby's shape for the reuse of plans (W835 review): the host,
/// the map, and per side the faction, the number of humans and of bot slots.
/// Nothing a host can change freely without changing the battle (other
/// accounts, VTs) goes in, so the same shape always gets the same open plan
/// (no re-rolling of bot VTs). W977b (user decision): no VT either, not even
/// the host's: a VT change in the lobby or after BEGIN keeps the plan of the
/// lobby (the request still carries the VTs; the plan module may use them
/// until W984 plans without them).
///
/// W837: the map is part of the shape. The result must name the plan's map
/// (`bot_result`, reason `map`), so a plan reused across a map change in the
/// lobby could never be counted. Another map is another battle like another
/// slot count: a new plan that supersedes the open one, and asking for
/// the old map again reopens the old plan. The gateway bounds the map to the
/// maps of the turn (`[public] map_base ..= +2`, W862), plans stay limited per identity (W977b: 1/s, burst 10, start quota) with one open
/// plan per host and turn, and every plan needs the minimum mission time.
pub fn request_key(host: Uuid, map: u8, req: &bot_plan::BotPlanRequest) -> String {
    let mut h = Sha256::new();
    h.update(host.as_bytes());
    h.update([map]);
    for s in &req.sides {
        h.update(s.side.as_str().as_bytes());
        h.update([s.humans.len() as u8, s.bot_slots]);
    }
    h.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// W977b (security review S3): the "no bot plan" journal line at most once a
/// minute (a host may ask once per second).
fn no_plan_log_due() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let last = LAST.load(Ordering::Relaxed);
    now >= last + 60 && LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

/// 16-bit tag of a strength table version for the wire (never 0, which
/// stands for "no table" in the host's fallback).
pub fn wire_table_version(version: &str) -> u16 {
    let d = Sha256::digest(version.as_bytes());
    u16::from_be_bytes([d[0], d[1]]).max(1)
}

/// The plan on the wire. None: the plan id has no wire id (low 64 bits 0).
pub fn wire_plan(p: &bot_plan::BotPlan) -> Option<BotPlan> {
    let plan_id = bot_plan::wire_id_of(p.plan_id);
    (plan_id != 0).then(|| BotPlan {
        plan_id,
        table_version: wire_table_version(&p.table_version),
        sides: [0, 1].map(|i| PlanSide {
            faction: side_faction(p.sides[i].side),
            power: p.sides[i].bot_strength.unwrap_or(FALLBACK_POWER),
            bot_vts: p.sides[i].bot_vts.clone(),
        }),
    })
}

/// One side-counts answer serves every client this long (review M1).
pub const SIDE_COUNTS_CACHE_SECS: u64 = 45;

/// The cache of one core (one per gateway).
/// An async lock: while one request reads the database, the others wait
/// for its answer (single flight, W835 review).
pub type SideCountsCache = std::sync::Arc<tokio::sync::Mutex<Option<(Instant, Option<SideCounts>)>>>;

impl ExtCore for SbCampaignCore {
    async fn bot_plan(&self, host: &ResolvedIdentity, req: &BotPlanRequest, ask: PlanAsk) -> Result<PlanAnswer, StoreError> {
        if !self.checks().rules.enabled {
            return Ok(PlanAnswer::Fallback);
        }
        let Some(plan_req) = plan_request(host, req) else { return Ok(PlanAnswer::Fallback) };
        let link = bot_plan::PlanLink { request_key: request_key(host.player_id, req.map, &plan_req), map: i16::from(req.map) };
        match bot_plan::bot_plan_linked_again(
            self.pool(),
            self.core_pool(),
            super::bot_strength::table(),
            Some(host.player_id),
            &plan_req,
            Some(&link),
            ask,
        )
        .await
        {
            // W977b: the open plan of the same shape again -> Again (no audit row).
            Ok((p, again)) => Ok(wire_plan(&p).map_or(PlanAnswer::Fallback, if again { PlanAnswer::Again } else { PlanAnswer::Plan })),
            Err(bot_plan::BotPlanError::Db(e)) => Err(StoreError::Storage(e)),
            // W923: the campaign does not fill with bots (admin page).
            Err(bot_plan::BotPlanError::BotFillOff) => Ok(PlanAnswer::NoBots),
            // W977b: another computation is running (not logged: at 1 request
            // per second a line per refusal would fill the journal).
            Err(bot_plan::BotPlanError::Busy | bot_plan::BotPlanError::Stale) => Ok(PlanAnswer::Fallback),
            Err(e) => {
                // A lobby the plan module does not plan (size, turn): the host's
                // fallback. W977b (review S3): at most one line a minute.
                if no_plan_log_due() {
                    let _ = systemd_log!(6, "ext: no bot plan: {} (further such lines within a minute are not logged)", e);
                }
                Ok(PlanAnswer::Fallback)
            }
        }
    }

    async fn bot_result(&self, host: &ResolvedIdentity, report: &BotResultReport) -> Result<BotResultOutcome, StoreError> {
        if !self.checks().rules.enabled {
            return Ok(BotResultOutcome::NotCounted);
        }
        let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT now()").fetch_one(self.pool()).await?;
        match bot_result::take(self.pool(), host, report, now, &self.checks().bots).await? {
            Ok(_) => Ok(BotResultOutcome::Recorded),
            Err(reason) => {
                let _ = systemd_log!(5, "ext: bot result of plan {:016x} refused ({})", report.plan_id, reason);
                Ok(BotResultOutcome::NotCounted)
            }
        }
    }

    async fn lobby_key(&self, pilot: &ResolvedIdentity, claim: &LobbyKeyClaim) -> Result<LobbyKeyOutcome, StoreError> {
        Ok(if record_lobby_key(self.pool(), pilot.player_id, claim).await? {
            LobbyKeyOutcome::Recorded
        } else {
            LobbyKeyOutcome::Repeated
        })
    }

    async fn item_roll(&self, pilot: &ResolvedIdentity, claim: &LobbyKeyClaim) -> Result<ItemRollOutcome, StoreError> {
        let c = &self.checks().items;
        if !c.enabled {
            return Ok(ItemRollOutcome::Unavailable);
        }
        // The database clock, like the claim's time (`lobby_key_claim.at`).
        let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT now()").fetch_one(self.pool()).await?;
        Ok(match super::items::roll(self.pool(), c, pilot.player_id, &claim.key, now).await? {
            super::items::RollOutcome::Unavailable => ItemRollOutcome::Unavailable,
            super::items::RollOutcome::Refused(why) => ItemRollOutcome::Refused(why.as_str()),
            super::items::RollOutcome::Rolled { item, tier } => ItemRollOutcome::Rolled { item, tier: tier.clamp(0, 255) as u8 },
        })
    }

    async fn side_counts(&self) -> Result<Option<SideCounts>, StoreError> {
        let mut cache = self.side_counts_cache().lock().await;
        if let Some((at, c)) = *cache
            && at.elapsed() < Duration::from_secs(SIDE_COUNTS_CACHE_SECS)
        {
            return Ok(c);
        }
        let c = self.side_counts_now().await?;
        *cache = Some((Instant::now(), c));
        Ok(c)
    }
}

/// W911: store a pilot's lobby key claim (`sql/fork/base_0100.sql`) and
/// drop his claims that no result can use any more (older than the sortie
/// window, [`super::battle::LOBBY_KEY_WINDOW_MINUTES`]).
///
/// W920 (review SOLL 3): one row per pilot and key. A repeat of the same key
/// (the client retries after a lost answer) only renews its time, so it
/// stays the newest claim.
///
/// W920 addendum 1 (review): only a repeat of the pilot's newest claim is a
/// silent repeat. A switch back to an older key (A, B, then A again) changes
/// which battle his next result joins, so it is a normal claim: its row
/// becomes the newest again and the caller writes an audit row.
///
/// Returns `true` for a claim that changed the newest key (new row or a
/// switch back), `false` for a repeat of the newest key (no audit row).
pub async fn record_lobby_key(pool: &sqlx::PgPool, player: Uuid, claim: &LobbyKeyClaim) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // One claim of a pilot at a time (two connections of one pilot would
    // otherwise both read the same newest claim).
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('lobby_key_claim:' || $1::text, 0))")
        .bind(player)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM lobby_key_claim WHERE player_id = $1 AND at < now() - make_interval(mins => $2)")
        .bind(player)
        .bind(super::battle::LOBBY_KEY_WINDOW_MINUTES)
        .execute(&mut *tx)
        .await?;
    // The same order as `lobby_key_of` (the key his next result would join).
    let newest: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT lobby_key FROM lobby_key_claim WHERE player_id = $1 ORDER BY at DESC, claim_id DESC LIMIT 1",
    )
    .bind(player)
    .fetch_optional(&mut *tx)
    .await?;
    let repeat = newest.as_deref() == Some(&claim.key[..]);
    // A switch back renews the time and takes a fresh id, so the row is the
    // newest claim in both sort keys even within one clock tick.
    sqlx::query(
        "INSERT INTO lobby_key_claim (player_id, lobby_key) VALUES ($1, $2)
         ON CONFLICT (player_id, lobby_key) DO UPDATE SET at = now(),
             claim_id = CASE WHEN $3 THEN lobby_key_claim.claim_id ELSE EXCLUDED.claim_id END",
    )
    .bind(player)
    .bind(&claim.key[..])
    .bind(repeat)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(!repeat)
}

impl SbCampaignCore {
    /// The side counts from the database (no cache).
    pub async fn side_counts_now(&self) -> Result<Option<SideCounts>, StoreError> {
        let mut c = self.pool().acquire().await?;
        Ok(side_counts_on(&mut c).await?)
    }
}

/// The side counts on a connection (no cache).
pub async fn side_counts_on(c: &mut sqlx::PgConnection) -> Result<Option<SideCounts>, sqlx::Error> {
    let turn_minutes = crate::CONFIG.get().and_then(|c| c.turn_minutes);
    let turn_secs = super::turn::turn_length(turn_minutes).as_secs() as f64;
    let Some((round, turn)) = sqlx::query_as::<_, (i16, i16)>(
        "SELECT round, turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1",
    )
    .fetch_optional(&mut *c)
    .await?
    else {
        return Ok(None);
    };
    let rows: Vec<(Faction, i64, i64, i64)> = sqlx::query_as(
        "WITH cur AS (
             SELECT period - make_interval(secs => $1) AS turn_start
             FROM settings ORDER BY round DESC, turn DESC LIMIT 1
         ), bounds AS (
             SELECT turn_start, date_trunc('day', now(), 'UTC') AS day_start FROM cur
         )
         SELECT acc.faction,
                count(DISTINCT l.player_id) FILTER (WHERE l.at > now() - interval '15 minutes'),
                count(DISTINCT l.player_id) FILTER (WHERE l.at >= b.day_start),
                count(DISTINCT l.player_id) FILTER (WHERE l.at >= b.turn_start)
         FROM audit_log l
         JOIN accounts acc ON acc.xuid = l.player_id
         CROSS JOIN bounds b
         WHERE l.action = 'game_write' AND l.outcome = 'ok'
           AND (l.method IS NULL OR l.method NOT LIKE 'Ext%')
           AND l.at >= LEAST(b.day_start, b.turn_start, now() - interval '15 minutes')
         GROUP BY acc.faction",
    )
    .bind(turn_secs)
    .fetch_all(&mut *c)
    .await?;
    let clamp = |v: i64| v.clamp(0, i64::from(u16::MAX)) as u16;
    let mut sides = [SideActivity::default(); 3];
    for (faction, recent, today, turn) in rows {
        let Some(side) = SideFaction::of(faction) else { continue };
        sides[side as usize - 1] = SideActivity { recent: clamp(recent), today: clamp(today), turn: clamp(turn) };
    }
    Ok(Some(SideCounts {
        season: 0,
        round: round.max(0) as u16,
        turn: turn.max(0) as u16,
        sides,
    }))
}
