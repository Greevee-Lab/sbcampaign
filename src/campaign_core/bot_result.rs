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
//!    no sooner than a plausible mission ([`BotRules::min_battle_secs`],
//!    default 5 min) and within [`RESULT_WINDOW_SECS`] after the plan, for the
//!    host's open plan (not superseded). Refusals answer "not counted" and
//!    write an audit row (`bot_result_refused`). Taken results wait as
//!    `pending`.
//! 2. **Settlement** (`battle.rs`, when the battle of the host's own report
//!    is settled, W820 pairing). W862: a pending result belongs to the
//!    battle of its plan ([`pending_for`]): the host's own report of a
//!    planned battle opens or joins the battle of that plan, other reports
//!    join it only while they fit the plan's humans per side
//!    ([`super::battle::assign`], [`fits_plan`]), so a second lobby on the
//!    same map at the same time stays a battle of its own. Cross-check with the humans' reports
//!    ([`settle_decision`]): the host's own result agrees with the bots'
//!    winner, every human fought for one of the two plan sides, no side has
//!    more reporting humans than the plan; and when every human of the plan
//!    reported, the kills of both sides together are at most their losses
//!    (every kill is a loss of someone; losses without a killer exist). Then:
//!    - the humans' reports alone decide a scored battle: the bots' winner
//!      must agree (otherwise rejected);
//!    - only one side reported (typically one human with bots against bots):
//!      a plan side **the plan had no human on** and with bots becomes a
//!      party of the pairing with the bots' result, one report per side (the
//!      host cannot outvote humans with his bots). A side the plan had humans
//!      on stays silent when they do not report: the battle stays unpaired
//!      (the host cannot turn an abort into a win);
//!    - an annulled battle stays annulled.
//!
//!    A counted result: the battle is scored with the bots (so it counts
//!    for the meta map, awards and Elo like any scored battle). War points
//!    of the bots follow the game (W849, RE W848 §3: a pilot gets ⌊60/n⌋
//!    for a win, n = humans of his side, so a side gets at most 60 per
//!    battle): a plan side **without humans** that wins gets once
//!    `[campaign] bot_win_war_points` (default 60, at most 60), bots on a
//!    side with humans get 0 ([`bot_war_points`], never derived from the
//!    host's own report), with the farm brake of the host's battle number
//!    (the same factor for both sides, concept §2 "immer symmetrisch"); the
//!    bots' VTs are the enemy VTs of the pay check (K02); the Elo update
//!    gets the bots of each side with the strength of the plan as fixed
//!    anchors (§12.1). A rejected result writes an audit row and the battle
//!    is settled as without it.
//!
//!    **Cap of bot-only battles** (no human opponent reported): per host and
//!    turn the first [`BotRules::bot_only_per_turn`] (default 6) count fully;
//!    above it the battle is scored for the Elo only (`battle.ranked =
//!    false`: no war points at all, no ranking points, no awards, claims or
//!    underdog activity), in addition to the farm brake.
//!
//! **Result of the time end (W849):** the game decides the time end (end
//! code 6) by the side points: more points win, equal points are a draw
//! (result code 2), fewer lose (RE W848 §1.1, `FUN_000F3200`). The host
//! reports it the same way (K32, `lce_winner_of_code`); the report is
//! checked against the humans' win flags like any other result. A draw is
//! only what the reports say: nobody reports a win. AddUserPoint carries a
//! win flag only, so against bots alone a draw and a loss of the humans'
//! side look the same to the server (FORK.md, conditions for `enforce`).
//!
//! **Assumptions (to confirm):**
//! - War points of a bot-only side (decision of the coordinator 12.12.,
//!   W849): once `bot_win_war_points` (60) for a win, like the game gives a
//!   side of humans at most 60; 0 otherwise.
//! - Minimum time between plan and result 5 min (decision of the
//!   coordinator): a mission needs a few minutes at least (approach, three
//!   or more VTs destroyed or a base taken; the rules menu offers 10 min
//!   and more of play time, default 60 min); live data 26.11.2026: matches
//!   11 to 16 minutes apart, lobby included.
//! - Bases captured by bots are stored, but do not count yet (the host sends
//!   0, the game has no source yet, W824).
//!
//! Only under `[campaign] steelbound_rules`; without them the extension core
//! answers "not counted" and stores nothing (upstream has no bots).

