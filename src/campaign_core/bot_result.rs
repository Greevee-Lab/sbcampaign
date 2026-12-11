// SPDX-License-Identifier: AGPL-3.0-only
//! K17 (W835): results of the bots of a campaign battle (Steelbound campaign
//! concept §2 "Bots zählen wie echte Spieler", §12; UMSETZUNG K17).
//!
//! The host sends `bot_result` over the extension channel (K04/K32) at the
//! end of a battle that had a bot plan (K16). Two stages:
//!
//! 1. **Taking the report** ([`take`], gateway time). The plan is looked up by
//!    its wire id **and** the host's player (the identity of the ticket); a
//!    fallback result (no plan, plan id 0) is never taken. Every plan takes
//!    one result (UNIQUE). Round, turn, map and sides come from the stored
//!    plan: the report must name the same turn, map and sides, and the bots
//!    of each side must be exactly the VTs of the plan. The report must come
//!    within [`RESULT_WINDOW_SECS`] of the plan. Refusals answer "not
//!    counted" and write an audit row (`bot_result_refused`). Taken results
//!    wait as `pending`.
//! 2. **Settlement** (`battle.rs`, when the battle of the host's own report
//!    is settled, W820 pairing). A pending result belongs to the battle that
//!    has the host's report in the same round and turn, within the battle
//!    window ([`match_window`]). Cross-check with the humans' reports
//!    ([`settle_decision`]): the host's own result agrees with the bots'
//!    winner, every human fought for one of the two plan sides, no side has
//!    more reporting humans than the plan; and when every human of the plan
//!    reported, the kills of both sides together are at most their losses
//!    (every kill is a loss of someone; losses without a killer exist). Then:
//!    - the humans' reports alone decide a scored battle: the bots' winner
//!      must agree (otherwise rejected);
//!    - only one side reported (typically one human with bots against bots):
//!      every plan side without a human report but with bots becomes a party
//!      of the pairing with the bots' result, one report per side (the host
//!      cannot outvote humans with his bots);
//!    - an annulled battle stays annulled.
//!
//!    A counted result: the battle is scored with the bots (so it counts
//!    for the meta map, awards and Elo like any scored battle); each bot gets
//!    war points as if a pilot had reported ([`bot_war_points`]), with the
//!    farm brake of the host's battle number (the same factor for both
//!    sides, concept §2 "immer symmetrisch"); the bots' VTs are the enemy VTs
//!    of the pay check (K02); the Elo update gets the bots of each side with
//!    the strength of the plan as fixed anchors (§12.1). A rejected result
//!    writes an audit row and the battle is settled as without it.
//!
//! **Assumptions (to confirm):**
//! - The time end (end code 6) is a draw (`winner = 0`, W824 K32): both
//!   sides score 0.5 in the Elo, no side wins the battle, bots get the war
//!   points of a losing pilot.
//! - War points of a bot: the mean of what the agreeing human pilots of the
//!   same outcome in this battle reported (AddMissionPoint); a winning bot
//!   without a human winner's report gets `[server_checks]
//!   bot_win_war_points` (default 60: live data 26.11.2026, every won match
//!   brought its side 60), a losing bot without a loser's report 0.
//! - Bases captured by bots are stored, but do not count yet (the host sends
//!   0, the game has no source yet, W824).
//!
//! Only under `[campaign] steelbound_rules`; without them the extension core
//! answers "not counted" and stores nothing (upstream has no bots).

use super::{
    battle::{Decision, Outcome, Report, WAR_SIDES, decide},
    bot_plan,
    public::MATCH_WINDOW_SECS,
};
use crate::core_api::{
    ResolvedIdentity,
    ext::{BotResultReport, SideFaction, Winner},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// A result is taken at most this long after its plan (longest LoC battle 60
/// minutes, plus lobby and margin).
pub const RESULT_WINDOW_SECS: i64 = 3 * 3600;
/// Plans without a result are deleted after this many days (review M2; the
/// weekly calibration report reads the last 7 days).
pub const PLAN_KEEP_DAYS: i64 = 35;
/// War points of a winning bot when no human winner of the battle reported
/// any (live data 26.11.2026: every won match brought its side 60).
pub const DEFAULT_BOT_WIN_WAR_POINTS: i64 = 60;

/// Reason code of a refused or rejected result (audit detail, `note`).
pub type Reason = &'static str;

/// The faction text of a side.
pub fn side_text(s: SideFaction) -> &'static str {
    match s {
        SideFaction::Hsd => "hsd",
        SideFaction::Prf => "prf",
        SideFaction::Rb => "rb",
    }
}

