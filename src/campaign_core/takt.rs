// SPDX-License-Identifier: AGPL-3.0-only
//! Campaign clock Season -> Round -> Turn and the turn change (W821: K05).
//!
//! Rules (`KONZEPT_KAMPAGNE.md` §1, §10): a round has 8 turns of 7 days, the
//! turn changes on **Monday 06:00 UTC**, a round ends on Sunday (with that
//! change) and the next round starts at once. W835: a season has no fixed
//! number of rounds any more. The war on the meta map is an open war (§11.5):
//! it is decided after **every** turn and runs until one side holds every
//! region, across rounds and across season resets (schema `meta`). The
//! campaign season is the economy between two wipes (`campaign_reset`), an
//! admin decision, and ends only with that wipe. The five-round season war of
//! §11.4 rule 5 (and its round-end meta map step) is gone: it would end the
//! war after 5 rounds, which §11.5 replaces.
//! UTC has no daylight saving time, so the change is at 06:00 UTC all year
//! (07:00 CET in winter, 08:00 CEST in summer).
//!
//! `settings (round, turn, period)` stays the clock the game reads
//! (CampaignPeriod). The base schema (`fork/base_0100.sql`) has `season`, `round` and
//! the journal `takt_step`. Only active with `[campaign] steelbound_rules =
//! true`; the short test turns of `turn_minutes` ([`super::turn`]) keep
//! working: then a turn is `turn_minutes` long instead of "until the next
//! Monday 06:00 UTC".
//!
//! **Turn change** ([`run_change`]): when the latest turn has ended, the steps
//! of [`steps`] run in order. Each step runs in its own transaction together
//! with its journal row in `takt_step`; a step that is in the journal is
//! skipped. A restart in the middle of a change (crash, deploy, database
//! error) therefore continues with the first missing step and repeats
//! nothing. The hook points ([`TaktHooks`]) are:
//!
//! | step | hook | who builds it |
//! |---|---|---|
//! | (every call) | [`TaktHooks::war_open`] | W822/W835: open war 1 when the campaign starts |
//! | (every call) | [`TaktHooks::war_refresh`] | W880 addendum 7: annulled results off the stored turns and war sums |
//! | `turn_awards` | [`TaktHooks::turn_awards`] | K11 (#206, W832): [`super::awards::turn_awards`] |
//! | `supply` | [`super::supply::turn_change`] | K08/K09: claims of the turn, convoys of the next |
//! | `war` (every turn) | [`TaktHooks::war_turn`] | W822 (K20), W835: [`super::meta_store::turn_hook`] |
//! | `carryover_auto` (end of turn 1) | [`super::carryover::auto_decide`] | K12 (W832): automatic choice |
//! | `carryover` (round end) | [`TaktHooks::carryover`] | K12 (W832): [`super::carryover::round_end`] |
//! | `hall_of_fame` (round end) | [`TaktHooks::hall_of_fame`] | K11/K12, web |
//! | `round_awards` (round end) | [`TaktHooks::round_awards`] | none under the rules (round prizes are the carry-over, W832) |

use super::economy;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, TimeZone, Utc};
#[cfg(test)]
use chrono::{Timelike, Weekday};
use sqlx::{PgConnection, PgPool};
use std::future::Future;

/// Turns per round.
pub const TURNS_PER_ROUND: i16 = 8;
/// Hour (UTC) of the turn change on Monday.
pub const CHANGE_HOUR_UTC: u32 = 6;

// ---------------------------------------------------------------------------
// Times

/// Is `t` a turn change time (Monday 06:00:00 UTC)?
#[cfg(test)]
pub fn is_change_time(t: DateTime<Utc>) -> bool {
    t.weekday() == Weekday::Mon && t.hour() == CHANGE_HOUR_UTC && t.minute() == 0 && t.second() == 0 && t.nanosecond() == 0
}

/// First turn change (Monday 06:00 UTC) strictly after `t`.
pub fn next_change_after(t: DateTime<Utc>) -> DateTime<Utc> {
    let d = t.date_naive();
    let back = d.weekday().num_days_from_monday() as i64;
    let monday = d - ChronoDuration::days(back);
    let mut c = Utc.from_utc_datetime(&monday.and_hms_opt(CHANGE_HOUR_UTC, 0, 0).expect("valid time"));
    while c <= t {
        c += ChronoDuration::days(7);
    }
    c
}

