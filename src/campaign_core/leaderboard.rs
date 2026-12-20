// SPDX-License-Identifier: AGPL-3.0-only
//! W880 addendum 6: leaderboards of every turn, round and war (website
//! leaderboards W888: the same columns on every level, filtered by war,
//! round, turn and side).
//!
//! **Source** ([`from_results`]): only the verified results the rankings
//! already use. Per pilot and turn: the ten sums of `public.leaderboard`
//! (the booked stats), the booked war points of the pilot's own mission
//! reports (`mission_points`, `applied_points`), the booked battles
//! (`user_points` with `applied_at`, not annulled, identity not suspended)
//! with their wins in order (a win: missions played and won, as the VT
//! statistics count it) and the VTs of those battles (`battle_vt`). Nothing
//! is estimated: a pilot without booked battles has 0 battles, no streak and
//! no VT.
//!
//! **Storage** ([`record`]): one row per pilot and decided turn in
//! `meta.turn_pilot` (+ `meta.turn_pilot_vt`), written in the transaction of
//! the turn change, so the archives survive the season reset (the
//! leaderboard of a season is wiped with it). Hidden players are stored and
//! left out when reading ([`stored`]), like `meta.war_pilot`.
//!
//! **Combining** ([`aggregate`]): turns in order; sums, the side of the
//! latest turn with one, the win streak as a [`Streak`] (best run, leading
//! run, trailing run: two turns combine exactly, a streak may span turns),
//! VT battles summed (most driven VT), turn awards counted per category
//! (the places of every turn, recomputed like schema 1 `awards`).
//!
//! **Files** ([`page_docs`]): one list of every pilot ranked by kill points,
//! then kills (equal values share the rank, 1, 1, 3; within it the order of
//! the player UUIDs, never the name; [`rank_order`]), with `rank` and
//! `side_rank`, split into
//! pages of [`PAGE_PILOTS`] (no pilot is cut; every page stays below the
//! size limit).
//!
//! **vs. bots** (W983, #284; [`Part::Bots`]): a second part of the same
//! levels, from the scored bot-only battles with a counted bot result within
//! the cap ([`VS_BOTS`], [`from_bot_battles`]). Those battles book nothing in
//! `public.leaderboard` (W835), so this part never enters `meta.turn_pilot`,
//! the war sums or the rankings: it is stored in `meta.turn_pilot_bots` with
//! the turn and written to files of its own (`vs-bots/...`). Checked by the
//! server: battles, wins (the settlement's winner, `stats[5]`), missions
//! (= battles, `stats[6]`), streak, VTs, war points; the other stats are the
//! pilot's own report ([`HOST_REPORTED`]). Ranked by wins, then war points
//! ([`rank_order_part`]), never by a reported number. The part vs. players takes only the side from it: a
//! pilot without a side of his own leaderboard rows gets the side of his
//! battles against bots ([`results`]).

use super::meta_map::SIDES;
use super::public::{self, AWARD_CATEGORIES, AWARD_PLACES, Placeholders};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;

/// Pilots per leaderboard page. A row is at most ~530 bytes (16-character
/// names, long VT names, 12-digit sums, every award), typically ~330; 300
/// rows stay below 3/4 of the 256 KiB of a file (test
/// `leaderboard_page_stays_under_the_limit`).
pub const PAGE_PILOTS: usize = 300;

/// W983: the two parts of every leaderboard level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    /// Battles against humans: the verified results (`meta.turn_pilot`).
    Players,
    /// Battles against bots only ([`VS_BOTS`], `meta.turn_pilot_bots`).
    Bots,
}

impl Part {
    pub const ALL: [Part; 2] = [Part::Players, Part::Bots];

    /// Directory of the part's files below `war/` (`""` or `"vs-bots/"`).
    pub fn prefix(self) -> &'static str {
        match self {
            Part::Players => "",
            Part::Bots => "vs-bots/",
        }
    }

    /// Key of the links in `index.json`.
    pub fn link_key(self) -> &'static str {
        match self {
            Part::Players => "leaderboard",
            Part::Bots => "leaderboard_vs_bots",
        }
    }

    /// The stem `stem` of the part (`vs-bots/` in front for [`Part::Bots`]).
    pub fn stem(self, stem: &str) -> String {
        format!("{}{stem}", self.prefix())
    }

    /// For log lines: `""` or `"vs. bots "`.
    pub fn label(self) -> &'static str {
        match self {
            Part::Players => "",
            Part::Bots => "vs. bots ",
        }
    }

    /// The part of a file below `war/` by its path.
    pub fn of_path(path: &str) -> Part {
        if path.starts_with(Part::Bots.prefix()) { Part::Bots } else { Part::Players }
    }
}

/// W983: the battles of the part vs. bots (`public.battle` as `b`): scored
/// bot-only battles (no human opponent reported, the bots were a party)
/// with a counted bot result, within the cap of the host's turn (`ranked`;
/// above it the battle counts for the Elo only, so not here either). A
/// fallback result (no plan), a rejected or unmatched bot result, an
/// unpaired or annulled battle: nowhere.
pub const VS_BOTS: &str = "b.outcome = 'scored' AND b.bot_only AND b.ranked
     AND EXISTS (SELECT 1 FROM public.bot_result r WHERE r.battle_id = b.battle_id AND r.status = 'counted')";

/// W983: the row keys of the part vs. bots that come from the pilot's own
/// report, not cross-checked (no human opponent reports against it).
/// `sorties` (missions) is the server's: the battles (security review W983).
pub const HOST_REPORTED: [&str; 8] =
    ["points", "kills", "deaths", "hits", "shots", "base_captures", "capture_count", "tippings"];

/// Win streaks of battles in order, combinable: `a.then(b)` is the streak of
/// the battles of `a` followed by those of `b`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Streak {
    pub battles: i64,
    /// Longest run of wins.
    pub best: i64,
    /// Wins before the first battle that was not won or the first gap (all
    /// wins without a gap: `battles`).
    pub head: i64,
    /// Wins after the last battle that was not won or the last gap (all
    /// wins without a gap: `battles`).
    pub tail: i64,
    /// A gap lies between the battles (a turn without stored pilots, see
    /// [`Streak::gap`]); only in memory, a stored turn has none.
    pub cut: bool,
}

impl Streak {
    pub fn of(wins: impl IntoIterator<Item = bool>) -> Self {
        wins.into_iter().fold(Self::default(), |s, w| {
            let w = i64::from(w);
            s.then(Self { battles: 1, best: w, head: w, tail: w, cut: false })
        })
    }

    pub fn then(self, b: Self) -> Self {
        let (all_a, all_b) = (self.unbroken(), b.unbroken());
        Self {
            battles: self.battles + b.battles,
            best: self.best.max(b.best).max(self.tail + b.head),
            head: if all_a { self.head + b.head } else { self.head },
            tail: if all_b { self.tail + b.tail } else { b.tail },
            cut: self.cut || b.cut,
        }
    }

    /// Every battle won and no gap: one run.
    fn unbroken(&self) -> bool {
        !self.cut && self.head == self.battles
    }

    /// A gap after the battles (review N5/N6, W880 addendum 7: a turn whose
    /// pilots are not stored, so whether the pilot fought there is unknown):
    /// no streak runs across it.
    pub fn gap(self) -> Self {
        Self { tail: 0, cut: true, ..self }
    }
}

/// One pilot in one turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PilotTurn {
    pub player: Uuid,
    pub turn: i16,
    /// The side of the pilot's most played missions in the turn (as schema
    /// 1 `turn_rows`); None: only missions outside the three sides.
    pub side: Option<usize>,
    /// stat1..stat10 of the leaderboard (see `public::Standing`).
    pub stats: [i64; 10],
    pub war_points: i64,
    /// Booked battles and their win streak (`streak.battles` = battles).
    pub streak: Streak,
    /// (VT type, booked battles), by type.
    pub vts: Vec<(i16, i64)>,
    /// What the turn adds to the war sums (`meta.war_pilot`); None: nothing
    /// (only missions outside the three sides, or all five sums 0).
    pub war: Option<WarShare>,
}

