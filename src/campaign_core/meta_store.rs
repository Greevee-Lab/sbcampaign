// SPDX-License-Identifier: AGPL-3.0-only
//! Meta campaign in the database (W822, K20; fields and rule b W880): wars,
//! the board, decided turns.
//!
//! Tables: `sql/fork/w822_meta_map.sql` and `sql/fork/w880_war_fields.sql`
//! (schema `meta`, untouched by the season reset). Rules: `meta_map.rs`
//! (open war on a board of fields, rule b).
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
//!
//! **Orders** (KRIEG_UND_KAMPAGNE.md 8.2): the orders of a round follow from
//! the board before its first turn ([`round_orders`]); they are not stored,
//! every reader derives them the same way.
//!
//! **Island memory** (8.5): the winner of every played sector of a decided
//! turn (`meta.turn_sector`, from `wartide` like the score), over all wars
//! and seasons; [`island`]. Turns of the running season decided before W880
//! are filled in from `wartide` by the next turn change (earlier seasons'
//! sectors are gone with the season reset).
//!
//! **Rule b** ([`decide_turn`]): the turn that gives one side every field
//! decides the war (`meta.war.decided_*`); later turns are stored as frozen
//! and move nothing. The decided war ends with the last turn of its round
//! (`war_ended`), and the next war starts on the start board with the next
//! round. Should a round end without its last turn being decided here (the
//! round counter started over), the decided war ends before the first turn
//! of the new round instead.

use super::meta_map::{
    Board, Change, FIELDS_PER_REGION, Fields, MetaMap, Order, Owner, Quota, SIDES, Take, TurnScore, orders,
    play_turn, possible_in_turn, rank_turn,
};
use super::operation::{Operations, running_season_at};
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

/// How a war is fought: whole regions (before W880) or fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WarModel {
    Regions,
    #[default]
    Fields,
}

impl WarModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Regions => "regions",
            Self::Fields => "fields",
        }
    }
}

/// Rule b: the turn after which one side held every field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub side: usize,
    pub turn_end: DateTime<Utc>,
    pub week: i32,
    pub season: i16,
    pub round: i16,
    pub turn: i16,
}

/// A war.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarRow {
    pub war: i32,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub winner: Option<usize>,
    pub model: WarModel,
    /// Decided (rule b); ends with the round of the decision.
    pub decided: Option<Decision>,
}

impl WarRow {
    /// A new war of the field model.
    pub fn new(war: i32, started_at: DateTime<Utc>) -> Self {
        Self { war, started_at, ended_at: None, winner: None, model: WarModel::Fields, decided: None }
    }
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
    /// Region model (turns before W880): the region that changed owner.
    pub change: Option<Change>,
    /// Field model: fields due to place 1 (0: none) and the fields taken.
    pub k: i16,
    pub takes: Vec<Take>,
    /// A side holds every field (region) after this turn: field model, the
    /// war was decided by it; region model, the war ended with it.
    pub war_won: bool,
    /// The war was decided before this turn: nothing moved (rule b).
    pub frozen: bool,
    /// The war ended with this turn.
    pub war_ended: bool,
    pub battles: i32,
    pub decided_at: DateTime<Utc>,
}

/// The running turn as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTurn {
    pub war: i32,
    pub week: i32,
    /// Season of the running round (as `meta.turn` counts it).
    pub season: i16,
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
    for (_, leader, p) in turn_sectors(tides, map_base, turn) {
        for s in 0..3 {
            if possible_in_turn(s, turn) > 0 {
                points[s] += p[s];
            }
        }
        if let Some(l) = leader {
            won[l] += 1;
        }
    }
    TurnScore::new(turn, won, points).expect("won <= possible by construction")
}

/// The played sectors of turn `turn` in the war tide rows of its round:
/// (sector index of the round 0..24, strict leader, points). A side that is
/// not in the war in this turn (RB before turn 3) cannot lead.
pub fn turn_sectors(tides: &[(i16, [i64; 3])], map_base: i16, turn: i16) -> Vec<(i16, Option<usize>, [i64; 3])> {
    let first = (turn - 1) * SECTORS_PER_TURN;
    let mut out: Vec<(i16, Option<usize>, [i64; 3])> = tides
        .iter()
        .filter(|(m, _)| (first..first + SECTORS_PER_TURN).contains(&(m - map_base)))
        .map(|(m, p)| {
            let mut q = *p;
            for s in 0..3 {
                if possible_in_turn(s, turn) == 0 {
                    q[s] = i64::MIN;
                }
            }
            (m - map_base, public::leader(&q), *p)
        })
        .collect();
    out.sort_by_key(|x| x.0);
    out
}

