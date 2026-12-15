// SPDX-License-Identifier: AGPL-3.0-only
//! Meta campaign as an open war on a board of fields (W822, K20; field model
//! and rule b W880): the rules, without the database.
//!
//! Rules (KONZEPT_KAMPAGNE.md 11.4/11.5, KRIEG_UND_KAMPAGNE.md 2.4, 7.1 and 8;
//! tool `meta_karte_hex_sim.py`, `step`/`trace` with steps 3/2 and 5/2,
//! place 2 takes nothing, rule b, orders):
//! - The board: the 11 regions of the map (in the interface "zones" of the
//!   strategic board, names from `meta_board.json`) with their neighbours,
//!   start 3/3/3 plus 2 neutral regions. Every region has
//!   [`FIELDS_PER_REGION`] fields. The owner of a region is the side (or
//!   neutral) with the most fields; on a tie the old owner stays, otherwise
//!   the first of HSD, PRF, RB, neutral.
//! - After **every turn** the compared sides (in the war, with fields, RB from
//!   turn 3 of a round) are placed by their quota of the turn (won of the
//!   possible sectors), then war points, then the order of the sides.
//!   **Place 1 takes k fields from the last place**: k = 1, +1 when its quota
//!   is at least 1.5 times the last one's, +1 at 2.5 times (whole numbers:
//!   `QUOTA_UNITS`, percent; a last place with quota 0 gives k = 3). With 3
//!   sectors per turn: equal quotas 1, 2:1 gives 2, a last place without a
//!   sector 3.
//!   A single compared side takes one neutral field. A turn in which no
//!   compared side won a sector changes nothing.
//! - **Front:** a field is taken only in a region with fields of the source
//!   in which place 1 already stands or which borders a region of place 1;
//!   regions where place 1 stands first, then the most of its fields there,
//!   then the most neighbours it owns, then the fixed map order. Nobody
//!   chooses. When the last place has no such field: neutral fields, then
//!   fields of place 2 (the rule of W822).
//! - **Orders** (KRIEG_UND_KAMPAGNE.md 8.2): at the start of every round each
//!   side in the war gets an attack order on one zone of its front, from the
//!   board alone ([`orders`]): the leading opponent first (most fields), then
//!   the next, then neutral fields; within a source the target rule of the
//!   front. RB's order counts from turn 3. A decided war has no attack orders
//!   ("consolidate").
//! - **Stakes** (8.3): sector j (0..3) of turn t is fought for order
//!   (j + t) mod n of the n active orders ([`stakes`]; display only). The
//!   fields of a turn fall **in the order zone of place 1 first** while it
//!   holds fields of the source, otherwise by the front rule.
//! - **HQ:** the fields of a side's HQ are protected while the side has
//!   fields outside it. A side without fields is out of the war (its pilots
//!   play on).
//! - **Rule b:** when one side holds every field, the war is **decided**: the
//!   board freezes and the following turns change nothing ("consolidation").
//!   The war **ends with the round** (after its turn 8); the next round starts
//!   the next war on the start board. A balanced war has no end.
//! - Only glory: nothing here changes money, VTs or prices.
//!
//! Before W880 a turn moved whole regions (`Change`); decided turns of that
//! time are kept as they are and replayed as "the region goes to the winner
//! with all its fields" ([`Board::apply_change`]).

use serde::Deserialize;
use std::{cmp::Ordering, sync::OnceLock};

/// Sides in the order of the game (`public::SIDES`).
pub use super::public::SIDES;
/// Turns per round and sectors per turn (`public.rs`).
pub use super::public::{RB_START_TURN, SECTORS_PER_TURN, TURNS_PER_ROUND};
/// Common denominator of every quota: possible sectors are 3 x (1..=8), and
/// 2520 = 3 x lcm(1..=8), so `won / possible` is a whole number of 1/2520.
pub const QUOTA_UNITS: i64 = 2520;