fn war_side(s: &str) -> Option<&'static str> {
    WAR_SIDES.iter().copied().find(|x| *x == s)
}

/// Winner code of the report: 0 draw, 1 side 0, 2 side 1.
pub fn winner_code(w: Winner) -> i16 {
    match w {
        Winner::Draw => 0,
        Winner::Side0 => 1,
        Winner::Side1 => 2,
    }
}

// ---- Stage 1: taking the report ---------------------------------------------

/// What K17 needs of a stored plan.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanFacts {
    pub plan_id: Uuid,
    pub host: Uuid,
    pub created_at: DateTime<Utc>,
    pub round: i16,
    pub turn: u16,
    pub map: i16,
    pub sides: [&'static str; 2],
    pub humans: [usize; 2],
    pub bot_vts: [Vec<u16>; 2],
    pub strength: [Option<u16>; 2],
}

/// Read the facts from the stored input and plan JSON.
pub fn plan_facts(
    plan_id: Uuid,
    host: Uuid,
    created_at: DateTime<Utc>,
    round: i16,
    map: Option<i16>,
    input: &Value,
    plan: &Value,
) -> Option<PlanFacts> {
    let input = bot_plan::input_from_json(input)?;
    let side = |i: usize| -> Option<(&'static str, usize, Vec<u16>, Option<u16>)> {
        let s = &input.request.sides[i];
        let p = plan.get("sides")?.get(i)?;
        let vts = p
            .get("bot_vts")?
            .as_array()?
            .iter()
            .map(|v| v.as_u64().and_then(|x| u16::try_from(x).ok()))
            .collect::<Option<Vec<u16>>>()?;
        let strength = p.get("bot_strength").and_then(|v| v.as_u64()).and_then(|x| u16::try_from(x).ok());
        Some((war_side(s.side.as_str())?, s.humans.len(), vts, strength))
    };
    let (a, b) = (side(0)?, side(1)?);
    Some(PlanFacts {
        plan_id,
        host,
        created_at,
        round,
        turn: input.request.turn,
        map: map.unwrap_or(0),
        sides: [a.0, b.0],
        humans: [a.1, b.1],
        bot_vts: [a.2, b.2],
        strength: [a.3, b.3],
    })
}

/// Check a report against its plan (pure).
pub fn check_report(plan: &PlanFacts, report: &BotResultReport, now: DateTime<Utc>) -> Result<(), Reason> {
    if report.fallback || report.plan_id == 0 {
        return Err("fallback");
    }
    if now < plan.created_at || now - plan.created_at > Duration::seconds(RESULT_WINDOW_SECS) {
        return Err("expired");
    }
    if report.turn != plan.turn {
        return Err("turn");
    }
    if i16::from(report.map) != plan.map {
        return Err("map");
    }
    if [side_text(report.factions[0]), side_text(report.factions[1])] != plan.sides {
        return Err("sides");
    }
    for (i, want) in plan.bot_vts.iter().enumerate() {
        let mut got: Vec<u16> = report.bots.iter().filter(|b| usize::from(b.side) == i).map(|b| b.vt_type).collect();
        let mut want = want.clone();
        got.sort_unstable();
        want.sort_unstable();
        if got != want {
            return Err("vts_not_plan");
        }
    }
    if report.bots.iter().any(|b| b.side > 1) {
        return Err("bot_side");
    }
    Ok(())
}