use super::audit::Audit;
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
/// minutes, plus lobby and margin); a plan stays open this long.
pub const RESULT_WINDOW_SECS: i64 = 3 * 3600;
/// Plans without a result are deleted after this many days (review M2; the
/// weekly calibration report reads the last 7 days).
pub const PLAN_KEEP_DAYS: i64 = 35;
/// War points of a side per battle at most (W849, see
/// [`super::battle::SIDE_WAR_POINTS_MAX`]).
pub const SIDE_WAR_POINTS_MAX: i64 = super::battle::SIDE_WAR_POINTS_MAX;

/// How bot results count (`[campaign]` keys, decision of the coordinator
/// 12.12.2026; safe defaults).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotRules {
    /// `bot_win_war_points`: war points of a winning plan side without humans,
    /// once per battle (default and at most [`SIDE_WAR_POINTS_MAX`], W849;
    /// live data 26.11.2026: every won match brought its side 60).
    pub win_war_points: i64,
    /// `bot_min_battle_secs`: shortest plausible time from plan to result (default 300).
    pub min_battle_secs: i64,
    /// `bot_only_battles_per_turn`: bot-only battles of a host per turn that count fully (default 6).
    pub bot_only_per_turn: i64,
    /// W977b `bot_host_vt_above_plan`: what a result counts for when the
    /// host flew a stronger VT than his plan was made for (default
    /// [`HostVtRule::WinVoid`]).
    pub host_vt_above_plan: HostVtRule,
}

impl Default for BotRules {
    fn default() -> Self {
        Self { win_war_points: SIDE_WAR_POINTS_MAX, min_battle_secs: 300, bot_only_per_turn: 6, host_vt_above_plan: HostVtRule::WinVoid }
    }
}

/// W977b: the second check behind the host's start plan. The plan is made
/// for the host's VT (`request_key`, the bot choice); the server knows the
/// VT the host really flew from his own sortie (`battle_vt`, VtSortie of the
/// game at the mission start, linked to his AddUserPoint), independent of
/// the host's report. A host who asks the plan with a weak VT and flies a
/// stronger one ([`host_vt_check`] `Stronger`) gets an audit row
/// (`server_checks` / `bot_host_vt_above_plan`) and, per this rule:
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostVtRule {
    /// `observe`: audit only, the result counts as usual.
    Observe,
    /// `reject`: the bot result is rejected (the battle is settled as
    /// without it). Also a loss then counts for nothing: a host could fly a
    /// stronger VT as an insurance against losses.
    Reject,
    /// `win_void` (default): a win of the host's side does not count (the
    /// bot result is rejected); a draw or a loss counts as usual (the Elo
    /// takes the VT he flew, `battle::rated_battle`). Nothing counts in the
    /// host's favour, and the wrong VT is no way out of a loss.
    WinVoid,
}

impl HostVtRule {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "observe" => Some(Self::Observe),
            "reject" => Some(Self::Reject),
            "win_void" => Some(Self::WinVoid),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Reject => "reject",
            Self::WinVoid => "win_void",
        }
    }
}

/// W977b: the VT the host flew against the VT of his plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostVt {
    /// One of the two is unknown (no sortie linked, plan without the host):
    /// nothing to compare, the result counts as usual.
    Unknown,
    /// The same type.
    Same,
    /// Another type that is at most as strong (or a weaker one).
    NotStronger,
    /// Stronger than planned.
    Stronger,
}

