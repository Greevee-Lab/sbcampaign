// SPDX-License-Identifier: AGPL-3.0-only
//! Bot plan of a campaign battle (Steelbound campaign concept §2.1, §12.2,
//! §12.3; package K16). Logic and storage; the transport (`bot_plan_req` /
//! `bot_plan_resp` over the extension channel K04) calls [`bot_plan`].
//!
//! When the mission starts and every player has picked a VT, the host asks
//! with the lobby: players per side with their VTs, free places (bots) per
//! side, turn. The server answers with the **bot VTs** and the **bot
//! strength** per side, chosen together (W852, user decision 12.12.2026):
//!
//! - Candidates: only VTs of the bot's side, released in this turn, never
//!   round prizes (Juggernaut, Earth Shaker), never Jaralaccs. No longer
//!   capped at the strongest player VT: the cheapest lineup that reaches the
//!   strength keeps the bots at or below the players' VTs unless the strength
//!   needs more.
//! - The **expectation** uses the combat value per VT type
//!   ([`super::vt_combat`], tracked like Elo) when the strength table has a
//!   `[vt_combat]` section, otherwise `c` x VT value (W840).
//! - Every pair of lineups is tried. A lineup **reaches the strength** when
//!   some pair of bot strengths (grid 0..300 in steps of 10) brings the win
//!   chance within the tolerance of 50 % (W841). W865: a lineup with fewer
//!   Gen 3 that comes within the wider VT tolerance (`vt_tolerance_pp`, 2 pp)
//!   is taken before one with more Gen 3 (user wish "rather cheap, efficient
//!   models"). Among the lineups with the fewest Gen 3 the plan takes those
//!   that reach the strength, then the **smallest value sum** of the bot VTs:
//!   a cheap bot VT gives the enemy fewer points and costs its side less when
//!   it falls (Conquest). So a weak Gen 2 (combat value below Gen 1, W828)
//!   never comes as a reinforcement, and a Gen 3 only when nothing without
//!   it comes within the VT tolerance. Then what the side flies (§12.3: weight = share
//!   of the type in the sorties of the side's players in the last 7 days of
//!   this turn, `battle_vt`), then the bots nearest to the players' Elo mean
//!   (§12.2), then a draw from the plan id.
//! - The plan names the faction of each side (W852): side 0 the host's side,
//!   side 1 its opponent, as the request paired them.
//! - A **plan id**. The plan is a pure function of its input (with the combat
//!   values in use) and the plan id ([`compute_plan`]); the input is stored
//!   with the plan in `battle_plan`, so the server can recompute every plan
//!   ([`recompute_stored_plan`]).

use super::{
    bot_strength::{StrengthTable, win_chance},
    rating,
    vt_combat::{CombatValues, VT_SLOTS},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

// ---- VT data -------------------------------------------------------------

/// Game data of a VT type: value `+0xA0` (the Conquest price, also the hangar
/// size, §3.3) and generation (cockpit type -> generation, `FUN_0006ABB0`).
/// Source: Steelbound `orchestra/kampagne/LOC_BOTS_VT_WAFFEN_DATEN.md`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VtData {
    pub vt_type: u16,
    pub value: i32,
    pub generation: u8,
}

/// Every VT type of the campaign (type 4, the unused "Dammy", is not one).
pub const VT_DATA: [VtData; 31] = {
    const fn v(vt_type: u16, value: i32, generation: u8) -> VtData {
        VtData { vt_type, value, generation }
    }
    [
        v(0, 10, 1),   // Vitzh
        v(1, 10, 1),   // m-Vitzh
        v(2, 10, 1),   // Vortex
        v(3, 90, 3),   // Juggernaut (round prize)
        v(5, 20, 1),   // Falchion
        v(6, 35, 2),   // Blade
        v(7, 20, 1),   // Decider
        v(8, 20, 1),   // Scare Face
        v(9, 20, 1),   // Scare Face A1
        v(10, 40, 2),  // Prominence M1
        v(11, 60, 2),  // Prominence M2
        v(12, 65, 2),  // Prominence M3
        v(13, 40, 2),  // Scare Face II
        v(14, 45, 2),  // Rapier
        v(15, 85, 3),  // Quasar
        v(16, 50, 2),  // Jaralaccs C
        v(17, 60, 2),  // Jaralaccs NS-R
        v(18, 45, 2),  // Jaralaccs N
        v(19, 70, 3),  // Regal Dress N
        v(20, 70, 3),  // Regal Dress A
        v(21, 65, 2),  // Behemoth
        v(22, 40, 2),  // Maelstrom
        v(23, 45, 2),  // Sheepdog
        v(24, 55, 2),  // Garpike
        v(25, 60, 2),  // Siegeszug
        v(26, 16, 1),  // Colt Executive
        v(27, 14, 1),  // Colt
        v(28, 70, 2),  // Jaralaccs Macabre
        v(29, 100, 3), // Earth Shaker (round prize)
        v(30, 30, 2),  // Yellow Jacket
        v(31, 15, 1),  // Decider Volcanic
    ]
};

/// Round prizes: never for bots (§2.1).
pub const ROUND_PRIZES: [u16; 2] = [3, 29];

/// Game data of a VT type.
pub fn vt_data(vt_type: u16) -> Option<VtData> {
    VT_DATA.iter().copied().find(|v| v.vt_type == vt_type)
}

// ---- Weights (§12.3) -------------------------------------------------------

/// Days of sorties that give the weights (§12.3).
pub const WEIGHT_DAYS: i64 = 7;
/// Smallest weight of a released Gen-1 type (§12.3: "at least 5 %").
pub const MIN_WEIGHT_GEN1: f64 = 0.05;
/// Smallest weight of any other released type. The concept names only the
/// Gen-1 floor; without a floor a type nobody flew would have weight 0
/// (ln 0) and could never be picked, which can break the balance. Open
/// question for the concept (report W823).
pub const MIN_WEIGHT_OTHER: f64 = 0.01;

/// Weights of the candidate types of a side: share of each type in the
/// sorties of the side's players (`counts`, every type the side flew), with
/// the floors above; no sorties = equal weights.
pub fn weights(candidates: &[VtData], counts: &HashMap<u16, u32>) -> HashMap<u16, f64> {
    let total: u64 = counts.values().map(|&c| u64::from(c)).sum();
    candidates
        .iter()
        .map(|c| {
            let w = if total == 0 {
                1.0 / candidates.len() as f64
            } else {
                let share = f64::from(counts.get(&c.vt_type).copied().unwrap_or(0)) / total as f64;
                share.max(if c.generation == 1 { MIN_WEIGHT_GEN1 } else { MIN_WEIGHT_OTHER })
            };
            (c.vt_type, w)
        })
        .collect()
}

// ---- Request and plan ------------------------------------------------------

/// Side of a campaign lobby (the Jaralaccs fight for one of these).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanSide {
    Hsd,
    Prf,
    Rb,
}