async fn audit(c: &mut PgConnection, action: &str, identity: Option<Uuid>, player: Option<Uuid>, detail: String) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO audit_log (source, action, identity_id, player_id, detail) VALUES ('bot-result', $1, $2, $3, $4)")
        .bind(action)
        .bind(identity)
        .bind(player)
        .bind(detail)
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// The plan of the host with this wire id (never another host's plan).
pub async fn load_plan(c: &mut PgConnection, wire_id: u64, host: Uuid) -> Result<Option<PlanFacts>, sqlx::Error> {
    let row: Option<(Uuid, DateTime<Utc>, i16, Option<i16>, String, String)> = sqlx::query_as(
        "SELECT plan_id, created_at, round, \"map\", input::text, plan::text FROM battle_plan
         WHERE wire_id = $1 AND host_player_id = $2",
    )
    .bind(wire_id as i64)
    .bind(host)
    .fetch_optional(&mut *c)
    .await?;
    Ok(row.and_then(|(plan_id, created_at, round, map, input, plan)| {
        let input: Value = serde_json::from_str(&input).ok()?;
        let plan: Value = serde_json::from_str(&plan).ok()?;
        plan_facts(plan_id, host, created_at, round, map, &input, &plan)
    }))
}

/// Stage 1: take a report of `host` at `now`. `Ok(Ok(result_id))`: stored as
/// pending; `Ok(Err(reason))`: refused (audit row written).
pub async fn take(pool: &PgPool, host: &ResolvedIdentity, report: &BotResultReport, now: DateTime<Utc>) -> Result<Result<i64, Reason>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let out = take_on(&mut tx, host, report, now).await?;
    tx.commit().await?;
    Ok(out)
}

/// [`take`] on a connection (inside the caller's transaction).
pub async fn take_on(c: &mut PgConnection, host: &ResolvedIdentity, report: &BotResultReport, now: DateTime<Utc>) -> Result<Result<i64, Reason>, sqlx::Error> {
    let out = take_in(c, host, report, now).await?;
    if let Err(reason) = out {
        audit(c, "bot_result_refused", Some(host.identity_id), Some(host.player_id), format!("plan {:016x} {reason}", report.plan_id)).await?;
    }
    Ok(out)
}

async fn take_in(c: &mut PgConnection, host: &ResolvedIdentity, report: &BotResultReport, now: DateTime<Utc>) -> Result<Result<i64, Reason>, sqlx::Error> {
    if report.fallback || report.plan_id == 0 {
        return Ok(Err("fallback"));
    }
    let Some(plan) = load_plan(c, report.plan_id, host.player_id).await? else { return Ok(Err("unknown_plan")) };
    if let Err(r) = check_report(&plan, report, now) {
        return Ok(Err(r));
    }
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO bot_result (plan_id, host_player_id, identity_id, received_at, round, turn, \"map\", side0, side1,
                                 humans0, humans1, strength0, strength1, winner)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8::faction, $9::faction, $10, $11, $12, $13, $14)
         ON CONFLICT (plan_id) DO NOTHING RETURNING result_id",
    )
    .bind(plan.plan_id)
    .bind(host.player_id)
    .bind(host.identity_id)
    .bind(now)
    .bind(plan.round)
    .bind(plan.turn as i16)
    .bind(plan.map)
    .bind(plan.sides[0])
    .bind(plan.sides[1])
    .bind(plan.humans[0] as i16)
    .bind(plan.humans[1] as i16)
    .bind(plan.strength[0].map(|x| x as i16))
    .bind(plan.strength[1].map(|x| x as i16))
    .bind(winner_code(report.winner))
    .fetch_optional(&mut *c)
    .await?;
    let Some(id) = id else { return Ok(Err("duplicate")) };
    for (i, b) in report.bots.iter().enumerate() {
        sqlx::query(
            "INSERT INTO bot_result_bot (result_id, idx, side, vt_type, kills, losses, bases) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(i as i16)
        .bind(i16::from(b.side))
        .bind(b.vt_type as i16)
        .bind(b.kills as i16)
        .bind(b.losses as i16)
        .bind(i16::from(b.bases))
        .execute(&mut *c)
        .await?;
    }
    Ok(Ok(id))
}

// ---- Stage 2: settlement ------------------------------------------------------