/// W977b (pure): compare by the measure the plan uses for VTs (`measure`:
/// the combat value of the plan's input under `[vt_combat]`, else the VT
/// value, [`vt_measure`]).
pub fn host_vt_check(planned: Option<u16>, flown: Option<u16>, measure: impl Fn(u16) -> Option<f64>) -> HostVt {
    let (Some(p), Some(f)) = (planned, flown) else { return HostVt::Unknown };
    if p == f {
        return HostVt::Same;
    }
    match (measure(p), measure(f)) {
        (Some(mp), Some(mf)) if mf > mp + 1e-9 => HostVt::Stronger,
        (Some(_), Some(_)) => HostVt::NotStronger,
        _ => HostVt::Unknown,
    }
}

/// W977b (pure): the bot result is rejected for the host's VT. `host_won`:
/// the bots' result names the host's side (plan side 0) the winner.
pub fn host_vt_rejects(rule: HostVtRule, check: HostVt, host_won: bool) -> bool {
    check == HostVt::Stronger
        && match rule {
            HostVtRule::Observe => false,
            HostVtRule::Reject => true,
            HostVtRule::WinVoid => host_won,
        }
}

/// W977b: the measure of a VT type the plan compares with (as
/// `bot_plan::choose`): the combat values of the plan's input (or the
/// table's start values) under `[vt_combat]`, else the VT value.
pub fn vt_measure(table: &super::bot_strength::StrengthTable, combat: Option<&super::vt_combat::CombatValues>, vt: u16) -> Option<f64> {
    bot_plan::vt_data(vt)?;
    match (&table.vt_combat, combat) {
        (Some(_), Some(c)) => Some(c.get(vt)),
        (Some(_), None) => table.combat_seeds().map(|c| c.get(vt)),
        (None, _) => bot_plan::vt_data(vt).map(|v| f64::from(v.value)),
    }
}

/// W977b: the host's VT in a stored plan and the plan's combat values.
pub async fn plan_host_vt(c: &mut PgConnection, plan_id: Uuid, host: Uuid) -> Result<Option<(u16, Option<super::vt_combat::CombatValues>)>, sqlx::Error> {
    let input: Option<String> = sqlx::query_scalar("SELECT input::text FROM battle_plan WHERE plan_id = $1")
        .bind(plan_id)
        .fetch_optional(&mut *c)
        .await?;
    let Some(input) = input.and_then(|s| serde_json::from_str::<Value>(&s).ok()).as_ref().and_then(bot_plan::input_from_json) else {
        return Ok(None);
    };
    let vt = input.request.sides.iter().flat_map(|s| s.humans.iter()).find(|h| h.player_id == host).map(|h| h.vt_type);
    Ok(vt.map(|v| (v, input.combat)))
}

/// W977b: the host-VT check of a pending result at the settlement: audit row
/// for a stronger VT; `Err` = reject the result ([`host_vt_rejects`]).
pub async fn host_vt_gate(c: &mut PgConnection, bots: &PendingBots, flown: Option<i16>, rule: HostVtRule) -> Result<Result<(), Reason>, sqlx::Error> {
    let planned = plan_host_vt(c, bots.plan_id, bots.host).await?;
    let table = super::bot_strength::table();
    let flown = flown.and_then(|t| u16::try_from(t).ok());
    let combat = planned.as_ref().and_then(|p| p.1.as_ref());
    let check = host_vt_check(planned.as_ref().map(|p| p.0), flown, |vt| vt_measure(table, combat, vt));
    if check != HostVt::Stronger {
        return Ok(Ok(()));
    }
    let host_won = bots.winner == 1;
    let rejects = host_vt_rejects(rule, check, host_won);
    let detail = format!(
        "plan {} vt {} flown {} winner {} rule {} -> {}",
        bots.plan_id,
        planned.as_ref().map_or(-1, |p| i32::from(p.0)),
        flown.map_or(-1, i32::from),
        bots.winner,
        rule.as_str(),
        if rejects { "rejected" } else { "counted" }
    );
    Audit::new(super::audit::SERVER_CHECKS, "bot_host_vt_above_plan", detail)
        .player(bots.host)
        .outcome(if rule == HostVtRule::Observe { "observe" } else { "enforce" })
        .write(c)
        .await?;
    Ok(if rejects { Err("host_vt_above_plan") } else { Ok(()) })
}

