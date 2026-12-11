// SPDX-License-Identifier: AGPL-3.0-only
//! Meta campaign in the database (W822, K20): wars, ownership, decided turns.
//!
//! Tables: `sql/fork/w822_meta_map.sql` (schema `meta`, untouched by the
//! season reset). Rules: `meta_map.rs` (KONZEPT_KAMPAGNE.md 11.5, open war).
//!
//! **Hooks for the turn-change job (W821, `takt.rs`):**
//! - [`turn_hook`] is the body of a turn-end hook `(c, round, turn, turn_end)`:
//!   it runs inside the transaction of the job's step at the end of **every**
//!   turn (`turn_end` = `settings."period"` of the ending turn) and decides the
//!   turn ([`turn_end`]).
//! - [`open_war`] when the campaign starts: creates war 1 with the start
//!   ownership, so the live state shows from the first turn on. Idempotent;
//!   [`turn_end`] opens war 1 itself when nobody did.
//! - Both take a connection and work in a nested transaction (a savepoint in
//!   the caller's transaction, otherwise a transaction of their own).
//! - [`turn_end`] is idempotent: a second call for the same turn end (a
//!   restart in the middle of the change) returns the stored result and
//!   changes nothing.
//!
//! **Input** ([`turn_score`]): sector wins of the turn from `wartide`, the
//! strict leader of each sector like the game (`public::leader`), and the war
//! points of the turn's sectors. When the rated battles (W820) change how
//! `wartide` is filled, only this function looks at the source.
//!
//! The live state (the running turn as it stands) is not stored; the export
//! computes it from `wartide` ([`live_turn`]).

use super::meta_map::{
    Change, MetaMap, Owner, Quota, SIDES, TurnScore, alive_after, play_turn, possible_in_turn, rank_turn,
};
use super::public::{self, SECTORS_PER_TURN, TURNS_PER_ROUND};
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

/// A war.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarRow {
    pub war: i32,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub winner: Option<usize>,
}

/// A decided turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecidedTurn {
    pub turn_end: DateTime<Utc>,
    pub war: i32,
    /// Turn of the war, 1, 2, ...
    pub week: i32,
    /// Campaign season as the meta map counts it (a new one whenever the round counter starts over).
    pub season: i16,
    pub round: i16,
    pub turn: i16,
    pub score: TurnScore,
    /// Compared sides, first to last.
    pub rank: Vec<usize>,
    pub change: Option<Change>,
    pub war_won: bool,
    pub battles: i32,
    pub decided_at: DateTime<Utc>,
}

/// The running turn as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTurn {
    pub war: i32,
    pub week: i32,
    pub round: i16,
    pub turn: i16,
    pub ends_at: DateTime<Utc>,
    pub score: TurnScore,
}

fn side_index(s: &str) -> Result<usize, MetaError> {
    SIDES.iter().position(|x| *x == s).map_or_else(|| rule(format!("unknown side {s:?}")), Ok)
}

fn opt_side(s: Option<String>) -> Result<Owner, MetaError> {
    s.as_deref().map(side_index).transpose()
}

/// Score of turn `turn` from the war tide rows `(map, [hsd, prf, rb])` of its
/// round. Sector = map - map_base; the turn's sectors are 3 x (turn - 1) ..
/// 3 x turn. RB cannot win a sector before turn 3 (it is not in the war yet).
pub fn score_from_tides(tides: &[(i16, [i64; 3])], map_base: i16, turn: i16) -> TurnScore {
    let mut won = [0i16; 3];
    let mut points = [0i64; 3];
    let first = (turn - 1) * SECTORS_PER_TURN;
    for (m, p) in tides {
        let idx = m - map_base;
        if !(first..first + SECTORS_PER_TURN).contains(&idx) {
            continue;
        }
        let mut p = *p;
        for s in 0..3 {
            if possible_in_turn(s, turn) == 0 {
                p[s] = i64::MIN;
            } else {
                points[s] += p[s];
            }
        }
        if let Some(l) = public::leader(&p) {
            won[l] += 1;
        }
    }
    TurnScore::new(turn, won, points).expect("won <= possible by construction")
}

