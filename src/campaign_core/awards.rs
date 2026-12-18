// SPDX-License-Identifier: AGPL-3.0-only
//! W832 (K11, #206): turn awards and round rank of the Steelbound campaign
//! rules (KONZEPT_KAMPAGNE.md §3.5, KONZEPT_KAMPAGNE_VERLAUF.md §4.9, §6.1).
//!
//! **Turn awards** ([`turn_awards`], takt hook `turn_awards`; replaces the
//! upstream `give_turn_award` under `[campaign] steelbound_rules`):
//!
//! - Only **scored battles** count (`battle_scored_pilot`, with the stats as
//!   booked after the farm brake, `gateway_result.applied_points`). Upstream
//!   summed every leaderboard row, also of unpaired or annulled battles.
//! - Categories (the order of `awards.rank1..rank4`): 1 accuracy (hits /
//!   shots, at least [`MIN_SHOTS`] shots in the turn), 2 kill points, 3 win
//!   rate (won scored battles / scored battles, at least [`MIN_MISSIONS`]
//!   battles; the result is the server's decision, not the game's stat), 4
//!   base captures. Kill points, wins and base captures need more than 0.
//! - Places: the best 25 % of the **rated pilots of the turn** (pilots with
//!   at least one scored battle), at least 3, at most 10 ([`places`]); per
//!   category only pilots that qualify. Equal scores share a place
//!   (1, 1, 3, ...); every pilot within the places is awarded.
//! - Written like upstream (`set_award_rank`, table `awards`): the game
//!   offers one award per pilot and turn by the best place, turns 1-5 supply
//!   points (`turn_points`), from turn 6 places 1-3 a VT of the side
//!   (`*_turn_awards`) or supply points. The places are also kept in
//!   `award_place` for the round rank (the `awards` row goes with the claim).
//!
//! **Round rank** ([`round_rank`], at the round end before the carry-over):
//! the pilot's side is the side of most of his turns; score = active turns
//! + per turn placement 4 (place 1), 3 (2), 2 (3), 1 (4 and lower); at least
//!   [`MIN_ACTIVE_TURNS`] active turns, otherwise no rank. Ties: kill points of
//!   the round, then the player id (stable). Per side: place 1 = round prize 1,
//!   then places up to 10 % (at least place 2) = round prize 2-3, then up to
//!   30 % (at least one more place) = round prize 4-10 ([`prize_of`]).

use crate::client::Faction;
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

/// Accuracy needs this many shots in the turn (Capcom, upstream).
pub const MIN_SHOTS: i64 = 50;
/// Win rate needs this many scored battles in the turn (#206; upstream 5).
pub const MIN_MISSIONS: i64 = 3;
/// Round rank needs this many active turns.
pub const MIN_ACTIVE_TURNS: i64 = 3;
/// Fewest and most places per category.
pub const PLACES_MIN: usize = 3;
pub const PLACES_MAX: usize = 10;

/// A pilot's sums over his scored battles of one turn.
#[derive(Clone)]
pub struct TurnStats {
    pub player: Uuid,
    pub faction: Faction,
    pub hits: i64,
    pub shots: i64,
    pub kill_points: i64,
    pub base_captures: i64,
    pub battles: i64,
    pub wins: i64,
}

/// Places per category for `rated` pilots: 25 %, at least 3, at most 10
/// (rounded up).
pub fn places(rated: usize) -> usize {
    rated.div_ceil(4).clamp(PLACES_MIN, PLACES_MAX)
}

/// Score of a pilot in a category (1..=4), `None` = does not qualify.
pub fn category_score(s: &TurnStats, category: u8) -> Option<f64> {
    match category {
        1 if s.shots >= MIN_SHOTS => Some(s.hits as f64 / s.shots as f64),
        2 if s.kill_points > 0 => Some(s.kill_points as f64),
        3 if s.battles >= MIN_MISSIONS && s.wins > 0 => Some(s.wins as f64 / s.battles as f64),
        4 if s.base_captures > 0 => Some(s.base_captures as f64),
        _ => None,
    }
}

/// Turn award places: `(player, category, place, score)` for every pilot
/// within the places of a category. Pure; see the module documentation.
pub fn turn_places(stats: &[TurnStats]) -> Vec<(Uuid, u8, u32, f64)> {
    let limit = places(stats.len());
    let mut out = Vec::new();
    for category in 1..=4u8 {
        let mut scored: Vec<(Uuid, f64)> =
            stats.iter().filter_map(|s| category_score(s, category).map(|v| (s.player, v))).collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut place = 0u32;
        for (i, &(player, score)) in scored.iter().enumerate() {
            if i == 0 || score < scored[i - 1].1 {
                place = i as u32 + 1;
            }
            if place as usize > limit {
                break;
            }
            out.push((player, category, place, score));
        }
    }
    out
}