/// Owner of a region: a side index (0 HSD, 1 PRF, 2 RB) or neutral.
pub type Owner = Option<usize>;

/// A region of the map.
#[derive(Debug, Clone)]
pub struct Region {
    pub id: String,
    pub name: String,
    /// The side whose headquarters this is.
    pub hq: Option<usize>,
    /// Owner at the start of a war.
    pub start: Owner,
    /// Indices of the neighbours (symmetric).
    pub neighbours: Vec<usize>,
    pub missions: Vec<u16>,
    pub lore: String,
}

/// The map of the war. The order of `regions` is the fixed tie order.
#[derive(Debug, Clone)]
pub struct MetaMap {
    pub id: String,
    pub name: String,
    pub regions: Vec<Region>,
}

#[derive(Deserialize)]
struct RawMap {
    id: String,
    name: String,
    regions: Vec<RawRegion>,
}

#[derive(Deserialize)]
struct RawRegion {
    id: String,
    name: String,
    hq: Option<String>,
    start: Option<String>,
    neighbours: Vec<String>,
    missions: Vec<u16>,
    lore: String,
}

fn side_of(s: &str) -> Result<usize, String> {
    SIDES.iter().position(|x| *x == s).ok_or_else(|| format!("unknown side {s:?}"))
}

impl MetaMap {
    /// Parse and check a map: unique ids, symmetric neighbours, one HQ per
    /// side owned by that side at the start.
    pub fn parse(json: &str) -> Result<Self, String> {
        let raw: RawMap = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let index = |id: &str| raw.regions.iter().position(|r| r.id == id).ok_or_else(|| format!("unknown region {id:?}"));
        let mut regions = Vec::with_capacity(raw.regions.len());
        for (i, r) in raw.regions.iter().enumerate() {
            if raw.regions[..i].iter().any(|o| o.id == r.id) {
                return Err(format!("region {:?} twice", r.id));
            }
            let hq = r.hq.as_deref().map(side_of).transpose()?;
            let start = r.start.as_deref().map(side_of).transpose()?;
            if hq.is_some() && hq != start {
                return Err(format!("HQ {:?} must start with its side", r.id));
            }
            let neighbours = r.neighbours.iter().map(|n| index(n)).collect::<Result<Vec<_>, _>>()?;
            if neighbours.contains(&i) {
                return Err(format!("region {:?} borders itself", r.id));
            }
            regions.push(Region {
                id: r.id.clone(),
                name: r.name.clone(),
                hq,
                start,
                neighbours,
                missions: r.missions.clone(),
                lore: r.lore.clone(),
            });
        }
        for (i, r) in regions.iter().enumerate() {
            for &n in &r.neighbours {
                if !regions[n].neighbours.contains(&i) {
                    return Err(format!("{:?} -> {:?} is not symmetric", r.id, regions[n].id));
                }
            }
        }
        for s in 0..SIDES.len() {
            if regions.iter().filter(|r| r.hq == Some(s)).count() != 1 {
                return Err(format!("side {} needs exactly one HQ", SIDES[s]));
            }
        }
        Ok(Self { id: raw.id, name: raw.name, regions })
    }

    /// The map of the campaign (Hai Shi Dao, 11 regions).
    pub fn hai_shi_dao() -> &'static MetaMap {
        static MAP: OnceLock<MetaMap> = OnceLock::new();
        MAP.get_or_init(|| MetaMap::parse(include_str!("meta_hai_shi_dao.json")).expect("meta_hai_shi_dao.json"))
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.regions.iter().position(|r| r.id == id)
    }

    /// Region index of a side's HQ.
    pub fn hq_of(&self, side: usize) -> usize {
        self.regions.iter().position(|r| r.hq == Some(side)).expect("checked in parse")
    }

    pub fn start_owners(&self) -> Vec<Owner> {
        self.regions.iter().map(|r| r.start).collect()
    }

    /// Neighbours of `region` owned by `side`.
    pub fn border(&self, owners: &[Owner], region: usize, side: usize) -> usize {
        self.regions[region].neighbours.iter().filter(|&&n| owners[n] == Some(side)).count()
    }
}