/// End of the turn after a turn that ended at `previous_end`: the next Monday
/// 06:00 UTC, or `turn_minutes` later for a short test turn.
pub fn next_period(previous_end: DateTime<Utc>, turn_minutes: Option<u32>) -> DateTime<Utc> {
    match turn_minutes {
        Some(_) => {
            let len = super::turn::turn_length(turn_minutes);
            previous_end + ChronoDuration::from_std(len).expect("turn length fits")
        }
        None => next_change_after(previous_end),
    }
}

/// Start of a turn that ends at `end` (one turn length before).
pub fn turn_start(end: DateTime<Utc>, turn_minutes: Option<u32>) -> DateTime<Utc> {
    let len = super::turn::turn_length(turn_minutes);
    end - ChronoDuration::from_std(len).expect("turn length fits")
}

/// Planned end of a round whose turn `turn` ends at `turn_end`: the end of turn 8.
pub fn round_end(turn: i16, turn_end: DateTime<Utc>, turn_minutes: Option<u32>) -> DateTime<Utc> {
    let mut t = turn_end;
    for _ in turn.max(1)..TURNS_PER_ROUND {
        t = next_period(t, turn_minutes);
    }
    t
}

// ---------------------------------------------------------------------------
// Steps of a change

/// One step of the turn change, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Upstream: refill the shop stock (`vtstock = vtlimit`).
    Restock,
    /// Hook: turn awards of the ending turn.
    TurnAwards,
    /// Underdog factors of the next turn from the ending turn (K13).
    Underdog,
    /// Claims of the ending turn, convoy schedule of the next turn (K08/K09).
    Supply,
    /// Hook: the open war decides the ending turn (W822 K20, §11.5; W835).
    War,
    /// End of turn 1: automatic carry-over choice for the pilots who did not choose (K12).
    CarryoverAuto,
    /// Round end, hook: carry-over into the next round (K12).
    Carryover,
    /// Round end, hook: hall of fame (K11/K12).
    HallOfFame,
    /// Round end, hook: round awards.
    RoundAwards,
    /// Round end: close the round (the season goes on until the wipe), open the next.
    RoundClose,
    /// Upstream: everybody chooses a side again in turns 3 and 5 and in a new round.
    FactionReset,
    /// The next turn: new settings row.
    NextTurn,
}

impl Step {
    pub fn name(self) -> &'static str {
        match self {
            Step::Restock => "restock",
            Step::TurnAwards => "turn_awards",
            Step::Underdog => "underdog",
            Step::Supply => "supply",
            Step::War => "war",
            Step::CarryoverAuto => "carryover_auto",
            Step::Carryover => "carryover",
            Step::HallOfFame => "hall_of_fame",
            Step::RoundAwards => "round_awards",
            Step::RoundClose => "round_close",
            Step::FactionReset => "faction_reset",
            Step::NextTurn => "next_turn",
        }
    }
}

/// Round and turn after (round, turn).
pub fn next_turn(round: i16, turn: i16) -> (i16, i16) {
    if turn < TURNS_PER_ROUND { (round, turn + 1) } else { (round + 1, 1) }
}

/// Steps of the change at the end of `turn` (KONZEPT §1: turn end -> awards ->
/// war (every turn, §11.5) -> at a round end carry-over, hall of fame -> new
/// turn).
pub fn steps(turn: i16) -> Vec<Step> {
    let mut v = vec![Step::Restock, Step::TurnAwards, Step::Underdog, Step::Supply, Step::War];
    if turn == 1 {
        v.push(Step::CarryoverAuto);
    }
    let round_end = turn >= TURNS_PER_ROUND;
    if round_end {
        v.extend([Step::Carryover, Step::HallOfFame, Step::RoundAwards, Step::RoundClose]);
    }
    let (_, nt) = next_turn(0, turn);
    if round_end || nt == 3 || nt == 5 {
        v.push(Step::FactionReset);
    }
    v.push(Step::NextTurn);
    v
}

// ---------------------------------------------------------------------------
// Hooks