/// Input of the meta map: the score of (round, turn) as `wartide` stands now.
pub async fn turn_score(c: &mut PgConnection, round: i16, turn: i16, map_base: i16) -> Result<TurnScore, MetaError> {
    if !(1..=TURNS_PER_ROUND).contains(&turn) {
        return rule(format!("turn {turn} is not 1..={TURNS_PER_ROUND}"));
    }
    let rows: Vec<(i16, i32, i32, i32)> =
        sqlx::query_as("SELECT \"map\", hsd, prf, rb FROM public.wartide WHERE round = $1")
            .bind(round)
            .fetch_all(&mut *c)
            .await?;
    let tides: Vec<(i16, [i64; 3])> = rows.into_iter().map(|(m, h, p, b)| (m, [h.into(), p.into(), b.into()])).collect();
    Ok(score_from_tides(&tides, map_base, turn))
}

const WAR_COLS: &str = "war, started_at, ended_at, winner";

type WarTuple = (i32, DateTime<Utc>, Option<DateTime<Utc>>, Option<String>);

fn decode_war((war, started_at, ended_at, winner): WarTuple) -> Result<WarRow, MetaError> {
    Ok(WarRow { war, started_at, ended_at, winner: opt_side(winner)? })
}

/// The newest war (locked when `lock`).
async fn latest_war(c: &mut PgConnection, lock: bool) -> Result<Option<WarRow>, MetaError> {
    let sql = format!("SELECT {WAR_COLS} FROM meta.war ORDER BY war DESC LIMIT 1{}", if lock { " FOR UPDATE" } else { "" });
    let r: Option<WarTuple> = sqlx::query_as(sqlx::AssertSqlSafe(sql)).fetch_optional(&mut *c).await?;
    r.map(decode_war).transpose()
}

/// Create war `war` with the start ownership.
async fn create_war(c: &mut PgConnection, war: i32, started_at: DateTime<Utc>) -> Result<(), MetaError> {
    let map = MetaMap::hai_shi_dao();
    sqlx::query("INSERT INTO meta.war (war, map, started_at) VALUES ($1, $2, $3)")
        .bind(war)
        .bind(&map.id)
        .bind(started_at)
        .execute(&mut *c)
        .await?;
    for r in &map.regions {
        sqlx::query("INSERT INTO meta.region (war, region, owner) VALUES ($1, $2, $3)")
            .bind(war)
            .bind(&r.id)
            .bind(r.start.map(|s| SIDES[s]))
            .execute(&mut *c)
            .await?;
    }
    Ok(())
}

/// Make sure a war exists: create war 1 (started at `at`) when there is none.
/// Returns the newest war. Idempotent.
pub async fn open_war(c: &mut PgConnection, at: DateTime<Utc>) -> Result<WarRow, MetaError> {
    let mut tx = sqlx::Connection::begin(&mut *c).await?;
    // Serialize the first creation (two callers at once would both see no war).
    sqlx::query("LOCK TABLE meta.war IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    let w = match latest_war(&mut tx, true).await? {
        Some(w) => w,
        None => {
            create_war(&mut tx, 1, at).await?;
            latest_war(&mut tx, true).await?.expect("just created")
        }
    };
    tx.commit().await?;
    Ok(w)
}

/// W835: open war 1 when no war exists (the campaign starts). Cheap when a war
/// exists (one indexed read, no lock), so the turn-change job can call it on
/// every run; the creation itself is [`open_war`] (serialized, idempotent).
/// A war that ends opens the next one itself ([`turn_end`]).
pub async fn ensure_war(c: &mut PgConnection, at: DateTime<Utc>) -> Result<(), sqlx::Error> {
    let any: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM meta.war)").fetch_one(&mut *c).await?;
    if any {
        return Ok(());
    }
    match open_war(c, at).await {
        Ok(_) => Ok(()),
        Err(MetaError::Db(e)) => Err(e),
        Err(MetaError::Rule(m)) => Err(sqlx::Error::InvalidArgument(m)),
    }
}

/// W835: map base of the game's map numbers for the turn-change job
/// (`[public] map_base`, the same value the export uses).
static MAP_BASE: std::sync::OnceLock<i16> = std::sync::OnceLock::new();

/// Read `[public] map_base` once at start (default
/// [`public::DEFAULT_MAP_BASE`]).
pub fn init(root: &toml::Table) -> Result<i16, String> {
    let base = public::parse_map_base(root)?;
    let _ = MAP_BASE.set(base);
    Ok(base)
}