impl BotRules {
    /// Read the `bot_*` keys of `[campaign]`.
    pub fn from_campaign(t: &toml::Table) -> Result<Self, String> {
        let mut r = Self::default();
        let int = |name: &str, max: i64, into: &mut i64| -> Result<(), String> {
            if let Some(v) = t.get(name) {
                *into = v
                    .as_integer()
                    .filter(|i| (0..=max).contains(i))
                    .ok_or_else(|| format!("campaign.{name} must be an integer 0..={max}"))?;
            }
            Ok(())
        };
        int("bot_win_war_points", SIDE_WAR_POINTS_MAX, &mut r.win_war_points)?;
        // W849: removed; the game gives a side that does not win 0 war points.
        let mut loss = 0;
        int("bot_loss_war_points", 0, &mut loss)
            .map_err(|_| "campaign.bot_loss_war_points was removed (W849): a side that does not win gets 0 war points".to_owned())?;
        int("bot_min_battle_secs", RESULT_WINDOW_SECS - 60, &mut r.min_battle_secs)?;
        // W862: at least the battle window: a mission is longer than the
        // window that groups the reports of one battle, so the battle of a
        // plan is settled before the host's next plan can have a result
        // (the result is bound by the plan, `pending_for`; this keeps the
        // windows of one host's battles apart as well).
        if r.min_battle_secs < MATCH_SPAN_SECS {
            return Err(format!(
                "campaign.bot_min_battle_secs must be at least {MATCH_SPAN_SECS} (the window that assigns a bot result to its battle)"
            ));
        }
        int("bot_only_battles_per_turn", 1000, &mut r.bot_only_per_turn)?;
        if let Some(v) = t.get("bot_host_vt_above_plan") {
            r.host_vt_above_plan = v
                .as_str()
                .and_then(HostVtRule::parse)
                .ok_or("campaign.bot_host_vt_above_plan must be \"observe\", \"reject\" or \"win_void\"")?;
        }
        Ok(r)
    }
}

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
    /// A newer plan of the host for this turn replaced it.
    pub superseded: bool,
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
        superseded: false,
    })
}