/// Hook points of the turn change. Each runs inside the transaction of its
/// step: what it writes to the database counts exactly once. Work outside the
/// database (files, Discord) must be repeatable, because a hook can run again
/// when its transaction did not commit.
pub trait TaktHooks: Sync {
    /// Turn awards of (round, turn).
    fn turn_awards(&self, c: &mut PgConnection, round: i16, turn: i16) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
    /// Carry-over at the end of `round` (K12).
    fn carryover(&self, c: &mut PgConnection, round: i16) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
    /// Hall of fame at the end of `round` (K11/K12).
    fn hall_of_fame(&self, c: &mut PgConnection, round: i16) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
    /// Round awards at the end of `round`.
    fn round_awards(&self, c: &mut PgConnection, round: i16) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
    /// The open war decides the turn (round, turn) that ended at `turn_end`
    /// (W822 K20, §11.5): runs at the end of every turn, idempotent.
    fn war_turn(
        &self,
        c: &mut PgConnection,
        round: i16,
        turn: i16,
        turn_end: DateTime<Utc>,
    ) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
    /// W880 addendum 7: results annulled after their turn was decided are
    /// taken off the stored pilots of that turn and the war sums
    /// ([`super::leaderboard::refresh_annulled`]; (round, turn) = the running
    /// period). Called on every run of the job; cheap when nothing was
    /// annulled. Default: nothing (test hooks).
    fn war_refresh(
        &self,
        _c: &mut PgConnection,
        _round: i16,
        _turn: i16,
    ) -> impl Future<Output = Result<(), sqlx::Error>> + Send {
        async { Ok(()) }
    }
    /// The campaign runs (a settings row exists) but no war does: open war 1
    /// at `at` (the start of the running turn). Idempotent; called on every
    /// run of the job, so it must be cheap when a war exists.
    fn war_open(&self, c: &mut PgConnection, at: DateTime<Utc>) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
}

/// The hooks of the running server (the change job runs only under the
/// campaign rules): turn awards from scored battles (K11) and the carry-over
/// with the round prizes (K12, W832), the open war of the meta map (W822,
/// W835); the hall of fame is not built yet.
pub struct ServerHooks;

impl TaktHooks for ServerHooks {
    async fn turn_awards(&self, c: &mut PgConnection, round: i16, turn: i16) -> Result<(), sqlx::Error> {
        super::awards::turn_awards(c, round, turn).await?;
        Ok(())
    }
    async fn carryover(&self, c: &mut PgConnection, round: i16) -> Result<(), sqlx::Error> {
        super::carryover::round_end(c, crate::get_config(), round).await?;
        Ok(())
    }
    async fn hall_of_fame(&self, _c: &mut PgConnection, _round: i16) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn round_awards(&self, _c: &mut PgConnection, _round: i16) -> Result<(), sqlx::Error> {
        // W832: under the rules the round prizes go straight into the hangar
        // with the carry-over (K12); the upstream round awards (AwardClaim of
        // turn 0, `give_round_award`) would hand out a second prize.
        Ok(())
    }
    async fn war_turn(&self, c: &mut PgConnection, round: i16, turn: i16, turn_end: DateTime<Utc>) -> Result<(), sqlx::Error> {
        super::meta_store::turn_hook(c, round, turn, turn_end, super::meta_store::map_base()).await
    }
    async fn war_open(&self, c: &mut PgConnection, at: DateTime<Utc>) -> Result<(), sqlx::Error> {
        super::meta_store::ensure_war(c, at).await
    }
    async fn war_refresh(&self, c: &mut PgConnection, round: i16, turn: i16) -> Result<(), sqlx::Error> {
        let turns = super::leaderboard::refresh_annulled(c, round, turn).await?;
        if !turns.is_empty() {
            eprintln!("war: {} decided turn(s) computed again after an annulment", turns.len());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Season and round rows

/// The latest settings row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Period {
    pub round: i16,
    pub turn: i16,
    pub period: DateTime<Utc>,
}

pub async fn latest_period(c: &mut PgConnection) -> Result<Option<Period>, sqlx::Error> {
    sqlx::query_as("SELECT round, turn, \"period\" FROM settings ORDER BY round DESC, turn DESC LIMIT 1")
        .fetch_optional(c)
        .await
}

/// The running round as stored in `round`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct RoundRow {
    pub round: i16,
    pub season_id: i32,
    pub season_round: i16,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
}

/// Make sure a running season and the row of `p.round` exist (after a season
/// reset there are none). Idempotent. Returns the round row.
pub async fn ensure_round(c: &mut PgConnection, p: Period, turn_minutes: Option<u32>) -> Result<RoundRow, sqlx::Error> {
    let found: Option<RoundRow> = sqlx::query_as(
        "SELECT round, season_id, season_round, starts_at, ends_at FROM \"round\" WHERE round = $1",
    )
    .bind(p.round)
    .fetch_optional(&mut *c)
    .await?;
    if let Some(r) = found {
        return Ok(r);
    }
    // Start of the round: start of its turn 1 (settings keeps every turn).
    let turn1_end: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT \"period\" FROM settings WHERE round = $1 AND turn = 1")
            .bind(p.round)
            .fetch_optional(&mut *c)
            .await?;
    let (starts_at, ends_at) = match turn1_end {
        Some(e) => (turn_start(e, turn_minutes), round_end(1, e, turn_minutes)),
        None => {
            // Only a later turn is known: count back from it.
            let mut start = turn_start(p.period, turn_minutes);
            for _ in 1..p.turn {
                start = turn_start(start, turn_minutes);
            }
            (start, round_end(p.turn, p.period, turn_minutes))
        }
    };
    let season_id = ensure_season(c, starts_at).await?;
    let season_round: i16 = sqlx::query_scalar("SELECT (coalesce(max(season_round), 0) + 1)::smallint FROM \"round\" WHERE season_id = $1")
        .bind(season_id)
        .fetch_one(&mut *c)
        .await?;
    sqlx::query(
        "INSERT INTO \"round\" (round, season_id, season_round, starts_at, ends_at) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (round) DO NOTHING",
    )
    .bind(p.round)
    .bind(season_id)
    .bind(season_round)
    .bind(starts_at)
    .bind(ends_at)
    .execute(&mut *c)
    .await?;
    sqlx::query_as("SELECT round, season_id, season_round, starts_at, ends_at FROM \"round\" WHERE round = $1")
        .bind(p.round)
        .fetch_one(c)
        .await
}

