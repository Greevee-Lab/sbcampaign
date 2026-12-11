// SPDX-License-Identifier: AGPL-3.0-only
//! Meta campaign in the database (W822, K20): seasons, ownership, decided rounds.
//!
//! Tables: `sql/fork/w822_meta_map.sql`. Rules: `meta_map.rs`.
//!
//! **Hooks for the turn-change job (W821, `takt.rs`):**
//! - [`meta_map_hook`] is the body of `TaktHooks::meta_map(c, season_id, round,
//!   season_round)`: it runs inside the transaction of the job's `meta_map`
//!   step and decides the round ([`round_end`]).
//! - [`open_season`] when a season starts (its round 1 begins): creates the
//!   season with the start ownership, so the live state shows from turn 1 on.
//!   Idempotent. [`round_end`] opens the season itself when round 1 ends and
//!   nobody opened it.
//! - Both take a connection and work in a nested transaction (a savepoint in
//!   the caller's transaction, otherwise a transaction of their own).
//! - [`round_end`] is idempotent: a second call (a restart in the middle of the
//!   change) returns the stored result and changes nothing.
//!
//! **Input** ([`sector_quotas`]): sector wins of the round from `wartide`, the
//! strict leader of each sector like the game (`public::leader`), turns 1..=n.
//! When the rated battles (W820) change how `wartide` is filled, only this
//! function looks at the source.
//!
//! The live state (the running round after its finished turns) is not stored;
//! the export computes it from `wartide` ([`live_round`]).

use super::meta_map::{
    Change, MetaMap, Owner, Quota, ROUNDS_PER_SEASON, SIDES, play_round, possible, rank_quotas, season_standing,
};
use super::public::{self, RB_START_TURN, SECTORS_PER_TURN, TURNS_PER_ROUND};
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    #[error("database: {0}")]
    Db(#[from] sqlx::Error),
    #[error("meta campaign: {0}")]
    Rule(String),
}