/// The map base for the war step ([`init`], otherwise the default).
pub fn map_base() -> i16 {
    MAP_BASE.get().copied().unwrap_or(public::DEFAULT_MAP_BASE)
}

/// Ownership of the war's regions in map order.
pub async fn owners(c: &mut PgConnection, war: i32) -> Result<Vec<Owner>, MetaError> {
    let map = MetaMap::hai_shi_dao();
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT region, owner FROM meta.region WHERE war = $1").bind(war).fetch_all(&mut *c).await?;
    let mut out: Vec<Option<Owner>> = vec![None; map.regions.len()];
    for (region, owner) in rows {
        let Some(i) = map.index(&region) else { return rule(format!("unknown region {region:?} in war {war}")) };
        out[i] = Some(opt_side(owner)?);
    }
    out.into_iter()
        .enumerate()
        .map(|(i, o)| o.map_or_else(|| rule(format!("region {} missing in war {war}", map.regions[i].id)), Ok))
        .collect()
}

const TURN_COLS: &str = "turn_end, war, week, season, round, turn, hsd_won, hsd_possible, prf_won, prf_possible, \
     rb_won, rb_possible, hsd_points, prf_points, rb_points, placement, change_region, change_from, change_to, \
     change_hq, war_won, battles, decided_at";

#[derive(sqlx::FromRow)]
struct TurnRow {
    turn_end: DateTime<Utc>,
    war: i32,
    week: i32,
    season: i16,
    round: i16,
    turn: i16,
    hsd_won: i16,
    hsd_possible: i16,
    prf_won: i16,
    prf_possible: i16,
    rb_won: i16,
    rb_possible: i16,
    hsd_points: i64,
    prf_points: i64,
    rb_points: i64,
    placement: Vec<String>,
    change_region: Option<String>,
    change_from: Option<String>,
    change_to: Option<String>,
    change_hq: bool,
    war_won: bool,
    battles: i32,
    decided_at: DateTime<Utc>,
}

fn decode_turn(r: TurnRow) -> Result<DecidedTurn, MetaError> {
    let map = MetaMap::hai_shi_dao();
    let q = |w, p| Quota::new(w, p).map_err(MetaError::Rule);
    let change = match (r.change_region, r.change_to) {
        (Some(region), Some(to)) => Some(Change {
            region: map.index(&region).map_or_else(|| rule(format!("unknown region {region:?}")), Ok)?,
            from: opt_side(r.change_from)?,
            to: side_index(&to)?,
            hq: r.change_hq,
        }),
        _ => None,
    };
    Ok(DecidedTurn {
        turn_end: r.turn_end,
        war: r.war,
        week: r.week,
        season: r.season,
        round: r.round,
        turn: r.turn,
        score: TurnScore {
            quotas: [q(r.hsd_won, r.hsd_possible)?, q(r.prf_won, r.prf_possible)?, q(r.rb_won, r.rb_possible)?],
            points: [r.hsd_points, r.prf_points, r.rb_points],
        },
        rank: r.placement.iter().map(|s| side_index(s)).collect::<Result<_, _>>()?,
        change,
        war_won: r.war_won,
        battles: r.battles,
        decided_at: r.decided_at,
    })
}

/// The decided turns of a war, in order.
pub async fn turns_of(c: &mut PgConnection, war: i32) -> Result<Vec<DecidedTurn>, MetaError> {
    let rows: Vec<TurnRow> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {TURN_COLS} FROM meta.turn WHERE war = $1 ORDER BY turn_end")))
            .bind(war)
            .fetch_all(&mut *c)
            .await?;
    rows.into_iter().map(decode_turn).collect()
}

/// Sides still in the war after the decided turns `turns` of one war.
pub fn alive_of(turns: &[DecidedTurn]) -> [bool; 3] {
    alive_after(turns.iter().filter_map(|t| t.change.filter(|c| c.hq).and_then(|c| c.from)))
}

/// Body of a turn-end hook in W821's turn-change job: decide the turn that
/// ends at `turn_end` ((round, turn) of the campaign). Rule violations come
/// back as `sqlx::Error::InvalidArgument`, so the job's step fails and is
/// retried.
pub async fn turn_hook(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
    turn_end: DateTime<Utc>,
    map_base: i16,
) -> Result<(), sqlx::Error> {
    match self::turn_end(c, round, turn, turn_end, map_base).await {
        Ok(_) => Ok(()),
        Err(MetaError::Db(e)) => Err(e),
        Err(MetaError::Rule(m)) => Err(sqlx::Error::InvalidArgument(m)),
    }
}