/// Check a report against its plan (pure).
pub fn check_report(plan: &PlanFacts, report: &BotResultReport, now: DateTime<Utc>, rules: &BotRules) -> Result<(), Reason> {
    if report.fallback || report.plan_id == 0 {
        return Err("fallback");
    }
    if plan.superseded {
        return Err("superseded");
    }
    if now < plan.created_at || now - plan.created_at > Duration::seconds(RESULT_WINDOW_SECS) {
        return Err("expired");
    }
    if now - plan.created_at < Duration::seconds(rules.min_battle_secs) {
        return Err("too_soon");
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

/// Source of the audit rows of bot results.
const BOT_RESULT: &str = "bot-result";

/// The plan of the host with this wire id (never another host's plan).
pub async fn load_plan(c: &mut PgConnection, wire_id: u64, host: Uuid) -> Result<Option<PlanFacts>, sqlx::Error> {
    let row: Option<(Uuid, DateTime<Utc>, i16, Option<i16>, String, String, bool)> = sqlx::query_as(
        "SELECT plan_id, created_at, round, \"map\", input::text, plan::text, superseded_at IS NOT NULL FROM battle_plan
         WHERE wire_id = $1 AND host_player_id = $2",
    )
    .bind(wire_id as i64)
    .bind(host)
    .fetch_optional(&mut *c)
    .await?;
    Ok(row.and_then(|(plan_id, created_at, round, map, input, plan, superseded)| {
        let input: Value = serde_json::from_str(&input).ok()?;
        let plan: Value = serde_json::from_str(&plan).ok()?;
        plan_facts(plan_id, host, created_at, round, map, &input, &plan).map(|f| PlanFacts { superseded, ..f })
    }))
}

fn facts_of_row(row: (Uuid, Uuid, DateTime<Utc>, i16, Option<i16>, String, String, bool)) -> Option<PlanFacts> {
    let (plan_id, host, created_at, round, map, input, plan, superseded) = row;
    let input: Value = serde_json::from_str(&input).ok()?;
    let plan: Value = serde_json::from_str(&plan).ok()?;
    plan_facts(plan_id, host, created_at, round, map, &input, &plan).map(|f| PlanFacts { superseded, ..f })
}

const PLAN_COLS: &str =
    "p.plan_id, p.host_player_id, p.created_at, p.round, p.\"map\", p.input::text, p.plan::text, p.superseded_at IS NOT NULL";

/// W862: a stored plan by its id (the plan of a battle, [`super::battle::assign`]).
pub async fn plan_by_id(c: &mut PgConnection, plan_id: Uuid) -> Result<Option<PlanFacts>, sqlx::Error> {
    let row: Option<(Uuid, Uuid, DateTime<Utc>, i16, Option<i16>, String, String, bool)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {PLAN_COLS} FROM battle_plan p WHERE p.plan_id = $1")))
            .bind(plan_id)
            .fetch_optional(&mut *c)
            .await?;
    Ok(row.and_then(facts_of_row))
}

/// W862: the open plan of `host` for (round, turn, map) at `at`, the battle
/// his own report belongs to: linked to the wire (a plan of the extension
/// channel), not superseded, made at most [`RESULT_WINDOW_SECS`] before,
/// without a finished result and without a settled battle. The newest.
pub async fn open_plan_of_host(c: &mut PgConnection, host: Uuid, round: i16, turn: i16, map: i16, at: DateTime<Utc>) -> Result<Option<PlanFacts>, sqlx::Error> {
    let row: Option<(Uuid, Uuid, DateTime<Utc>, i16, Option<i16>, String, String, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {PLAN_COLS} FROM battle_plan p
         WHERE p.host_player_id = $1 AND p.round = $2 AND p.turn = $3 AND p.\"map\" = $4 AND p.wire_id IS NOT NULL
           AND p.superseded_at IS NULL AND p.created_at <= $5 AND $5 - p.created_at <= make_interval(secs => $6)
           AND NOT EXISTS (SELECT 1 FROM bot_result r WHERE r.plan_id = p.plan_id AND r.status <> 'pending')
           AND NOT EXISTS (SELECT 1 FROM battle b WHERE b.plan_id = p.plan_id AND b.settled_at IS NOT NULL)
         ORDER BY p.created_at DESC LIMIT 1"
    )))
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(at)
    .bind(RESULT_WINDOW_SECS as f64)
    .fetch_optional(&mut *c)
    .await?;
    Ok(row.and_then(facts_of_row))
}

/// W862: the reporters of a battle (distinct players with their faction)
/// fit the plan's humans: per plan side at most its humans, JAR pilots in
/// the places left over, nobody of a third faction.
pub fn fits_plan(plan: &PlanFacts, members: &[(Uuid, String)]) -> bool {
    let mut seen: Vec<Uuid> = Vec::new();
    let mut count = [0usize; 2];
    let mut jar = 0usize;
    for (player, faction) in members {
        if seen.contains(player) {
            continue;
        }
        seen.push(*player);
        match plan.sides.iter().position(|s| *s == faction.as_str()) {
            Some(i) => count[i] += 1,
            None if faction == "jar" => jar += 1,
            None => return false,
        }
    }
    count[0] <= plan.humans[0] && count[1] <= plan.humans[1] && jar <= plan.humans[0] - count[0] + plan.humans[1] - count[1]
}

