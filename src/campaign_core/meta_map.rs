// SPDX-License-Identifier: AGPL-3.0-only
//! Meta campaign "Feldzug um Regionen" as an open war (W822, K20): the rules,
//! without the database.
//!
//! Rules (KONZEPT_KAMPAGNE.md sections 11.4 no. 1-4 and 6, and 11.5 "Offener
//! Krieg"; tool `meta_karte_sim.py`, functions `take_open` / `war_open`):
//! - A war is fought on a fixed map of 11 regions (Hai Shi Dao), start 3/3/3
//!   plus 2 neutral regions. Fighting does not change: the sectors of a turn.
//! - After **every turn** the sides are placed by their quota of this turn:
//!   won sectors of the possible ones (3 per turn; RB only from turn 3 of a
//!   round, before that it is not compared at all).
//! - **Place 1 takes one region from the last place**: a region of the last
//!   place on the common border; if they do not border each other, an
//!   adjacent neutral region, otherwise one of place 2. Of the candidates the
//!   one with the most neighbours owned by the winner, on a tie the first in
//!   the fixed map order. Nobody chooses. A side's own HQ is never a candidate.
//! - **HQ:** it falls when its side holds nothing else, is last in the turn and
//!   the winner borders it. The side is out of the war (on the map; its pilots
//!   play on). With two sides left the winner takes from the loser; with one
//!   side left it takes adjacent neutral regions.
//! - **End of the war:** one side holds all 11 regions. The next war starts at
//!   the next turn on the start map. Wars do not depend on campaign seasons.
//! - Only glory: nothing here changes money, VTs or prices.
//!
//! Decided here where the concept is silent (see the W822 report):
//! - Equal quotas: more war points in the turn's sectors first, then the
//!   order of the sides (HSD, PRF, RB). The tool never ties (its quotas are
//!   real numbers); a turn has only 3 sectors, so ties are common, and the
//!   order of the sides alone would favour HSD every time.
//! - A turn in which no compared side won a single sector changes no region.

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

/// A region that changes owner after a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub region: usize,
    pub from: Owner,
    pub to: usize,
    /// The HQ of `from` fell: that side is out of the war.
    pub hq: bool,
}

/// The rule of sections 11.4 no. 4 and 11.5 (`take_open` in the tool): which
/// region place 1 of `rank` gets. `rank` holds the compared sides, first to
/// last; with a single side it takes neutral regions only. None when nothing
/// qualifies.
pub fn take_open(map: &MetaMap, owners: &[Owner], rank: &[usize]) -> Option<Change> {
    let &win = rank.first()?;
    let last: Owner = if rank.len() > 1 { rank.last().copied() } else { None };
    let mid: Option<Owner> = (rank.len() == 3).then(|| Some(rank[1]));
    if let Some(l) = last {
        let hq = map.hq_of(l);
        if owners[hq] == Some(l) && count(owners, Some(l)) == 1 && map.border(owners, hq, win) > 0 {
            return Some(Change { region: hq, from: Some(l), to: win, hq: true });
        }
    }
    for src in [Some(last), Some(None), mid].into_iter().flatten() {
        let best = (0..map.regions.len())
            .filter(|&r| owners[r] == src && map.border(owners, r, win) > 0)
            // A side's own HQ only falls by the rule above.
            .filter(|&r| src.is_none() || map.regions[r].hq != src)
            // Most neighbours of the winner; on a tie the first in the map order.
            .max_by(|&a, &b| map.border(owners, a, win).cmp(&map.border(owners, b, win)).then(b.cmp(&a)));
        if let Some(region) = best {
            return Some(Change { region, from: src, to: win, hq: false });
        }
    }
    None
}

/// Result of one turn on the map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    /// Compared sides, first to last.
    pub rank: Vec<usize>,
    pub change: Option<Change>,
    pub owners_after: Vec<Owner>,
    /// The side that is out of the war after this turn (its HQ fell).
    pub out: Option<usize>,
    /// The side that holds every region after this turn: the war is over.
    pub war_won: Option<usize>,
}

/// Apply the placement `rank` (no check of quotas; the tool's loop).
pub fn apply_rank(map: &MetaMap, owners: &[Owner], rank: Vec<usize>) -> TurnOutcome {
    let change = take_open(map, owners, &rank);
    outcome(map, owners, rank, change)
}

fn outcome(map: &MetaMap, owners: &[Owner], rank: Vec<usize>, change: Option<Change>) -> TurnOutcome {
    let mut owners_after = owners.to_vec();
    if let Some(c) = change {
        owners_after[c.region] = Some(c.to);
    }
    let out = change.filter(|c| c.hq).and_then(|c| c.from);
    let war_won = change.map(|c| c.to).filter(|&w| count(&owners_after, Some(w)) == map.regions.len());
    TurnOutcome { rank, change, owners_after, out, war_won }
}

/// Play one turn: placement of the compared sides, then the rule. A turn in
/// which no compared side won a sector changes nothing.
pub fn play_turn(map: &MetaMap, owners: &[Owner], alive: [bool; 3], score: &TurnScore) -> TurnOutcome {
    let rank = rank_turn(score, alive);
    let any_win = rank.iter().any(|&s| score.quotas[s].won > 0);
    let change = if any_win { take_open(map, owners, &rank) } else { None };
    outcome(map, owners, rank, change)
}

/// The orders of the placement, as indices into the sorted compared sides.
const PLACEMENTS: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];

/// Every placement of the compared sides `sides` with what it would do (for
/// the live state: "who can take what in this turn").
pub fn turn_options(map: &MetaMap, owners: &[Owner], sides: &[usize]) -> Vec<(Vec<usize>, Option<Change>)> {
    let mut s = sides.to_vec();
    s.sort_unstable();
    let orders: Vec<Vec<usize>> = match s.len() {
        0 => Vec::new(),
        1 => vec![s.clone()],
        2 => vec![vec![s[0], s[1]], vec![s[1], s[0]]],
        _ => PLACEMENTS.iter().map(|p| p.iter().map(|&i| s[i]).collect()).collect(),
    };
    orders
        .into_iter()
        .map(|p| {
            let c = take_open(map, owners, &p);
            (p, c)
        })
        .collect()
}

/// Sides still in the war after the HQ falls `outs`.
pub fn alive_after(outs: impl IntoIterator<Item = usize>) -> [bool; 3] {
    let mut a = [true; 3];
    for s in outs {
        a[s] = false;
    }
    a
}

/// Round and turn after (round, turn).
pub fn next_turn(round: i16, turn: i16) -> (i16, i16) {
    if turn < TURNS_PER_ROUND { (round, turn + 1) } else { (round + 1, 1) }
}

/// Regions per side.
pub fn regions_per_side(owners: &[Owner]) -> [usize; 3] {
    [0, 1, 2].map(|s| count(owners, Some(s)))
}