/// One bot of a pending result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRow {
    pub idx: i16,
    /// 0 or 1 (plan side).
    pub side: usize,
    pub vt_type: i16,
    pub kills: i64,
    pub losses: i64,
}

/// A pending result as the settlement sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingBots {
    pub result_id: i64,
    pub plan_id: Uuid,
    pub host: Uuid,
    /// 0 draw, 1 side 0, 2 side 1.
    pub winner: i16,
    pub sides: [&'static str; 2],
    pub humans: [usize; 2],
    pub bots: Vec<BotRow>,
}

impl PendingBots {
    /// Winning faction (None = draw).
    pub fn winner_side(&self) -> Option<&'static str> {
        match self.winner {
            1 => Some(self.sides[0]),
            2 => Some(self.sides[1]),
            _ => None,
        }
    }
    fn bots_of(&self, side: usize) -> usize {
        self.bots.iter().filter(|b| b.side == side).count()
    }
}

/// A human report of the battle for the cross-check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanFacts {
    pub player_id: Uuid,
    /// `Some(true)` win, `Some(false)` loss, `None` without the ten stats.
    pub won: Option<bool>,
    /// Kills (stat 3) and losses (stat 5) of the report.
    pub kills: i64,
    pub losses: i64,
}

/// Kills and losses of a report's ten stats.
pub fn kills_losses(points: &[i64]) -> (i64, i64) {
    (points.get(2).copied().unwrap_or(0).max(0), points.get(4).copied().unwrap_or(0).max(0))
}

/// Time window of a battle that opened at `opened_at` in which the host's
/// result may have arrived (before or after his own report).
pub fn match_window(opened_at: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let w = Duration::seconds(MATCH_WINDOW_SECS);
    (opened_at - w, opened_at + w + Duration::seconds(super::battle::SETTLE_GRACE_SECS))
}

/// The settled decision with the bots: the decision and, per extra report
/// appended after the humans' reports, the plan side it stands for.
#[derive(Debug, Clone, PartialEq)]
pub struct BotDecision {
    pub decision: Decision,
    /// Plan sides (0/1) whose bots were added as a party.
    pub bot_parties: Vec<usize>,
}

/// Stage 2 (pure): decide the battle with a pending bot result. `reports`
/// and `humans` are the humans' user reports of the battle in the same order.
/// Err: why the bot result is rejected (the battle is then decided as
/// without it).
pub fn settle_decision(bots: &PendingBots, reports: &[Report], humans: &[HumanFacts]) -> Result<BotDecision, Reason> {
    let d0 = decide(reports);
    let Some(h) = humans.iter().position(|x| x.player_id == bots.host) else { return Err("no_host_report") };
    let Some(host_won) = humans[h].won else { return Err("host_no_result") };
    if host_won != (bots.winner == 1) {
        return Err("host_disagrees");
    }
    let mut per_side = [0usize; 2];
    for s in d0.sides.iter().flatten() {
        match bots.sides.iter().position(|x| x == s) {
            Some(i) => per_side[i] += 1,
            None => return Err("side_not_in_plan"),
        }
    }
    if per_side[0] > bots.humans[0] || per_side[1] > bots.humans[1] {
        return Err("more_humans_than_plan");
    }
    let unknown_side = d0.sides.iter().any(Option::is_none);
    if !unknown_side && per_side == bots.humans {
        let kills: i64 = humans.iter().map(|x| x.kills).sum::<i64>() + bots.bots.iter().map(|b| b.kills).sum::<i64>();
        let losses: i64 = humans.iter().map(|x| x.losses).sum::<i64>() + bots.bots.iter().map(|b| b.losses).sum::<i64>();
        if kills > losses {
            return Err("kills_exceed_losses");
        }
    }
    let agrees = |d: &Decision| d.outcome == Outcome::Scored && d.winner == bots.winner_side() && d.draw == (bots.winner == 0);
    match d0.outcome {
        Outcome::Annulled => Err("annulled"),
        Outcome::Scored if agrees(&d0) => Ok(BotDecision { decision: d0, bot_parties: Vec::new() }),
        Outcome::Scored => Err("disagrees"),
        Outcome::Unpaired => {
            let parties: Vec<usize> = (0..2).filter(|&i| per_side[i] == 0 && bots.bots_of(i) > 0).collect();
            if parties.is_empty() {
                return Err("unpaired");
            }
            let mut all = reports.to_vec();
            for &i in &parties {
                all.push(Report { faction: bots.sides[i].to_owned(), won: Some(bots.winner_side() == Some(bots.sides[i])), declared_side: None });
            }
            let d = decide(&all);
            if agrees(&d) { Ok(BotDecision { decision: d, bot_parties: parties }) } else { Err("disagrees") }
        }
    }
}