/// Stage 1: take a report of `host` at `now`. `Ok(Ok(result_id))`: stored as
/// pending; `Ok(Err(reason))`: refused (audit row written).
pub async fn take(pool: &PgPool, host: &ResolvedIdentity, report: &BotResultReport, now: DateTime<Utc>, rules: &BotRules) -> Result<Result<i64, Reason>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let out = take_on(&mut tx, host, report, now, rules).await?;
    tx.commit().await?;
    Ok(out)
}

/// [`take`] on a connection (inside the caller's transaction).
pub async fn take_on(c: &mut PgConnection, host: &ResolvedIdentity, report: &BotResultReport, now: DateTime<Utc>, rules: &BotRules) -> Result<Result<i64, Reason>, sqlx::Error> {
    let out = take_in(c, host, report, now, rules).await?;
    if let Err(reason) = out {
        Audit::new(BOT_RESULT, "bot_result_refused", format!("plan {:016x} {reason}", report.plan_id))
            .identity(host.identity_id)
            .player(host.player_id)
            .write(c).await?;
    }
    Ok(out)
}

async fn take_in(c: &mut PgConnection, host: &ResolvedIdentity, report: &BotResultReport, now: DateTime<Utc>, rules: &BotRules) -> Result<Result<i64, Reason>, sqlx::Error> {
    if report.fallback || report.plan_id == 0 {
        return Ok(Err("fallback"));
    }
    let Some(plan) = load_plan(c, report.plan_id, host.player_id).await? else { return Ok(Err("unknown_plan")) };
    if let Err(r) = check_report(&plan, report, now, rules) {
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

/// Length of the time window of a battle in which the host's result may
/// arrive: before and after the battle opened, plus the settle grace (W862:
/// the shortest allowed `bot_min_battle_secs`).
pub const MATCH_SPAN_SECS: i64 = 2 * MATCH_WINDOW_SECS + super::battle::SETTLE_GRACE_SECS;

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
            // Only a side the PLAN had no human on (W835 review): humans of
            // the plan who do not report leave the battle unpaired.
            let parties: Vec<usize> = (0..2).filter(|&i| bots.humans[i] == 0 && bots.bots_of(i) > 0).collect();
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

/// War points of each bot before the farm brake (pure), like the game counts
/// a side (W849, RE W848 §3): a plan side **without humans** that wins gets
/// `win_war_points` once (on its first bot); bots on a side with humans and
/// every bot of a side that does not win get 0, so a side never gets more
/// than [`SIDE_WAR_POINTS_MAX`] per battle. Never derived from the host's own
/// report (W835 review: a host would set them with his AddMissionPoint).
pub fn bot_war_points(bots: &PendingBots, rules: &BotRules) -> Vec<i64> {
    let mut given = [false; 2];
    bots.bots
        .iter()
        .map(|b| {
            let wins = bots.winner_side() == Some(bots.sides[b.side]);
            if wins && bots.humans[b.side] == 0 && !given[b.side] {
                given[b.side] = true;
                rules.win_war_points
            } else {
                0
            }
        })
        .collect()
}

/// Ranked bot-only battles of `host` in (round, turn) so far (for the cap).
pub async fn bot_only_count(c: &mut PgConnection, host: Uuid, round: i16, turn: i16) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM bot_result r JOIN battle b ON b.battle_id = r.battle_id
         WHERE r.host_player_id = $1 AND r.round = $2 AND r.turn = $3 AND r.status = 'counted' AND r.bot_only AND b.ranked",
    )
    .bind(host)
    .bind(round)
    .bind(turn)
    .fetch_one(c)
    .await
}