impl PlanSide {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanSide::Hsd => "hsd",
            PlanSide::Prf => "prf",
            PlanSide::Rb => "rb",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "hsd" => Some(PlanSide::Hsd),
            "prf" => Some(PlanSide::Prf),
            "rb" => Some(PlanSide::Rb),
            _ => None,
        }
    }
}

/// A player of the lobby with the VT type picked for the battle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanHuman {
    pub player_id: Uuid,
    pub vt_type: u16,
}

/// One side of the lobby.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanSideRequest {
    pub side: PlanSide,
    pub humans: Vec<PlanHuman>,
    /// Free places of this side, filled with bots.
    pub bot_slots: u8,
}

/// The host's request (`bot_plan_req`).
#[derive(Debug, Clone, PartialEq)]
pub struct BotPlanRequest {
    pub turn: u16,
    pub sides: [PlanSideRequest; 2],
}

/// Fewest and most members of a side in a campaign battle (§2: at least 3
/// per side; the game has at most 5 per side).
pub const SIDE_MIN: usize = 3;
pub const SIDE_MAX: usize = 5;

/// A catalog entry: VT type of a side and the turn it is released in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CatalogEntry {
    pub vt_type: u16,
    pub side: PlanSide,
    pub release_turn: u16,
}

/// Everything a plan is computed from (stored with the plan).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanInput {
    pub request: BotPlanRequest,
    /// Elo of the players (missing = veteran).
    pub elo: HashMap<Uuid, f64>,
    /// Catalog of the campaign (all sides).
    pub catalog: Vec<CatalogEntry>,
    /// Sorties per VT type of the players of each side (same order as
    /// `request.sides`), for the weights.
    pub sorties: [HashMap<u16, u32>; 2],
    /// W852: the combat values per VT type in use when the plan was asked for
    /// (None: the start values of the table; unused without `[vt_combat]`).
    pub combat: Option<CombatValues>,
}

/// Result for one side.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanSideResult {
    /// W852: the faction of this side (the request's pairing: side 0 the
    /// host's side, side 1 its opponent), sent to the host with the plan.
    pub side: PlanSide,
    /// VT type of every bot (sorted by value, then type).
    pub bot_vts: Vec<u16>,
    /// Strength of the bots 0..300 (None without bots).
    pub bot_strength: Option<u16>,
    /// Sum of the VT values of the side (players and bots).
    pub vt_sum: i32,
    /// Team strength (mean Elo of players and bots).
    pub team_elo: f64,
}