/// The orders of round (season, round) of a war from its decided turns: from
/// the board before the war's first turn of that round, or from `now` (the
/// board as it stands) when the round has no decided turn of this war yet.
pub fn round_orders(map: &MetaMap, turns: &[DecidedTurn], now: &Board, season: i16, round: i16) -> Vec<Order> {
    orders(map, &round_start_board(map, turns, now, season, round))
}

/// The board before the war's first turn of round (season, round) (`now`
/// when the round has no decided turn of this war yet).
pub fn round_start_board(map: &MetaMap, turns: &[DecidedTurn], now: &Board, season: i16, round: i16) -> Board {
    match turns.iter().position(|t| (t.season, t.round) == (season, round)) {
        None => now.clone(),
        Some(0) => Board::start(map),
        Some(i) => boards_after(map, &turns[..i]).pop().expect("i > 0"),
    }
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

const WAR_COLS: &str = "war, started_at, ended_at, winner, model, decided_side, decided_turn_end, decided_week, \
     decided_season, decided_round, decided_turn";

#[derive(sqlx::FromRow)]
struct WarDbRow {
    war: i32,
    started_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
    winner: Option<String>,
    model: String,
    decided_side: Option<String>,
    decided_turn_end: Option<DateTime<Utc>>,
    decided_week: Option<i32>,
    decided_season: Option<i16>,
    decided_round: Option<i16>,
    decided_turn: Option<i16>,
}

fn decode_war(r: WarDbRow) -> Result<WarRow, MetaError> {
    let model = match r.model.as_str() {
        "regions" => WarModel::Regions,
        "fields" => WarModel::Fields,
        m => return rule(format!("war {}: unknown model {m:?}", r.war)),
    };
    let decided = match (r.decided_side, r.decided_turn_end, r.decided_week, r.decided_season, r.decided_round, r.decided_turn)
    {
        (Some(s), Some(turn_end), Some(week), Some(season), Some(round), Some(turn)) => {
            Some(Decision { side: side_index(&s)?, turn_end, week, season, round, turn })
        }
        _ => None,
    };
    Ok(WarRow { war: r.war, started_at: r.started_at, ended_at: r.ended_at, winner: opt_side(r.winner)?, model, decided })
}

/// The newest war (locked when `lock`).
async fn latest_war(c: &mut PgConnection, lock: bool) -> Result<Option<WarRow>, MetaError> {
    let sql = format!("SELECT {WAR_COLS} FROM meta.war ORDER BY war DESC LIMIT 1{}", if lock { " FOR UPDATE" } else { "" });
    let r: Option<WarDbRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql)).fetch_optional(&mut *c).await?;
    r.map(decode_war).transpose()
}

/// War `war`.
pub async fn war_row(c: &mut PgConnection, war: i32) -> Result<Option<WarRow>, MetaError> {
    let r: Option<WarDbRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {WAR_COLS} FROM meta.war WHERE war = $1")))
        .bind(war)
        .fetch_optional(&mut *c)
        .await?;
    r.map(decode_war).transpose()
}