/// The share of one pilot's turn in the war sums (W880 addendum 8): the
/// leaderboard rows of the three sides only, as the war step always summed
/// them. `meta.war_pilot` = the shares of the war's stored turns
/// ([`war_sums`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WarShare {
    /// The side of the pilot's highest map among the three sides' rows.
    pub side: usize,
    /// Kill points, kills, deaths, mission victories, missions (stat4, stat3,
    /// stat5, stat6, stat7).
    pub sums: [i64; 5],
}

impl PilotTurn {
    fn is_empty(&self) -> bool {
        self.stats.iter().all(|&v| v == 0) && self.war_points == 0 && self.streak.battles == 0
    }
}

/// A booked battle was won: missions played and won (stat7, stat6), as the
/// VT statistics of schema 1 count a win.
pub fn won(points: &[i64]) -> bool {
    points.len() == 10 && points[6] > 0 && points[5] > 0
}

fn side_index(s: &str) -> Option<usize> {
    SIDES.iter().position(|x| *x == s)
}

/// W983: both parts of (round, turn), or of every turn of the round.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parts {
    /// vs. players ([`from_results`]).
    pub players: Vec<PilotTurn>,
    /// vs. bots ([`from_bot_battles`]).
    pub bots: Vec<PilotTurn>,
}

impl Parts {
    pub fn of(&self, part: Part) -> &[PilotTurn] {
        match part {
            Part::Players => &self.players,
            Part::Bots => &self.bots,
        }
    }
}

/// W983: both parts of (round, turn) (`turn` None: every turn of the
/// round). The part vs. players as [`from_results`]; only its side comes
/// from the battles against bots for a pilot whose leaderboard rows have
/// none (nothing else of the part vs. bots enters it).
pub async fn results(c: &mut PgConnection, round: i16, turn: Option<i16>) -> Result<Parts, sqlx::Error> {
    let mut players = from_results(&mut *c, round, turn).await?;
    let bots = from_bot_battles(&mut *c, round, turn).await?;
    let side_of: HashMap<(i16, Uuid), usize> =
        bots.iter().filter_map(|b| b.side.map(|s| ((b.turn, b.player), s))).collect();
    for p in players.iter_mut().filter(|p| p.side.is_none()) {
        p.side = side_of.get(&(p.turn, p.player)).copied();
    }
    Ok(Parts { players, bots })
}

/// W983: the part vs. bots of (round, turn), or of every turn of the round
/// (`turn` None): per pilot and turn the user results of the battles of
/// [`VS_BOTS`] (not annulled, identity not suspended), in order. `stats`:
/// the ten values as the pilot reported them (summed, each at least 0),
/// except `stats[5]` = the battles won by the settlement (the pilot's side is
/// the battle's winner, no draw) and `stats[6]` = the battles (missions; so
/// win rate and the per-mission rates rest on the server's numbers); the streak from the same wins; the VTs of
/// those battles; the booked war points of the pilot's mission reports in
/// them. The side: the side of most of the pilot's battles (the settlement's,
/// `gateway_result.side`; equal counts: hsd, prf, rb). Ordered by turn and
/// player; hidden players are included (the export leaves them out).
pub async fn from_bot_battles(c: &mut PgConnection, round: i16, turn: Option<i16>) -> Result<Vec<PilotTurn>, sqlx::Error> {
    let scope = "g.annulled_at IS NULL AND g.round = $1 AND ($2::smallint IS NULL OR g.turn = $2)
         AND NOT EXISTS (SELECT 1 FROM core.identity i WHERE i.identity_id = g.identity_id AND i.suspended)";
    #[allow(clippy::type_complexity)]
    let battles: Vec<(Uuid, i16, Option<String>, Vec<i64>, Option<i16>, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT g.player_id, g.turn, g.side::text, g.points, v.vt_type,
                coalesce(NOT b.draw AND b.winner IS NOT NULL AND g.side = b.winner, false)
         FROM public.gateway_result g
         JOIN public.battle b ON b.battle_id = g.battle_id
         LEFT JOIN public.battle_vt v ON v.result_id = g.result_id
         WHERE g.kind = 'user_points' AND {scope} AND {VS_BOTS}
         ORDER BY g.player_id, g.turn, g.at, g.result_id"
    )))
    .bind(round)
    .bind(turn)
    .fetch_all(&mut *c)
    .await?;
    let wp: Vec<(Uuid, i16, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT g.player_id, g.turn, COALESCE(SUM((coalesce(g.applied_points, g.points))[1]), 0)::bigint
         FROM public.gateway_result g
         JOIN public.battle b ON b.battle_id = g.battle_id
         WHERE g.kind = 'mission_points' AND g.applied_at IS NOT NULL AND {scope} AND {VS_BOTS}
         GROUP BY g.player_id, g.turn"
    )))
    .bind(round)
    .bind(turn)
    .fetch_all(&mut *c)
    .await?;

    let mut out: HashMap<(i16, Uuid), (PilotTurn, [i64; 3], BTreeMap<i16, i64>)> = HashMap::new();
    fn entry(
        out: &mut HashMap<(i16, Uuid), (PilotTurn, [i64; 3], BTreeMap<i16, i64>)>,
        player: Uuid,
        turn: i16,
    ) -> &mut (PilotTurn, [i64; 3], BTreeMap<i16, i64>) {
        out.entry((turn, player)).or_insert_with(|| (PilotTurn { player, turn, ..Default::default() }, [0; 3], BTreeMap::new()))
    }
    for (player, t, side, points, vt, won) in battles {
        let (p, sides, vts) = entry(&mut out, player, t);
        for (i, v) in points.iter().take(10).enumerate() {
            // Security review W983 (1): wins and missions are the server's,
            // so the rates (win rate, per mission) cannot be steered.
            if i != 5 && i != 6 {
                p.stats[i] = p.stats[i].saturating_add((*v).max(0));
            }
        }
        p.stats[5] += i64::from(won);
        p.stats[6] += 1;
        p.streak = p.streak.then(Streak::of([won]));
        if let Some(s) = side.as_deref().and_then(side_index) {
            sides[s] += 1;
        }
        if let Some(v) = vt {
            *vts.entry(v).or_default() += 1;
        }
    }
    for (player, t, points) in wp {
        entry(&mut out, player, t).0.war_points = points;
    }
    let mut rows: Vec<PilotTurn> = out
        .into_values()
        .map(|(mut p, sides, vts)| {
            // Most battles first; equal counts in the order of the sides.
            p.side = (0..3).filter(|&s| sides[s] > 0).max_by_key(|&s| (sides[s], std::cmp::Reverse(s)));
            p.vts = vts.into_iter().collect();
            p
        })
        .filter(|p| !p.is_empty())
        .collect();
    rows.sort_by_key(|p| (p.turn, p.player));
    Ok(rows)
}

