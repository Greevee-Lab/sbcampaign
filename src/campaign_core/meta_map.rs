// SPDX-License-Identifier: AGPL-3.0-only
//! Meta campaign "Feldzug um Regionen" (W822, K20): the rules, without the database.
//!
//! Rules (KONZEPT_KAMPAGNE.md section 11.4, tool `meta_karte_sim.py`):
//! - A season is a fixed map of 11 regions (Hai Shi Dao), start 3/3/3 plus 2
//!   neutral regions. Fighting does not change: the 24 sectors of a round.
//! - After every round the sides are placed by their **quota**: won sectors of
//!   the possible ones (HSD/PRF 24, RB 18, because RB joins in turn 3).
//! - **Place 1 takes one region from place 3**: a region of place 3 on the
//!   common border; if they do not border each other, an adjacent neutral
//!   region, otherwise one of place 2. Of the candidates the one with the most
//!   neighbours owned by the winner, on a tie the first in the fixed map order.
//!   Nobody chooses.
//! - A headquarters (HQ) is never a target, except in the final (round 5):
//!   when place 3 holds nothing but its HQ and the winner borders it, the HQ
//!   falls.
//! - Round 5 ends the season: most regions, then the highest sum of the
//!   quotas, then the order of the sides (HSD, PRF, RB) like the mockup.
//! - Only glory: nothing here changes money, VTs or prices.
//!
//! Decided here where the concept is silent (see the W822 report):
//! - Equal quotas: the order of the sides (HSD, PRF, RB); this is what the
//!   tool and the mockup do (stable sort).
//! - A round in which no side won a single sector changes no region (without
//!   it an empty round would hand HSD a region of RB).

use serde::Deserialize;
use std::{cmp::Ordering, sync::OnceLock};

/// Sides in the order of the game (`public::SIDES`).
pub use super::public::SIDES;
/// Rounds per season; the last one is the final.
pub const ROUNDS_PER_SEASON: i16 = 5;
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
    /// Owner at the start of a season.
    pub start: Owner,
    /// Indices of the neighbours (symmetric).
    pub neighbours: Vec<usize>,
    pub missions: Vec<u16>,
    pub lore: String,
}

/// The map of a season. The order of `regions` is the fixed tie order.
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

/// Won and possible sectors of one side in one round (or the part of it played so far).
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

    /// The quota in 1/2520 (exact); 0 when nothing was possible yet.
    pub fn units(&self) -> i64 {
        if self.possible == 0 { 0 } else { i64::from(self.won) * QUOTA_UNITS / i64::from(self.possible) }
    }

    /// The quota as a number (for the export only; the rules use `units`).
    pub fn ratio(&self) -> f64 {
        self.units() as f64 / QUOTA_UNITS as f64
    }
}

/// Possible sectors of a side after `turns` counted turns of a round:
/// 3 per turn, RB only from turn 3 (24 / 24 / 18 for a full round).
pub fn possible(side: usize, turns: i16) -> i16 {
    let turns = turns.clamp(0, TURNS_PER_ROUND);
    let in_war = if side == 2 { (turns - (RB_START_TURN - 1)).max(0) } else { turns };
    in_war * SECTORS_PER_TURN
}

/// Sides from first to last place; equal keys keep the order of the sides
/// (a stable sort, like `sorted(..., reverse=True)` in the tool).
pub fn rank_by<K>(keys: &[K; 3], cmp: impl Fn(&K, &K) -> Ordering) -> [usize; 3] {
    let mut r = [0, 1, 2];
    r.sort_by(|&a, &b| cmp(&keys[b], &keys[a]));
    r
}

/// Placement of a round by quota.
pub fn rank_quotas(q: &[Quota; 3]) -> [usize; 3] {
    rank_by(q, |a, b| a.units().cmp(&b.units()))
}

/// The region that changes after a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub region: usize,
    pub from: Owner,
    pub to: usize,
    /// An HQ fell (only in the final); the season is decided.
    pub hq: bool,
}

