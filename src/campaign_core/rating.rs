// SPDX-License-Identifier: AGPL-3.0-only
//! Internal Elo of the players (Steelbound campaign concept §12.1, package K15).
//!
//! One number per player (core schema: a career over all campaigns of this
//! instance, it survives a season reset). It only feeds the bot strength of a
//! battle (§12.2) and is **never public**: not in the public export, not on the
//! web page, not in the launcher (see the guard test in `rating_tests.rs`).
//!
//! - Scale = bot scale ([`super::bot_strength`]): recruit 1000, veteran 1379,
//!   godlike 1475. Bots are fixed anchors and never change.
//! - Team strength = mean of the members (players with their Elo, bots with
//!   the Elo of their strength). Expectation of side 0:
//!   E = 1 / (1 + 10^(-D/400)), D = team 0 - team 1 + c x (VT sum 0 - VT sum 1)
//!   / team size (c and the limit of the difference per member, +-50, from
//!   the strength table; W840: c = 3.5 measured by the bot lab, W828).
//! - Update per player: new = old + K x (result - E), result 1 / 0 / 0.5.
//!   K = 40 while provisional (the first 10 battles), then 20. Start at the
//!   veteran (1379). After 8 weeks without a battle 5 battles are provisional
//!   again.
//! - Only paired battles count (K01, "rated battles" of the result pairing):
//!   not annulled, not aborted. The caller hands them in as [`RatedBattle`]
//!   and [`apply_rated_battles`] applies them in time order, once each.

use super::{
    bot_strength::{StrengthTable, win_chance},
    vt_combat::{self, CombatValues},
};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// K while a player is provisional.
pub const K_PROVISIONAL: f64 = 40.0;
/// K afterwards.
pub const K_STANDARD: f64 = 20.0;
/// Provisional battles of a new player.
pub const PROVISIONAL_NEW: i16 = 10;
/// Provisional battles after a long break.
pub const PROVISIONAL_RETURN: i16 = 5;
/// A break of this length (8 weeks without a rated battle) makes a player
/// provisional again.
pub const INACTIVE_DAYS: i64 = 56;

/// Result of a battle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    /// Side 0 or 1 won.
    Won(usize),
    Draw,
}

impl Outcome {
    /// Score of a side: 1 win, 0 loss, 0.5 draw.
    pub fn score(self, side: usize) -> f64 {
        match self {
            Outcome::Won(s) if s == side => 1.0,
            Outcome::Won(_) => 0.0,
            Outcome::Draw => 0.5,
        }
    }
}

/// One side of a rated battle.
#[derive(Debug, Clone, PartialEq)]
pub struct RatedSide {
    /// Players (core player_id) of this side.
    pub humans: Vec<Uuid>,
    /// Number of bots of this side.
    pub bots: u8,
    /// Strength of the bots (0..300), from the bot plan (K16); required when
    /// `bots > 0`. Without a plan the host falls back to the veteran (100).
    pub bot_strength: Option<u16>,
    /// Sum of the VT values (`+0xA0`) of the side, humans and bots; only used
    /// with a VT factor c other than 0.
    pub vt_sum: i32,
    /// W852: VT types of the members with a known VT (humans and bots), for
    /// the combat values (`[vt_combat]` in the strength table).
    pub vt_types: Vec<u16>,
}

/// A paired, rated battle: the input of the Elo update.
///
/// Interface to the result pairing (K01, W820): the "rated battles" source
/// fills one of these per battle. `battle_id` and `fought_at` together name
/// the battle for ever (a season reset restarts ids, the time differs).
#[derive(Debug, Clone, PartialEq)]
pub struct RatedBattle {
    pub battle_id: i64,
    pub fought_at: DateTime<Utc>,
    /// The bot plan of the battle (K16), if there was one.
    pub plan_id: Option<Uuid>,
    pub sides: [RatedSide; 2],
    pub outcome: Outcome,
    /// The result is paired between humans (security review 13.12.2026, M1):
    /// scored from the reports of two parties, no bot party (the bots of a
    /// counted bot result fought beside humans, `bot_result.bot_only` false).
    /// Set by the source ([`super::battle::rated_battle`]); only such a
    /// battle with humans on both sides moves the combat values
    /// ([`Self::tracks_combat_values`]).
    pub human_paired: bool,
}