/// Verified results of (round, turn), or of every turn of the round
/// (`turn` None): one [`PilotTurn`] per pilot and turn with any value,
/// ordered by turn and player. Hidden players are included (the export
/// leaves them out). W983: without the side from the battles against bots
/// (see [`results`]).
pub async fn from_results(c: &mut PgConnection, round: i16, turn: Option<i16>) -> Result<Vec<PilotTurn>, sqlx::Error> {
    let sums = (1..=10).map(|i| format!("SUM(l.stat{i})")).collect::<Vec<_>>().join(", ");
    // The war share: the rows of the three sides (side of the highest map),
    // stat4, stat3, stat5, stat6, stat7 (the war step's sums since W822).
    let war = [4, 3, 5, 6, 7]
        .iter()
        .map(|i| format!("coalesce(SUM(l.stat{i}) FILTER (WHERE l.faction::text IN ('hsd', 'prf', 'rb')), 0)"))
        .collect::<Vec<_>>()
        .join(", ");
    #[allow(clippy::type_complexity)]
    let lb: Vec<(Uuid, i16, Option<String>, Vec<i64>, Option<String>, Vec<i64>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT l.xuid, l.turn,
                (array_agg(l.faction::text ORDER BY l.stat7 DESC, l.faction)
                    FILTER (WHERE l.faction::text IN ('hsd', 'prf', 'rb')))[1],
                ARRAY[{sums}]::bigint[],
                (array_agg(l.faction::text ORDER BY l.\"map\" DESC, l.faction)
                    FILTER (WHERE l.faction::text IN ('hsd', 'prf', 'rb')))[1],
                ARRAY[{war}]::bigint[]
         FROM public.leaderboard l
         WHERE l.round = $1 AND ($2::smallint IS NULL OR l.turn = $2)
         GROUP BY l.xuid, l.turn"
    )))
    .bind(round)
    .bind(turn)
    .fetch_all(&mut *c)
    .await?;
    let booked = "g.applied_at IS NOT NULL AND g.annulled_at IS NULL AND g.round = $1 AND ($2::smallint IS NULL OR g.turn = $2)
         AND NOT EXISTS (SELECT 1 FROM core.identity i WHERE i.identity_id = g.identity_id AND i.suspended)";
    let wp: Vec<(Uuid, i16, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT g.player_id, g.turn, COALESCE(SUM((coalesce(g.applied_points, g.points))[1]), 0)::bigint
         FROM public.gateway_result g
         WHERE g.kind = 'mission_points' AND {booked}
         GROUP BY g.player_id, g.turn"
    )))
    .bind(round)
    .bind(turn)
    .fetch_all(&mut *c)
    .await?;
    let battles: Vec<(Uuid, i16, Vec<i64>, Option<i16>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT g.player_id, g.turn, coalesce(g.applied_points, g.points), v.vt_type
         FROM public.gateway_result g
         LEFT JOIN public.battle_vt v ON v.result_id = g.result_id
         WHERE g.kind = 'user_points' AND {booked}
         ORDER BY g.player_id, g.turn, g.at, g.result_id"
    )))
    .bind(round)
    .bind(turn)
    .fetch_all(&mut *c)
    .await?;

    let mut out: HashMap<(i16, Uuid), PilotTurn> = HashMap::new();
    fn entry(out: &mut HashMap<(i16, Uuid), PilotTurn>, player: Uuid, turn: i16) -> &mut PilotTurn {
        out.entry((turn, player)).or_insert_with(|| PilotTurn { player, turn, ..Default::default() })
    }
    for (player, t, side, s, war_side, w) in lb {
        let p = entry(&mut out, player, t);
        p.side = side.as_deref().and_then(side_index);
        for (i, v) in s.into_iter().take(10).enumerate() {
            p.stats[i] = v;
        }
        let mut sums = [0i64; 5];
        for (i, v) in w.into_iter().take(5).enumerate() {
            sums[i] = v;
        }
        // As the war step's HAVING: a turn with all five sums 0 adds nothing
        // (W880 addendum 9: `any`, no sum that could overflow; the migration
        // tests the same per pilot and turn).
        if sums.iter().any(|&v| v != 0) {
            p.war = war_side.as_deref().and_then(side_index).map(|side| WarShare { side, sums });
        }
    }
    for (player, t, points) in wp {
        entry(&mut out, player, t).war_points = points;
    }
    let mut vts: HashMap<(i16, Uuid), HashMap<i16, i64>> = HashMap::new();
    for (player, t, points, vt) in battles {
        let p = entry(&mut out, player, t);
        p.streak = p.streak.then(Streak::of([won(&points)]));
        if let Some(v) = vt {
            *vts.entry((t, player)).or_default().entry(v).or_default() += 1;
        }
    }
    for (k, m) in vts {
        if let Some(p) = out.get_mut(&k) {
            let mut list: Vec<(i16, i64)> = m.into_iter().collect();
            list.sort();
            p.vts = list;
        }
    }
    let mut rows: Vec<PilotTurn> = out.into_values().filter(|p| !p.is_empty()).collect();
    rows.sort_by_key(|p| (p.turn, p.player));
    Ok(rows)
}

/// Store the pilots of every decided turn of season `season` that has none
/// yet (`meta.turn.pilots`): the turn just decided, and after the
/// migration of addendum 6 the earlier turns of the running season.
/// Idempotent. Then the war sums of every pilot with a war share in such a
/// turn are set again ([`war_sums`]): the war step adds the pilots of its
/// turn to `meta.war_pilot` only here.
///
/// Addendum 8 (review N7): the annulled ledger rows of a turn are claimed
/// (`meta.turn_annulled`) **before** its results are read, so every claimed
/// row is reflected in the stored pilots; a row annulled while the turn is
/// read is not claimed and [`refresh_annulled`] computes the turn again.
/// The caller holds the war lock (`LOCK TABLE meta.war IN SHARE ROW
/// EXCLUSIVE MODE`, as `meta_store::decide_turn`).
///
/// `start`: the start of the running campaign season (`public.season`,
/// [`super::meta_store::running_season_of`]); only the turns of
/// [`RUNNING_TURNS`] (W902: the same filter as [`refresh_annulled`]).
pub async fn record(c: &mut PgConnection, season: i16, start: Option<DateTime<Utc>>) -> Result<(), sqlx::Error> {
    let todo: Vec<(DateTime<Utc>, i32, i16, i16)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.turn_end, t.war, t.round, t.turn FROM meta.turn t
         WHERE {RUNNING_TURNS} AND NOT t.pilots ORDER BY t.turn_end"
    )))
    .bind(season)
    .bind(start)
    .fetch_all(&mut *c)
    .await?;
    let mut touched: BTreeMap<i32, BTreeSet<Uuid>> = BTreeMap::new();
    for (end, war, round, turn) in todo {
        mark_annulled(&mut *c, end, round, turn).await?;
        #[cfg(test)]
        pause::point("record_read", end).await;
        let parts = results(&mut *c, round, Some(turn)).await?;
        insert(&mut *c, end, &parts.players).await?;
        insert_bots(&mut *c, end, &parts.bots).await?;
        #[cfg(test)]
        pause::point("record_after_read", end).await;
        touched.entry(war).or_default().extend(parts.players.iter().filter(|p| p.war.is_some()).map(|p| p.player));
        sqlx::query("UPDATE meta.turn SET pilots = true, bots = true WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
    }
    // W983: turns of the running season stored before the part vs. bots
    // existed: both parts computed again (the side of the part vs. players
    // too), as after an annulment (a changed part gets a new revision).
    let before: Vec<(DateTime<Utc>, i32, i16, i16)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.turn_end, t.war, t.round, t.turn FROM meta.turn t
         WHERE {RUNNING_TURNS} AND t.pilots AND NOT t.bots ORDER BY t.turn_end"
    )))
    .bind(season)
    .bind(start)
    .fetch_all(&mut *c)
    .await?;
    for (end, war, round, turn) in before {
        mark_annulled(&mut *c, end, round, turn).await?;
        let players = recompute(&mut *c, end, round, turn).await?;
        touched.entry(war).or_default().extend(players);
    }
    for (war, players) in touched {
        war_sums(&mut *c, war, &players.into_iter().collect::<Vec<_>>()).await?;
    }
    Ok(())
}

/// W902 R1: after [`record`] in the turn change, whether the turn ending at
/// `end` got its pilots. A turn that ended at or before the start of the
/// running campaign season (`start`, e.g. a season reset whose start lies
/// after a turn decided late) is outside [`RUNNING_TURNS`]: [`record`] leaves
/// it out and its pilots are never stored. Returns the warning for the
/// server log then, `None` when the turn was stored.
pub(crate) async fn unrecorded_turn(
    c: &mut PgConnection,
    end: DateTime<Utc>,
    start: Option<DateTime<Utc>>,
) -> Result<Option<String>, sqlx::Error> {
    let stored: Option<bool> =
        sqlx::query_scalar("SELECT pilots FROM meta.turn WHERE turn_end = $1").bind(end).fetch_optional(&mut *c).await?;
    if stored == Some(true) {
        return Ok(None);
    }
    let start = start.map_or_else(|| "none".to_owned(), |s| s.to_rfc3339());
    Ok(Some(format!(
        "war: pilots of the turn ending {} not stored (season start {}): it ended at or before the start, so the turn, round and war leaderboards leave it out",
        end.to_rfc3339(),
        start
    )))
}