/// Create war `war` (field model) on the start board.
async fn create_war(c: &mut PgConnection, war: i32, started_at: DateTime<Utc>) -> Result<(), MetaError> {
    let map = MetaMap::hai_shi_dao();
    sqlx::query("INSERT INTO meta.war (war, map, started_at, model) VALUES ($1, $2, $3, 'fields')")
        .bind(war)
        .bind(&map.id)
        .bind(started_at)
        .execute(&mut *c)
        .await?;
    let board = Board::start(map);
    for (r, f) in map.regions.iter().zip(&board.fields) {
        sqlx::query(
            "INSERT INTO meta.region (war, region, owner, hsd, prf, rb, neutral) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(war)
        .bind(&r.id)
        .bind(r.start.map(|s| SIDES[s]))
        .bind(f.sides[0])
        .bind(f.sides[1])
        .bind(f.sides[2])
        .bind(f.neutral)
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

/// W880 addendum 9: the turn grace of the gateway
/// (`[gateway_steelbound.limits] turn_grace`): how many turns after turn T
/// a report for T is still accepted ([`turn_grace`]).
static TURN_GRACE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();

/// The settings of the war step read at start ([`init`]): `[public]
/// map_base` and the gateway's `[gateway_steelbound.limits] turn_grace`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub map_base: i16,
    pub turn_grace: u16,
}

impl Settings {
    /// Parse both values (defaults: [`public::DEFAULT_MAP_BASE`], the
    /// gateway's default; the same parser as the gateway).
    pub fn from_toml(root: &toml::Table) -> Result<Self, String> {
        let map_base = public::parse_map_base(root)?;
        let limits = root.get("gateway_steelbound").and_then(|g| g.get("limits")).and_then(|l| l.as_table());
        let turn_grace = crate::gateway_steelbound::limits::Limits::from_toml(limits)
            .map_err(|e| format!("gateway_steelbound.{e}"))?
            .plausibility
            .turn_grace;
        Ok(Settings { map_base, turn_grace })
    }

    /// W902: a turn grace longer than a round is valid, but reports are
    /// only accepted within their round and every turn becomes final at
    /// the first turn change of the next round; a warning at start.
    pub fn grace_warning(&self) -> Option<String> {
        (i32::from(self.turn_grace) > i32::from(TURNS_PER_ROUND)).then(|| {
            format!(
                "gateway_steelbound.limits.turn_grace = {} is longer than a round ({} turns): reports are accepted \
                 within their round only, each turn becomes final at the first turn change of the next round",
                self.turn_grace, TURNS_PER_ROUND
            )
        })
    }
}

/// Read [`Settings`] once at start; warn about a turn grace longer than a
/// round (W902). Returns the map base.
pub fn init(root: &toml::Table) -> Result<i16, String> {
    let s = Settings::from_toml(root)?;
    if let Some(w) = s.grace_warning() {
        let _ = systemd_log!(4, "{}", w);
    }
    let _ = MAP_BASE.set(s.map_base);
    let _ = TURN_GRACE.set(s.turn_grace);
    Ok(s.map_base)
}

#[cfg(test)]
tokio::task_local! {
    /// Tests only (W902): the settings of [`init`] for the turn changes of
    /// one task (`TEST_SETTINGS.scope`); the process-wide ones are set once,
    /// and other tests run in parallel with the default.
    pub(crate) static TEST_SETTINGS: Settings;
}

/// The turn grace for the final computation of a turn
/// ([`super::leaderboard::finalize`]; [`init`], otherwise the gateway's
/// default).
pub fn turn_grace() -> u16 {
    #[cfg(test)]
    if let Ok(g) = TEST_SETTINGS.try_with(|s| s.turn_grace) {
        return g;
    }
    TURN_GRACE
        .get()
        .copied()
        .unwrap_or_else(|| crate::gateway_steelbound::limits::Plausibility::default().turn_grace)
}

/// The map base for the war step ([`init`], otherwise the default).
pub fn map_base() -> i16 {
    MAP_BASE.get().copied().unwrap_or(public::DEFAULT_MAP_BASE)
}

/// The board of a war now: fields and owner of every region in map order.
pub async fn board(c: &mut PgConnection, war: i32) -> Result<Board, MetaError> {
    let map = MetaMap::hai_shi_dao();
    let rows: Vec<(String, Option<String>, i16, i16, i16, i16)> =
        sqlx::query_as("SELECT region, owner, hsd, prf, rb, neutral FROM meta.region WHERE war = $1")
            .bind(war)
            .fetch_all(&mut *c)
            .await?;
    let mut out: Vec<Option<(Owner, Fields)>> = vec![None; map.regions.len()];
    for (region, owner, h, p, r, n) in rows {
        let Some(i) = map.index(&region) else { return rule(format!("unknown region {region:?} in war {war}")) };
        let f = Fields { sides: [h, p, r], neutral: n };
        if f.total() != FIELDS_PER_REGION {
            return rule(format!("region {region} of war {war} has {} fields", f.total()));
        }
        out[i] = Some((opt_side(owner)?, f));
    }
    let mut b = Board { fields: Vec::with_capacity(out.len()), owners: Vec::with_capacity(out.len()) };
    for (i, o) in out.into_iter().enumerate() {
        let Some((owner, f)) = o else { return rule(format!("region {} missing in war {war}", map.regions[i].id)) };
        b.owners.push(owner);
        b.fields.push(f);
    }
    Ok(b)
}

/// Ownership of the war's regions in map order.
pub async fn owners(c: &mut PgConnection, war: i32) -> Result<Vec<Owner>, MetaError> {
    Ok(board(c, war).await?.owners)
}

const TURN_COLS: &str = "turn_end, war, week, season, round, turn, hsd_won, hsd_possible, prf_won, prf_possible, \
     rb_won, rb_possible, hsd_points, prf_points, rb_points, placement, change_region, change_from, change_to, \
     change_hq, war_won, battles, decided_at, fields_due, frozen, war_ended";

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
    fields_due: i16,
    frozen: bool,
    war_ended: bool,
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
        k: r.fields_due,
        takes: Vec::new(),
        war_won: r.war_won,
        frozen: r.frozen,
        war_ended: r.war_ended,
        battles: r.battles,
        decided_at: r.decided_at,
    })
}