/// Players that never appear and battles that do not count (as schema 1).
fn open_results() -> String {
    format!(
        "g.kind = 'user_points' AND g.annulled_at IS NULL AND g.round = $2 AND g.turn = $3
         AND g.player_id NOT IN {hidden}
         AND NOT EXISTS (SELECT 1 FROM core.identity i WHERE i.identity_id = g.identity_id AND i.suspended)",
        hidden = public::HIDDEN
    )
}

/// The turn-end hook: decide the turn that ends at `turn_end` from the sector
/// wins of (round, turn) and add its pilots and VTs to the war sums. When a
/// side holds every region, the war ends and the next one starts. Idempotent.
pub async fn turn_end(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
    turn_end: DateTime<Utc>,
    map_base: i16,
) -> Result<DecidedTurn, MetaError> {
    if round < 1 || !(1..=TURNS_PER_ROUND).contains(&turn) {
        return rule(format!("round {round} / turn {turn} out of range"));
    }
    let mut tx = sqlx::Connection::begin(&mut *c).await?;
    // Commit or roll back explicitly on every path: a dropped transaction would
    // keep the lock until the connection is used again.
    match decide_turn(&mut tx, round, turn, turn_end, map_base).await {
        Ok(d) => {
            tx.commit().await?;
            Ok(d)
        }
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

async fn decide_turn(
    tx: &mut PgConnection,
    round: i16,
    turn: i16,
    turn_end: DateTime<Utc>,
    map_base: i16,
) -> Result<DecidedTurn, MetaError> {
    let map = MetaMap::hai_shi_dao();
    let tx = &mut *tx;
    sqlx::query("LOCK TABLE meta.war IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    let done: Vec<DecidedTurn> = {
        let rows: Vec<TurnRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {TURN_COLS} FROM meta.turn WHERE turn_end >= $1 ORDER BY turn_end DESC LIMIT 1"
        )))
        .bind(turn_end)
        .fetch_all(&mut *tx)
        .await?;
        rows.into_iter().map(decode_turn).collect::<Result<_, _>>()?
    };
    if let Some(d) = done.first() {
        if d.turn_end == turn_end && (d.round, d.turn) == (round, turn) {
            // Already decided (a restart in the middle of the turn change): nothing changes.
            return Ok(d.clone());
        }
        return rule(format!(
            "turn ending {turn_end} (round {round}, turn {turn}): round {} turn {} ending {} is decided already",
            d.round, d.turn, d.turn_end
        ));
    }
    let last: Option<(i16, i16, i16)> =
        sqlx::query_as("SELECT season, round, turn FROM meta.turn ORDER BY turn_end DESC LIMIT 1")
            .fetch_optional(&mut *tx)
            .await?;
    let season = match last {
        None => 1,
        Some((s, r, t)) if (round, turn) > (r, t) => s,
        // The round counter started over: a new campaign season (season reset).
        Some((s, _, _)) => s + 1,
    };
    let war = match latest_war(&mut *tx, true).await? {
        Some(w) => w,
        None => {
            create_war(&mut *tx, 1, turn_end).await?;
            latest_war(&mut *tx, true).await?.expect("just created")
        }
    };
    if war.ended_at.is_some() {
        return rule(format!("war {} has ended and no next war was opened", war.war));
    }
    let before_turns = turns_of(&mut *tx, war.war).await?;
    let week = before_turns.len() as i32 + 1;
    let alive = alive_of(&before_turns);
    let before = owners(&mut *tx, war.war).await?;
    let score = turn_score(&mut *tx, round, turn, map_base).await?;
    let out = play_turn(map, &before, alive, &score);
    let open = open_results();
    let battles: i64 =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM public.gateway_result g WHERE {open}")))
            .bind(war.war)
            .bind(round)
            .bind(turn)
            .fetch_one(&mut *tx)
            .await?;
    let side = |s: usize| SIDES[s];
    let ch = out.change;
    let q = score.quotas;
    sqlx::query(
        "INSERT INTO meta.turn (turn_end, war, week, season, round, turn, hsd_won, hsd_possible, prf_won,
             prf_possible, rb_won, rb_possible, hsd_points, prf_points, rb_points, placement, change_region,
             change_from, change_to, change_hq, war_won, battles)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22)",
    )
    .bind(turn_end)
    .bind(war.war)
    .bind(week)
    .bind(season)
    .bind(round)
    .bind(turn)
    .bind(q[0].won)
    .bind(q[0].possible)
    .bind(q[1].won)
    .bind(q[1].possible)
    .bind(q[2].won)
    .bind(q[2].possible)
    .bind(score.points[0])
    .bind(score.points[1])
    .bind(score.points[2])
    .bind(out.rank.iter().map(|&s| side(s)).collect::<Vec<_>>())
    .bind(ch.map(|c| map.regions[c.region].id.clone()))
    .bind(ch.and_then(|c| c.from).map(side))
    .bind(ch.map(|c| side(c.to)))
    .bind(ch.is_some_and(|c| c.hq))
    .bind(out.war_won.is_some())
    .bind(i32::try_from(battles).unwrap_or(i32::MAX))
    .execute(&mut *tx)
    .await?;
    if let Some(c) = ch {
        sqlx::query("UPDATE meta.region SET owner = $3, since_turn_end = $4 WHERE war = $1 AND region = $2")
            .bind(war.war)
            .bind(&map.regions[c.region].id)
            .bind(side(c.to))
            .bind(turn_end)
            .execute(&mut *tx)
            .await?;
    }
    // War sums: pilots of the turn (leaderboard) and VTs (battle_vt).
    sqlx::query(
        "INSERT INTO meta.war_pilot (war, player, side, points, kills, deaths, wins, sorties)
         SELECT $1, l.xuid, (array_agg(l.faction::text ORDER BY l.\"map\" DESC))[1],
                SUM(l.stat4), SUM(l.stat3), SUM(l.stat5), SUM(l.stat6), SUM(l.stat7)
         FROM public.leaderboard l
         WHERE l.round = $2 AND l.turn = $3 AND l.faction::text IN ('hsd', 'prf', 'rb')
         GROUP BY l.xuid
         HAVING SUM(abs(l.stat3) + abs(l.stat4) + abs(l.stat5) + abs(l.stat6) + abs(l.stat7)) > 0
         ON CONFLICT (war, player) DO UPDATE SET
             side = EXCLUDED.side,
             points = meta.war_pilot.points + EXCLUDED.points,
             kills = meta.war_pilot.kills + EXCLUDED.kills,
             deaths = meta.war_pilot.deaths + EXCLUDED.deaths,
             wins = meta.war_pilot.wins + EXCLUDED.wins,
             sorties = meta.war_pilot.sorties + EXCLUDED.sorties",
    )
    .bind(war.war)
    .bind(round)
    .bind(turn)
    .execute(&mut *tx)
    .await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO meta.war_vt (war, side, vt_type, battles)
         SELECT $1, g.faction::text, v.vt_type, count(*)
         FROM public.gateway_result g JOIN public.battle_vt v ON v.result_id = g.result_id
         WHERE {open} AND g.faction::text IN ('hsd', 'prf', 'rb')
         GROUP BY g.faction, v.vt_type
         ON CONFLICT (war, side, vt_type) DO UPDATE SET battles = meta.war_vt.battles + EXCLUDED.battles"
    )))
    .bind(war.war)
    .bind(round)
    .bind(turn)
    .execute(&mut *tx)
    .await?;
    if let Some(w) = out.war_won {
        sqlx::query("UPDATE meta.war SET ended_at = $2, winner = $3 WHERE war = $1")
            .bind(war.war)
            .bind(turn_end)
            .bind(side(w))
            .execute(&mut *tx)
            .await?;
        // The next war starts with the next turn, on the start map.
        create_war(&mut *tx, war.war + 1, turn_end).await?;
    }
    let stored = turns_of(&mut *tx, war.war).await?.pop().expect("just inserted");
    debug_assert_eq!(stored.rank, rank_turn(&score, alive));
    Ok(stored)
}