fn rule<T>(msg: impl Into<String>) -> Result<T, MetaError> {
    Err(MetaError::Rule(msg.into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonRow {
    pub season: i32,
    pub first_round: i16,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecidedRound {
    pub round: i16,
    pub campaign_round: i16,
    pub decided_at: DateTime<Utc>,
    pub quotas: [Quota; 3],
    pub rank: [usize; 3],
    pub change: Option<Change>,
}

/// The running round as it stands after its finished turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRound {
    pub season: i32,
    pub round: i16,
    pub campaign_round: i16,
    /// The running turn (1..=8).
    pub turn: i16,
    /// Finished turns that count (0..=8).
    pub after_turn: i16,
    pub quotas: [Quota; 3],
}

fn side_index(s: &str) -> Result<usize, MetaError> {
    SIDES.iter().position(|x| *x == s).map_or_else(|| rule(format!("unknown side {s:?}")), Ok)
}

fn opt_side(s: Option<String>) -> Result<Owner, MetaError> {
    s.as_deref().map(side_index).transpose()
}

/// Quotas from the war tide rows `(map, [hsd, prf, rb])` of one round,
/// counting the turns 1..=`upto_turn`. Sector = map - map_base (0..24); RB
/// cannot win a sector before turn 3 (it is not in the war yet).
pub fn quotas_from_tides(tides: &[(i16, [i64; 3])], map_base: i16, upto_turn: i16) -> [Quota; 3] {
    let upto = upto_turn.clamp(0, TURNS_PER_ROUND);
    let mut won = [0i16; 3];
    for (m, p) in tides {
        let idx = m - map_base;
        if !(0..TURNS_PER_ROUND * SECTORS_PER_TURN).contains(&idx) {
            continue;
        }
        let turn = idx / SECTORS_PER_TURN + 1;
        if turn > upto {
            continue;
        }
        let mut p = *p;
        if turn < RB_START_TURN {
            p[2] = i64::MIN;
        }
        if let Some(l) = public::leader(&p) {
            won[l] += 1;
        }
    }
    [0, 1, 2].map(|s| Quota::new(won[s], possible(s, upto)).expect("won <= possible by construction"))
}

/// Input of the meta map: the sector quotas of a campaign round after `upto_turn` turns.
pub async fn sector_quotas(
    c: &mut PgConnection,
    campaign_round: i16,
    upto_turn: i16,
    map_base: i16,
) -> Result<[Quota; 3], sqlx::Error> {
    let rows: Vec<(i16, i32, i32, i32)> =
        sqlx::query_as("SELECT \"map\", hsd, prf, rb FROM public.wartide WHERE round = $1")
            .bind(campaign_round)
            .fetch_all(&mut *c)
            .await?;
    let tides: Vec<(i16, [i64; 3])> = rows.into_iter().map(|(m, h, p, b)| (m, [h.into(), p.into(), b.into()])).collect();
    Ok(quotas_from_tides(&tides, map_base, upto_turn))
}

const SEASON_COLS: &str = "season, first_round, started_at, ended_at";

/// Create the season with the start ownership; nothing happens when it exists
/// with the same first round. Another first round is an error.
pub async fn open_season(c: &mut PgConnection, season: i32, first_round: i16) -> Result<SeasonRow, MetaError> {
    let mut tx = sqlx::Connection::begin(&mut *c).await?;
    let row = open_season_tx(&mut tx, season, first_round).await?;
    tx.commit().await?;
    Ok(row)
}

async fn open_season_tx(c: &mut PgConnection, season: i32, first_round: i16) -> Result<SeasonRow, MetaError> {
    if season < 1 || first_round < 1 {
        return rule(format!("season {season} / first round {first_round} must be positive"));
    }
    let map = MetaMap::hai_shi_dao();
    let inserted = sqlx::query("INSERT INTO meta_season (season, map, first_round) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
        .bind(season)
        .bind(&map.id)
        .bind(first_round)
        .execute(&mut *c)
        .await?
        .rows_affected();
    if inserted == 1 {
        for r in &map.regions {
            sqlx::query("INSERT INTO meta_region (season, region, owner, since_round) VALUES ($1, $2, $3, 0)")
                .bind(season)
                .bind(&r.id)
                .bind(r.start.map(|s| SIDES[s]))
                .execute(&mut *c)
                .await?;
        }
    }
    let row = season_row(c, season, true).await?.expect("just created or present");
    if row.first_round != first_round {
        return rule(format!("season {season} starts with campaign round {}, not {first_round}", row.first_round));
    }
    Ok(row)
}

async fn season_row(c: &mut PgConnection, season: i32, lock: bool) -> Result<Option<SeasonRow>, sqlx::Error> {
    let sql = format!("SELECT {SEASON_COLS} FROM meta_season WHERE season = $1{}", if lock { " FOR UPDATE" } else { "" });
    let r: Option<(i32, i16, DateTime<Utc>, Option<DateTime<Utc>>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(season).fetch_optional(&mut *c).await?;
    Ok(r.map(|(season, first_round, started_at, ended_at)| SeasonRow { season, first_round, started_at, ended_at }))
}

/// Ownership of the season's regions in map order.
pub async fn owners(c: &mut PgConnection, season: i32) -> Result<Vec<Owner>, MetaError> {
    let map = MetaMap::hai_shi_dao();
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT region, owner FROM meta_region WHERE season = $1").bind(season).fetch_all(&mut *c).await?;
    let mut out: Vec<Option<Owner>> = vec![None; map.regions.len()];
    for (region, owner) in rows {
        let Some(i) = map.index(&region) else { return rule(format!("unknown region {region:?} in season {season}")) };
        out[i] = Some(opt_side(owner)?);
    }
    out.into_iter()
        .enumerate()
        .map(|(i, o)| o.map_or_else(|| rule(format!("region {} missing in season {season}", map.regions[i].id)), Ok))
        .collect()
}

const ROUND_COLS: &str = "round, campaign_round, decided_at, hsd_won, hsd_possible, prf_won, prf_possible, rb_won, \
     rb_possible, place1, place2, place3, change_region, change_from, change_to, change_hq";

type RoundRow = (
    i16,
    i16,
    DateTime<Utc>,
    i16,
    i16,
    i16,
    i16,
    i16,
    i16,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
);

fn decode_round(r: RoundRow) -> Result<DecidedRound, MetaError> {
    let map = MetaMap::hai_shi_dao();
    let (round, campaign_round, decided_at, hw, hp, pw, pp, rw, rp, p1, p2, p3, region, from, to, hq) = r;
    let q = |w, p| Quota::new(w, p).map_err(MetaError::Rule);
    let change = match (region, to) {
        (Some(region), Some(to)) => Some(Change {
            region: map.index(&region).map_or_else(|| rule(format!("unknown region {region:?}")), Ok)?,
            from: opt_side(from)?,
            to: side_index(&to)?,
            hq,
        }),
        _ => None,
    };
    Ok(DecidedRound {
        round,
        campaign_round,
        decided_at,
        quotas: [q(hw, hp)?, q(pw, pp)?, q(rw, rp)?],
        rank: [side_index(&p1)?, side_index(&p2)?, side_index(&p3)?],
        change,
    })
}

async fn rounds_of(c: &mut PgConnection, season: i32) -> Result<Vec<DecidedRound>, MetaError> {
    let rows: Vec<RoundRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROUND_COLS} FROM meta_round WHERE season = $1 ORDER BY round"
    )))
    .bind(season)
    .fetch_all(&mut *c)
    .await?;
    rows.into_iter().map(decode_round).collect()
}

/// Body of W821's `TaktHooks::meta_map(c, season_id, round, season_round)`:
/// decide round `season_round` of season `season_id` (campaign round `round`).
/// Rule violations (wrong order, unknown season) come back as
/// `sqlx::Error::InvalidArgument`, so the job's step fails and is retried.
pub async fn meta_map_hook(
    c: &mut PgConnection,
    season_id: i32,
    round: i16,
    season_round: i16,
    map_base: i16,
) -> Result<(), sqlx::Error> {
    match round_end(c, season_id, season_round, round, map_base).await {
        Ok(_) => Ok(()),
        Err(MetaError::Db(e)) => Err(e),
        Err(MetaError::Rule(m)) => Err(sqlx::Error::InvalidArgument(m)),
    }
}

/// The round-end hook: decide round `round` of `season` (campaign round
/// `campaign_round`) from the sector wins of all 8 turns. Idempotent.
pub async fn round_end(
    c: &mut PgConnection,
    season: i32,
    round: i16,
    campaign_round: i16,
    map_base: i16,
) -> Result<DecidedRound, MetaError> {
    if !(1..=ROUNDS_PER_SEASON).contains(&round) {
        return rule(format!("round {round} is not 1..={ROUNDS_PER_SEASON}"));
    }
    let map = MetaMap::hai_shi_dao();
    let mut tx = sqlx::Connection::begin(&mut *c).await?;
    let s = match season_row(&mut tx, season, true).await? {
        Some(s) => s,
        None if round == 1 => open_season_tx(&mut tx, season, campaign_round).await?,
        None => return rule(format!("season {season} was never opened")),
    };
    if campaign_round != s.first_round + round - 1 {
        return rule(format!(
            "season {season} round {round} is campaign round {}, not {campaign_round}",
            s.first_round + round - 1
        ));
    }
    let done = rounds_of(&mut tx, season).await?;
    if let Some(r) = done.iter().find(|r| r.round == round) {
        // Already decided (a restart in the middle of the turn change): nothing changes.
        return Ok(r.clone());
    }
    if s.ended_at.is_some() {
        return rule(format!("season {season} has ended"));
    }
    if done.len() as i16 != round - 1 {
        return rule(format!("season {season}: round {round} before round {}", done.len() + 1));
    }
    let before = owners(&mut tx, season).await?;
    let quotas = sector_quotas(&mut tx, campaign_round, TURNS_PER_ROUND, map_base).await?;
    let out = play_round(map, &before, &quotas, round == ROUNDS_PER_SEASON);
    let side = |s: usize| SIDES[s];
    let c = out.change;
    sqlx::query(
        "INSERT INTO meta_round (season, round, campaign_round, hsd_won, hsd_possible, prf_won, prf_possible,
             rb_won, rb_possible, place1, place2, place3, change_region, change_from, change_to, change_hq)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
    )
    .bind(season)
    .bind(round)
    .bind(campaign_round)
    .bind(quotas[0].won)
    .bind(quotas[0].possible)
    .bind(quotas[1].won)
    .bind(quotas[1].possible)
    .bind(quotas[2].won)
    .bind(quotas[2].possible)
    .bind(side(out.rank[0]))
    .bind(side(out.rank[1]))
    .bind(side(out.rank[2]))
    .bind(c.map(|c| map.regions[c.region].id.clone()))
    .bind(c.and_then(|c| c.from).map(side))
    .bind(c.map(|c| side(c.to)))
    .bind(c.is_some_and(|c| c.hq))
    .execute(&mut *tx)
    .await?;
    if let Some(c) = c {
        sqlx::query("UPDATE meta_region SET owner = $3, since_round = $4 WHERE season = $1 AND region = $2")
            .bind(season)
            .bind(&map.regions[c.region].id)
            .bind(side(c.to))
            .bind(round)
            .execute(&mut *tx)
            .await?;
    }
    if round == ROUNDS_PER_SEASON || c.is_some_and(|c| c.hq) {
        let mut all: Vec<[Quota; 3]> = done.iter().map(|r| r.quotas).collect();
        all.push(quotas);
        let st = season_standing(&out.owners_after, &all);
        sqlx::query(
            "UPDATE meta_season SET ended_at = now(), ended_round = $2, winner = $3, decided_by = $4 WHERE season = $1",
        )
        .bind(season)
        .bind(round)
        .bind(side(st.order[0]))
        .bind(st.decided_by.as_str())
        .execute(&mut *tx)
        .await?;
    }
    let stored = rounds_of(&mut tx, season).await?.into_iter().find(|r| r.round == round).expect("just inserted");
    tx.commit().await?;
    debug_assert_eq!(stored.rank, rank_quotas(&quotas));
    Ok(stored)
}