/// Regions held by `owner`.
pub fn count(owners: &[Owner], owner: Owner) -> usize {
    owners.iter().filter(|&&o| o == owner).count()
}

/// Won and possible sectors of one side (a turn: possible 0 or 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Quota {
    pub won: i16,
    pub possible: i16,
}

impl Quota {
    /// `possible` must be 0 or 3 x (1..=8); `won` at most `possible`.
    pub fn new(won: i16, possible: i16) -> Result<Self, String> {
        let ok = possible >= 0
            && possible % SECTORS_PER_TURN == 0
            && possible <= TURNS_PER_ROUND * SECTORS_PER_TURN
            && (0..=possible).contains(&won);
        if ok { Ok(Self { won, possible }) } else { Err(format!("bad quota {won}/{possible}")) }
    }

    /// The quota in 1/2520 (exact); 0 when nothing was possible.
    pub fn units(&self) -> i64 {
        if self.possible == 0 { 0 } else { i64::from(self.won) * QUOTA_UNITS / i64::from(self.possible) }
    }

    /// The quota as a number (for the export only; the rules use `units`).
    pub fn ratio(&self) -> f64 {
        self.units() as f64 / QUOTA_UNITS as f64
    }
}

/// Whether `side` fights in turn `turn` of a round (RB from turn 3 on).
pub fn in_war(side: usize, turn: i16) -> bool {
    side != 2 || turn >= RB_START_TURN
}

/// Possible sectors of a side in turn `turn` of a round: 3, RB 0 before turn 3.
pub fn possible_in_turn(side: usize, turn: i16) -> i16 {
    if in_war(side, turn) { SECTORS_PER_TURN } else { 0 }
}

/// What a turn brought each side: sector wins of the possible ones, and the
/// war points in the turn's sectors (only to break equal quotas).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TurnScore {
    pub quotas: [Quota; 3],
    pub points: [i64; 3],
}

impl TurnScore {
    /// Score of turn `turn` from sector wins and points; a side that does not
    /// fight in this turn gets 0 of 0 and 0 points.
    pub fn new(turn: i16, won: [i16; 3], points: [i64; 3]) -> Result<Self, String> {
        let mut quotas = [Quota::default(); 3];
        let mut pts = [0; 3];
        for s in 0..3 {
            let p = possible_in_turn(s, turn);
            if p == 0 && won[s] != 0 {
                return Err(format!("{} cannot win a sector in turn {turn}", SIDES[s]));
            }
            quotas[s] = Quota::new(won[s], p)?;
            pts[s] = if p == 0 { 0 } else { points[s] };
        }
        Ok(Self { quotas, points: pts })
    }
}

/// Sides from first to last place by `keys`; equal keys keep the order of the
/// sides (a stable sort, like `sorted(..., reverse=True)` in the tool).
pub fn rank_by<K>(sides: &[usize], keys: &[K; 3], cmp: impl Fn(&K, &K) -> Ordering) -> Vec<usize> {
    let mut r = sides.to_vec();
    r.sort_by(|&a, &b| cmp(&keys[b], &keys[a]));
    r
}

/// Placement of a turn: the compared sides (in the war, still alive) by quota,
/// then war points, then the order of the sides.
pub fn rank_turn(score: &TurnScore, alive: [bool; 3]) -> Vec<usize> {
    let sides: Vec<usize> = (0..3).filter(|&s| alive[s] && score.quotas[s].possible > 0).collect();
    let keys = [0, 1, 2].map(|s| (score.quotas[s].units(), score.points[s]));
    rank_by(&sides, &keys, |a, b| a.cmp(b))
}