/// Sums of every pilot with a scored battle in (round, turn).
pub async fn turn_stats(c: &mut PgConnection, round: i16, turn: i16) -> Result<Vec<TurnStats>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        player_id: Uuid,
        faction: Faction,
        hits: i64,
        shots: i64,
        kill_points: i64,
        base_captures: i64,
        battles: i64,
        wins: i64,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT s.player_id, mode() WITHIN GROUP (ORDER BY s.faction) AS faction,
                coalesce(sum(x.p[1]), 0)::bigint AS hits, coalesce(sum(x.p[2]), 0)::bigint AS shots,
                coalesce(sum(x.p[4]), 0)::bigint AS kill_points, coalesce(sum(x.p[8]), 0)::bigint AS base_captures,
                count(*) AS battles, count(*) FILTER (WHERE s.won) AS wins
         FROM battle_scored_pilot s
         JOIN gateway_result g ON g.result_id = s.result_id
         CROSS JOIN LATERAL (SELECT coalesce(g.applied_points, g.points)) AS x(p)
         WHERE s.round = $1 AND s.turn = $2
         GROUP BY s.player_id ORDER BY s.player_id",
    )
    .bind(round)
    .bind(turn)
    .fetch_all(c)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| TurnStats {
            player: r.player_id,
            faction: r.faction,
            hits: r.hits,
            shots: r.shots,
            kill_points: r.kill_points,
            base_captures: r.base_captures,
            battles: r.battles,
            wins: r.wins,
        })
        .collect())
}

/// Turn awards of (round, turn) from its scored battles (takt hook, in the
/// step's transaction). Idempotent: the same places again.
pub async fn turn_awards(c: &mut PgConnection, round: i16, turn: i16) -> Result<usize, sqlx::Error> {
    let stats = turn_stats(c, round, turn).await?;
    let side: HashMap<Uuid, Faction> = stats.iter().map(|s| (s.player, s.faction)).collect();
    let placed = turn_places(&stats);
    for &(player, category, place, score) in &placed {
        let mut ranks = [None::<i32>; 4];
        ranks[usize::from(category - 1)] = Some(place as i32);
        sqlx::query("CALL set_award_rank($1, $2, $3, $4, $5, $6, $7)")
            .bind(player)
            .bind(round)
            .bind(turn)
            .bind(ranks[0])
            .bind(ranks[1])
            .bind(ranks[2])
            .bind(ranks[3])
            .execute(&mut *c)
            .await?;
        sqlx::query(
            "INSERT INTO award_place (round, turn, player_id, category, place, score, faction)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (round, turn, player_id, category) DO UPDATE SET place = EXCLUDED.place, score = EXCLUDED.score,
                 faction = EXCLUDED.faction",
        )
        .bind(round)
        .bind(turn)
        .bind(player)
        .bind(i16::from(category))
        .bind(place as i32)
        .bind(score)
        .bind(side[&player])
        .execute(&mut *c)
        .await?;
    }
    Ok(placed.len())
}

// ---------------------------------------------------------------------------
// Round rank

/// Points of one turn placement for the round score.
#[cfg(test)]
pub fn placement_points(place: u32) -> i64 {
    match place {
        1 => 4,
        2 => 3,
        3 => 2,
        _ => 1,
    }
}

/// One pilot's round summary.
#[derive(Clone)]
pub struct RoundEntry {
    pub player: Uuid,
    pub faction: Faction,
    pub active_turns: i64,
    pub placement_points: i64,
    pub kill_points: i64,
}

impl RoundEntry {
    pub fn score(&self) -> i64 {
        self.active_turns + self.placement_points
    }
    pub fn ranked(&self) -> bool {
        self.active_turns >= MIN_ACTIVE_TURNS
    }
}

/// Round prize bracket of a place in the side ranking of `ranked` pilots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prize {
    /// Round prize 1 of the side (Juggernaut, Quasar, Earth Shaker, Macabre).
    First,
    /// Round prize 2-3 (Gen 3 or strong Gen 2).
    Top10,
    /// Round prize 4-10 (Gen 2).
    Top30,
}

impl Prize {
    pub fn as_db(self) -> &'static str {
        match self {
            Prize::First => "first",
            Prize::Top10 => "top10",
            Prize::Top30 => "top30",
        }
    }
}

/// Bracket of `place` (1-based) among `ranked` pilots of a side: place 1;
/// up to 10 % (at least place 2); up to 30 % (at least one place more).
pub fn prize_of(place: usize, ranked: usize) -> Option<Prize> {
    let top10 = (ranked * 10).div_ceil(100).max(2);
    let top30 = (ranked * 30).div_ceil(100).max(top10 + 1);
    match place {
        0 => None,
        _ if place > ranked => None,
        1 => Some(Prize::First),
        p if p <= top10 => Some(Prize::Top10),
        p if p <= top30 => Some(Prize::Top30),
        _ => None,
    }
}

/// Index into the side's `*_round_awards` list of the configuration (round
/// prize 1..10) for a place and its bracket.
pub fn prize_index(place: usize, prize: Prize) -> usize {
    match prize {
        Prize::First => 0,
        Prize::Top10 => (place - 1).clamp(1, 2),
        Prize::Top30 => (place - 1).clamp(3, 9),
    }
}