/// All seasons, oldest first.
pub async fn seasons(pool: &PgPool) -> Result<Vec<SeasonRow>, sqlx::Error> {
    let rows: Vec<(i32, i16, DateTime<Utc>, Option<DateTime<Utc>>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {SEASON_COLS} FROM meta_season ORDER BY season")))
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(season, first_round, started_at, ended_at)| SeasonRow { season, first_round, started_at, ended_at })
        .collect())
}

/// The decided rounds of a season, in order.
pub async fn decided_rounds(pool: &PgPool, season: i32) -> Result<Vec<DecidedRound>, MetaError> {
    let mut c = pool.acquire().await?;
    rounds_of(&mut c, season).await
}

/// The current campaign period from `settings`: (campaign round, turn).
pub async fn current_period(pool: &PgPool) -> Result<(i16, i16), sqlx::Error> {
    sqlx::query_as("SELECT round, turn FROM public.settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(pool).await
}

/// The running round of the open season at campaign round `cr`, turn `turn`,
/// counted over its finished turns. None: no open season (or not `only`), the
/// campaign round is outside the season, or the round is decided already.
pub async fn live_round(
    pool: &PgPool,
    (cr, turn): (i16, i16),
    map_base: i16,
    only: Option<i32>,
) -> Result<Option<LiveRound>, MetaError> {
    let mut c = pool.acquire().await?;
    let s: Option<(i32, i16)> = sqlx::query_as(
        "SELECT season, first_round FROM meta_season
         WHERE ended_at IS NULL AND first_round <= $1 AND ($2::integer IS NULL OR season = $2)
         ORDER BY first_round DESC LIMIT 1",
    )
    .bind(cr)
    .bind(only)
    .fetch_optional(&mut *c)
    .await?;
    let Some((season, first)) = s else { return Ok(None) };
    let round = cr - first + 1;
    if !(1..=ROUNDS_PER_SEASON).contains(&round) {
        return Ok(None);
    }
    let decided: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM meta_round WHERE season = $1 AND round = $2)")
        .bind(season)
        .bind(round)
        .fetch_one(&mut *c)
        .await?;
    if decided {
        return Ok(None);
    }
    let after_turn = (turn - 1).clamp(0, TURNS_PER_ROUND);
    let quotas = sector_quotas(&mut c, cr, after_turn, map_base).await?;
    Ok(Some(LiveRound { season, round, campaign_round: cr, turn, after_turn, quotas }))
}