/// W880 addendum 5: how each two neighbouring places of `rank` (from
/// [`rank_turn`]) are separated: `"quota"` (more sectors of the possible),
/// `"points"` (equal quota, more war points) or `"order"` (both equal: the
/// order of the sides decides). One entry less than `rank`.
pub fn separated_by(score: &TurnScore, rank: &[usize]) -> Vec<&'static str> {
    rank.windows(2)
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            if score.quotas[a].units() != score.quotas[b].units() {
                "quota"
            } else if score.points[a] != score.points[b] {
                "points"
            } else {
                "order"
            }
        })
        .collect()
}

// ---- Field model (W880) -------------------------------------------------------

/// Fields of every region.
pub const FIELDS_PER_REGION: i16 = 3;
/// Most fields place 1 takes in a turn.
pub const K_MAX: i16 = 3;
/// Place 1 takes one field more at each quota ratio first / last of at least
/// this many percent (1.5 and 2.5; W880 addendum 3: with 3 sectors per turn
/// the only finite ratio above 1 is 2:1, which gives k = 2).
pub const K_STEPS_PERCENT: [i64; 2] = [150, 250];

/// Fields of one region per side and neutral.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Fields {
    pub sides: [i16; 3],
    pub neutral: i16,
}

impl Fields {
    /// All `n` fields with one owner.
    pub fn all(owner: Owner, n: i16) -> Self {
        let mut f = Self::default();
        f.add(owner, n);
        f
    }

    pub fn get(&self, o: Owner) -> i16 {
        o.map_or(self.neutral, |s| self.sides[s])
    }

    fn add(&mut self, o: Owner, n: i16) {
        match o {
            Some(s) => self.sides[s] += n,
            None => self.neutral += n,
        }
    }

    pub fn total(&self) -> i16 {
        self.sides.iter().sum::<i16>() + self.neutral
    }

    /// Owner with these fields: the most fields; on a tie `prev` stays when it
    /// is among the most, otherwise the first of HSD, PRF, RB, neutral (the
    /// tool's `owner`).
    pub fn owner(&self, prev: Owner) -> Owner {
        let all: [Owner; 4] = [Some(0), Some(1), Some(2), None];
        let most = all.iter().map(|&o| self.get(o)).max().unwrap_or(0);
        if self.get(prev) == most {
            return prev;
        }
        all.into_iter().find(|&o| self.get(o) == most).unwrap_or(prev)
    }
}

/// One field that changes hands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Take {
    pub region: usize,
    pub from: Owner,
    pub to: usize,
}

/// The board of a war: fields and owner of every region in map order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub fields: Vec<Fields>,
    pub owners: Vec<Owner>,
}

impl Board {
    /// The start board of a war.
    pub fn start(map: &MetaMap) -> Self {
        Self::from_owners(&map.start_owners())
    }

    /// Every region with all its fields to its owner (start, migration of a
    /// war of the region model).
    pub fn from_owners(owners: &[Owner]) -> Self {
        Self { fields: owners.iter().map(|&o| Fields::all(o, FIELDS_PER_REGION)).collect(), owners: owners.to_vec() }
    }

    /// Fields of `side` on the board.
    pub fn total(&self, side: usize) -> i16 {
        self.fields.iter().map(|f| f.sides[side]).sum()
    }

    pub fn totals(&self) -> [i16; 3] {
        [0, 1, 2].map(|s| self.total(s))
    }

    /// Sides still in the war: those with fields.
    pub fn alive(&self) -> [bool; 3] {
        [0, 1, 2].map(|s| self.total(s) > 0)
    }

    /// The side that holds every field.
    pub fn holder(&self) -> Option<usize> {
        let all: i16 = self.fields.iter().map(Fields::total).sum();
        (0..3).find(|&s| all > 0 && self.total(s) == all)
    }

    /// Regions owned by each side.
    pub fn regions_per_side(&self) -> [usize; 3] {
        [0, 1, 2].map(|s| count(&self.owners, Some(s)))
    }