/// The plan (`bot_plan_resp`).
#[derive(Debug, Clone, PartialEq)]
pub struct BotPlan {
    pub plan_id: Uuid,
    /// Version of the strength table the plan was computed with.
    pub table_version: String,
    pub turn: u16,
    pub sides: [PlanSideResult; 2],
    /// Predicted win chance of side 0.
    pub win_chance: f64,
    /// A side with bots sits at strength 0 or 300, or at its floor
    /// `min_strength_vs_humans` against players (W978) while the win chance
    /// stays beyond the plan tolerance: the plan could not go further
    /// (calibration report K19).
    pub at_limit: bool,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BotPlanError {
    #[error("bot plan: {0}")]
    Invalid(&'static str),
    #[error("bot plan: turn {0} is not the campaign turn {1}")]
    TurnMismatch(u16, u16),
    #[error("bot plan: strength table {0} is not the loaded table {1}")]
    #[cfg(test)]
    TableVersion(String, String),
    #[error("bot plan: no such plan")]
    #[cfg(test)]
    NotFound,
    /// W923: bot fill is switched off for this campaign (admin page): no
    /// plan, and no bots in the battle.
    #[error("bot plan: bot fill is off in this campaign")]
    BotFillOff,
    /// W977b: another plan is being computed and this one waited
    /// [`COMPUTE_WAIT`] for its turn (the host asks again).
    #[error("bot plan: busy")]
    Busy,
    /// W977b: a lobby request of the host that arrived before his start
    /// request was served: it does not replace the start plan.
    #[error("bot plan: older than the host's start request")]
    Stale,
    #[error("bot plan: database: {0}")]
    Db(String),
}

impl From<sqlx::Error> for BotPlanError {
    fn from(e: sqlx::Error) -> Self {
        BotPlanError::Db(e.to_string())
    }
}

/// Check a request: two different sides, 3..5 members each, at most 5 bots,
/// at least one player, each player once, known VT types.
pub fn check_request(req: &BotPlanRequest) -> Result<(), BotPlanError> {
    let bad = |m| Err(BotPlanError::Invalid(m));
    if req.turn == 0 {
        return bad("turn 0");
    }
    if req.sides[0].side == req.sides[1].side {
        return bad("both sides are the same");
    }
    let mut seen = HashSet::new();
    for s in &req.sides {
        let n = s.humans.len() + usize::from(s.bot_slots);
        if !(SIDE_MIN..=SIDE_MAX).contains(&n) {
            return bad("a side needs 3 to 5 members");
        }
        for h in &s.humans {
            if !seen.insert(h.player_id) {
                return bad("a player appears twice");
            }
            if vt_data(h.vt_type).is_none() {
                return bad("unknown VT type");
            }
        }
    }
    if seen.is_empty() {
        return bad("no player in the lobby");
    }
    Ok(())
}

// ---- Deterministic draw from the plan id ----------------------------------

/// SplitMix64, seeded from the plan id: the only randomness of a plan.
struct PlanRng(u64);

impl PlanRng {
    fn new(plan_id: Uuid) -> Self {
        let (hi, lo) = plan_id.as_u64_pair();
        Self(hi ^ lo.rotate_left(32))
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

// ---- VT choice (§2.1, §12.3; W852) -------------------------------------------

/// Scores closer than this are equal.
const EPS: f64 = 1e-9;

/// Candidate types of a side: of the side's catalog (no Jaralaccs), released
/// by `turn`, not a round prize. Sorted by value, then type. W852: no longer
/// capped at the strongest player VT of the lobby (§2.1 before 12.12.2026):
/// the choice takes the cheapest lineup that reaches the strength, so a bot
/// flies a VT above the players' only when the strength needs it.
pub fn candidates(catalog: &[CatalogEntry], side: PlanSide, turn: u16) -> Vec<VtData> {
    let mut released: Vec<VtData> = catalog
        .iter()
        .filter(|c| c.side == side && c.release_turn <= turn && !ROUND_PRIZES.contains(&c.vt_type))
        .filter_map(|c| vt_data(c.vt_type))
        .collect();
    released.sort_by_key(|v| (v.value, v.vt_type));
    released.dedup_by_key(|v| v.vt_type);
    released
}

/// The bot lineups of one side with the same cost and the same strength:
/// Gen-3 VTs, value sum and combat sum of the bots.
#[derive(Debug, Clone)]
struct SideGroup {
    gen3: u32,
    value: i32,
    combat: f64,
    /// Smallest weight term (-sum ln weight, §12.3) in the group, and the
    /// lineups with it (enumeration order).
    weight: f64,
    combos: Vec<Vec<VtData>>,
}

/// Every lineup of `bots` places from `cands` (multisets), grouped by cost
/// and combat sum (W852). Deterministic order (by the group key).
fn side_groups(
    cands: &[VtData],
    weights: &HashMap<u16, f64>,
    bots: usize,
    values: Option<&CombatValues>,
) -> Vec<SideGroup> {
    let mut groups: BTreeMap<(u32, i32, i64), SideGroup> = BTreeMap::new();
    if bots == 0 {
        return vec![SideGroup { gen3: 0, value: 0, combat: 0.0, weight: 0.0, combos: vec![Vec::new()] }];
    }
    let mut idx = vec![0usize; bots];
    loop {
        let combo: Vec<VtData> = idx.iter().map(|&i| cands[i]).collect();
        let gen3 = combo.iter().filter(|v| v.generation >= 3).count() as u32;
        let value: i32 = combo.iter().map(|v| v.value).sum();
        let combat: f64 = values.map_or(0.0, |c| combo.iter().map(|v| c.get(v.vt_type)).sum());
        let weight: f64 = -combo.iter().map(|v| weights[&v.vt_type].ln()).sum::<f64>();
        let key = (gen3, value, (combat * 1e6).round() as i64);
        match groups.get_mut(&key) {
            None => {
                groups.insert(key, SideGroup { gen3, value, combat, weight, combos: vec![combo] });
            }
            Some(g) if weight < g.weight - EPS => {
                g.weight = weight;
                g.combos = vec![combo];
            }
            Some(g) if weight <= g.weight + EPS => g.combos.push(combo),
            Some(_) => {}
        }
        // Next non-decreasing index sequence (multisets in canonical order).
        let mut k = bots;
        loop {
            if k == 0 {
                return groups.into_values().collect();
            }
            k -= 1;
            if idx[k] + 1 < cands.len() {
                let v = idx[k] + 1;
                for j in idx.iter_mut().skip(k) {
                    *j = v;
                }
                break;
            }
        }
    }
}

// ---- Strength (§12.2) ------------------------------------------------------

/// Distance of a win chance from 50 % beyond the tolerance of the table
/// (W841), in 0.1 percentage points (0 = within the tolerance).
fn off_of(table: &StrengthTable, p: f64) -> i64 {
    off_beyond(p, table.plan_tolerance_pp)
}

/// Distance of a win chance from 50 % beyond `tolerance_pp`, in 0.1
/// percentage points (0 = within it).
fn off_beyond(p: f64, tolerance_pp: f64) -> i64 {
    (((p - 0.5).abs() * 100.0 - tolerance_pp).max(0.0) * 10.0).round() as i64
}

/// Lowest strength of side `i`'s bots (W978): the table's
/// `min_strength_vs_humans` when the opposing side has players, else 0.
fn side_floor(table: &StrengthTable, humans: [&[f64]; 2], i: usize) -> u16 {
    table.floor(!humans[1 - i].is_empty())
}

/// The strengths the plan may give each side (§12.2, W978): `None` alone
/// for a side without bots, else the grid from the side's floor
/// ([`side_floor`]) to 300. The one grid of [`strength_differences`] (the
/// VT choice) and [`choose_strength`], so both see the same pairs.
fn side_grids(table: &StrengthTable, humans: [&[f64]; 2], bots: [u8; 2]) -> [Vec<Option<u16>>; 2] {
    std::array::from_fn(|i| {
        if bots[i] == 0 { vec![None] } else { StrengthTable::grid_from(side_floor(table, humans, i)).map(Some).collect() }
    })
}

/// Team strengths of both sides for every pair of bot strengths of the
/// sides' grids ([`side_grids`]): (team 0 - team 1, sorted).
fn strength_differences(table: &StrengthTable, humans: [&[f64]; 2], bots: [u8; 2]) -> Vec<f64> {
    let elo = |s: Option<u16>| s.map_or(0.0, |s| table.elo(s));
    let [ga, gb] = side_grids(table, humans, bots);
    let mut d: Vec<f64> = Vec::with_capacity(ga.len() * gb.len());
    for &sa in &ga {
        for &sb in &gb {
            d.push(rating::team_strength(humans[0], bots[0], elo(sa)) - rating::team_strength(humans[1], bots[1], elo(sb)));
        }
    }
    d.sort_by(f64::total_cmp);
    d
}

/// The smallest distance from 50 % any strength pair reaches with VT part
/// `x`, beyond the VT tolerance (W865) and beyond the plan tolerance (W841):
/// the win chance is monotone and symmetric in D, so it is the team
/// difference nearest to -x (both distances grow with |p - 50 %|).
fn best_off(table: &StrengthTable, diffs: &[f64], x: f64) -> (i64, i64) {
    let i = diffs.partition_point(|&d| d + x < 0.0);
    [i.checked_sub(1), (i < diffs.len()).then_some(i)]
        .into_iter()
        .flatten()
        .map(|j| {
            let p = win_chance(diffs[j] + x);
            (off_beyond(p, table.vt_tolerance_pp), off_of(table, p))
        })
        .min()
        .unwrap_or((i64::MAX, i64::MAX))
}

/// The strength pair chosen for VT part `x`: smallest distance from 50 %
/// beyond the tolerance, then the bots nearest to the players' Elo mean.
struct StrengthChoice {
    strength: [Option<u16>; 2],
    win_chance: f64,
    team: [f64; 2],
    off: i64,
    near: f64,
}

/// Bot strength per side (§12.2) for a VT part `x` of D, from the sides'
/// grids ([`side_grids`], W978).
fn choose_strength(table: &StrengthTable, humans: [&[f64]; 2], bots: [u8; 2], x: f64) -> StrengthChoice {
    let all: Vec<f64> = humans[0].iter().chain(humans[1].iter()).copied().collect();
    let h_mean = all.iter().sum::<f64>() / all.len().max(1) as f64;
    let [ga, gb] = side_grids(table, humans, bots);
    let mut best: Option<StrengthChoice> = None;
    for &sa in &ga {
        let ea = sa.map_or(0.0, |s| table.elo(s));
        for &sb in &gb {
            let eb = sb.map_or(0.0, |s| table.elo(s));
            let t0 = rating::team_strength(humans[0], bots[0], ea);
            let t1 = rating::team_strength(humans[1], bots[1], eb);
            let p = win_chance(t0 - t1 + x);
            // §12.2 with the tolerance of the table (W841): a win chance within
            // `plan_tolerance_pp` of 50 % counts as exact, beyond it the excess
            // counts to 0.1 percentage points (tolerance 0 = the rule before W841).
            let off = off_of(table, p);
            let near = ((ea - h_mean).abs() * f64::from(bots[0]) + (eb - h_mean).abs() * f64::from(bots[1]))
                / f64::from((bots[0] + bots[1]).max(1));
            if best.as_ref().is_none_or(|b| off < b.off || (off == b.off && near < b.near)) {
                best = Some(StrengthChoice { strength: [sa, sb], win_chance: p, team: [t0, t1], off, near });
            }
        }
    }
    best.expect("grid is never empty")
}

// ---- The plan --------------------------------------------------------------

/// Bot VTs and bot strengths of both sides together (W852, §2.1/§12.2/§12.3):
/// every pair of lineups is tried; the order of the choice is
/// 1. the win chance the bot strengths can reach, beyond the VT tolerance
///    (W865, `vt_tolerance_pp`, 2 pp; 0 = within it),
/// 2. fewest Gen-3 bot VTs (a Gen 3 only when nothing without it comes within
///    the VT tolerance: user wish "rather cheap, efficient models", W865),
/// 2a. the win chance beyond the plan tolerance (W841, 0.5 pp): the lineups
///    that reach the strength,
/// 3. smallest value sum of the bot VTs (a cheap bot VT gives the enemy fewer
///    points and costs its side less when it falls),
/// 4. what the side flies (-sum ln weight, §12.3),
/// 5. bots nearest to the players' Elo mean (§12.2),
/// 6. a draw from the plan id.
/// A weak Gen 2 has a combat value below Gen 1 (W828) and costs more, so it
/// never comes as a reinforcement; it can only make a side weaker where the
/// strengths alone cannot.
fn choose(
    input: &PlanInput,
    table: &StrengthTable,
    elos: [&[f64]; 2],
    values: Option<&CombatValues>,
    rng: &mut PlanRng,
) -> Result<([Vec<VtData>; 2], StrengthChoice), BotPlanError> {
    let req = &input.request;
    let mut groups: Vec<Vec<SideGroup>> = Vec::with_capacity(2);
    for (i, s) in req.sides.iter().enumerate() {
        let bots = usize::from(s.bot_slots);
        let cands = if bots == 0 { Vec::new() } else { candidates(&input.catalog, s.side, req.turn) };
        if bots > 0 && cands.is_empty() {
            return Err(BotPlanError::Invalid("a side with bots has no released VT"));
        }
        let w = weights(&cands, &input.sorties[i]);
        groups.push(side_groups(&cands, &w, bots, values));
    }
    let bots = [req.sides[0].bot_slots, req.sides[1].bot_slots];
    let size = (req.sides.iter().map(|s| s.humans.len() + usize::from(s.bot_slots)).sum::<usize>()) as f64 / 2.0;
    let human_value: [i32; 2] =
        std::array::from_fn(|i| req.sides[i].humans.iter().map(|h| vt_data(h.vt_type).map_or(0, |v| v.value)).sum());
    let human_combat: [f64; 2] = std::array::from_fn(|i| values.map_or(0.0, |c| req.sides[i].humans.iter().map(|h| c.get(h.vt_type)).sum()));
    // The VT part of D for a pair of lineups: combat values (W852) or c x value (W840).
    let x_of = |a: &SideGroup, b: &SideGroup| -> f64 {
        match values {
            Some(_) if size > 0.0 => (human_combat[0] + a.combat - human_combat[1] - b.combat) / size,
            Some(_) => 0.0,
            None => rating::vt_term(table.vt_factor, table.vt_diff_cap, [human_value[0] + a.value, human_value[1] + b.value], size),
        }
    };
    let diffs = strength_differences(table, elos, bots);
    type Key = (i64, u32, i64, i32);
    let mut best: Option<(Key, f64)> = None;
    let mut tied: Vec<(usize, usize)> = Vec::new();
    for (a, ga) in groups[0].iter().enumerate() {
        for (b, gb) in groups[1].iter().enumerate() {
            let (wide, narrow) = best_off(table, &diffs, x_of(ga, gb));
            let key: Key = (wide, ga.gen3 + gb.gen3, narrow, ga.value + gb.value);
            let w = ga.weight + gb.weight;
            match &best {
                Some((k, bw)) if key > *k || (key == *k && w > *bw + EPS) => {}
                Some((k, bw)) if key == *k && w >= *bw - EPS => tied.push((a, b)),
                _ => {
                    best = Some((key, w));
                    tied.clear();
                    tied.push((a, b));
                }
            }
        }
    }
    // Among the tied pairs of lineups: the bots nearest to the players, then a draw.
    let mut near_best = f64::INFINITY;
    let mut chosen: Vec<(usize, usize, StrengthChoice)> = Vec::new();
    for (a, b) in tied {
        let sc = choose_strength(table, elos, bots, x_of(&groups[0][a], &groups[1][b]));
        if sc.near < near_best - EPS {
            near_best = sc.near;
            chosen.clear();
            chosen.push((a, b, sc));
        } else if sc.near <= near_best + EPS {
            chosen.push((a, b, sc));
        }
    }
    let mut pick: Vec<(usize, usize, usize)> = Vec::new();
    for (k, (a, b, _)) in chosen.iter().enumerate() {
        for ca in 0..groups[0][*a].combos.len() {
            for cb in 0..groups[1][*b].combos.len() {
                pick.push((k, ca, cb));
            }
        }
    }
    let (k, ca, cb) = pick[if pick.len() > 1 { rng.below(pick.len()) } else { 0 }];
    let (a, b, sc) = chosen.swap_remove(k);
    Ok(([groups[0][a].combos[ca].clone(), groups[1][b].combos[cb].clone()], sc))
}

/// The plan: a pure function of the input, the strength table and the plan id.
pub fn compute_plan(input: &PlanInput, table: &StrengthTable, plan_id: Uuid) -> Result<BotPlan, BotPlanError> {
    check_request(&input.request)?;
    let req = &input.request;
    let mut rng = PlanRng::new(plan_id);
    let veteran = table.veteran();
    // Elo to 0.001: the stored input (JSON) gives back exactly the same plan.
    let milli = |e: f64| (e * 1000.0).round() / 1000.0;
    let elos: Vec<Vec<f64>> = req
        .sides
        .iter()
        .map(|s| s.humans.iter().map(|h| milli(input.elo.get(&h.player_id).copied().unwrap_or(veteran))).collect())
        .collect();
    // W852: the combat values the plan was asked with (stored with the input),
    // else the start values of the table; none without `[vt_combat]`.
    let values: Option<CombatValues> = table.vt_combat.as_ref().map(|_| match &input.combat {
        Some(c) => c.clone(),
        None => table.combat_seeds().expect("table has vt_combat"),
    });
    let (vts, sc) = choose(input, table, [&elos[0], &elos[1]], values.as_ref(), &mut rng)?;
    let vt_sums: [i32; 2] = std::array::from_fn(|i| {
        req.sides[i].humans.iter().map(|h| vt_data(h.vt_type).map_or(0, |v| v.value)).sum::<i32>()
            + vts[i].iter().map(|v| v.value).sum::<i32>()
    });
    // At the limit: a bot side at strength 0 or 300 (K19), or at the floor
    // `min_strength_vs_humans` (W978) while the plan stays beyond the plan
    // tolerance: the floor held the bots up. Bots at the floor of a fair plan
    // are the usual choice against unrated players (veteran Elo = strength
    // 100, nearest to the players' mean), not a limit (review W978, SOLL 1).
    let at_limit = (0..2).any(|i| {
        sc.strength[i].is_some_and(|s| {
            s == super::bot_strength::STRENGTH_MIN
                || s == super::bot_strength::STRENGTH_MAX
                || (sc.off > 0 && s == side_floor(table, [elos[0].as_slice(), elos[1].as_slice()], i))
        })
    });
    let side = |i: usize| PlanSideResult {
        side: req.sides[i].side,
        bot_vts: vts[i].iter().map(|v| v.vt_type).collect(),
        bot_strength: sc.strength[i],
        vt_sum: vt_sums[i],
        team_elo: sc.team[i],
    };
    Ok(BotPlan {
        plan_id,
        table_version: table.version.clone(),
        turn: req.turn,
        sides: [side(0), side(1)],
        win_chance: sc.win_chance,
        at_limit,
    })
}

// ---- Storage (battle_plan) -------------------------------------------------

/// The stored input of a plan (JSON). Contains the players' Elo: never
/// exported, admin data only.
pub fn input_to_json(input: &PlanInput) -> Value {
    let sides: Vec<Value> = input
        .request
        .sides
        .iter()
        .zip(&input.sorties)
        .map(|(s, sorties)| {
            let mut sorties: Vec<(u16, u32)> = sorties.iter().map(|(&t, &n)| (t, n)).collect();
            sorties.sort();
            json!({
                "side": s.side.as_str(),
                "bot_slots": s.bot_slots,
                "humans": s.humans.iter().map(|h| json!({
                    "player_id": h.player_id.to_string(),
                    "vt": h.vt_type,
                    "elo": input.elo.get(&h.player_id),
                })).collect::<Vec<_>>(),
                "sorties": sorties.iter().map(|(t, n)| json!([t, n])).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut catalog: Vec<(u16, &str, u16)> =
        input.catalog.iter().map(|c| (c.vt_type, c.side.as_str(), c.release_turn)).collect();
    catalog.sort();
    let mut v = json!({
        "turn": input.request.turn,
        "sides": sides,
        "catalog": catalog.iter().map(|(t, s, r)| json!([t, s, r])).collect::<Vec<_>>(),
    });
    // W852: the combat values in use (admin data like the Elo, never exported).
    if let Some(c) = &input.combat {
        v["vt_combat"] = json!({
            "version": c.version,
            "values": c.values.iter().enumerate().map(|(t, x)| json!([t, x])).collect::<Vec<_>>(),
        });
    }
    v
}

/// Read a stored input back.
pub fn input_from_json(v: &Value) -> Option<PlanInput> {
    let u16_of = |v: &Value| v.as_u64().and_then(|x| u16::try_from(x).ok());
    let turn = u16_of(v.get("turn")?)?;
    let mut elo = HashMap::new();
    let mut sides = Vec::new();
    let mut sorties = Vec::new();
    for s in v.get("sides")?.as_array()? {
        let side = PlanSide::parse(s.get("side")?.as_str()?)?;
        let bot_slots = u8::try_from(s.get("bot_slots")?.as_u64()?).ok()?;
        let mut humans = Vec::new();
        for h in s.get("humans")?.as_array()? {
            let player_id = Uuid::parse_str(h.get("player_id")?.as_str()?).ok()?;
            if let Some(e) = h.get("elo").and_then(|e| e.as_f64()) {
                elo.insert(player_id, e);
            }
            humans.push(PlanHuman { player_id, vt_type: u16_of(h.get("vt")?)? });
        }
        let mut counts = HashMap::new();
        for p in s.get("sorties")?.as_array()? {
            counts.insert(u16_of(p.get(0)?)?, u32::try_from(p.get(1)?.as_u64()?).ok()?);
        }
        sides.push(PlanSideRequest { side, humans, bot_slots });
        sorties.push(counts);
    }
    let mut catalog = Vec::new();
    for c in v.get("catalog")?.as_array()? {
        catalog.push(CatalogEntry {
            vt_type: u16_of(c.get(0)?)?,
            side: PlanSide::parse(c.get(1)?.as_str()?)?,
            release_turn: u16_of(c.get(2)?)?,
        });
    }
    let sides: [PlanSideRequest; 2] = sides.try_into().ok()?;
    let sorties: [HashMap<u16, u32>; 2] = sorties.try_into().ok()?;
    let combat = match v.get("vt_combat") {
        None => None,
        Some(c) => {
            let mut values = [0.0; VT_SLOTS];
            for row in c.get("values")?.as_array()? {
                let t = usize::try_from(row.get(0)?.as_u64()?).ok().filter(|&t| t < VT_SLOTS)?;
                values[t] = row.get(1)?.as_f64()?;
            }
            Some(CombatValues { version: c.get("version")?.as_str()?.to_owned(), values })
        }
    };
    Some(PlanInput { request: BotPlanRequest { turn, sides }, elo, catalog, sorties, combat })
}

/// The plan as JSON (stored, and the content of `bot_plan_resp`).
/// W977b: a stored plan (`battle_plan.plan`, [`plan_to_json`]) read back.
/// The open plan of the same lobby shape is handed out from its row instead
/// of being computed again (a repeat costs a lookup, not a computation).
pub fn plan_from_json(v: &Value) -> Option<BotPlan> {
    let sides: Vec<PlanSideResult> = v
        .get("sides")?
        .as_array()?
        .iter()
        .map(|s| {
            Some(PlanSideResult {
                side: PlanSide::parse(s.get("side")?.as_str()?)?,
                bot_vts: s.get("bot_vts")?.as_array()?.iter().map(|x| x.as_u64().and_then(|t| u16::try_from(t).ok())).collect::<Option<Vec<u16>>>()?,
                bot_strength: match s.get("bot_strength")? {
                    Value::Null => None,
                    x => Some(u16::try_from(x.as_u64()?).ok()?),
                },
                vt_sum: i32::try_from(s.get("vt_sum")?.as_i64()?).ok()?,
                team_elo: s.get("team_elo")?.as_f64()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(BotPlan {
        plan_id: v.get("plan_id")?.as_str()?.parse().ok()?,
        table_version: v.get("table_version")?.as_str()?.to_owned(),
        turn: u16::try_from(v.get("turn")?.as_u64()?).ok()?,
        sides: sides.try_into().ok()?,
        win_chance: v.get("win_chance")?.as_f64()?,
        at_limit: v.get("at_limit")?.as_bool()?,
    })
}

/// W977b: a new plan (its reads, its computation and its row) is made one at
/// a time per server: one plan of 9 bots costs about 100 ms of CPU (release,
/// `FORK.md` "Bot plan limits (W977b)") plus its reads (catalog, sorties,
/// ratings, combat values). The computation runs on the blocking pool, never
/// on the gateway's async workers. A new plan waits at most this long for its
/// turn, then the host gets "unavailable" and asks again.
pub const COMPUTE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
static NEW_PLAN_SLOT: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(1)));

async fn new_plan_slot() -> Result<tokio::sync::OwnedSemaphorePermit, BotPlanError> {
    let slot = tokio::time::timeout(COMPUTE_WAIT, NEW_PLAN_SLOT.clone().acquire_owned()).await;
    slot.map_err(|_| BotPlanError::Busy)?.map_err(|_| BotPlanError::Busy)
}

/// Compute on the blocking pool. The slot travels with the computation: a
/// request whose session ends meanwhile cannot free it while the CPU is still
/// busy (security review W977b S2).
async fn compute_with_slot(
    input: PlanInput,
    table: &StrengthTable,
    plan_id: Uuid,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<(BotPlan, tokio::sync::OwnedSemaphorePermit), BotPlanError> {
    let table = table.clone();
    let (plan, slot) = tokio::task::spawn_blocking(move || (compute_plan(&input, &table, plan_id), slot))
        .await
        .map_err(|_| BotPlanError::Busy)?;
    Ok((plan?, slot))
}

/// W977b (security review S1): one planning per host at a time. A request the
/// host gave up on (3 s without answer, or replaced at the mission start)
/// still runs to its end on the server; serialized, the next request of the
/// host finds its plan (same shape: handed out again) instead of racing it,
/// so no late request supersedes a plan the host was given meanwhile.
/// What the planning of one host remembers.
#[derive(Default)]
pub(super) struct HostPlanning {
    /// When the host's last start request was served (W977b).
    last_start: Option<std::time::Instant>,
}

type HostLocks = HashMap<Uuid, std::sync::Arc<tokio::sync::Mutex<HostPlanning>>>;

async fn host_planning(host: Uuid) -> tokio::sync::OwnedMutexGuard<HostPlanning> {
    static LOCKS: std::sync::LazyLock<std::sync::Mutex<HostLocks>> = std::sync::LazyLock::new(Default::default);
    let lock = {
        let mut m = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() > 1024 {
            prune_host_locks(&mut m);
        }
        m.entry(host).or_default().clone()
    };
    lock.lock_owned().await
}

/// Drop idle hosts: keep every host someone holds (a planning, or a lock
/// cloned but not yet locked - delta review W977b SOLL 2: else a second lock
/// for the same host) and hosts with a start request in the last 10 minutes.
pub(super) fn prune_host_locks(m: &mut HostLocks) {
    m.retain(|_, l| {
        std::sync::Arc::strong_count(l) > 1
            || l.try_lock().map_or(true, |g| g.last_start.is_some_and(|t| t.elapsed().as_secs() < 600))
    });
}

pub fn plan_to_json(plan: &BotPlan) -> Value {
    json!({
        "plan_id": plan.plan_id.to_string(),
        "table_version": plan.table_version,
        "turn": plan.turn,
        "win_chance": plan.win_chance,
        "at_limit": plan.at_limit,
        "sides": plan.sides.iter().map(|s| json!({
            "side": s.side.as_str(),
            "bot_vts": s.bot_vts,
            "bot_strength": s.bot_strength,
            "vt_sum": s.vt_sum,
            "team_elo": s.team_elo,
        })).collect::<Vec<_>>(),
    })
}

/// Catalog of the campaign: the shop (type, side, turn of release), sides
/// HSD/PRF/RB. W829: under the campaign rules the turn of release is the one
/// of K06 (`economy::release_turn`: class, side and catalog turn; round
/// prizes never), the same release the shop sells by; without them the
/// upstream `shop.turn`.
pub async fn load_catalog(campaign: &PgPool, rules: super::economy::SteelboundRules) -> Result<Vec<CatalogEntry>, sqlx::Error> {
    use super::economy::{VtClass, release_turn};
    use crate::client::Faction;
    let rows: Vec<(i16, Faction, i16, Option<String>)> = sqlx::query_as(
        "SELECT \"type\", faction, turn, class FROM shop WHERE faction IN ('hsd', 'prf', 'rb') ORDER BY \"type\"",
    )
    .fetch_all(campaign)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(t, f, catalog_turn, class)| {
            let release = if rules.enabled {
                release_turn(VtClass::from_db(class.as_deref()?)?, f, catalog_turn)?
            } else {
                catalog_turn
            };
            Some(CatalogEntry {
                vt_type: u16::try_from(t).ok()?,
                side: PlanSide::parse(super::checks::faction_text(f))?,
                release_turn: u16::try_from(release).ok()?,
            })
        })
        .collect())
}

/// Current round and turn of the campaign and the start of the turn (end of
/// the previous turn in `settings`, if there is one).
pub async fn current_turn(campaign: &PgPool) -> Result<(i16, i16, Option<DateTime<Utc>>), sqlx::Error> {
    let (round, turn): (i16, i16) =
        sqlx::query_as("SELECT round, turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(campaign).await?;
    let start: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT \"period\" FROM settings WHERE (round, turn) < ($1, $2) ORDER BY round DESC, turn DESC LIMIT 1",
    )
    .bind(round)
    .bind(turn)
    .fetch_optional(campaign)
    .await?;
    Ok((round, turn, start))
}

/// Sorties per VT type of the players of a side since `since` (`battle_vt`).
pub async fn load_sorties(campaign: &PgPool, side: PlanSide, since: DateTime<Utc>) -> Result<HashMap<u16, u32>, sqlx::Error> {
    let rows: Vec<(i16, i64)> = sqlx::query_as(
        "SELECT vt_type, count(*) FROM battle_vt WHERE faction::text = $1 AND sortied_at >= $2 GROUP BY vt_type",
    )
    .bind(side.as_str())
    .bind(since)
    .fetch_all(campaign)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(t, n)| Some((u16::try_from(t).ok()?, u32::try_from(n).ok()?)))
        .collect())
}

/// Start of the weight window: 7 days back, but not before the turn began
/// (at the start of a turn the weights are equal, §12.3).
pub fn weight_since(now: DateTime<Utc>, turn_start: Option<DateTime<Utc>>) -> DateTime<Utc> {
    let week = now - Duration::days(WEIGHT_DAYS);
    turn_start.map_or(week, |t| t.max(week))
}

/// Handler of `bot_plan_req` (K16): check the request against the campaign
/// turn, gather the input (catalog, sorties of the last 7 days of this turn,
/// players' Elo), compute the plan with a new plan id and store it in
/// `battle_plan`. `host` is the player who asked (by value, may be None in
/// tests).
#[cfg(test)]
pub async fn bot_plan(
    campaign: &PgPool,
    core: &PgPool,
    table: &StrengthTable,
    host: Option<Uuid>,
    req: &BotPlanRequest,
) -> Result<BotPlan, BotPlanError> {
    bot_plan_linked(campaign, core, table, host, req, None).await
}

/// W923: whether the campaign fills free places with bots
/// (`campaign_option.bot_fill`, `sql/fork/base_0100.sql`, set on the admin
/// page). A missing row is the default: on.
pub async fn bot_fill_enabled(campaign: &PgPool) -> Result<bool, sqlx::Error> {
    let v: Option<bool> = sqlx::query_scalar("SELECT bot_fill FROM campaign_option WHERE one").fetch_optional(campaign).await?;
    Ok(v.unwrap_or(true))
}

/// W835: how a plan of the extension channel is found again (K17): wire id
/// (low 64 bits of the random plan id, never 0), the key of the request (same
/// host, same lobby shape and map -> same plan while it is open,
/// [`REUSE_SECS`]; W837: the map is part of the key) and the map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanLink {
    pub request_key: String,
    pub map: i16,
}

/// W835 (review M2 and follow-up): a plan stays open this long (the window of
/// its result, `bot_result::RESULT_WINDOW_SECS`); the same lobby shape of the
/// same host in the same turn gets the stored plan again instead of a new
/// draw.
/// W977b: 2 h (was 3 h, the result window): a plan handed out again near
/// the end of its reuse window still has an hour for its mission's result.
pub const REUSE_SECS: i64 = 2 * 3600;

/// The wire id of a plan id: its low 64 bits (random in a v4 uuid).
pub fn wire_id_of(plan_id: Uuid) -> u64 {
    plan_id.as_u64_pair().1
}

/// [`bot_plan`] with the link of the extension channel: an open plan of the
/// same host, turn and lobby shape (request key) from the last
/// [`REUSE_SECS`] without a result and without a battle is handed out again
/// from its stored row (same plan, same wire id; W977b: before, it was
/// recomputed from its stored input). W961: a plan whose
/// battle was already opened (the first report of its mission, whether that
/// battle is scored, unpaired or still open, e.g. the host died or his result
/// was refused) is spent: the next lobby of the same shape gets a new plan,
/// so its battle and bot result do not land on the old battle. Otherwise a
/// new plan is computed and stored with wire id, request key and map.
/// Either way it becomes the host's only open plan of the turn: the others are superseded (they take
/// no result until their shape is asked again).
pub async fn bot_plan_linked(
    campaign: &PgPool,
    core: &PgPool,
    table: &StrengthTable,
    host: Option<Uuid>,
    req: &BotPlanRequest,
    link: Option<&PlanLink>,
) -> Result<BotPlan, BotPlanError> {
    bot_plan_linked_again(campaign, core, table, host, req, link, crate::core_api::ext::PlanAsk::any()).await.map(|(p, _)| p)
}

/// W977b: plan rows kept per host and turn. A new plan of a new lobby shape
/// deletes the host's oldest superseded plans of the turn beyond this many
/// (only plans without a result and without a battle: nothing refers to
/// them). With one plan request per second the rows of a host stay bounded
/// by this number, not by the request rate; a shape asked again after its
/// plan was deleted gets a new plan.
pub const PLANS_KEPT_PER_TURN: i64 = 16;

/// [`bot_plan_linked`], and whether the plan is the open plan of the same
/// lobby shape handed out again (W977b: no new row; true) or a new one.
pub async fn bot_plan_linked_again(
    campaign: &PgPool,
    core: &PgPool,
    table: &StrengthTable,
    host: Option<Uuid>,
    req: &BotPlanRequest,
    link: Option<&PlanLink>,
    ask: crate::core_api::ext::PlanAsk,
) -> Result<(BotPlan, bool), BotPlanError> {
    check_request(req)?;
    // W923: the campaign's bot fill switch (admin page), before anything is
    // read or stored: switched off, no plan is made or handed out again.
    if !bot_fill_enabled(campaign).await? {
        return Err(BotPlanError::BotFillOff);
    }
    let (round, turn, turn_start) = current_turn(campaign).await?;
    if i32::from(req.turn) != i32::from(turn) {
        return Err(BotPlanError::TurnMismatch(req.turn, u16::try_from(turn).unwrap_or(0)));
    }
    let mut planning = match host {
        Some(h) => Some(host_planning(h).await),
        None => None,
    };
    // W977b: the plan of the host's start request is never replaced by a lobby
    // request that arrived before it (and was served after it).
    if !ask.start && planning.as_ref().and_then(|p| p.last_start).is_some_and(|t| t > ask.asked_at) {
        return Err(BotPlanError::Stale);
    }
    let made = plan_or_again(campaign, core, table, host, req, link, (round, turn, turn_start), ask.new_ok).await;
    if ask.start && made.is_ok()
        && let Some(p) = planning.as_mut()
    {
        p.last_start = Some(std::time::Instant::now());
    }
    made
}

/// The open plan of the same shape again, else (`new_ok`, the gateway's
/// new-plan limit) a new plan.
#[allow(clippy::too_many_arguments)]
async fn plan_or_again(
    campaign: &PgPool,
    core: &PgPool,
    table: &StrengthTable,
    host: Option<Uuid>,
    req: &BotPlanRequest,
    link: Option<&PlanLink>,
    (round, turn, turn_start): (i16, i16, Option<DateTime<Utc>>),
    new_ok: bool,
) -> Result<(BotPlan, bool), BotPlanError> {
    if let (Some(h), Some(l)) = (host, link)
        && let Some(plan) = open_plan_again(campaign, table, h, (round, turn), l).await?
    {
        return Ok((plan, true));
    }
    if !new_ok {
        return Err(BotPlanError::Busy);
    }
    let slot = new_plan_slot().await?;
    let input = plan_input(campaign, core, table, req, turn_start).await?;
    let plan_id = new_plan_id(campaign, link.is_some()).await?;
    let stored_input = input_to_json(&input).to_string();
    let (plan, _slot) = compute_with_slot(input, table, plan_id, slot).await?;
    store_plan(campaign, &plan, &stored_input, host, (round, turn), link).await?;
    if let (Some(h), Some(_)) = (host, link) {
        only_open_plan(campaign, h, round, turn, plan.plan_id).await?;
        drop_old_plans(campaign, h, round, turn).await?;
    }
    Ok((plan, false))
}

/// The open plan of the same host, turn and lobby shape (request key) from
/// the last [`REUSE_SECS`] without a result and without a battle, read from
/// its row (W977b: no recomputation) and made the host's only open plan again.
async fn open_plan_again(
    campaign: &PgPool,
    table: &StrengthTable,
    host: Uuid,
    (round, turn): (i16, i16),
    link: &PlanLink,
) -> Result<Option<BotPlan>, BotPlanError> {
    let open: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT p.plan_id, p.table_version, p.plan::text FROM battle_plan p
         WHERE p.host_player_id = $1 AND p.round = $2 AND p.turn = $3 AND p.request_key = $4
           AND p.created_at > now() - make_interval(secs => $5)
           AND NOT EXISTS (SELECT 1 FROM bot_result r WHERE r.plan_id = p.plan_id)
           AND NOT EXISTS (SELECT 1 FROM battle b WHERE b.plan_id = p.plan_id)
         ORDER BY p.created_at DESC LIMIT 1",
    )
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(&link.request_key)
    .bind(REUSE_SECS as f64)
    .fetch_optional(campaign)
    .await?;
    let Some((plan_id, version, plan)) = open else { return Ok(None) };
    let plan = serde_json::from_str::<Value>(&plan).ok().as_ref().and_then(plan_from_json);
    let Some(plan) = plan.filter(|p| version == table.version && p.plan_id == plan_id) else { return Ok(None) };
    only_open_plan(campaign, host, round, turn, plan_id).await?;
    Ok(Some(plan))
}

/// The input of a new plan: the request, the catalog, the sorties of the
/// weight window, the players' Elo and the combat values in use.
async fn plan_input(
    campaign: &PgPool,
    core: &PgPool,
    table: &StrengthTable,
    req: &BotPlanRequest,
    turn_start: Option<DateTime<Utc>>,
) -> Result<PlanInput, BotPlanError> {
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(campaign).await?;
    let since = weight_since(now, turn_start);
    let catalog = load_catalog(campaign, super::checks::config().rules).await?;
    let mut sorties = [HashMap::new(), HashMap::new()];
    for (i, s) in req.sides.iter().enumerate() {
        sorties[i] = load_sorties(campaign, s.side, since).await?;
    }
    let players: Vec<Uuid> = req.sides.iter().flat_map(|s| s.humans.iter().map(|h| h.player_id)).collect();
    let elo = rating::load_ratings(core, &players).await?;
    // W852: the combat values in use (start values overlaid with the tracked ones).
    let combat = match &table.vt_combat {
        Some(cfg) => Some(super::vt_combat::load_values(&mut *core.acquire().await?, cfg).await?),
        None => None,
    };
    Ok(PlanInput { request: req.clone(), elo, catalog, sorties, combat })
}

/// A random (v4) plan id; with a link its low 64 bits are the wire id, never 0.
async fn new_plan_id(campaign: &PgPool, linked: bool) -> Result<Uuid, sqlx::Error> {
    loop {
        let id: Uuid = sqlx::query_scalar("SELECT gen_random_uuid()").fetch_one(campaign).await?;
        if !linked || wire_id_of(id) != 0 {
            return Ok(id);
        }
    }
}

/// Store a new plan with its input (and, linked, wire id, request key, map).
async fn store_plan(
    campaign: &PgPool,
    plan: &BotPlan,
    stored_input: &str,
    host: Option<Uuid>,
    (round, turn): (i16, i16),
    link: Option<&PlanLink>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO battle_plan (plan_id, created_at, host_player_id, round, turn, table_version, win_chance, at_limit,
                                  input, plan, wire_id, request_key, \"map\")
         VALUES ($1, now(), $2, $3, $4, $5, $6, $7, $8::jsonb, $9::jsonb, $10, $11, $12)",
    )
    .bind(plan.plan_id)
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(&plan.table_version)
    .bind(plan.win_chance)
    .bind(plan.at_limit)
    .bind(stored_input)
    .bind(plan_to_json(plan).to_string())
    .bind(link.map(|_| wire_id_of(plan.plan_id) as i64))
    .bind(link.map(|l| l.request_key.clone()))
    .bind(link.map(|l| l.map))
    .execute(campaign)
    .await?;
    Ok(())
}

/// W977b: delete the host's superseded plans of (round, turn) beyond the
/// newest [`PLANS_KEPT_PER_TURN`] rows, if nothing refers to them (no
/// result, no battle). Open plans and plans with a result or battle stay.
async fn drop_old_plans(campaign: &PgPool, host: Uuid, round: i16, turn: i16) -> Result<(), sqlx::Error> {
    drop_old_plans_on(&mut *campaign.acquire().await?, host, round, turn).await
}

/// [`drop_old_plans`] on a connection.
pub(super) async fn drop_old_plans_on(c: &mut sqlx::PgConnection, host: Uuid, round: i16, turn: i16) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM battle_plan p
         WHERE p.plan_id IN (
             SELECT q.plan_id FROM battle_plan q
             WHERE q.host_player_id = $1 AND q.round = $2 AND q.turn = $3 AND q.wire_id IS NOT NULL
             ORDER BY q.created_at DESC, q.plan_id DESC
             OFFSET $4)
           AND p.superseded_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM bot_result r WHERE r.plan_id = p.plan_id)
           AND NOT EXISTS (SELECT 1 FROM battle b WHERE b.plan_id = p.plan_id)",
    )
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(PLANS_KEPT_PER_TURN)
    .execute(&mut *c)
    .await?;
    Ok(())
}

/// Make `plan_id` the host's only open plan of (round, turn): the other open
/// plans of the turn (no result yet) are superseded, `plan_id` is open again.
async fn only_open_plan(campaign: &PgPool, host: Uuid, round: i16, turn: i16, plan_id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = campaign.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))").bind(super::locks::HOST_PLANS).bind(host).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE battle_plan p SET superseded_at = CASE WHEN p.plan_id = $4 THEN NULL ELSE now() END
         WHERE p.host_player_id = $1 AND p.round = $2 AND p.turn = $3 AND p.wire_id IS NOT NULL
           AND (p.plan_id = $4 OR p.superseded_at IS NULL)
           AND NOT EXISTS (SELECT 1 FROM bot_result r WHERE r.plan_id = p.plan_id)",
    )
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(plan_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Recompute a stored plan from its stored input and plan id (needs the
/// strength table of the same version) and return (stored, recomputed).
#[cfg(test)]
pub async fn recompute_stored_plan(
    campaign: &PgPool,
    table: &StrengthTable,
    plan_id: Uuid,
) -> Result<(Value, Value), BotPlanError> {
    let row: Option<(String, String, String)> =
        sqlx::query_as("SELECT table_version, input::text, plan::text FROM battle_plan WHERE plan_id = $1")
            .bind(plan_id)
            .fetch_optional(campaign)
            .await?;
    let (version, input, plan) = row.ok_or(BotPlanError::NotFound)?;
    if version != table.version {
        return Err(BotPlanError::TableVersion(version, table.version.clone()));
    }
    let parse = |s: &str| serde_json::from_str::<Value>(s).map_err(|_| BotPlanError::Invalid("stored JSON"));
    let input = input_from_json(&parse(&input)?).ok_or(BotPlanError::Invalid("stored input"))?;
    let again = compute_plan(&input, table, plan_id)?;
    Ok((parse(&plan)?, plan_to_json(&again)))
}