/// VT names by type (`shop.name`).
pub async fn vt_names(pool: &PgPool) -> Result<HashMap<i16, String>, sqlx::Error> {
    let names: Vec<(i16, String)> = sqlx::query_as("SELECT \"type\", name FROM public.shop").fetch_all(pool).await?;
    Ok(names.into_iter().collect())
}

/// Season sums for `season.json`: pilots (leaderboard over the campaign
/// rounds), VTs per side and battles. Hidden players are left out, like schema 1.
pub async fn season_stats(
    pool: &PgPool,
    campaign_rounds: &[i16],
    vt_names: &HashMap<i16, String>,
) -> Result<super::meta_export::SeasonStats, sqlx::Error> {
    use super::meta_export::{SeasonPilot, SeasonStats};
    let hidden = public::HIDDEN;
    let rounds: Vec<i16> = campaign_rounds.to_vec();
    let rows: Vec<(Uuid, Option<String>, Option<String>, i64, i64, i64, i64, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT l.xuid, d.name, a.faction::text, SUM(l.stat4)::bigint, SUM(l.stat3)::bigint, SUM(l.stat5)::bigint,
                SUM(l.stat6)::bigint, SUM(l.stat7)::bigint
         FROM public.leaderboard l
         LEFT JOIN public.accounts a ON a.xuid = l.xuid
         LEFT JOIN core.display_name d ON d.player_id = l.xuid
         WHERE l.round = ANY($1) AND l.xuid NOT IN {hidden}
         GROUP BY l.xuid, d.name, a.faction"
    )))
    .bind(&rounds)
    .fetch_all(pool)
    .await?;
    let pilots = rows
        .into_iter()
        .filter(|r| [r.3, r.4, r.5, r.6, r.7].iter().any(|&v| v != 0))
        .map(|(player, name, side, points, kills, deaths, wins, sorties)| SeasonPilot {
            player,
            name,
            side,
            points,
            kills,
            deaths,
            wins,
            sorties,
        })
        .collect();
    let open = format!(
        "g.kind = 'user_points' AND g.annulled_at IS NULL AND g.round = ANY($1) AND g.player_id NOT IN {hidden}
         AND NOT EXISTS (SELECT 1 FROM core.identity i WHERE i.identity_id = g.identity_id AND i.suspended)"
    );
    let vts: Vec<(String, i16, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT g.faction::text, v.vt_type, count(*)
         FROM public.gateway_result g JOIN public.battle_vt v ON v.result_id = g.result_id
         WHERE {open} GROUP BY g.faction, v.vt_type"
    )))
    .bind(&rounds)
    .fetch_all(pool)
    .await?;
    let battles: i64 =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM public.gateway_result g WHERE {open}")))
            .bind(&rounds)
            .fetch_one(pool)
            .await?;
    Ok(SeasonStats {
        pilots,
        vts: vts.into_iter().map(|(f, t, n)| (f, public::vt_display_name(vt_names, t), n)).collect(),
        battles,
    })
}