/// Insert the pilots `rows` of the turn ending at `end` (one statement per
/// table; review N5/N6, W880 addendum 7).
async fn insert(c: &mut PgConnection, end: DateTime<Utc>, rows: &[PilotTurn]) -> Result<(), sqlx::Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let clamp = |v: i64| i32::try_from(v).unwrap_or(i32::MAX);
    let players: Vec<Uuid> = rows.iter().map(|p| p.player).collect();
    let sides: Vec<Option<&str>> = rows.iter().map(|p| p.side.map(|s| SIDES[s])).collect();
    // A two-dimensional array: one row of ten stats per pilot.
    let stats: Vec<i64> = rows.iter().flat_map(|p| p.stats).collect();
    let war_points: Vec<i64> = rows.iter().map(|p| p.war_points).collect();
    let battles: Vec<i32> = rows.iter().map(|p| clamp(p.streak.battles)).collect();
    let best: Vec<i32> = rows.iter().map(|p| clamp(p.streak.best)).collect();
    let head: Vec<i32> = rows.iter().map(|p| clamp(p.streak.head)).collect();
    let tail: Vec<i32> = rows.iter().map(|p| clamp(p.streak.tail)).collect();
    let war_sides: Vec<Option<&str>> = rows.iter().map(|p| p.war.map(|w| SIDES[w.side])).collect();
    // One row of five war sums per pilot (0 without a war share).
    let war_sums: Vec<i64> = rows.iter().flat_map(|p| p.war.map(|w| w.sums).unwrap_or_default()).collect();
    sqlx::query(
        "INSERT INTO meta.turn_pilot (turn_end, player, side, stats, war_points, battles, streak_best,
             streak_head, streak_tail, war_side, war_sums)
         SELECT $1, u.player, u.side, $4[(u.i * 10 - 9)::int : (u.i * 10)::int], u.war_points, u.battles, u.best, u.head, u.tail,
                u.war_side, $11[(u.i * 5 - 4)::int : (u.i * 5)::int]
         FROM unnest($2::uuid[], $3::text[], $5::bigint[], $6::int[], $7::int[], $8::int[], $9::int[], $10::text[])
              WITH ORDINALITY AS u(player, side, war_points, battles, best, head, tail, war_side, i)
         ON CONFLICT (turn_end, player) DO NOTHING",
    )
    .bind(end)
    .bind(&players)
    .bind(&sides)
    .bind(&stats)
    .bind(&war_points)
    .bind(&battles)
    .bind(&best)
    .bind(&head)
    .bind(&tail)
    .bind(&war_sides)
    .bind(&war_sums)
    .execute(&mut *c)
    .await?;
    let vts: Vec<(Uuid, i16, i32)> =
        rows.iter().flat_map(|p| p.vts.iter().map(move |&(vt, n)| (p.player, vt, clamp(n)))).collect();
    if !vts.is_empty() {
        sqlx::query(
            "INSERT INTO meta.turn_pilot_vt (turn_end, player, vt_type, battles)
             SELECT $1, u.player, u.vt_type, u.battles FROM unnest($2::uuid[], $3::smallint[], $4::int[]) AS u(player, vt_type, battles)
             ON CONFLICT (turn_end, player, vt_type) DO NOTHING",
        )
        .bind(end)
        .bind(vts.iter().map(|v| v.0).collect::<Vec<_>>())
        .bind(vts.iter().map(|v| v.1).collect::<Vec<_>>())
        .bind(vts.iter().map(|v| v.2).collect::<Vec<_>>())
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

/// W983: insert the part vs. bots `rows` of the turn ending at `end`
/// (`meta.turn_pilot_bots`, one statement).
async fn insert_bots(c: &mut PgConnection, end: DateTime<Utc>, rows: &[PilotTurn]) -> Result<(), sqlx::Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let clamp = |v: i64| i32::try_from(v).unwrap_or(i32::MAX);
    let players: Vec<Uuid> = rows.iter().map(|p| p.player).collect();
    let sides: Vec<Option<&str>> = rows.iter().map(|p| p.side.map(|s| SIDES[s])).collect();
    let stats: Vec<i64> = rows.iter().flat_map(|p| p.stats).collect();
    let war_points: Vec<i64> = rows.iter().map(|p| p.war_points).collect();
    let battles: Vec<i32> = rows.iter().map(|p| clamp(p.streak.battles)).collect();
    let best: Vec<i32> = rows.iter().map(|p| clamp(p.streak.best)).collect();
    let head: Vec<i32> = rows.iter().map(|p| clamp(p.streak.head)).collect();
    let tail: Vec<i32> = rows.iter().map(|p| clamp(p.streak.tail)).collect();
    sqlx::query(
        "INSERT INTO meta.turn_pilot_bots (turn_end, player, side, stats, war_points, battles, streak_best,
             streak_head, streak_tail)
         SELECT $1, u.player, u.side, $4[(u.i * 10 - 9)::int : (u.i * 10)::int], u.war_points, u.battles, u.best, u.head, u.tail
         FROM unnest($2::uuid[], $3::text[], $5::bigint[], $6::int[], $7::int[], $8::int[], $9::int[])
              WITH ORDINALITY AS u(player, side, war_points, battles, best, head, tail, i)
         ON CONFLICT (turn_end, player) DO NOTHING",
    )
    .bind(end)
    .bind(&players)
    .bind(&sides)
    .bind(&stats)
    .bind(&war_points)
    .bind(&battles)
    .bind(&best)
    .bind(&head)
    .bind(&tail)
    .execute(&mut *c)
    .await?;
    let vts: Vec<(Uuid, i16, i32)> =
        rows.iter().flat_map(|p| p.vts.iter().map(move |&(vt, n)| (p.player, vt, clamp(n)))).collect();
    if !vts.is_empty() {
        sqlx::query(
            "INSERT INTO meta.turn_pilot_bots_vt (turn_end, player, vt_type, battles)
             SELECT $1, u.player, u.vt_type, u.battles FROM unnest($2::uuid[], $3::smallint[], $4::int[]) AS u(player, vt_type, battles)
             ON CONFLICT (turn_end, player, vt_type) DO NOTHING",
        )
        .bind(end)
        .bind(vts.iter().map(|v| v.0).collect::<Vec<_>>())
        .bind(vts.iter().map(|v| v.1).collect::<Vec<_>>())
        .bind(vts.iter().map(|v| v.2).collect::<Vec<_>>())
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

/// Claim the annulled ledger rows of (round, turn) for the turn ending at
/// `end`: called before its pilots are read ([`record`]).
async fn mark_annulled(c: &mut PgConnection, end: DateTime<Utc>, round: i16, turn: i16) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO meta.turn_annulled (turn_end, result_id)
         SELECT $1, g.result_id FROM public.gateway_result g
         WHERE g.round = $2 AND g.turn = $3 AND g.annulled_at IS NOT NULL
         ON CONFLICT DO NOTHING",
    )
    .bind(end)
    .bind(round)
    .bind(turn)
    .execute(&mut *c)
    .await?;
    Ok(())
}