/// Fill the fields taken (`meta.turn_take`) into decided turns.
async fn with_takes(c: &mut PgConnection, mut turns: Vec<DecidedTurn>) -> Result<Vec<DecidedTurn>, MetaError> {
    let map = MetaMap::hai_shi_dao();
    let ends: Vec<DateTime<Utc>> = turns.iter().map(|t| t.turn_end).collect();
    let rows: Vec<(DateTime<Utc>, String, Option<String>, String)> = sqlx::query_as(
        "SELECT turn_end, region, from_side, to_side FROM meta.turn_take WHERE turn_end = ANY($1) ORDER BY turn_end, seq",
    )
    .bind(&ends)
    .fetch_all(&mut *c)
    .await?;
    let mut by_end: HashMap<DateTime<Utc>, Vec<Take>> = HashMap::new();
    for (end, region, from, to) in rows {
        let region = map.index(&region).map_or_else(|| rule(format!("unknown region {region:?}")), Ok)?;
        by_end.entry(end).or_default().push(Take { region, from: opt_side(from)?, to: side_index(&to)? });
    }
    for t in &mut turns {
        t.takes = by_end.remove(&t.turn_end).unwrap_or_default();
    }
    Ok(turns)
}

/// The decided turns of a war, in order.
pub async fn turns_of(c: &mut PgConnection, war: i32) -> Result<Vec<DecidedTurn>, MetaError> {
    let rows: Vec<TurnRow> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {TURN_COLS} FROM meta.turn WHERE war = $1 ORDER BY turn_end")))
            .bind(war)
            .fetch_all(&mut *c)
            .await?;
    let turns = rows.into_iter().map(decode_turn).collect::<Result<Vec<_>, _>>()?;
    with_takes(c, turns).await
}