impl RatedBattle {
    /// Does this battle move the combat values of the VT types? Only a paired
    /// battle with humans on both sides: a bot battle rests on the host's
    /// report alone, and the values are global (every player's bot plan and
    /// expectation use them). The players' Elo counts every rated battle.
    pub fn tracks_combat_values(&self) -> bool {
        self.human_paired && self.sides.iter().all(|s| !s.humans.is_empty())
    }
}

/// Rating of one player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerRating {
    pub rating: f64,
    /// Rated battles so far.
    pub games: i32,
    /// Battles left with K 40.
    pub provisional_left: i16,
    /// Time of the last rated battle (None: none yet).
    pub updated_at: Option<DateTime<Utc>>,
}

impl PlayerRating {
    /// A player without a rated battle: veteran, 10 provisional battles.
    pub fn new_player(table: &StrengthTable) -> Self {
        Self { rating: table.veteran(), games: 0, provisional_left: PROVISIONAL_NEW, updated_at: None }
    }

    /// Provisional battles left at `at`: after 8 weeks without a battle at
    /// least 5 again.
    pub fn provisional_at(&self, at: DateTime<Utc>) -> i16 {
        match self.updated_at {
            Some(last) if at - last >= Duration::days(INACTIVE_DAYS) => self.provisional_left.max(PROVISIONAL_RETURN),
            _ => self.provisional_left,
        }
    }
}

/// K for a battle with this many provisional battles left.
pub fn k_factor(provisional_left: i16) -> f64 {
    if provisional_left > 0 { K_PROVISIONAL } else { K_STANDARD }
}

/// Mean strength of a team: players with their Elo, bots with `bot_elo`.
pub fn team_strength(humans: &[f64], bots: u8, bot_elo: f64) -> f64 {
    let n = humans.len() + usize::from(bots);
    if n == 0 {
        return 0.0;
    }
    (humans.iter().sum::<f64>() + f64::from(bots) * bot_elo) / n as f64
}

/// The VT part of D (§12.1): c x (VT sum 0 - VT sum 1) / team size, with the
/// difference per member limited to +-`vt_diff_cap` (W840: the bot lab
/// measured `c` up to 48 value points per member, W828; beyond that the line
/// is not extrapolated).
pub fn vt_term(vt_factor: f64, vt_diff_cap: f64, vt_sums: [i32; 2], team_size: f64) -> f64 {
    if vt_factor == 0.0 || team_size <= 0.0 {
        return 0.0;
    }
    let per_member = f64::from(vt_sums[0] - vt_sums[1]) / team_size;
    vt_factor * per_member.clamp(-vt_diff_cap, vt_diff_cap)
}

/// Expectation of side 0 (§12.1): D = team 0 - team 1 + c x (VT sum 0 - VT
/// sum 1) / team size; team size = mean size of the two sides; the VT
/// difference per member is limited to +-`vt_diff_cap` ([`vt_term`]).
pub fn expectation(team0: f64, team1: f64, vt_factor: f64, vt_diff_cap: f64, vt_sums: [i32; 2], team_size: f64) -> f64 {
    win_chance(team0 - team1 + vt_term(vt_factor, vt_diff_cap, vt_sums, team_size))
}