/// Set the war sums of `players` in war `war` again (W880 addendum 8, review
/// N7): `meta.war_pilot` = the war shares of the war's stored turns
/// (`meta.turn_pilot.war_sums`), the side of the latest stored turn with a
/// share. A pilot without a share is removed. Absolute, so idempotent; rows
/// in the order of the players.
pub async fn war_sums(c: &mut PgConnection, war: i32, players: &[Uuid]) -> Result<(), sqlx::Error> {
    if players.is_empty() {
        return Ok(());
    }
    let mut players = players.to_vec();
    players.sort();
    players.dedup();
    sqlx::query(
        "WITH x AS (SELECT unnest($2::uuid[]) AS player),
         s AS (
             SELECT p.player,
                    sum(p.war_sums[1]) AS points, sum(p.war_sums[2]) AS kills, sum(p.war_sums[3]) AS deaths,
                    sum(p.war_sums[4]) AS wins, sum(p.war_sums[5]) AS sorties,
                    (array_agg(p.war_side ORDER BY p.turn_end DESC))[1] AS side
             FROM meta.turn_pilot p JOIN meta.turn t ON t.turn_end = p.turn_end
             WHERE t.war = $1 AND p.player = ANY ($2) AND p.war_side IS NOT NULL
             GROUP BY p.player
         ),
         v AS (
             SELECT x.player, s.side, s.points, s.kills, s.deaths, s.wins, s.sorties
             FROM x LEFT JOIN s ON s.player = x.player
         ),
         gone AS (
             DELETE FROM meta.war_pilot w USING v
             WHERE w.war = $1 AND w.player = v.player AND v.side IS NULL
         )
         INSERT INTO meta.war_pilot (war, player, side, points, kills, deaths, wins, sorties)
         SELECT $1, v.player, v.side, v.points, v.kills, v.deaths, v.wins, v.sorties
         FROM v WHERE v.side IS NOT NULL
         ORDER BY v.player
         ON CONFLICT (war, player) DO UPDATE SET
             side = EXCLUDED.side, points = EXCLUDED.points, kills = EXCLUDED.kills,
             deaths = EXCLUDED.deaths, wins = EXCLUDED.wins, sorties = EXCLUDED.sorties",
    )
    .bind(war)
    .bind(&players)
    .execute(&mut *c)
    .await?;
    Ok(())
}

/// The decided turns of the running campaign season (round, turn = the
/// running period): `t.season = $1`, and with a running `public.season` row
/// only the turns that ended after it started (review N7, W880 addendum 8:
/// after a season reset the old season's R1T1 is not the new one's, the
/// result ids start over). The one filter of [`record`], [`finalize`] and
/// [`refresh_annulled`] (W902): `meta.turn` as `t`, `$1` = season, `$2` =
/// start.
pub(crate) const RUNNING_TURNS: &str = "t.season = $1 AND ($2::timestamptz IS NULL OR t.turn_end > $2)";

/// Review N5/N6 (W880 addendum 7), N7 (addendum 8): results annulled after
/// their turn was decided (`gateway_annul.sql` corrects `public.leaderboard`,
/// not the stored turn). For every decided turn of the running season with
/// ledger rows annulled since (not in `meta.turn_annulled`):
///
/// 1. those rows are **claimed** first (`INSERT … ON CONFLICT DO NOTHING
///    RETURNING`): only the turns of rows this call claimed are computed
///    again, a row claimed by a concurrent call is not (no double work);
/// 2. the stored pilots of the turn are computed again from the results
///    ([`recompute`]: deleted and inserted; when they changed,
///    `meta.turn.pilots_rev` + 1, so the export writes the files of the turn
///    again). A row annulled after the claim is reflected or not; it is not
///    claimed, so the next call computes the turn again;
/// 3. the war sums of every pilot of the turn (before and after) are set
///    again from the stored turns ([`war_sums`], absolute: nothing is
///    subtracted).
///
/// A turn whose turn grace is not over yet takes in the late results booked
/// so far; [`finalize`] computes it once more when the grace is over, so the
/// end result does not depend on whether something was annulled (W880
/// addendum 9).
///
/// Under the war lock (`LOCK TABLE meta.war IN SHARE ROW EXCLUSIVE MODE`,
/// as the war step): never at the same time as a turn change or another
/// call. Turns of the running season not stored yet are stored first
/// ([`record`]). Without anything to do, no lock is taken. One transaction;
/// idempotent. Returns the turns computed again.
pub async fn refresh_annulled(c: &mut PgConnection, round: i16, turn: i16) -> Result<Vec<DateTime<Utc>>, sqlx::Error> {
    let (season, start) = super::meta_store::running_season_of(&mut *c, round, turn).await?;
    let pending: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (
             SELECT 1 FROM meta.turn t
             JOIN public.gateway_result g ON g.round = t.round AND g.turn = t.turn AND g.annulled_at IS NOT NULL
             WHERE {RUNNING_TURNS}
               AND NOT EXISTS (SELECT 1 FROM meta.turn_annulled a WHERE a.turn_end = t.turn_end AND a.result_id = g.result_id))"
    )))
    .bind(season)
    .bind(start)
    .fetch_one(&mut *c)
    .await?;
    if !pending {
        return Ok(Vec::new());
    }
    let mut tx = sqlx::Connection::begin(&mut *c).await?;
    // Commit or roll back explicitly (W880 addendum 9, review W898): a
    // dropped transaction would keep the war lock until the connection is
    // used again (as `meta_store::turn_end`). W902: a failed rollback is
    // logged (W902 R1: on the log path of the caller, takt.rs); the caller
    // gets the error that made the refresh fail.
    match refresh_locked(&mut tx, round, turn).await {
        Ok(revised) => {
            tx.commit().await?;
            Ok(revised)
        }
        Err(e) => {
            if let Err(r) = tx.rollback().await {
                eprintln!("war: rollback of the annulment refresh failed: {r} (after: {e})");
            }
            Err(e)
        }
    }
}

async fn refresh_locked(tx: &mut PgConnection, round: i16, turn: i16) -> Result<Vec<DateTime<Utc>>, sqlx::Error> {
    sqlx::query("LOCK TABLE meta.war IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    // The season again under the lock (a turn change may have run).
    let (season, start) = super::meta_store::running_season_of(&mut *tx, round, turn).await?;
    record(&mut *tx, season, start).await?;
    let claimed: Vec<(DateTime<Utc>, i32, i16, i16)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH claim AS (
             INSERT INTO meta.turn_annulled (turn_end, result_id)
             SELECT t.turn_end, g.result_id
             FROM meta.turn t
             JOIN public.gateway_result g ON g.round = t.round AND g.turn = t.turn AND g.annulled_at IS NOT NULL
             WHERE {RUNNING_TURNS}
             ON CONFLICT DO NOTHING
             RETURNING turn_end
         )
         SELECT DISTINCT t.turn_end, t.war, t.round, t.turn
         FROM claim JOIN meta.turn t ON t.turn_end = claim.turn_end
         ORDER BY t.turn_end"
    )))
    .bind(season)
    .bind(start)
    .fetch_all(&mut *tx)
    .await?;
    let mut touched: BTreeMap<i32, BTreeSet<Uuid>> = BTreeMap::new();
    let mut revised = Vec::new();
    for &(end, war, round, turn) in &claimed {
        #[cfg(test)]
        pause::point("refresh_read", end).await;
        let players = recompute(&mut *tx, end, round, turn).await?;
        touched.entry(war).or_default().extend(players);
        revised.push(end);
    }
    #[cfg(test)]
    if let Some(&end) = revised.last() {
        pause::point("refresh_after_read", end).await;
    }
    for (war, players) in touched {
        war_sums(&mut *tx, war, &players.into_iter().collect::<Vec<_>>()).await?;
    }
    Ok(revised)
}