    /// Move one field; returns the owner before and after when the region
    /// changes owner.
    pub fn apply(&mut self, t: &Take) -> Option<(Owner, Owner)> {
        let f = &mut self.fields[t.region];
        f.add(t.from, -1);
        f.add(Some(t.to), 1);
        let before = self.owners[t.region];
        let after = f.owner(before);
        self.owners[t.region] = after;
        (after != before).then_some((before, after))
    }

    /// A decided turn of the region model (before W880): the region goes to
    /// the winner with all its fields.
    pub fn apply_change(&mut self, c: &Change) {
        self.fields[c.region] = Fields::all(Some(c.to), FIELDS_PER_REGION);
        self.owners[c.region] = Some(c.to);
    }

    /// Neighbours of `region` owned by `side`.
    fn border(&self, map: &MetaMap, region: usize, side: usize) -> usize {
        map.border(&self.owners, region, side)
    }

    /// Regions where `att` can take a field of `src` (the tool's `cands`):
    /// fields of `src` there, not a protected HQ, and `att` stands there or
    /// borders it. In map order.
    pub fn candidates(&self, map: &MetaMap, att: usize, src: Owner) -> Vec<usize> {
        (0..map.regions.len())
            .filter(|&r| self.fields[r].get(src) > 0)
            // HQ fields are protected while the side has fields elsewhere.
            .filter(|&r| {
                !(src.is_some() && map.regions[r].hq == src && self.total(src.unwrap_or(0)) > self.fields[r].get(src))
            })
            .filter(|&r| self.fields[r].sides[att] > 0 || self.border(map, r, att) > 0)
            .collect()
    }

    /// The target rule (the tool's `best`): regions where `att` stands first,
    /// then the most of its fields there, then the most neighbours it owns,
    /// then the first in the map order.
    pub fn best(&self, map: &MetaMap, att: usize, cand: &[usize]) -> Option<usize> {
        cand.iter().copied().max_by(|&a, &b| {
            let key = |r: usize| (self.fields[r].sides[att] > 0, self.fields[r].sides[att], self.border(map, r, att));
            // Equal keys: the first in the map order.
            key(a).cmp(&key(b)).then(b.cmp(&a))
        })
    }

    /// The tool's `take`: up to `n` fields of `src` to `att`, one at a time at
    /// the front; in region `pref` (the order zone of `att`) while it is a
    /// candidate. Stops when no field qualifies; returns the fields taken.
    pub fn take(&mut self, map: &MetaMap, att: usize, src: Owner, n: i16, pref: Option<usize>, out: &mut Vec<Take>) -> i16 {
        let mut taken = 0;
        while taken < n {
            let cand = self.candidates(map, att, src);
            let region = match pref {
                Some(p) if cand.contains(&p) => Some(p),
                _ => self.best(map, att, &cand),
            };
            let Some(region) = region else { break };
            let t = Take { region, from: src, to: att };
            self.apply(&t);
            out.push(t);
            taken += 1;
        }
        taken
    }
}

/// Fields place 1 takes from the last place: 1, +1 per step of
/// [`K_STEPS_PERCENT`] (whole numbers: quota units x 100 against percent).
/// A last place with quota 0 against a first with more gives [`K_MAX`].
pub fn k_of(first: Quota, last: Quota) -> i16 {
    let (a, b) = (first.units(), last.units());
    if b == 0 {
        return if a > 0 { K_MAX } else { 1 };
    }
    1 + K_STEPS_PERCENT.iter().filter(|&&p| a * 100 >= p * b).count() as i16
}