/// The board after each decided turn of one war, from the start board:
/// region changes (region model) and fields taken (field model) replayed.
pub fn boards_after(map: &MetaMap, turns: &[DecidedTurn]) -> Vec<Board> {
    let mut b = Board::start(map);
    turns
        .iter()
        .map(|t| {
            if let Some(c) = &t.change {
                b.apply_change(c);
            }
            for tk in &t.takes {
                b.apply(tk);
            }
            b.clone()
        })
        .collect()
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
        let turns = rows.into_iter().map(decode_turn).collect::<Result<Vec<_>, _>>()?;
        with_takes(&mut *tx, turns).await?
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
    let last: Option<(i16, i16, i16, DateTime<Utc>)> =
        sqlx::query_as("SELECT season, round, turn, turn_end FROM meta.turn ORDER BY turn_end DESC LIMIT 1")
            .fetch_optional(&mut *tx)
            .await?;
    let start = running_season_start(&mut *tx).await?;
    // The round counter started over, or the last decided turn ended before
    // the running campaign season started: a new season (season reset;
    // W880 addendum 9: the same two rules as [`running_season_of`]).
    let season = super::operation::season_of_turn(last, start, round, turn);
    let mut war = match latest_war(&mut *tx, true).await? {
        Some(w) => w,
        None => {
            create_war(&mut *tx, 1, turn_end).await?;
            latest_war(&mut *tx, true).await?.expect("just created")
        }
    };
    if war.ended_at.is_some() {
        return rule(format!("war {} has ended and no next war was opened", war.war));
    }
    if let Some(d) = war.decided.filter(|d| (d.season, d.round) != (season, round)) {
        // Rule b: a decided war ends with its round. Its last turn was not
        // decided here (the round counter started over): end it at the last
        // decided turn, and this turn belongs to the next war.
        let last_end: DateTime<Utc> = sqlx::query_scalar("SELECT max(turn_end) FROM meta.turn WHERE war = $1")
            .bind(war.war)
            .fetch_one(&mut *tx)
            .await?;
        end_war(&mut *tx, war.war, last_end, d.side).await?;
        war = latest_war(&mut *tx, true).await?.expect("just created");
    }
    let war_turns = turns_of(&mut *tx, war.war).await?;
    let week = war_turns.len() as i32 + 1;
    let before = board(&mut *tx, war.war).await?;
    let score = turn_score(&mut *tx, round, turn, map_base).await?;
    let ords = round_orders(map, &war_turns, &before, season, round);
    let out = play_turn(map, &before, war.decided.map(|d| d.side), turn, &score, &ords);
    let open = open_results();
    let battles: i64 =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM public.gateway_result g WHERE {open}")))
            .bind(war.war)
            .bind(round)
            .bind(turn)
            .fetch_one(&mut *tx)
            .await?;
    let side = |s: usize| SIDES[s];
    let q = score.quotas;
    sqlx::query(
        "INSERT INTO meta.turn (turn_end, war, week, season, round, turn, hsd_won, hsd_possible, prf_won,
             prf_possible, rb_won, rb_possible, hsd_points, prf_points, rb_points, placement, war_won, battles,
             fields_due, frozen, war_ended)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)",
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
    .bind(out.decided.is_some())
    .bind(i32::try_from(battles).unwrap_or(i32::MAX))
    .bind(out.k)
    .bind(out.frozen)
    .bind(out.ends_war)
    .execute(&mut *tx)
    .await?;
    for (i, t) in out.takes.iter().enumerate() {
        sqlx::query("INSERT INTO meta.turn_take (turn_end, seq, region, from_side, to_side) VALUES ($1, $2, $3, $4, $5)")
            .bind(turn_end)
            .bind(i as i16 + 1)
            .bind(&map.regions[t.region].id)
            .bind(t.from.map(side))
            .bind(side(t.to))
            .execute(&mut *tx)
            .await?;
    }
    // The regions whose fields changed: new fields, and the owner since this turn when it changed.
    for r in 0..map.regions.len() {
        let (a, b) = (&before.fields[r], &out.board_after.fields[r]);
        if a == b {
            continue;
        }
        let owner = out.board_after.owners[r];
        sqlx::query(
            "UPDATE meta.region SET hsd = $3, prf = $4, rb = $5, neutral = $6,
                 since_turn_end = CASE WHEN owner IS DISTINCT FROM $7 THEN $8 ELSE since_turn_end END, owner = $7
             WHERE war = $1 AND region = $2",
        )
        .bind(war.war)
        .bind(&map.regions[r].id)
        .bind(b.sides[0])
        .bind(b.sides[1])
        .bind(b.sides[2])
        .bind(b.neutral)
        .bind(owner.map(side))
        .bind(turn_end)
        .execute(&mut *tx)
        .await?;
    }
    // War sums: the VTs (battle_vt) here; the pilots of the turn with its
    // stored pilots below (`leaderboard::record`, W880 addendum 8: the war
    // sums are the shares of the stored turns, so an annulment later sets
    // them again exactly).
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
    if let Some(w) = out.decided {
        sqlx::query(
            "UPDATE meta.war SET decided_side = $2, decided_turn_end = $3, decided_week = $4, decided_season = $5,
                 decided_round = $6, decided_turn = $7
             WHERE war = $1",
        )
        .bind(war.war)
        .bind(side(w))
        .bind(turn_end)
        .bind(week)
        .bind(season)
        .bind(round)
        .bind(turn)
        .execute(&mut *tx)
        .await?;
    }
    record_sectors(&mut *tx, season, map_base).await?;
    // W880 addendum 6: the pilots of the turn (turn, round and war
    // leaderboards); addendum 8: and their war sums (`meta.war_pilot`).
    super::leaderboard::record(&mut *tx, season, start).await?;
    // W902 R1: a turn that ended at or before the season start is not
    // stored by `record`; say so in the server log (as the turn job, takt.rs).
    if let Some(w) = super::leaderboard::unrecorded_turn(&mut *tx, turn_end, start).await? {
        eprintln!("{w}");
    }
    // W880 addendum 9: the turns of the season whose turn grace is over are
    // computed once more, finally (late results in).
    super::leaderboard::finalize(&mut *tx, season, start, round, turn, turn_grace()).await?;
    if out.ends_war {
        let w = war.decided.map(|d| d.side).or(out.decided).expect("ends only when decided");
        end_war(&mut *tx, war.war, turn_end, w).await?;
    }
    let stored = turns_of(&mut *tx, war.war).await?.pop().expect("just inserted");
    debug_assert_eq!(stored.rank, rank_turn(&score, before.alive()));
    Ok(stored)
}