/// The running season; a new one (next number) when none runs.
pub async fn ensure_season(c: &mut PgConnection, starts_at: DateTime<Utc>) -> Result<i32, sqlx::Error> {
    if let Some(id) = sqlx::query_scalar("SELECT season_id FROM season WHERE status = 'running'")
        .fetch_optional(&mut *c)
        .await?
    {
        return Ok(id);
    }
    sqlx::query_scalar(
        "INSERT INTO season (number, started_at) SELECT coalesce(max(number), 0) + 1, $1 FROM season RETURNING season_id",
    )
    .bind(starts_at)
    .fetch_one(c)
    .await
}

/// Id of the running season and number of the running round in it. `None`
/// before the first round row exists.
#[cfg(test)]
pub async fn current_season_round(c: &mut PgConnection) -> Result<Option<(i32, i16, i16)>, sqlx::Error> {
    sqlx::query_as("SELECT season_id, round, season_round FROM \"round\" WHERE status = 'running'")
        .fetch_optional(c)
        .await
}

// ---------------------------------------------------------------------------
// The change job

/// What [`run_change`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeOutcome {
    /// No settings row: the campaign has not started.
    NotStarted,
    /// The running turn has not ended yet.
    NotDue { round: i16, turn: i16, ends: DateTime<Utc> },
    /// The change is done; `ran` lists the steps run now (a restart after a
    /// break runs only the missing ones).
    Changed { from: (i16, i16), to: (i16, i16), ran: Vec<&'static str> },
}