/// The fields of one turn for placement `rank` (first to last) and `k`:
/// from the last place as long as one qualifies, then neutral, then place 2;
/// in region `pref` (place 1's order zone) first. With a single compared
/// side: neutral fields only.
pub fn take_turn(map: &MetaMap, board: &mut Board, rank: &[usize], k: i16, pref: Option<usize>) -> Vec<Take> {
    let mut takes = Vec::new();
    let Some(&win) = rank.first() else { return takes };
    let mut got = 0;
    if rank.len() > 1 {
        got += board.take(map, win, rank.last().copied(), k, pref, &mut takes);
    }
    if got < k {
        got += board.take(map, win, None, k - got, pref, &mut takes);
    }
    if got < k && rank.len() == 3 {
        board.take(map, win, Some(rank[1]), k - got, pref, &mut takes);
    }
    takes
}

/// Result of one turn on the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    /// Compared sides, first to last.
    pub rank: Vec<usize>,
    /// Fields due to place 1 (0: no change was due).
    pub k: i16,
    /// The fields that changed hands, in order (fewer than `k` when the front
    /// had no more).
    pub takes: Vec<Take>,
    pub board_after: Board,
    /// Sides that lost their last field in this turn: out of the war.
    pub out: Vec<usize>,
    /// The side that holds every field after this turn when this turn decided
    /// the war.
    pub decided: Option<usize>,
    /// The war was decided before this turn: the board did not move.
    pub frozen: bool,
    /// The war ends with this turn (decided, and this is the last turn of the round).
    pub ends_war: bool,
}

/// Apply placement `rank` with `k` fields (no check of quotas, no orders; the tool's loop).
pub fn apply_rank(map: &MetaMap, board: &Board, rank: Vec<usize>, k: i16) -> TurnOutcome {
    apply_rank_pref(map, board, rank, k, None)
}

/// [`apply_rank`] with the order zone `pref` of place 1.
pub fn apply_rank_pref(map: &MetaMap, board: &Board, rank: Vec<usize>, k: i16, pref: Option<usize>) -> TurnOutcome {
    let mut after = board.clone();
    let takes = take_turn(map, &mut after, &rank, k, pref);
    let out = (0..3).filter(|&s| board.total(s) > 0 && after.total(s) == 0).collect();
    let decided = if takes.is_empty() { None } else { after.holder() };
    TurnOutcome { rank, k, takes, board_after: after, out, decided, frozen: false, ends_war: false }
}

/// Play turn `turn` of a round on `board`: placement of the compared sides,
/// k from their quotas, the fields (in place 1's order zone first; `orders`
/// of the round, [`orders`]). `decided`: the war was decided before (rule b:
/// nothing moves). The war ends after the last turn of a round once it is
/// decided.
pub fn play_turn(
    map: &MetaMap,
    board: &Board,
    decided: Option<usize>,
    turn: i16,
    score: &TurnScore,
    orders: &[Order],
) -> TurnOutcome {
    let rank = rank_turn(score, board.alive());
    let any_win = rank.iter().any(|&s| score.quotas[s].won > 0);
    let mut out = if decided.is_some() || !any_win {
        TurnOutcome {
            rank,
            k: 0,
            takes: Vec::new(),
            board_after: board.clone(),
            out: Vec::new(),
            decided: None,
            frozen: decided.is_some(),
            ends_war: false,
        }
    } else {
        let k = match (rank.first(), rank.len()) {
            (Some(&w), n) if n > 1 => k_of(score.quotas[w], score.quotas[rank[n - 1]]),
            _ => 1,
        };
        let pref = rank.first().and_then(|&w| order_zone(orders, board, turn, w));
        apply_rank_pref(map, board, rank, k, pref)
    };
    out.ends_war = decided.or(out.decided).is_some() && turn == TURNS_PER_ROUND;
    out
}

/// The orders of the placement, as indices into the sorted compared sides.
const PLACEMENTS: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];

/// One placement the running turn can still end with: the fields place 1
/// would take with [`K_MAX`] (with k fields it takes the first k of them) and
/// the smallest k that would decide the war.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOption {
    pub rank: Vec<usize>,
    pub takes: Vec<Take>,
    pub decides_with: Option<i16>,
}