/// Compute the stored pilots of the decided turn (round, turn) ending at
/// `end` again from the results (deleted and inserted). Only when they
/// changed, `meta.turn.pilots_rev` + 1 (the export writes the files of the
/// turn again; W880 addendum 9: an unchanged turn keeps its files). Returns
/// the pilots of the turn before and after (for [`war_sums`]). The caller
/// claimed the annulled rows of the turn before and holds the war lock.
/// W983: the part vs. bots likewise (`meta.turn.bots_rev`, `bots` set).
async fn recompute(c: &mut PgConnection, end: DateTime<Utc>, round: i16, turn: i16) -> Result<Vec<Uuid>, sqlx::Error> {
    let before: Vec<Uuid> =
        sqlx::query_scalar("SELECT player FROM meta.turn_pilot WHERE turn_end = $1").bind(end).fetch_all(&mut *c).await?;
    let old = fingerprint(&mut *c, end).await?;
    // W983: the part vs. bots with it, a revision of its own (its files only).
    let old_bots = fingerprint_bots(&mut *c, end).await?;
    sqlx::query("DELETE FROM meta.turn_pilot WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
    sqlx::query("DELETE FROM meta.turn_pilot_bots WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
    let fresh = results(&mut *c, round, Some(turn)).await?;
    insert(&mut *c, end, &fresh.players).await?;
    insert_bots(&mut *c, end, &fresh.bots).await?;
    if fingerprint(&mut *c, end).await? != old {
        sqlx::query("UPDATE meta.turn SET pilots_rev = pilots_rev + 1 WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
    }
    if fingerprint_bots(&mut *c, end).await? != old_bots {
        sqlx::query("UPDATE meta.turn SET bots_rev = bots_rev + 1 WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
    }
    sqlx::query("UPDATE meta.turn SET bots = true WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
    let mut players = before;
    players.extend(fresh.players.iter().map(|p| p.player));
    Ok(players)
}

/// W983: the stored part vs. bots of the turn ending at `end` as one text.
async fn fingerprint_bots(c: &mut PgConnection, end: DateTime<Utc>) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT md5(coalesce((SELECT string_agg(p::text, ';' ORDER BY p.player) FROM meta.turn_pilot_bots p WHERE p.turn_end = $1), '')
                    || '|' ||
                    coalesce((SELECT string_agg(v::text, ';' ORDER BY v.player, v.vt_type) FROM meta.turn_pilot_bots_vt v WHERE v.turn_end = $1), ''))",
    )
    .bind(end)
    .fetch_one(&mut *c)
    .await
}

/// The stored pilots and VTs of the turn ending at `end` as one text (to
/// tell whether [`recompute`] changed them).
async fn fingerprint(c: &mut PgConnection, end: DateTime<Utc>) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT md5(coalesce((SELECT string_agg(p::text, ';' ORDER BY p.player) FROM meta.turn_pilot p WHERE p.turn_end = $1), '')
                    || '|' ||
                    coalesce((SELECT string_agg(v::text, ';' ORDER BY v.player, v.vt_type) FROM meta.turn_pilot_vt v WHERE v.turn_end = $1), ''))",
    )
    .bind(end)
    .fetch_one(&mut *c)
    .await
}

/// W880 addendum 9 (review W898, 1): every decided turn is computed once
/// more, **finally**, when its turn grace is over: results of turn T are
/// accepted while the running turn is at most T + `grace` (same round), so
/// at the turn change of T + `grace` + 1, or the first one of a later round,
/// every result of T is booked (its battle settled, [`super::takt::CHANGE_DELAY_SECS`]
/// after the last report, long before). Then the stored pilots of T hold
/// the late results too, whether or not anything of T was annulled; after
/// that only annulments change it ([`refresh_annulled`]).
///
/// Called by the war step of turn (round, turn) of season `season` that
/// started at `start` (`meta_store::decide_turn`, war lock held, after
/// [`record`]): the stored turns of the season ([`RUNNING_TURNS`], W902)
/// not final yet (`NOT meta.turn.finalized`) with an earlier round or at
/// least `grace` + 1 turns before. As [`record`]: the
/// annulled rows are claimed before the results are read; the war sums of
/// every pilot of such a turn are set again. Turns of earlier seasons are
/// never computed again (their leaderboard is gone after a reset). Returns
/// the turns made final.
pub async fn finalize(
    c: &mut PgConnection,
    season: i16,
    start: Option<DateTime<Utc>>,
    round: i16,
    turn: i16,
    grace: u16,
) -> Result<Vec<DateTime<Utc>>, sqlx::Error> {
    let due: Vec<(DateTime<Utc>, i32, i16, i16)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.turn_end, t.war, t.round, t.turn FROM meta.turn t
         WHERE {RUNNING_TURNS} AND t.pilots AND NOT t.finalized
           AND (t.round < $3 OR (t.round = $3 AND $4::int - t.turn > $5::int))
         ORDER BY t.turn_end"
    )))
    .bind(season)
    .bind(start)
    .bind(round)
    .bind(turn)
    .bind(i32::from(grace))
    .fetch_all(&mut *c)
    .await?;
    let mut touched: BTreeMap<i32, BTreeSet<Uuid>> = BTreeMap::new();
    let mut done = Vec::new();
    for (end, war, r, t) in due {
        mark_annulled(&mut *c, end, r, t).await?;
        #[cfg(test)]
        pause::point("finalize_read", end).await;
        let players = recompute(&mut *c, end, r, t).await?;
        sqlx::query("UPDATE meta.turn SET finalized = true WHERE turn_end = $1").bind(end).execute(&mut *c).await?;
        touched.entry(war).or_default().extend(players);
        done.push(end);
    }
    for (war, players) in touched {
        war_sums(&mut *c, war, &players.into_iter().collect::<Vec<_>>()).await?;
    }
    Ok(done)
}

/// Tests only: hold a turn change or refresh between claiming the annulled
/// rows of a turn and reading its results, so a test can annul a result in
/// exactly that window (review N7, W880 addendum 8).
#[cfg(test)]
pub(crate) mod pause {
    use chrono::{DateTime, Utc};
    use tokio::sync::{Mutex, oneshot};