/// The pending result of the battle's plan (locked), if any.
///
/// W862: bound by the plan, not by map and time window. The battle knows
/// the plan of its host (`battle.plan_id`, set by [`super::battle::assign`]
/// with the host's own report); a plan takes one result, so the result is
/// that battle's and no other's. Before, the oldest pending result of a
/// host of the battle on the same map within the window was taken: a
/// result could land in another battle (two lobbies on one map at the same
/// time were one battle) and be rejected there, and a plan with map 0
/// matched every map.
pub async fn pending_for(c: &mut PgConnection, battle_id: i64) -> Result<Option<PendingBots>, sqlx::Error> {
    let row: Option<(i64, Uuid, Uuid, i16, String, String, i16, i16)> = sqlx::query_as(
        "SELECT r.result_id, r.plan_id, r.host_player_id, r.winner, r.side0::text, r.side1::text, r.humans0, r.humans1
         FROM bot_result r JOIN battle b ON b.plan_id = r.plan_id
         WHERE b.battle_id = $1 AND r.status = 'pending'
           AND EXISTS (SELECT 1 FROM gateway_result g WHERE g.battle_id = b.battle_id AND g.player_id = r.host_player_id)
         FOR UPDATE OF r",
    )
    .bind(battle_id)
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

/// Mark a pending result counted in `battle_id` (`bot_only`: no human
/// opponent reported; `ranked = false`: over the cap, Elo only).
pub async fn mark_counted(c: &mut PgConnection, result_id: i64, battle_id: i64, now: DateTime<Utc>, bot_only: bool, ranked: bool) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE bot_result SET status = 'counted', battle_id = $2, settled_at = $3, bot_only = $4, note = $5 WHERE result_id = $1")
        .bind(result_id)
        .bind(battle_id)
        .bind(now)
        .bind(bot_only)
        .bind((!ranked).then_some("over_cap"))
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
    Audit::new(BOT_RESULT, "bot_result_rejected", format!("battle {battle_id} plan {} {reason}", bots.plan_id))
        .player(bots.host)
        .write(c).await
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
        Audit::new(BOT_RESULT, "bot_result_rejected", format!("plan {plan} no_battle")).player(host).write(c).await?;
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
    /// W852: VT types of the bots per side (sorted), for the combat values.
    pub vt_types: [Vec<u16>; 2],
    /// The bots were a party of the battle (`bot_result.bot_only`: no human
    /// opponent; the result rests on the host's report alone). Such a battle
    /// never moves the combat values (M1, security review 13.12.2026).
    pub bot_only: bool,
}

/// The counted bot result of a battle.
pub async fn counted_for(c: &mut PgConnection, battle_id: i64) -> Result<Option<BattleBots>, sqlx::Error> {
    let row: Option<(i64, Uuid, String, String, Option<i16>, Option<i16>, bool)> = sqlx::query_as(
        "SELECT result_id, plan_id, side0::text, side1::text, strength0, strength1, bot_only FROM bot_result
         WHERE battle_id = $1 AND status = 'counted' LIMIT 1",
    )
    .bind(battle_id)
    .fetch_optional(&mut *c)
    .await?;
    let Some((result_id, plan_id, s0, s1, st0, st1, bot_only)) = row else { return Ok(None) };
    let bots: Vec<(i16, i16)> = sqlx::query_as("SELECT side, vt_type FROM bot_result_bot WHERE result_id = $1 ORDER BY side, vt_type")
        .bind(result_id)
        .fetch_all(&mut *c)
        .await?;
    let mut count = [0u8; 2];
    let mut vt_sum = [0i32; 2];
    let mut vt_types: [Vec<u16>; 2] = [Vec::new(), Vec::new()];
    for (side, vt) in bots {
        let i = side.clamp(0, 1) as usize;
        count[i] += 1;
        vt_sum[i] += u16::try_from(vt).ok().and_then(bot_plan::vt_data).map_or(0, |v| v.value);
        if let Ok(t) = u16::try_from(vt) {
            vt_types[i].push(t);
        }
    }
    let strength = [st0, st1].map(|s| s.and_then(|x| u16::try_from(x).ok()));
    Ok(Some(BattleBots {
        plan_id,
        sides: [s0, s1],
        count,
        strength: [0, 1].map(|i| if count[i] > 0 { strength[i] } else { None }),
        vt_sum,
        vt_types,
        bot_only,
    }))
}
