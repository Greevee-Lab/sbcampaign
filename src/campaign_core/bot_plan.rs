// SPDX-License-Identifier: AGPL-3.0-only
//! Bot plan of a campaign battle (Steelbound campaign concept §2.1, §12.2,
//! §12.3; package K16). Logic and storage; the transport (`bot_plan_req` /
//! `bot_plan_resp` over the extension channel K04) calls [`bot_plan`].
//!
//! When the mission starts and every player has picked a VT, the host asks
//! with the lobby: players per side with their VTs, free places (bots) per
//! side, turn. The server answers with
//! 1. the **bot VTs** (§12.3, coarse balance): only VTs of the bot's side,
//!    released in this turn, never round prizes (Juggernaut, Earth Shaker),
//!    never Jaralaccs, never above the strongest player VT of the lobby
//!    (unless the side has nothing weaker). Every combination of the
//!    candidates is tried; the pair with the smallest
//!    |sum A - sum B| + 0.5 x sum |bot value - player mean| - 2 x sum ln(weight)
//!    wins; weight = share of the type in the sorties of the side's players
//!    in the last 7 days of this turn (`battle_vt`).
//! 2. the **bot strength** per side (§12.2, fine balance): grid 0..300 in
//!    steps of 10, the pair with the win chance closest to 50 %; on a tie the
//!    pair whose bots are closest to the mean Elo of the lobby's players.
//! 3. a **plan id**. The plan is a pure function of its input and the plan id
//!    ([`compute_plan`]); the input is stored with the plan in `battle_plan`,
//!    so the server can recompute every plan ([`recompute_stored_plan`]).
//!
//! Ties of the VT choice: first the lower VT values (side 0, then side 1, in
//! ascending order; the rule of the concept's tool `bot_vt.py`, so its table
//! in §2.1 comes out exactly), then, between types of the same value and
//! weight, a draw from the plan id (§12.3).

use super::{
    bot_strength::{StrengthTable, win_chance},
    rating,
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
/// Factor of the weight term (§12.3).
pub const WEIGHT_FACTOR: f64 = 2.0;
/// Factor of the distance to the player mean (§2.1).
pub const MEAN_FACTOR: f64 = 0.5;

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
}