    type Armed = (&'static str, DateTime<Utc>, oneshot::Sender<()>, oneshot::Receiver<()>);
    static AT: Mutex<Option<Armed>> = Mutex::const_new(None);

    /// Arm point `name` for the turn ending at `end`: returns (reached, go).
    pub(crate) async fn arm(name: &'static str, end: DateTime<Utc>) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (go_tx, go_rx) = oneshot::channel();
        *AT.lock().await = Some((name, end, reached_tx, go_rx));
        (reached_rx, go_tx)
    }

    pub(crate) async fn point(name: &'static str, end: DateTime<Utc>) {
        let hit = {
            let mut g = AT.lock().await;
            if g.as_ref().is_some_and(|a| a.0 == name && a.1 == end) { g.take() } else { None }
        };
        if let Some((_, _, reached, go)) = hit {
            let _ = reached.send(());
            let _ = go.await;
        }
    }
}

/// The decided turns whose pilots are stored.
pub async fn stored_turns(pool: &PgPool) -> Result<HashSet<DateTime<Utc>>, sqlx::Error> {
    stored_turns_of(pool, Part::Players).await
}

/// W983: the decided turns whose part `part` is stored (`meta.turn.pilots`
/// or `bots`).
pub async fn stored_turns_of(pool: &PgPool, part: Part) -> Result<HashSet<DateTime<Utc>>, sqlx::Error> {
    let q = match part {
        Part::Players => "SELECT turn_end FROM meta.turn WHERE pilots",
        Part::Bots => "SELECT turn_end FROM meta.turn WHERE bots",
    };
    let rows: Vec<DateTime<Utc>> = sqlx::query_scalar(q).fetch_all(pool).await?;
    Ok(rows.into_iter().collect())
}

/// A stored row with the pilot's display name now.
#[derive(Debug, Clone)]
pub struct Named {
    pub name: Option<String>,
    pub row: PilotTurn,
}

/// The stored pilots of the turns ending at `ends`, grouped per turn in the
/// order of `ends`; hidden players left out (as schema 1).
pub async fn stored(pool: &PgPool, ends: &[DateTime<Utc>]) -> Result<Vec<Vec<Named>>, sqlx::Error> {
    stored_part(pool, Part::Players, ends).await
}

/// W983: [`stored`] for the part `part` (vs. bots: `meta.turn_pilot_bots`
/// and `meta.turn_pilot_bots_vt`).
pub async fn stored_part(pool: &PgPool, part: Part, ends: &[DateTime<Utc>]) -> Result<Vec<Vec<Named>>, sqlx::Error> {
    let (table, vt_table) = match part {
        Part::Players => ("meta.turn_pilot", "meta.turn_pilot_vt"),
        Part::Bots => ("meta.turn_pilot_bots", "meta.turn_pilot_bots_vt"),
    };
    #[allow(clippy::type_complexity)]
    let rows: Vec<(DateTime<Utc>, i16, Uuid, Option<String>, Option<String>, Vec<i64>, i64, i32, i32, i32, i32)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT p.turn_end, t.turn, p.player, d.name, p.side, p.stats, p.war_points, p.battles,
                    p.streak_best, p.streak_head, p.streak_tail
             FROM {table} p
             JOIN meta.turn t ON t.turn_end = p.turn_end
             LEFT JOIN core.display_name d ON d.player_id = p.player
             WHERE p.turn_end = ANY($1) AND p.player NOT IN {hidden}
             ORDER BY p.turn_end, p.player",
            hidden = public::HIDDEN
        )))
        .bind(ends)
        .fetch_all(pool)
        .await?;
    let vts: Vec<(DateTime<Utc>, Uuid, i16, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT turn_end, player, vt_type, battles FROM {vt_table}
         WHERE turn_end = ANY($1) AND player NOT IN {hidden} ORDER BY turn_end, player, vt_type",
        hidden = public::HIDDEN
    )))
    .bind(ends)
    .fetch_all(pool)
    .await?;
    let mut vt_of: HashMap<(DateTime<Utc>, Uuid), Vec<(i16, i64)>> = HashMap::new();
    for (end, player, vt, n) in vts {
        vt_of.entry((end, player)).or_default().push((vt, n.into()));
    }
    let at: HashMap<DateTime<Utc>, usize> = ends.iter().enumerate().map(|(i, e)| (*e, i)).collect();
    let mut out: Vec<Vec<Named>> = vec![Vec::new(); ends.len()];
    for (end, turn, player, name, side, s, war_points, battles, best, head, tail) in rows {
        let Some(&i) = at.get(&end) else { continue };
        let mut stats = [0i64; 10];
        for (k, v) in s.into_iter().take(10).enumerate() {
            stats[k] = v;
        }
        let row = PilotTurn {
            player,
            turn,
            side: side.as_deref().and_then(side_index),
            stats,
            war_points,
            streak: Streak { battles: battles.into(), best: best.into(), head: head.into(), tail: tail.into(), cut: false },
            vts: vt_of.remove(&(end, player)).unwrap_or_default(),
            war: None,
        };
        out[i].push(Named { name, row });
    }
    Ok(out)
}

/// One pilot over a set of turns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Agg {
    pub player: Uuid,
    pub name: String,
    pub side: Option<usize>,
    pub stats: [i64; 10],
    pub war_points: i64,
    pub streak: Streak,
    pub vts: Vec<(i16, i64)>,
    /// Turns with an award place (1..=AWARD_PLACES), per category.
    pub awards: [i64; 4],
    /// Of those, first places.
    pub award_firsts: [i64; 4],
    /// The places of a single turn (turn files), per category.
    pub places: [Option<usize>; 4],
}

impl Agg {
    /// Most driven VT: most battles, then the lower type.
    pub fn top_vt(&self) -> Option<i16> {
        self.vts.iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))).map(|&(t, _)| t)
    }
}

/// The shown name: display name or the placeholder (as schema 1).
fn shown(name: Option<&str>, player: &Uuid, names: &Placeholders) -> String {
    public::clean_name(name).unwrap_or_else(|| names.label(player))
}

/// Combine the turns `turns` (in order) to one row per pilot, ranked by
/// [`rank_order`]. `None`: a turn whose pilots are not stored; no win
/// streak runs across it ([`Streak::gap`]). Awards per turn as schema 1
/// (`public::turn_award_places` over the pilots of that turn). `places`:
/// keep the award places of the turn (only for the file of one turn;
/// review N5/N6, W880 addendum 7: the caller says so, not the number of turns).
pub fn aggregate(turns: &[Option<Vec<Named>>], names: &mut Placeholders, places: bool) -> Vec<Agg> {
    aggregate_part(turns, names, places, Part::Players)
}

/// W983: [`aggregate`] for the part `part`; vs. bots without awards (turn
/// awards are a matter of the verified results only).
pub fn aggregate_part(turns: &[Option<Vec<Named>>], names: &mut Placeholders, places: bool, part: Part) -> Vec<Agg> {
    let players: Vec<Uuid> = turns.iter().flatten().flatten().map(|n| n.row.player).collect();
    names.assign(&players);
    let mut by: HashMap<Uuid, Agg> = HashMap::new();
    // A gap so far: a pilot first seen after it may have fought in it too.
    let mut gap_seen = false;
    for list in turns {
        let Some(list) = list else {
            gap_seen = true;
            for a in by.values_mut() {
                a.streak = a.streak.gap();
            }
            continue;
        };
        let shown_names: Vec<String> = list.iter().map(|n| shown(n.name.as_deref(), &n.row.player, names)).collect();
        let stats: Vec<[i64; 10]> = list.iter().map(|n| n.row.stats).collect();
        let refs: Vec<&str> = shown_names.iter().map(String::as_str).collect();
        let turn_places = if part == Part::Players { public::turn_award_places(&stats, &refs) } else { Default::default() };
        for (i, n) in list.iter().enumerate() {
            let r = &n.row;
            let a = by.entry(r.player).or_insert_with(|| Agg {
                player: r.player,
                streak: if gap_seen { Streak::default().gap() } else { Streak::default() },
                ..Default::default()
            });
            a.name = shown_names[i].clone();
            a.side = r.side.or(a.side);
            for k in 0..10 {
                a.stats[k] += r.stats[k];
            }
            a.war_points += r.war_points;
            a.streak = a.streak.then(r.streak);
            for &(vt, b) in &r.vts {
                match a.vts.iter_mut().find(|(t, _)| *t == vt) {
                    Some(x) => x.1 += b,
                    None => a.vts.push((vt, b)),
                }
            }
            for (cat, list) in turn_places.iter().enumerate() {
                if let Some(p) = list.iter().position(|&x| x == i) {
                    a.awards[cat] += 1;
                    a.award_firsts[cat] += i64::from(p == 0);
                    a.places[cat] = Some(p + 1);
                }
            }
        }
    }
    let mut rows: Vec<Agg> = by.into_values().collect();
    for a in &mut rows {
        a.vts.sort();
        if !places {
            a.places = [None; 4];
        }
    }
    rows.sort_by(|a, b| rank_order_part(a, b, part));
    rows
}

/// Review N5/N6 (W880 addendum 7): the order of a leaderboard. Kill points,
/// then kills (both descending) give the rank; equal values share it
/// ([`ranks`]). Within a shared rank the player's UUID decides the order
/// only (stable, a new name never moves a row).
pub fn rank_order(a: &Agg, b: &Agg) -> std::cmp::Ordering {
    rank_order_part(a, b, Part::Players)
}

/// W983 (product decision 20.12.): [`rank_order`] of the part `part`. vs.
/// bots by the server's numbers only: wins (the settlement's), then war
/// points (both descending); the reported kill points and kills never decide
/// it. Within a shared rank the player's UUID, as vs. players.
pub fn rank_order_part(a: &Agg, b: &Agg, part: Part) -> std::cmp::Ordering {
    rank_key(b, part).cmp(&rank_key(a, part)).then(a.player.cmp(&b.player))
}

fn rank_key(a: &Agg, part: Part) -> (i64, i64) {
    match part {
        Part::Players => (a.stats[3], a.stats[2]),
        Part::Bots => (a.stats[5], a.war_points),
    }
}

/// Competition ranks (1, 1, 3) of rows in [`rank_order`]: overall, and
/// within each side (`side_rank`, None without a side).
pub fn ranks(rows: &[Agg]) -> Vec<(usize, Option<usize>)> {
    ranks_part(rows, Part::Players)
}