/// Side ranking: ranked pilots of one side, best first, with place and
/// bracket. Pure.
pub fn side_ranking(entries: &[RoundEntry]) -> Vec<(Uuid, usize, Option<Prize>)> {
    let mut ranked: Vec<&RoundEntry> = entries.iter().filter(|e| e.ranked()).collect();
    ranked.sort_by(|a, b| b.score().cmp(&a.score()).then(b.kill_points.cmp(&a.kill_points)).then(a.player.cmp(&b.player)));
    let n = ranked.len();
    ranked.iter().enumerate().map(|(i, e)| (e.player, i + 1, prize_of(i + 1, n))).collect()
}

/// Round prize VT of a side and bracket from the configuration.
pub fn prize_type(cfg: &crate::CampaignConfig, faction: Faction, place: usize, prize: Prize) -> Option<u16> {
    let list: &[u16] = match faction {
        Faction::Hsd => &cfg.hsd_round_awards,
        Faction::Prf => &cfg.prf_round_awards,
        Faction::Rb => &cfg.rb_round_awards,
        Faction::Jar => &cfg.jar_round_awards,
        Faction::None => &[],
    };
    list.get(prize_index(place, prize)).copied()
}

/// Round summaries of every pilot with a scored battle in `round`.
pub async fn round_entries(c: &mut PgConnection, round: i16) -> Result<Vec<RoundEntry>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        player_id: Uuid,
        faction: Faction,
        active_turns: i64,
        kill_points: i64,
        placement_points: i64,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "WITH t AS (
             SELECT s.player_id, s.turn, mode() WITHIN GROUP (ORDER BY s.faction) AS faction,
                    coalesce(sum(x.p[4]), 0)::bigint AS kp
             FROM battle_scored_pilot s
             JOIN gateway_result g ON g.result_id = s.result_id
             CROSS JOIN LATERAL (SELECT coalesce(g.applied_points, g.points)) AS x(p)
             WHERE s.round = $1
             GROUP BY s.player_id, s.turn)
         SELECT t.player_id, mode() WITHIN GROUP (ORDER BY t.faction) AS faction, count(*) AS active_turns,
                sum(t.kp)::bigint AS kill_points,
                coalesce((SELECT sum(CASE a.place WHEN 1 THEN 4 WHEN 2 THEN 3 WHEN 3 THEN 2 ELSE 1 END)
                          FROM award_place a WHERE a.round = $1 AND a.player_id = t.player_id), 0)::bigint AS placement_points
         FROM t GROUP BY t.player_id ORDER BY t.player_id",
    )
    .bind(round)
    .fetch_all(c)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| RoundEntry {
            player: r.player_id,
            faction: r.faction,
            active_turns: r.active_turns,
            placement_points: r.placement_points,
            kill_points: r.kill_points,
        })
        .collect())
}

/// Round rank of `round` into `round_rank` (idempotent). Returns the
/// entries with place and prize: `(entry, place, prize, prize VT)`.
pub async fn round_rank(
    c: &mut PgConnection,
    cfg: &crate::CampaignConfig,
    round: i16,
) -> Result<Vec<(RoundEntry, Option<usize>, Option<Prize>, Option<u16>)>, sqlx::Error> {
    let entries = round_entries(c, round).await?;
    let mut out = Vec::with_capacity(entries.len());
    for side in [Faction::Hsd, Faction::Prf, Faction::Rb, Faction::Jar] {
        let of_side: Vec<RoundEntry> = entries.iter().filter(|e| e.faction as u8 == side as u8).cloned().collect();
        let ranking = side_ranking(&of_side);
        for e in of_side {
            let r = ranking.iter().find(|(p, _, _)| *p == e.player);
            let place = r.map(|&(_, p, _)| p);
            let prize = r.and_then(|&(_, _, z)| z);
            let vt = match (place, prize) {
                (Some(p), Some(z)) => prize_type(cfg, side, p, z),
                _ => None,
            };
            sqlx::query(
                "INSERT INTO round_rank (round, player_id, faction, active_turns, score, kill_points, place, prize, prize_type)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                 ON CONFLICT (round, player_id) DO UPDATE SET faction = EXCLUDED.faction, active_turns = EXCLUDED.active_turns,
                     score = EXCLUDED.score, kill_points = EXCLUDED.kill_points, place = EXCLUDED.place,
                     prize = EXCLUDED.prize, prize_type = EXCLUDED.prize_type",
            )
            .bind(round)
            .bind(e.player)
            .bind(side)
            .bind(e.active_turns as i16)
            .bind(e.score() as i32)
            .bind(e.kill_points)
            .bind(place.map(|p| p as i32))
            .bind(prize.map(Prize::as_db))
            .bind(vt.map(|t| t as i16))
            .execute(&mut *c)
            .await?;
            out.push((e, place, prize, vt));
        }
    }
    Ok(out)
}