/// Island memory: store the played sectors (winner) of every decided turn of
/// season `season` that has none yet (`meta.turn.sectors`), from `wartide`.
/// The turn just decided, and after W880's migration the earlier turns of
/// the running season. Idempotent.
async fn record_sectors(c: &mut PgConnection, season: i16, map_base: i16) -> Result<(), MetaError> {
    let todo: Vec<(DateTime<Utc>, i16, i16)> =
        sqlx::query_as("SELECT turn_end, round, turn FROM meta.turn WHERE season = $1 AND NOT sectors ORDER BY turn_end")
            .bind(season)
            .fetch_all(&mut *c)
            .await?;
    for (end, round, turn) in todo {
        let rows: Vec<(i16, i32, i32, i32)> =
            sqlx::query_as("SELECT \"map\", hsd, prf, rb FROM public.wartide WHERE round = $1")
                .bind(round)
                .fetch_all(&mut *c)
                .await?;
        let tides: Vec<(i16, [i64; 3])> = rows.into_iter().map(|(m, h, p, b)| (m, [h.into(), p.into(), b.into()])).collect();
        for (sector, leader, _) in turn_sectors(&tides, map_base, turn) {
            sqlx::query(
                "INSERT INTO meta.turn_sector (turn_end, sector, winner) VALUES ($1, $2, $3)
                 ON CONFLICT (turn_end, sector) DO NOTHING",
            )
            .bind(end)
            .bind(sector)
            .bind(leader.map(|s| SIDES[s]))
            .execute(&mut *c)
            .await?;
        }
        sqlx::query("UPDATE meta.turn SET sectors = true WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
    }
    Ok(())
}

/// One sector in the island memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SectorMemory {
    /// Sector index of a round, 0..24 (as in the campaign export).
    pub sector: i16,
    /// Decided turns in which the sector was played.
    pub fought: i64,
    pub wins: [i64; 3],
    /// Winner of the latest fight; None: no fight yet or the latest had no
    /// strict leader.
    pub last: Option<usize>,
    /// Fights in a row (latest first) that `last` won.
    pub streak: i64,
}

/// The island memory from the played sectors `(sector, winner)` of every
/// decided turn, oldest first: all 24 sectors in order.
pub fn island_memory(rows: &[(i16, Option<usize>)]) -> Vec<SectorMemory> {
    let mut out: Vec<SectorMemory> = (0..(SECTORS_PER_TURN * TURNS_PER_ROUND))
        .map(|sector| SectorMemory { sector, ..Default::default() })
        .collect();
    for &(sector, winner) in rows {
        let Some(m) = usize::try_from(sector).ok().and_then(|i| out.get_mut(i)) else { continue };
        m.fought += 1;
        if let Some(w) = winner {
            m.wins[w] += 1;
        }
        m.streak = match (winner, m.last) {
            (Some(w), Some(l)) if w == l => m.streak + 1,
            (Some(_), _) => 1,
            (None, _) => 0,
        };
        m.last = winner;
    }
    out
}