/// Run the turn change if the latest turn ended at or before `now`.
/// Idempotent; see the module documentation. One change per call: after a
/// long outage call it again until it answers `NotDue`.
pub async fn run_change<H: TaktHooks>(
    c: &mut PgConnection,
    hooks: &H,
    turn_minutes: Option<u32>,
    now: DateTime<Utc>,
) -> Result<ChangeOutcome, sqlx::Error> {
    let Some(p) = latest_period(c).await? else { return Ok(ChangeOutcome::NotStarted) };
    let round_row = ensure_round(c, p, turn_minutes).await?;
    // W835: the open war starts with the campaign (live state from turn 1 on).
    hooks.war_open(c, turn_start(p.period, turn_minutes)).await?;
    // W880 addendum 7: a failure here never holds up the turn change (next run tries again).
    if let Err(e) = hooks.war_refresh(c, p.round, p.turn).await {
        eprintln!("war: annulled results not taken off yet: {e}");
    }
    if p.period > now {
        return Ok(ChangeOutcome::NotDue { round: p.round, turn: p.turn, ends: p.period });
    }
    let (nr, nt) = next_turn(p.round, p.turn);
    let mut ran = Vec::new();
    for step in steps(p.turn) {
        let mut tx = sqlx::Connection::begin(&mut *c).await?;
        let fresh = sqlx::query("INSERT INTO takt_step (round, turn, step) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
            .bind(p.round)
            .bind(p.turn)
            .bind(step.name())
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
        if !fresh {
            continue; // done before a restart
        }
        match step {
            Step::Restock => {
                sqlx::query("UPDATE shop SET vtstock = vtlimit").execute(&mut *tx).await?;
            }
            Step::TurnAwards => hooks.turn_awards(&mut tx, p.round, p.turn).await?,
            Step::Underdog => {
                economy::store_underdog(&mut tx, (p.round, p.turn), (nr, nt)).await?;
            }
            Step::Supply => {
                super::supply::turn_change(&mut tx, (p.round, p.turn), (nr, nt), p.period, turn_minutes).await?;
            }
            Step::War => {
                // W862: no settlement books into this turn's war tide while
                // (or after) the turn is decided (battle::war_tide_closed).
                super::battle::lock_turn_for_war(&mut tx, p.round, p.turn).await?;
                hooks.war_turn(&mut tx, p.round, p.turn, p.period).await?
            }
            Step::CarryoverAuto => {
                super::carryover::auto_decide(&mut tx, p.round, p.period).await?;
            }
            Step::Carryover => hooks.carryover(&mut tx, p.round).await?,
            Step::HallOfFame => hooks.hall_of_fame(&mut tx, p.round).await?,
            Step::RoundAwards => hooks.round_awards(&mut tx, p.round).await?,
            Step::RoundClose => close_round(&mut tx, round_row, p.period).await?,
            Step::FactionReset => {
                sqlx::query("UPDATE accounts SET faction = 'none'").execute(&mut *tx).await?;
            }
            Step::NextTurn => {
                let next = next_period(p.period, turn_minutes);
                sqlx::query("INSERT INTO settings (round, turn, \"period\") VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                    .bind(nr)
                    .bind(nt)
                    .bind(next)
                    .execute(&mut *tx)
                    .await?;
                if nt == 1 {
                    ensure_round(&mut tx, Period { round: nr, turn: nt, period: next }, turn_minutes).await?;
                }
            }
        }
        tx.commit().await?;
        ran.push(step.name());
    }
    Ok(ChangeOutcome::Changed { from: (p.round, p.turn), to: (nr, nt), ran })
}

/// Close the round that ended at `ended`. The season goes on (W835: it ends
/// only with the wipe, `campaign_reset`); the next round row is created by
/// the next turn step.
async fn close_round(c: &mut PgConnection, r: RoundRow, ended: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE \"round\" SET status = 'done', ends_at = $2 WHERE round = $1")
        .bind(r.round)
        .bind(ended)
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// W829: the change runs this long after the end of the turn. A battle is
/// settled [`super::public::MATCH_WINDOW_SECS`] plus
/// [`super::battle::SETTLE_GRACE_SECS`] after its first report, so every
/// battle that began before the end of the turn is scored (or not) before the
/// underdog step, the war step and the round-end hooks read the scored battles.
/// Reports that arrive later with the old turn (`limits.turn_grace`) form
/// battles of that turn that still count for the war tide and the Elo, but
/// not for the underdog factor of the next turn.
pub const CHANGE_DELAY_SECS: i64 = super::public::MATCH_WINDOW_SECS + super::battle::SETTLE_GRACE_SECS;

/// Service entry: settle the due battles (W820 pairing), then the change with
/// the server's hooks on a pool connection, [`CHANGE_DELAY_SECS`] after the
/// end of the turn.
pub async fn run_change_now(pg: &PgPool, turn_minutes: Option<u32>) -> Result<ChangeOutcome, sqlx::Error> {
    let now = Utc::now();
    super::battle::settle_due(pg, super::checks::config(), now).await?;
    let mut c = pg.acquire().await?;
    run_change(&mut c, &ServerHooks, turn_minutes, now - ChronoDuration::seconds(CHANGE_DELAY_SECS)).await
}