/// Result for one side.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanSideResult {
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
    /// A side with bots sits at an end of the strength scale (0 or 300):
    /// the plan could not go further (calibration report K19).
    pub at_limit: bool,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BotPlanError {
    #[error("bot plan: {0}")]
    Invalid(&'static str),
    #[error("bot plan: turn {0} is not the campaign turn {1}")]
    TurnMismatch(u16, u16),
    #[error("bot plan: strength table {0} is not the loaded table {1}")]
    TableVersion(String, String),
    #[error("bot plan: no such plan")]
    NotFound,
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

// ---- VT choice (§2.1, §12.3) -----------------------------------------------

/// Scores closer than this are equal.
const EPS: f64 = 1e-9;

/// Candidate types of a side: released by `turn`, not a round prize, of the
/// side's catalog (no Jaralaccs), at most `cap` (the strongest player VT of
/// the lobby) unless the side has nothing weaker. Sorted by value, then type.
pub fn candidates(catalog: &[CatalogEntry], side: PlanSide, turn: u16, top: i32) -> Vec<VtData> {
    let mut released: Vec<VtData> = catalog
        .iter()
        .filter(|c| c.side == side && c.release_turn <= turn && !ROUND_PRIZES.contains(&c.vt_type))
        .filter_map(|c| vt_data(c.vt_type))
        .collect();
    released.sort_by_key(|v| (v.value, v.vt_type));
    released.dedup_by_key(|v| v.vt_type);
    let Some(weakest) = released.first().map(|v| v.value) else { return released };
    let cap = top.max(weakest);
    released.retain(|v| v.value <= cap);
    released
}

/// Best combinations of one side per total: total -> (score part, combos).
type SideBest = BTreeMap<i32, (f64, Vec<Vec<VtData>>)>;

fn side_options(cands: &[VtData], weights: &HashMap<u16, f64>, bots: usize, human_sum: i32, mean: f64) -> SideBest {
    let mut best: SideBest = BTreeMap::new();
    let mut idx = vec![0usize; bots];
    loop {
        let combo: Vec<VtData> = idx.iter().map(|&i| cands[i]).collect();
        let total = human_sum + combo.iter().map(|v| v.value).sum::<i32>();
        let dev: f64 = combo.iter().map(|v| (f64::from(v.value) - mean).abs()).sum();
        let lw: f64 = combo.iter().map(|v| weights[&v.vt_type].ln()).sum();
        let part = MEAN_FACTOR * dev - WEIGHT_FACTOR * lw;
        match best.get_mut(&total) {
            None => {
                best.insert(total, (part, vec![combo]));
            }
            Some(e) if part < e.0 - EPS => *e = (part, vec![combo]),
            Some(e) if part <= e.0 + EPS => e.1.push(combo),
            Some(_) => {}
        }
        // Next non-decreasing index sequence (multisets in canonical order).
        let mut k = bots;
        loop {
            if k == 0 {
                return best;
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

/// Bot VTs of both sides (§2.1, §12.3). `None` for a side: no candidate VT.
fn choose_vts(input: &PlanInput, rng: &mut PlanRng) -> Result<[Vec<VtData>; 2], BotPlanError> {
    let req = &input.request;
    let human_values: Vec<i32> =
        req.sides.iter().flat_map(|s| s.humans.iter().map(|h| vt_data(h.vt_type).map_or(0, |v| v.value))).collect();
    let top = human_values.iter().copied().max().unwrap_or(0);
    let mean = f64::from(human_values.iter().sum::<i32>()) / human_values.len().max(1) as f64;
    let mut opts: Vec<SideBest> = Vec::with_capacity(2);
    for (i, s) in req.sides.iter().enumerate() {
        let human_sum: i32 = s.humans.iter().map(|h| vt_data(h.vt_type).map_or(0, |v| v.value)).sum();
        let bots = usize::from(s.bot_slots);
        if bots == 0 {
            opts.push(BTreeMap::from([(human_sum, (0.0, vec![Vec::new()]))]));
            continue;
        }
        let cands = candidates(&input.catalog, s.side, req.turn, top);
        if cands.is_empty() {
            return Err(BotPlanError::Invalid("a side with bots has no released VT"));
        }
        let w = weights(&cands, &input.sorties[i]);
        opts.push(side_options(&cands, &w, bots, human_sum, mean));
    }
    // Smallest score over all pairs of totals.
    let mut best = f64::INFINITY;
    let mut pairs: Vec<(i32, i32)> = Vec::new();
    for (&ta, (pa, _)) in &opts[0] {
        for (&tb, (pb, _)) in &opts[1] {
            let score = f64::from((ta - tb).abs()) + pa + pb;
            if score < best - EPS {
                best = score;
                pairs.clear();
                pairs.push((ta, tb));
            } else if score <= best + EPS {
                pairs.push((ta, tb));
            }
        }
    }
    // Ties: lower values first (side 0, then side 1), then a draw between
    // types of the same values.
    let values = |c: &[VtData]| c.iter().map(|v| v.value).collect::<Vec<i32>>();
    let mut tied: Vec<(&Vec<VtData>, &Vec<VtData>)> = Vec::new();
    let mut best_vals: Option<(Vec<i32>, Vec<i32>)> = None;
    for (ta, tb) in pairs {
        for ca in &opts[0][&ta].1 {
            for cb in &opts[1][&tb].1 {
                let key = (values(ca), values(cb));
                match &best_vals {
                    Some(b) if key > *b => {}
                    Some(b) if key == *b => tied.push((ca, cb)),
                    _ => {
                        best_vals = Some(key);
                        tied.clear();
                        tied.push((ca, cb));
                    }
                }
            }
        }
    }
    let (ca, cb) = tied[if tied.len() > 1 { rng.below(tied.len()) } else { 0 }];
    Ok([ca.clone(), cb.clone()])
}

// ---- Strength (§12.2) ------------------------------------------------------

/// Bot strength per side for the chosen VTs: (strength 0, strength 1, win
/// chance of side 0, team Elo 0, team Elo 1).
fn choose_strength(
    table: &StrengthTable,
    humans: [&[f64]; 2],
    bots: [u8; 2],
    vt_sums: [i32; 2],
) -> (Option<u16>, Option<u16>, f64, f64, f64) {
    let all: Vec<f64> = humans[0].iter().chain(humans[1].iter()).copied().collect();
    let h_mean = all.iter().sum::<f64>() / all.len().max(1) as f64;
    let size = (humans[0].len() + humans[1].len() + usize::from(bots[0]) + usize::from(bots[1])) as f64 / 2.0;
    let grid = |n: u8| -> Vec<Option<u16>> {
        if n == 0 { vec![None] } else { StrengthTable::grid().map(Some).collect() }
    };
    let mut best: Option<((i64, f64), Option<u16>, Option<u16>, f64, f64, f64)> = None;
    for sa in grid(bots[0]) {
        let ea = sa.map_or(0.0, |s| table.elo(s));
        for sb in grid(bots[1]) {
            let eb = sb.map_or(0.0, |s| table.elo(s));
            let t0 = rating::team_strength(humans[0], bots[0], ea);
            let t1 = rating::team_strength(humans[1], bots[1], eb);
            let p = rating::expectation(t0, t1, table.vt_factor, table.vt_diff_cap, vt_sums, size);
            // §12.2 with the tolerance of the table (W841): a win chance within
            // `plan_tolerance_pp` of 50 % counts as exact, beyond it the excess
            // counts to 0.1 percentage points (tolerance 0 = the rule before W841).
            let off = (((p - 0.5).abs() * 100.0 - table.plan_tolerance_pp).max(0.0) * 10.0).round() as i64;
            let near = ((ea - h_mean).abs() * f64::from(bots[0]) + (eb - h_mean).abs() * f64::from(bots[1]))
                / f64::from((bots[0] + bots[1]).max(1));
            let key = (off, near);
            if best.as_ref().is_none_or(|b| key.0 < b.0.0 || (key.0 == b.0.0 && key.1 < b.0.1)) {
                best = Some((key, sa, sb, p, t0, t1));
            }
        }
    }
    let (_, sa, sb, p, t0, t1) = best.expect("grid is never empty");
    (sa, sb, p, t0, t1)
}

/// Win chance of side 0 for given bot strengths, without choosing (for tests
/// and the calibration).
pub fn plan_win_chance(table: &StrengthTable, humans: [&[f64]; 2], bots: [(u8, u16); 2]) -> f64 {
    let t0 = rating::team_strength(humans[0], bots[0].0, table.elo(bots[0].1));
    let t1 = rating::team_strength(humans[1], bots[1].0, table.elo(bots[1].1));
    win_chance(t0 - t1)
}

// ---- The plan --------------------------------------------------------------

/// The plan: a pure function of the input, the strength table and the plan id.
pub fn compute_plan(input: &PlanInput, table: &StrengthTable, plan_id: Uuid) -> Result<BotPlan, BotPlanError> {
    check_request(&input.request)?;
    let req = &input.request;
    let mut rng = PlanRng::new(plan_id);
    let vts = choose_vts(input, &mut rng)?;
    let veteran = table.veteran();
    // Elo to 0.001: the stored input (JSON) gives back exactly the same plan.
    let milli = |e: f64| (e * 1000.0).round() / 1000.0;
    let elos: Vec<Vec<f64>> = req
        .sides
        .iter()
        .map(|s| s.humans.iter().map(|h| milli(input.elo.get(&h.player_id).copied().unwrap_or(veteran))).collect())
        .collect();
    let vt_sums: [i32; 2] = std::array::from_fn(|i| {
        req.sides[i].humans.iter().map(|h| vt_data(h.vt_type).map_or(0, |v| v.value)).sum::<i32>()
            + vts[i].iter().map(|v| v.value).sum::<i32>()
    });
    let bots = [req.sides[0].bot_slots, req.sides[1].bot_slots];
    let (sa, sb, p, t0, t1) = choose_strength(table, [&elos[0], &elos[1]], bots, vt_sums);
    let at_limit = [sa, sb].iter().flatten().any(|&s| s == 0 || s == super::bot_strength::STRENGTH_MAX);
    let side = |i: usize, s: Option<u16>, t: f64| PlanSideResult {
        bot_vts: vts[i].iter().map(|v| v.vt_type).collect(),
        bot_strength: s,
        vt_sum: vt_sums[i],
        team_elo: t,
    };
    Ok(BotPlan {
        plan_id,
        table_version: table.version.clone(),
        turn: req.turn,
        sides: [side(0, sa, t0), side(1, sb, t1)],
        win_chance: p,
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
    json!({
        "turn": input.request.turn,
        "sides": sides,
        "catalog": catalog.iter().map(|(t, s, r)| json!([t, s, r])).collect::<Vec<_>>(),
    })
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
    Some(PlanInput { request: BotPlanRequest { turn, sides }, elo, catalog, sorties })
}

/// The plan as JSON (stored, and the content of `bot_plan_resp`).
pub fn plan_to_json(plan: &BotPlan) -> Value {
    json!({
        "plan_id": plan.plan_id.to_string(),
        "table_version": plan.table_version,
        "turn": plan.turn,
        "win_chance": plan.win_chance,
        "at_limit": plan.at_limit,
        "sides": plan.sides.iter().map(|s| json!({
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
pub async fn bot_plan(
    campaign: &PgPool,
    core: &PgPool,
    table: &StrengthTable,
    host: Option<Uuid>,
    req: &BotPlanRequest,
) -> Result<BotPlan, BotPlanError> {
    bot_plan_linked(campaign, core, table, host, req, None).await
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
pub const REUSE_SECS: i64 = 3 * 3600;

/// The wire id of a plan id: its low 64 bits (random in a v4 uuid).
pub fn wire_id_of(plan_id: Uuid) -> u64 {
    plan_id.as_u64_pair().1
}

/// [`bot_plan`] with the link of the extension channel: an open plan of the
/// same host, turn and lobby shape (request key) from the last
/// [`REUSE_SECS`] without a result is recomputed from its stored input and
/// plan id (same plan, same wire id); otherwise a new plan is computed and
/// stored with wire id, request key and map. Either way it becomes the
/// host's only open plan of the turn: the others are superseded (they take
/// no result until their shape is asked again).
pub async fn bot_plan_linked(
    campaign: &PgPool,
    core: &PgPool,
    table: &StrengthTable,
    host: Option<Uuid>,
    req: &BotPlanRequest,
    link: Option<&PlanLink>,
) -> Result<BotPlan, BotPlanError> {
    check_request(req)?;
    let (round, turn, turn_start) = current_turn(campaign).await?;
    if i32::from(req.turn) != i32::from(turn) {
        return Err(BotPlanError::TurnMismatch(req.turn, u16::try_from(turn).unwrap_or(0)));
    }
    if let (Some(h), Some(l)) = (host, link) {
        let open: Option<(Uuid, String, String)> = sqlx::query_as(
            "SELECT p.plan_id, p.table_version, p.input::text FROM battle_plan p
             WHERE p.host_player_id = $1 AND p.round = $2 AND p.turn = $3 AND p.request_key = $4
               AND p.created_at > now() - make_interval(secs => $5)
               AND NOT EXISTS (SELECT 1 FROM bot_result r WHERE r.plan_id = p.plan_id)
             ORDER BY p.created_at DESC LIMIT 1",
        )
        .bind(h)
        .bind(round)
        .bind(turn)
        .bind(&l.request_key)
        .bind(REUSE_SECS as f64)
        .fetch_optional(campaign)
        .await?;
        if let Some((plan_id, version, input)) = open
            && version == table.version
            && let Some(input) = serde_json::from_str::<Value>(&input).ok().as_ref().and_then(input_from_json)
        {
            let plan = compute_plan(&input, table, plan_id)?;
            only_open_plan(campaign, h, round, turn, plan_id).await?;
            return Ok(plan);
        }
    }
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(campaign).await?;
    let since = weight_since(now, turn_start);
    let catalog = load_catalog(campaign, super::checks::config().rules).await?;
    let mut sorties = [HashMap::new(), HashMap::new()];
    for (i, s) in req.sides.iter().enumerate() {
        sorties[i] = load_sorties(campaign, s.side, since).await?;
    }
    let players: Vec<Uuid> = req.sides.iter().flat_map(|s| s.humans.iter().map(|h| h.player_id)).collect();
    let elo = rating::load_ratings(core, &players).await?;
    let input = PlanInput { request: req.clone(), elo, catalog, sorties };
    // A random (v4) plan id; with a link its low 64 bits are the wire id, never 0.
    let plan_id: Uuid = loop {
        let id: Uuid = sqlx::query_scalar("SELECT gen_random_uuid()").fetch_one(campaign).await?;
        if link.is_none() || wire_id_of(id) != 0 {
            break id;
        }
    };
    let plan = compute_plan(&input, table, plan_id)?;
    sqlx::query(
        "INSERT INTO battle_plan (plan_id, created_at, host_player_id, round, turn, table_version, win_chance, at_limit,
                                  input, plan, wire_id, request_key, \"map\")
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::jsonb, $10::jsonb, $11, $12, $13)",
    )
    .bind(plan.plan_id)
    .bind(now)
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(&plan.table_version)
    .bind(plan.win_chance)
    .bind(plan.at_limit)
    .bind(input_to_json(&input).to_string())
    .bind(plan_to_json(&plan).to_string())
    .bind(link.map(|_| wire_id_of(plan.plan_id) as i64))
    .bind(link.map(|l| l.request_key.clone()))
    .bind(link.map(|l| l.map))
    .execute(campaign)
    .await?;
    if let (Some(h), Some(_)) = (host, link) {
        only_open_plan(campaign, h, round, turn, plan.plan_id).await?;
    }
    Ok(plan)
}

/// Make `plan_id` the host's only open plan of (round, turn): the other open
/// plans of the turn (no result yet) are superseded, `plan_id` is open again.
async fn only_open_plan(campaign: &PgPool, host: Uuid, round: i16, turn: i16, plan_id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = campaign.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(835, hashtext($1::text))").bind(host).execute(&mut *tx).await?;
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