/// The VT part of D (§12.1; W852): with `[vt_combat]` in the table the
/// combat value difference per member ([`vt_combat::combat_term`]; `values`,
/// or the table's start values when None), otherwise `c` x value
/// ([`vt_term`]).
pub fn vt_part(
    table: &StrengthTable,
    values: Option<&CombatValues>,
    vt_sums: [i32; 2],
    vt_types: [&[u16]; 2],
    team_size: f64,
) -> f64 {
    match (&table.vt_combat, values) {
        (Some(_), Some(v)) => vt_combat::combat_term(v, vt_types, team_size),
        (Some(cfg), None) => vt_combat::combat_term(&CombatValues::seeds(cfg), vt_types, team_size),
        (None, _) => vt_term(table.vt_factor, table.vt_diff_cap, vt_sums, team_size),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RatingError {
    #[error("rated battle {0}: {1}")]
    Invalid(i64, &'static str),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// The change of one player in one battle.
#[derive(Debug, Clone, PartialEq)]
pub struct RatingUpdate {
    pub player_id: Uuid,
    pub side: usize,
    pub before: f64,
    pub after: f64,
    pub expected: f64,
    pub result: f64,
    pub k: f64,
    pub games: i32,
    pub provisional_left: i16,
}

/// Check a rated battle: a player at most once, at least one player, bots
/// with a strength in 0..300, a winner that exists.
pub fn check_battle(b: &RatedBattle) -> Result<(), RatingError> {
    let bad = |m| Err(RatingError::Invalid(b.battle_id, m));
    let mut seen = HashSet::new();
    for s in &b.sides {
        if s.humans.is_empty() && s.bots == 0 {
            return bad("a side without members");
        }
        if s.bots > 0 && !s.bot_strength.is_some_and(|x| x <= super::bot_strength::STRENGTH_MAX) {
            return bad("bots without a strength in 0..300");
        }
        for p in &s.humans {
            if !seen.insert(*p) {
                return bad("a player appears twice");
            }
        }
    }
    if seen.is_empty() {
        return bad("no player");
    }
    if matches!(b.outcome, Outcome::Won(s) if s > 1) {
        return bad("winner is not side 0 or 1");
    }
    Ok(())
}

/// Expectation of side 0 of a battle: team strengths from the ratings before
/// (missing = new player) and the bots' anchors, plus the VT part
/// ([`vt_part`]; W852: `values` = the combat values in use).
pub fn battle_expectation(
    table: &StrengthTable,
    battle: &RatedBattle,
    before: &HashMap<Uuid, PlayerRating>,
    values: Option<&CombatValues>,
) -> f64 {
    let get = |p: &Uuid| before.get(p).copied().unwrap_or_else(|| PlayerRating::new_player(table));
    let mut team = [0.0; 2];
    for (i, s) in battle.sides.iter().enumerate() {
        let humans: Vec<f64> = s.humans.iter().map(|p| get(p).rating).collect();
        let bot_elo = s.bot_strength.map_or(0.0, |x| table.elo(x));
        team[i] = team_strength(&humans, s.bots, bot_elo);
    }
    let size = battle.sides.iter().map(|s| s.humans.len() + usize::from(s.bots)).sum::<usize>() as f64 / 2.0;
    let vt_sums = [battle.sides[0].vt_sum, battle.sides[1].vt_sum];
    let types = [battle.sides[0].vt_types.as_slice(), battle.sides[1].vt_types.as_slice()];
    win_chance(team[0] - team[1] + vt_part(table, values, vt_sums, types, size))
}

/// The Elo update of one battle (pure): ratings before (missing = new
/// player) -> one update per player. All players are rated against the
/// ratings before the battle. `values`: the combat values in use (W852; None
/// = the table's start values; unused without `[vt_combat]`).
pub fn rate_battle(
    table: &StrengthTable,
    battle: &RatedBattle,
    before: &HashMap<Uuid, PlayerRating>,
    values: Option<&CombatValues>,
) -> Result<Vec<RatingUpdate>, RatingError> {
    check_battle(battle)?;
    let get = |p: &Uuid| before.get(p).copied().unwrap_or_else(|| PlayerRating::new_player(table));
    let e0 = battle_expectation(table, battle, before, values);
    let mut out = Vec::new();
    for (i, s) in battle.sides.iter().enumerate() {
        let expected = if i == 0 { e0 } else { 1.0 - e0 };
        let result = battle.outcome.score(i);
        for p in &s.humans {
            let r = get(p);
            let prov = r.provisional_at(battle.fought_at);
            let k = k_factor(prov);
            out.push(RatingUpdate {
                player_id: *p,
                side: i,
                before: r.rating,
                after: r.rating + k * (result - expected),
                expected,
                result,
                k,
                games: r.games + 1,
                provisional_left: (prov - 1).max(0),
            });
        }
    }
    Ok(out)
}

/// What [`apply_rated_battle`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    Rated(Vec<RatingUpdate>),
    /// The battle was rated before; nothing changed.
    AlreadyRated,
}

/// Lock that serialises all rating writes of the instance (few battles a
/// minute; the order of updates matters for Elo).
const RATING_LOCK: i64 = 0x5342_454C_4F00_0001; // "SBELO" + 1

/// Apply one rated battle to `core.rating` / `core.rating_event` (on the
/// core pool), once: a second call for the same battle changes nothing.
pub async fn apply_rated_battle(core: &PgPool, table: &StrengthTable, battle: &RatedBattle) -> Result<Applied, RatingError> {
    check_battle(battle)?;
    let mut tx = core.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(RATING_LOCK).execute(&mut *tx).await?;
    let done: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM rating_event WHERE battle_id = $1 AND fought_at = $2)")
        .bind(battle.battle_id)
        .bind(battle.fought_at)
        .fetch_one(&mut *tx)
        .await?;
    if done {
        return Ok(Applied::AlreadyRated);
    }
    let ids: Vec<Uuid> = battle.sides.iter().flat_map(|s| s.humans.iter().copied()).collect();
    let rows: Vec<(Uuid, f64, i32, i16, DateTime<Utc>)> = sqlx::query_as(
        "SELECT player_id, rating, games, provisional_left, updated_at FROM rating WHERE player_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    let before: HashMap<Uuid, PlayerRating> = rows
        .into_iter()
        .map(|(p, rating, games, provisional_left, at)| {
            (p, PlayerRating { rating, games, provisional_left, updated_at: Some(at) })
        })
        .collect();
    // W852: the combat values in use, read under the same lock: the order of
    // the battles is the order of the updates, as for the players.
    let values = match &table.vt_combat {
        Some(cfg) => Some(vt_combat::load_values(&mut *tx, cfg).await?),
        None => None,
    };
    let updates = rate_battle(table, battle, &before, values.as_ref())?;
    // Security review 13.12.2026 (M1): the combat values follow only paired
    // battles with humans on both sides, and at most `turn_drift` per turn.
    if let (Some(cfg), Some(v)) = (&table.vt_combat, &values)
        && battle.tracks_combat_values()
    {
        let e0 = battle_expectation(table, battle, &before, Some(v));
        let types = [battle.sides[0].vt_types.as_slice(), battle.sides[1].vt_types.as_slice()];
        let members = [0, 1].map(|i| battle.sides[i].humans.len() + usize::from(battle.sides[i].bots));
        let base = vt_combat::load_turn_base(&mut *tx, cfg, v, battle.fought_at).await?;
        let steps = vt_combat::bound_turn(cfg, &base, vt_combat::track(cfg, v, types, members, e0, battle.outcome));
        vt_combat::apply_steps(&mut *tx, cfg, battle.battle_id, battle.fought_at, e0, &steps).await?;
    }
    for u in &updates {
        sqlx::query(
            "INSERT INTO rating (player_id, rating, games, provisional_left, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (player_id) DO UPDATE
             SET rating = EXCLUDED.rating, games = EXCLUDED.games,
                 provisional_left = EXCLUDED.provisional_left,
                 updated_at = GREATEST(rating.updated_at, EXCLUDED.updated_at)",
        )
        .bind(u.player_id)
        .bind(u.after)
        .bind(u.games)
        .bind(u.provisional_left)
        .bind(battle.fought_at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO rating_event (player_id, battle_id, fought_at, plan_id, side, rating_before, rating_after,
                                       expected, result, k)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(u.player_id)
        .bind(battle.battle_id)
        .bind(battle.fought_at)
        .bind(battle.plan_id)
        .bind(u.side as i16)
        .bind(u.before)
        .bind(u.after)
        .bind(u.expected)
        .bind(u.result)
        .bind(u.k as i16)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Applied::Rated(updates))
}

/// Apply rated battles in time order (then by battle id), each once.
pub async fn apply_rated_battles(
    core: &PgPool,
    table: &StrengthTable,
    battles: &[RatedBattle],
) -> Result<Vec<Applied>, RatingError> {
    let mut order: Vec<&RatedBattle> = battles.iter().collect();
    order.sort_by_key(|b| (b.fought_at, b.battle_id));
    let mut out = Vec::with_capacity(order.len());
    for b in order {
        out.push(apply_rated_battle(core, table, b).await?);
    }
    Ok(out)
}

/// Current Elo of players for the bot plan (core pool); players without a
/// rated battle are missing from the map (= veteran).
pub async fn load_ratings(core: &PgPool, players: &[Uuid]) -> Result<HashMap<Uuid, f64>, sqlx::Error> {
    let rows: Vec<(Uuid, f64)> = sqlx::query_as("SELECT player_id, rating FROM rating WHERE player_id = ANY($1)")
        .bind(players)
        .fetch_all(core)
        .await?;
    Ok(rows.into_iter().collect())
}