/// All wars, oldest first.
pub async fn wars(pool: &PgPool) -> Result<Vec<WarRow>, MetaError> {
    let rows: Vec<WarTuple> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {WAR_COLS} FROM meta.war ORDER BY war")))
        .fetch_all(pool)
        .await?;
    rows.into_iter().map(decode_war).collect()
}

/// The decided turns of a war, in order.
pub async fn decided_turns(pool: &PgPool, war: i32) -> Result<Vec<DecidedTurn>, MetaError> {
    let mut c = pool.acquire().await?;
    turns_of(&mut c, war).await
}

/// Every decided turn of every war, oldest first.
pub async fn all_turns(pool: &PgPool) -> Result<Vec<DecidedTurn>, MetaError> {
    let rows: Vec<TurnRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {TURN_COLS} FROM meta.turn ORDER BY turn_end")))
        .fetch_all(pool)
        .await?;
    rows.into_iter().map(decode_turn).collect()
}

/// The current campaign period from `settings`: (round, turn, end of the turn).
pub async fn current_period(pool: &PgPool) -> Result<(i16, i16, DateTime<Utc>), sqlx::Error> {
    sqlx::query_as("SELECT round, turn, \"period\" FROM public.settings ORDER BY round DESC, turn DESC LIMIT 1")
        .fetch_one(pool)
        .await
}