/// War points of each bot before the farm brake (pure). `missions`: the
/// humans' war point reports of the battle as (reporter's result, the report
/// agrees with the decision, points). A bot gets the mean of the agreeing
/// reports of its outcome (win / not win); without one a winner gets
/// `win_default`, a loser 0.
pub fn bot_war_points(bots: &PendingBots, missions: &[(Option<bool>, bool, i64)], win_default: i64) -> Vec<i64> {
    let mean = |won: bool| {
        let v: Vec<i64> = missions.iter().filter(|m| m.1 && m.0 == Some(won)).map(|m| m.2.max(0)).collect();
        (!v.is_empty()).then(|| v.iter().sum::<i64>() / v.len() as i64)
    };
    let (win, loss) = (mean(true).unwrap_or(win_default), mean(false).unwrap_or(0));
    bots.bots.iter().map(|b| if bots.winner_side() == Some(bots.sides[b.side]) { win } else { loss }).collect()
}

/// The pending result of a host of this battle (locked), if any.
pub async fn pending_for(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
    map: i16,
    opened_at: DateTime<Utc>,
    hosts: &[Uuid],
) -> Result<Option<PendingBots>, sqlx::Error> {
    let (from, to) = match_window(opened_at);
    let row: Option<(i64, Uuid, Uuid, i16, String, String, i16, i16)> = sqlx::query_as(
        "SELECT result_id, plan_id, host_player_id, winner, side0::text, side1::text, humans0, humans1 FROM bot_result
         WHERE status = 'pending' AND host_player_id = ANY($1) AND round = $2 AND turn = $3
           AND (\"map\" IS NULL OR \"map\" = 0 OR \"map\" = $4) AND received_at BETWEEN $5 AND $6
         ORDER BY received_at, result_id LIMIT 1 FOR UPDATE",
    )
    .bind(hosts)
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(from)
    .bind(to)
    .fetch_optional(&mut *c)
    .await?;
    let Some((result_id, plan_id, host, winner, s0, s1, h0, h1)) = row else { return Ok(None) };
    let (Some(s0), Some(s1)) = (war_side(&s0), war_side(&s1)) else { return Ok(None) };
    let rows: Vec<(i16, i16, i16, i16, i16)> =
        sqlx::query_as("SELECT idx, side, vt_type, kills, losses FROM bot_result_bot WHERE result_id = $1 ORDER BY idx")
            .bind(result_id)
            .fetch_all(&mut *c)
            .await?;
    Ok(Some(PendingBots {
        result_id,
        plan_id,
        host,
        winner,
        sides: [s0, s1],
        humans: [h0.max(0) as usize, h1.max(0) as usize],
        bots: rows
            .into_iter()
            .map(|(idx, side, vt_type, kills, losses)| BotRow { idx, side: side.clamp(0, 1) as usize, vt_type, kills: kills.into(), losses: losses.into() })
            .collect(),
    }))
}

/// Mark a pending result counted in `battle_id`.
pub async fn mark_counted(c: &mut PgConnection, result_id: i64, battle_id: i64, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE bot_result SET status = 'counted', battle_id = $2, settled_at = $3 WHERE result_id = $1")
        .bind(result_id)
        .bind(battle_id)
        .bind(now)
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// Reject a pending result (audit row `bot_result_rejected`).
pub async fn mark_rejected(c: &mut PgConnection, bots: &PendingBots, battle_id: i64, reason: Reason, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE bot_result SET status = 'rejected', battle_id = $2, note = $3, settled_at = $4 WHERE result_id = $1")
        .bind(bots.result_id)
        .bind(battle_id)
        .bind(reason)
        .bind(now)
        .execute(&mut *c)
        .await?;
    audit(c, "bot_result_rejected", None, Some(bots.host), format!("battle {battle_id} plan {} {reason}", bots.plan_id)).await
}

/// Note the war points applied for one bot.
pub async fn mark_war_points(c: &mut PgConnection, result_id: i64, idx: i16, points: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE bot_result_bot SET war_points = $3 WHERE result_id = $1 AND idx = $2")
        .bind(result_id)
        .bind(idx)
        .bind(i32::try_from(points).unwrap_or(i32::MAX))
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// Housekeeping after a settlement run: pending results that found no
/// battle of their host in time become `unmatched` (audit row), and plans
/// without a result older than [`PLAN_KEEP_DAYS`] are deleted.
pub async fn sweep(c: &mut PgConnection, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    // A matching battle opens at most MATCH_WINDOW after the result arrived
    // and is settled MATCH_WINDOW + grace after it opened (same run, before
    // this sweep).
    let late = now - Duration::seconds(2 * (MATCH_WINDOW_SECS + super::battle::SETTLE_GRACE_SECS));
    let stale: Vec<(i64, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE bot_result SET status = 'unmatched', note = 'no_battle', settled_at = $2
         WHERE status = 'pending' AND received_at < $1 RETURNING result_id, plan_id, host_player_id",
    )
    .bind(late)
    .bind(now)
    .fetch_all(&mut *c)
    .await?;
    for (_, plan, host) in stale {
        audit(c, "bot_result_rejected", None, Some(host), format!("plan {plan} no_battle")).await?;
    }
    sqlx::query(
        "DELETE FROM battle_plan p WHERE p.created_at < $1
           AND NOT EXISTS (SELECT 1 FROM bot_result r WHERE r.plan_id = p.plan_id)",
    )
    .bind(now - Duration::days(PLAN_KEEP_DAYS))
    .execute(&mut *c)
    .await?;
    Ok(())
}

// ---- Elo ----------------------------------------------------------------------

/// The bots of a scored battle for the Elo (§12.1: fixed anchors).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BattleBots {
    pub plan_id: Uuid,
    pub sides: [String; 2],
    pub count: [u8; 2],
    /// Strength of the plan per side (None: no bots on the side).
    pub strength: [Option<u16>; 2],
    /// Sum of the VT values of the bots per side.
    pub vt_sum: [i32; 2],
}

/// The counted bot result of a battle.
pub async fn counted_for(c: &mut PgConnection, battle_id: i64) -> Result<Option<BattleBots>, sqlx::Error> {
    let row: Option<(i64, Uuid, String, String, Option<i16>, Option<i16>)> = sqlx::query_as(
        "SELECT result_id, plan_id, side0::text, side1::text, strength0, strength1 FROM bot_result
         WHERE battle_id = $1 AND status = 'counted' LIMIT 1",
    )
    .bind(battle_id)
    .fetch_optional(&mut *c)
    .await?;
    let Some((result_id, plan_id, s0, s1, st0, st1)) = row else { return Ok(None) };
    let bots: Vec<(i16, i16)> = sqlx::query_as("SELECT side, vt_type FROM bot_result_bot WHERE result_id = $1")
        .bind(result_id)
        .fetch_all(&mut *c)
        .await?;
    let mut count = [0u8; 2];
    let mut vt_sum = [0i32; 2];
    for (side, vt) in bots {
        let i = side.clamp(0, 1) as usize;
        count[i] += 1;
        vt_sum[i] += u16::try_from(vt).ok().and_then(bot_plan::vt_data).map_or(0, |v| v.value);
    }
    let strength = [st0, st1].map(|s| s.and_then(|x| u16::try_from(x).ok()));
    Ok(Some(BattleBots {
        plan_id,
        sides: [s0, s1],
        count,
        strength: [0, 1].map(|i| if count[i] > 0 { strength[i] } else { None }),
        vt_sum,
    }))
}