/// The rule of section 11.4: which region place 1 gets for the placement `rank`.
/// None when no region qualifies (the winner borders nothing it could take).
pub fn take(map: &MetaMap, owners: &[Owner], rank: [usize; 3], final_round: bool) -> Option<Change> {
    let [win, mid, last] = rank;
    if final_round {
        let hq = map.hq_of(last);
        if owners[hq] == Some(last) && count(owners, Some(last)) <= 1 && map.border(owners, hq, win) > 0 {
            return Some(Change { region: hq, from: Some(last), to: win, hq: true });
        }
    }
    for src in [Some(last), None, Some(mid)] {
        let best = (0..map.regions.len())
            .filter(|&r| owners[r] == src && map.regions[r].hq.is_none() && map.border(owners, r, win) > 0)
            // Most neighbours of the winner; on a tie the first in the map order.
            .max_by(|&a, &b| map.border(owners, a, win).cmp(&map.border(owners, b, win)).then(b.cmp(&a)));
        if let Some(region) = best {
            return Some(Change { region, from: src, to: win, hq: false });
        }
    }
    None
}

/// Result of one round on the meta map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundOutcome {
    pub rank: [usize; 3],
    pub change: Option<Change>,
    pub owners_after: Vec<Owner>,
}

/// Play one round: placement by quota, then the rule. A round without any won
/// sector changes nothing.
pub fn play_round(map: &MetaMap, owners: &[Owner], quotas: &[Quota; 3], final_round: bool) -> RoundOutcome {
    let rank = rank_quotas(quotas);
    let change = if quotas.iter().all(|q| q.won == 0) { None } else { take(map, owners, rank, final_round) };
    let mut owners_after = owners.to_vec();
    if let Some(c) = change {
        owners_after[c.region] = Some(c.to);
    }
    RoundOutcome { rank, change, owners_after }
}

/// What decided the season.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecidedBy {
    Regions,
    QuotaSum,
    /// Regions and quota sums equal: the order of the sides.
    Order,
}

impl DecidedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            DecidedBy::Regions => "regions",
            DecidedBy::QuotaSum => "quota_sum",
            DecidedBy::Order => "order",
        }
    }
}

/// Standing of the season: regions, sum of the quotas (in 1/2520), places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonStanding {
    pub regions: [usize; 3],
    pub quota_sum: [i64; 3],
    /// Sides from first to last.
    pub order: [usize; 3],
    pub decided_by: DecidedBy,
}

/// Season standing after the rounds `quotas` (all rounds of the season so
/// far, the running one included) with the owners `owners`.
pub fn season_standing(owners: &[Owner], quotas: &[[Quota; 3]]) -> SeasonStanding {
    let regions = [0, 1, 2].map(|s| count(owners, Some(s)));
    let quota_sum = [0, 1, 2].map(|s| quotas.iter().map(|q| q[s].units()).sum::<i64>());
    let keys = [0, 1, 2].map(|s| (regions[s], quota_sum[s]));
    let order = rank_by(&keys, |a, b| a.cmp(b));
    let (a, b) = (keys[order[0]], keys[order[1]]);
    let decided_by = if a.0 != b.0 {
        DecidedBy::Regions
    } else if a.1 != b.1 {
        DecidedBy::QuotaSum
    } else {
        DecidedBy::Order
    };
    SeasonStanding { regions, quota_sum, order, decided_by }
}

/// The six possible placements in the order of the mockup.
pub const PLACEMENTS: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];

/// For the final: what each of the six placements would do (change, season
/// winner). `quotas` are the season's quotas including the running final.
pub fn finale_options(
    map: &MetaMap,
    owners: &[Owner],
    quotas: &[[Quota; 3]],
) -> Vec<([usize; 3], Option<Change>, SeasonStanding)> {
    PLACEMENTS
        .iter()
        .map(|&p| {
            let change = take(map, owners, p, true);
            let mut after = owners.to_vec();
            if let Some(c) = change {
                after[c.region] = Some(c.to);
            }
            (p, change, season_standing(&after, quotas))
        })
        .collect()
}