/// Every placement of the compared sides `sides` with what it would do in
/// turn `turn` with the round's `orders` (for the live state: "who can take
/// what in this turn").
pub fn turn_options(map: &MetaMap, board: &Board, sides: &[usize], turn: i16, orders: &[Order]) -> Vec<TurnOption> {
    let mut s = sides.to_vec();
    s.sort_unstable();
    let ranks: Vec<Vec<usize>> = match s.len() {
        0 => Vec::new(),
        1 => vec![s.clone()],
        2 => vec![vec![s[0], s[1]], vec![s[1], s[0]]],
        _ => PLACEMENTS.iter().map(|p| p.iter().map(|&i| s[i]).collect()).collect(),
    };
    ranks
        .into_iter()
        .map(|rank| {
            let pref = order_zone(orders, board, turn, rank[0]);
            let takes = apply_rank_pref(map, board, rank.clone(), K_MAX, pref).takes;
            let decides_with =
                (1..=K_MAX).find(|&k| apply_rank_pref(map, board, rank.clone(), k, pref).decided.is_some());
            TurnOption { rank, takes, decides_with }
        })
        .collect()
}

// ---- Orders and stakes (W880, KRIEG_UND_KAMPAGNE.md 8.2/8.3) ----------------------

/// The attack order of one side for an operation (a round).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub side: usize,
    /// The zone (region) to attack.
    pub region: usize,
    /// First turn the order counts (RB: [`RB_START_TURN`]).
    pub from_turn: i16,
}

/// Target of `att` on `board` (the tool's `target`): a zone at its front with
/// fields of an opponent (the opponent with the most fields first, equal: the
/// order of the sides) or neutral fields, by the target rule of the front.
pub fn order_target(map: &MetaMap, board: &Board, att: usize) -> Option<usize> {
    let totals = board.totals();
    let mut opp: Vec<usize> = (0..3).filter(|&s| s != att && totals[s] > 0).collect();
    opp.sort_by(|&a, &b| totals[b].cmp(&totals[a]).then(a.cmp(&b)));
    opp.into_iter().map(Some).chain(std::iter::once(None)).find_map(|src| {
        let cand = board.candidates(map, att, src);
        board.best(map, att, &cand)
    })
}

/// The orders of a round from the board at its start (the tool's `orders`):
/// every side with fields that has a target, in the order of the sides.
pub fn orders(map: &MetaMap, board: &Board) -> Vec<Order> {
    (0..3)
        .filter(|&s| board.total(s) > 0)
        .filter_map(|s| {
            order_target(map, board, s).map(|region| Order { side: s, region, from_turn: if s == 2 { RB_START_TURN } else { 1 } })
        })
        .collect()
}

/// The orders that count in turn `turn` on `board` (the side still has
/// fields, the turn is not before `from_turn`), in the order of the sides.
pub fn active_orders<'a>(orders: &'a [Order], board: &Board, turn: i16) -> Vec<&'a Order> {
    orders.iter().filter(|o| board.total(o.side) > 0 && turn >= o.from_turn).collect()
}

/// The order zone of `side` in turn `turn`, when its order counts.
pub fn order_zone(orders: &[Order], board: &Board, turn: i16, side: usize) -> Option<usize> {
    active_orders(orders, board, turn).into_iter().find(|o| o.side == side).map(|o| o.region)
}

/// What one sector of a turn is fought for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stake {
    /// Sector of the turn, 0..3 (the round's sector index is 3 x (turn - 1) + slot).
    pub slot: i16,
    pub region: usize,
    pub attacker: usize,
    /// The side with the most fields in the zone besides the attacker (equal:
    /// the zone's owner, then the order of the sides); None: only the
    /// attacker or neutral fields.
    pub defender: Option<usize>,
}