/// The island memory over all wars and seasons, oldest fight first.
pub async fn island(c: &mut PgConnection) -> Result<Vec<SectorMemory>, MetaError> {
    let rows: Vec<(i16, Option<String>)> = sqlx::query_as(
        "SELECT s.sector, s.winner FROM meta.turn_sector s JOIN meta.turn t ON t.turn_end = s.turn_end
         ORDER BY t.turn_end, s.sector",
    )
    .fetch_all(&mut *c)
    .await?;
    let rows = rows.into_iter().map(|(s, w)| Ok((s, opt_side(w)?))).collect::<Result<Vec<_>, MetaError>>()?;
    Ok(island_memory(&rows))
}

/// The meta map's season of the running period (round, turn) and the start
/// of the running campaign season (`public.season`, None without one).
/// Review N7 (W880 addendum 8): with a start, the last decided turn belongs
/// to the running season exactly when it ended after the start
/// ([`running_season_at`]; right after a season reset the new R1T1 is not
/// the old one).
pub async fn running_season_of(c: &mut PgConnection, round: i16, turn: i16) -> Result<(i16, Option<DateTime<Utc>>), sqlx::Error> {
    let last: Option<(i16, i16, i16, DateTime<Utc>)> =
        sqlx::query_as("SELECT season, round, turn, turn_end FROM meta.turn ORDER BY turn_end DESC LIMIT 1")
            .fetch_optional(&mut *c)
            .await?;
    let start = running_season_start(&mut *c).await?;
    Ok((running_season_at(last, start, round, turn), start))
}

/// The start of the running campaign season (`public.season.started_at`),
/// None without one.
async fn running_season_start(c: &mut PgConnection) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar("SELECT started_at FROM public.season WHERE status = 'running'").fetch_optional(&mut *c).await
}

/// The operations of the campaign instance and the season of the running
/// period (round, turn): every (season, round) of `meta.turn`, plus the
/// running round.
pub async fn operations(c: &mut PgConnection, round: i16, turn: i16) -> Result<(Operations, i16), MetaError> {
    let keys: Vec<(i16, i16, i16)> =
        sqlx::query_as("SELECT season, round, turn FROM meta.turn ORDER BY turn_end").fetch_all(&mut *c).await?;
    let (season, _) = running_season_of(&mut *c, round, turn).await?;
    let ops = Operations::from_turns(keys.iter().map(|&(s, r, _)| (s, r))).with_running(season, round);
    Ok((ops, season))
}

/// End war `war` after the turn ending `at`, won by `winner`, and open the
/// next war on the start board (it starts with the next turn, the first of a
/// round).
async fn end_war(c: &mut PgConnection, war: i32, at: DateTime<Utc>, winner: usize) -> Result<(), MetaError> {
    sqlx::query("UPDATE meta.war SET ended_at = $2, winner = $3 WHERE war = $1")
        .bind(war)
        .bind(at)
        .bind(SIDES[winner])
        .execute(&mut *c)
        .await?;
    create_war(c, war + 1, at).await
}

/// All wars, oldest first.
pub async fn wars(pool: &PgPool) -> Result<Vec<WarRow>, MetaError> {
    let rows: Vec<WarDbRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {WAR_COLS} FROM meta.war ORDER BY war")))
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
    let mut c = pool.acquire().await?;
    let rows: Vec<TurnRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {TURN_COLS} FROM meta.turn ORDER BY turn_end")))
        .fetch_all(&mut *c)
        .await?;
    let turns = rows.into_iter().map(decode_turn).collect::<Result<Vec<_>, _>>()?;
    with_takes(&mut c, turns).await
}

/// The current campaign period from `settings`: (round, turn, end of the turn).
pub async fn current_period(pool: &PgPool) -> Result<(i16, i16, DateTime<Utc>), sqlx::Error> {
    sqlx::query_as("SELECT round, turn, \"period\" FROM public.settings ORDER BY round DESC, turn DESC LIMIT 1")
        .fetch_one(pool)
        .await
}

/// The running turn (round, turn, ending at `ends_at`) of the running war as
/// it stands (also while the war is decided: the export shows it frozen).
/// None: no war, the war has ended (the next one is not open), or the turn
/// is decided already.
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
    let (season, _) = running_season_of(&mut *c, round, turn).await?;
    let score = turn_score(&mut c, round, turn, map_base).await?;
    Ok(Some(LiveTurn { war: war.war, week: weeks as i32 + 1, season, round, turn, ends_at, score }))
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