/// The running turn (round, turn, ending at `ends_at`) of the running war as
/// it stands. None: no war, the war has ended (the next one is not open), or
/// the turn is decided already.
pub async fn live_turn(
    pool: &PgPool,
    (round, turn, ends_at): (i16, i16, DateTime<Utc>),
    map_base: i16,
) -> Result<Option<LiveTurn>, MetaError> {
    let mut c = pool.acquire().await?;
    let Some(war) = latest_war(&mut c, false).await? else { return Ok(None) };
    if war.ended_at.is_some() || !(1..=TURNS_PER_ROUND).contains(&turn) {
        return Ok(None);
    }
    let decided: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM meta.turn WHERE turn_end >= $1)")
        .bind(ends_at)
        .fetch_one(&mut *c)
        .await?;
    if decided {
        return Ok(None);
    }
    let weeks: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn WHERE war = $1").bind(war.war).fetch_one(&mut *c).await?;
    let score = turn_score(&mut c, round, turn, map_base).await?;
    Ok(Some(LiveTurn { war: war.war, week: weeks as i32 + 1, round, turn, ends_at, score }))
}

/// VT names by type (`shop.name`).
pub async fn vt_names(pool: &PgPool) -> Result<HashMap<i16, String>, sqlx::Error> {
    let names: Vec<(i16, String)> = sqlx::query_as("SELECT \"type\", name FROM public.shop").fetch_all(pool).await?;
    Ok(names.into_iter().collect())
}

/// War sums for `war.json`: pilots, VTs per side and battles of the decided
/// turns. Hidden players are left out, like schema 1.
pub async fn war_stats(
    pool: &PgPool,
    war: i32,
    vt_names: &HashMap<i16, String>,
) -> Result<super::meta_export::WarStats, sqlx::Error> {
    use super::meta_export::{WarPilot, WarStats};
    let rows: Vec<(Uuid, Option<String>, String, i64, i64, i64, i64, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.player, d.name, p.side, p.points, p.kills, p.deaths, p.wins, p.sorties
         FROM meta.war_pilot p
         LEFT JOIN core.display_name d ON d.player_id = p.player
         WHERE p.war = $1 AND p.player NOT IN {hidden}",
        hidden = public::HIDDEN
    )))
    .bind(war)
    .fetch_all(pool)
    .await?;
    let pilots = rows
        .into_iter()
        .map(|(player, name, side, points, kills, deaths, wins, sorties)| WarPilot {
            player,
            name,
            side: Some(side),
            points,
            kills,
            deaths,
            wins,
            sorties,
        })
        .collect();
    let vts: Vec<(String, i16, i64)> =
        sqlx::query_as("SELECT side, vt_type, battles FROM meta.war_vt WHERE war = $1").bind(war).fetch_all(pool).await?;
    let battles: i64 = sqlx::query_scalar("SELECT coalesce(sum(battles), 0)::bigint FROM meta.turn WHERE war = $1")
        .bind(war)
        .fetch_one(pool)
        .await?;
    Ok(WarStats {
        pilots,
        vts: vts.into_iter().map(|(f, t, n)| (f, public::vt_display_name(vt_names, t), n)).collect(),
        battles,
    })
}