/// Stakes of the 3 sectors of turn `turn` (the tool's `stakes`): sector j ->
/// active order (j + turn) mod n. Empty without an active order.
pub fn stakes(orders: &[Order], board: &Board, turn: i16) -> Vec<Stake> {
    let act = active_orders(orders, board, turn);
    if act.is_empty() {
        return Vec::new();
    }
    (0..SECTORS_PER_TURN)
        .map(|j| {
            let o = act[(j + turn) as usize % act.len()];
            let f = &board.fields[o.region];
            let owner = board.owners[o.region];
            let defender = (0..3)
                .filter(|&s| s != o.side && f.sides[s] > 0)
                .max_by(|&a, &b| {
                    f.sides[a].cmp(&f.sides[b]).then((owner == Some(a)).cmp(&(owner == Some(b)))).then(b.cmp(&a))
                });
            Stake { slot: j, region: o.region, attacker: o.side, defender }
        })
        .collect()
}

/// Round and turn after (round, turn).
pub fn next_turn(round: i16, turn: i16) -> (i16, i16) {
    if turn < TURNS_PER_ROUND { (round, turn + 1) } else { (round + 1, 1) }
}

// ---- Region model (before W880) ---------------------------------------------

/// A whole region that changed owner in a turn of the region model (decided
/// turns before W880; kept for the history).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub region: usize,
    pub from: Owner,
    pub to: usize,
    /// The HQ of `from` fell: that side was out of the war.
    pub hq: bool,
}

// ---- Zones of the strategic board (W880) --------------------------------------

/// How a region is shown on the strategic board: an abstract zone.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Zone {
    /// Display slug of the zone (the website's id, e.g. `capital-command`).
    pub zone: String,
    pub name: String,
    pub lore: String,
    /// Kind of the zone (the symbol: hq, sea, air, fuel, rail, ...).
    pub kind: String,
}

/// The zones of the board in map order (`meta_board.json`).
#[derive(Debug, Clone)]
pub struct MetaBoard {
    pub name: String,
    pub zones: Vec<Zone>,
}

impl MetaBoard {
    /// Parse the zones for `map`: an object region id -> zone, either at the
    /// top level or under `"zones"` (keys starting with `_` are notes). Every
    /// region needs a zone, unknown ids are refused, names are unique.
    pub fn parse(json: &str, map: &MetaMap) -> Result<Self, String> {
        let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let name = v.get("name").and_then(|n| n.as_str()).unwrap_or("Strategic board").to_string();
        let obj = v.get("zones").unwrap_or(&v).as_object().ok_or("zones must be an object")?;
        let mut zones: Vec<Option<Zone>> = vec![None; map.regions.len()];
        for (id, z) in obj {
            if id.starts_with('_') || (id == "name" && z.is_string()) {
                continue;
            }
            let i = map.index(id).ok_or_else(|| format!("unknown region {id:?}"))?;
            let zone: Zone = serde_json::from_value(z.clone()).map_err(|e| format!("{id}: {e}"))?;
            if zone.name.trim().is_empty() || zone.kind.trim().is_empty() || !super::public::valid_slug(&zone.zone) {
                return Err(format!("{id}: empty name or kind, or zone is not a slug"));
            }
            zones[i] = Some(zone);
        }
        let zones: Vec<Zone> = zones
            .into_iter()
            .enumerate()
            .map(|(i, z)| z.ok_or_else(|| format!("no zone for region {:?}", map.regions[i].id)))
            .collect::<Result<_, _>>()?;
        for (i, z) in zones.iter().enumerate() {
            if zones[..i].iter().any(|o| o.name == z.name || o.zone == z.zone) {
                return Err(format!("zone {:?} / {:?} twice", z.zone, z.name));
            }
        }
        Ok(Self { name, zones })
    }

    /// The zones of the campaign (`meta_board.json`).
    pub fn get() -> &'static MetaBoard {
        static BOARD: OnceLock<MetaBoard> = OnceLock::new();
        BOARD.get_or_init(|| {
            MetaBoard::parse(include_str!("meta_board.json"), MetaMap::hai_shi_dao()).expect("meta_board.json")
        })
    }
}