/// W983: [`ranks`] of rows in [`rank_order_part`] of the part `part`.
pub fn ranks_part(rows: &[Agg], part: Part) -> Vec<(usize, Option<usize>)> {
    let mut out = Vec::with_capacity(rows.len());
    // Per side: (rows so far, rank of the last row, its key).
    let mut side: [(usize, usize, Option<(i64, i64)>); 3] = [(0, 0, None); 3];
    let mut last: Option<((i64, i64), usize)> = None;
    for (i, a) in rows.iter().enumerate() {
        let key = rank_key(a, part);
        let rank = match last {
            Some((k, r)) if k == key => r,
            _ => i + 1,
        };
        last = Some((key, rank));
        let sr = a.side.map(|s| {
            let (n, r, k) = &mut side[s];
            *n += 1;
            if *k != Some(key) {
                *r = *n;
                *k = Some(key);
            }
            *r
        });
        out.push((rank, sr));
    }
    out
}

/// W983: [`rows_json`] for the part `part`; vs. bots without the award
/// keys (the same keys otherwise; `wins` is the settlement's, see
/// [`HOST_REPORTED`] for the keys as the pilot reported them).
/// The ranks are those of the part ([`ranks_part`]).
pub fn rows_json_part(rows: &[Agg], vt_names: &HashMap<i16, String>, places: bool, part: Part) -> Vec<Value> {
    let mut out = rows_json_ranked(rows, vt_names, places && part == Part::Players, part);
    if part == Part::Bots {
        for o in out.iter_mut().filter_map(Value::as_object_mut) {
            o.remove("awards");
            o.remove("award_firsts");
        }
    }
    out
}

/// The ranked rows as JSON (`pilots[]` of a leaderboard file). `places`:
/// add the award places of the turn (turn files).
pub fn rows_json(rows: &[Agg], vt_names: &HashMap<i16, String>, places: bool) -> Vec<Value> {
    rows_json_ranked(rows, vt_names, places, Part::Players)
}

fn rows_json_ranked(rows: &[Agg], vt_names: &HashMap<i16, String>, places: bool, part: Part) -> Vec<Value> {
    rows.iter()
        .zip(ranks_part(rows, part))
        .map(|(a, (rank, sr))| {
            let s = &a.stats;
            let mut o = json!({
                "rank": rank,
                "side_rank": sr,
                "pilot": a.name,
                "side": a.side.map(|x| SIDES[x]),
                "points": s[3],
                "kills": s[2],
                "deaths": s[4],
                "sorties": s[6],
                "wins": s[5],
                "hits": s[0],
                "shots": s[1],
                "base_captures": s[7],
                "capture_count": s[8],
                "tippings": s[9],
                "war_points": a.war_points,
                "battles": a.streak.battles,
                "best_streak": a.streak.best,
                "top_vt": a.top_vt().map(|t| public::vt_display_name(vt_names, t)),
                "awards": a.awards,
                "award_firsts": a.award_firsts,
            });
            if places {
                o["award_places"] = json!(a.places);
            }
            o
        })
        .collect()
}

/// File name of page `k` (1-based) of `stem`: `stem.json`, `stem-2.json`, ...
pub fn page_name(stem: &str, k: usize) -> String {
    if k <= 1 { format!("{stem}.json") } else { format!("{stem}-{k}.json") }
}

/// The pages of one leaderboard: (path relative to `war/`, document).
/// `head`: header and scope fields; every page carries them, its `page`,
/// `pages`, `next` (path of the next page or null), `pilots_total`,
/// `page_size`, `awards` (the categories) and its part of `rows`. Without
/// rows one page with an empty list.
pub fn page_docs(head: &Map<String, Value>, stem: &str, rows: Vec<Value>, totals: Value) -> Vec<(String, Value)> {
    let total = rows.len();
    let pages = total.div_ceil(PAGE_PILOTS).max(1);
    let mut chunks: Vec<Vec<Value>> = rows.chunks(PAGE_PILOTS).map(|c| c.to_vec()).collect();
    if chunks.is_empty() {
        chunks.push(Vec::new());
    }
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, list)| {
            let k = i + 1;
            let mut m = head.clone();
            m.insert("page".into(), k.into());
            m.insert("pages".into(), pages.into());
            m.insert("next".into(), if k < pages { page_name(stem, k + 1).into() } else { Value::Null });
            m.insert("pilots_total".into(), total.into());
            m.insert("page_size".into(), PAGE_PILOTS.into());
            m.insert("totals".into(), totals.clone());
            m.insert("awards".into(), json!({"categories": AWARD_CATEGORIES, "per_turn": AWARD_PLACES}));
            m.insert("pilots".into(), Value::Array(list));
            (page_name(stem, k), Value::Object(m))
        })
        .collect()
}

/// Totals of a leaderboard: battles (booked, summed over the pilots) and pilots.
pub fn totals(rows: &[Agg]) -> Value {
    json!({"pilots": rows.len(), "battles": rows.iter().map(|a| a.streak.battles).sum::<i64>(),
           "war_points": rows.iter().map(|a| a.war_points).sum::<i64>()})
}

/// Stem of the turn file of (season, round, turn), relative to `war/`.
pub fn turn_stem(season: i16, round: i16, turn: i16) -> String {
    format!("rounds/season-{season}-round-{round}/turn-{turn}")
}

/// Stem of the round leaderboard, relative to `war/`.
pub fn round_stem(season: i16, round: i16) -> String {
    format!("rounds/season-{season}-round-{round}/leaderboard")
}

/// Stem of the war leaderboard, relative to `war/`.
pub fn war_stem(war: i32) -> String {
    format!("{war}/leaderboard")
}

/// The running round from the results (nothing stored yet): turns 1..=`upto`
/// of `round`, one list per turn, display names now and hidden players left
/// out as in [`stored`]. W983: both parts (vs. players, vs. bots) from one
/// snapshot ([`results`], so the side of the part vs. players is the one the
/// turn will store).
#[allow(clippy::type_complexity)]
pub async fn live_parts(pool: &PgPool, round: i16, upto: i16) -> Result<(Vec<Vec<Named>>, Vec<Vec<Named>>), sqlx::Error> {
    // As `public::collect` (review N5/N6, W880 addendum 7): one consistent
    // snapshot that cannot write, a slow query does not hold it long.
    let mut c = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *c).await?;
    sqlx::query("SET LOCAL statement_timeout = '20s'").execute(&mut *c).await?;
    let parts = results(&mut c, round, None).await?;
    let mut players: Vec<Uuid> = parts.players.iter().chain(&parts.bots).map(|r| r.player).collect();
    players.sort();
    players.dedup();
    let hidden: HashSet<Uuid> = sqlx::query_scalar::<_, Uuid>(sqlx::AssertSqlSafe(format!(
        "SELECT u.p FROM unnest($1::uuid[]) AS u(p) WHERE u.p IN {hidden}",
        hidden = public::HIDDEN
    )))
    .bind(&players)
    .fetch_all(&mut *c)
    .await?
    .into_iter()
    .collect();
    let names: HashMap<Uuid, String> =
        sqlx::query_as::<_, (Uuid, String)>("SELECT player_id, name FROM core.display_name WHERE player_id = ANY($1)")
            .bind(&players)
            .fetch_all(&mut *c)
            .await?
            .into_iter()
            .collect();
    let per_turn = |rows: Vec<PilotTurn>| {
        let mut out: Vec<Vec<Named>> = (1..=upto.max(0)).map(|_| Vec::new()).collect();
        for r in rows {
            if hidden.contains(&r.player) || r.turn < 1 || r.turn > upto {
                continue;
            }
            out[(r.turn - 1) as usize].push(Named { name: names.get(&r.player).cloned(), row: r });
        }
        out
    };
    Ok((per_turn(parts.players), per_turn(parts.bots)))
}

/// Stem of the live leaderboards (`"round"`, `"turn"`), relative to `war/`.
pub fn live_stem(level: &str) -> String {
    format!("live/{level}")
}
