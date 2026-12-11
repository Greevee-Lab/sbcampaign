// SPDX-License-Identifier: AGPL-3.0-only
//! Tests of the campaign clock and the turn change (W821, K05).
//!
//! The database tests run in one outer transaction that is rolled back at the
//! end (the steps of a change become savepoints), on round numbers from 9100
//! up, and one after the other (`W821_DB`): the shared test database and the
//! other tests see nothing of them.

use super::takt::*;
use super::tests::test_pool;
use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc, Weekday};
use sqlx::{Acquire, PgConnection};
use std::sync::atomic::{AtomicU32, Ordering};

/// W821 database tests run one after the other (seasons and rounds are global).
pub(super) static W821_DB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Take the tables a change or a purchase writes in bulk before touching any
/// row, so a parallel test of another module waits for this transaction
/// instead of locking rows in another order (deadlock). `accounts` first:
/// the award claim (upstream `award_claim`) locks an accounts row and then
/// shop rows, so the other order deadlocked with it now and then (W830).
pub(super) async fn isolate(c: &mut PgConnection) {
    sqlx::query("LOCK TABLE accounts, shop IN EXCLUSIVE MODE").execute(c).await.unwrap();
}

pub(super) fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
}

// ---------------------------------------------------------------------------
// Times

#[test]
fn change_is_monday_0600_utc() {
    // Wednesday -> next Monday.
    assert_eq!(next_change_after(utc(2027, 1, 13, 12, 0)), utc(2027, 1, 18, 6, 0));
    // Monday before 06:00 -> same day; at 06:00 -> one week later.
    assert_eq!(next_change_after(utc(2027, 1, 18, 5, 59)), utc(2027, 1, 18, 6, 0));
    assert_eq!(next_change_after(utc(2027, 1, 18, 6, 0)), utc(2027, 1, 25, 6, 0));
    // Sunday evening (America) -> Monday morning.
    assert_eq!(next_change_after(utc(2027, 1, 24, 23, 0)), utc(2027, 1, 25, 6, 0));
    assert!(is_change_time(utc(2027, 1, 25, 6, 0)));
    assert!(!is_change_time(utc(2027, 1, 25, 7, 0)));
    assert!(!is_change_time(utc(2027, 1, 26, 6, 0)));
}

#[test]
fn daylight_saving_time_does_not_move_the_change() {
    // A whole year of weekly turns from the first Monday of 2027: every change
    // is Monday 06:00 UTC and exactly 168 h after the one before, also over
    // the clock changes in the US (14.3./7.11.2027) and the EU (28.3./31.10.2027).
    let mut t = utc(2027, 1, 4, 6, 0);
    for _ in 0..60 {
        let n = next_period(t, None);
        assert_eq!(n - t, Duration::hours(168), "{t} -> {n}");
        assert!(is_change_time(n), "{n}");
        t = n;
    }
    // Around the EU change (Sunday 28.3.2027): 22.3. -> 29.3., 06:00 UTC both.
    assert_eq!(next_period(utc(2027, 3, 22, 6, 0), None), utc(2027, 3, 29, 6, 0));
    // Around the EU end (Sunday 31.10.2027).
    assert_eq!(next_period(utc(2027, 10, 25, 6, 0), None), utc(2027, 11, 1, 6, 0));
    // A turn that ended off the grid (operator typo) snaps to the next Monday.
    assert_eq!(next_period(utc(2027, 1, 20, 18, 0), None), utc(2027, 1, 25, 6, 0));
}

#[test]
fn round_is_eight_weeks_and_ends_on_sunday() {
    let turn1_end = utc(2027, 1, 18, 6, 0);
    let end = round_end(1, turn1_end, None);
    assert_eq!(end, utc(2027, 3, 8, 6, 0));
    assert_eq!(end - turn_start(turn1_end, None), Duration::weeks(8));
    // The round ends in the night from Sunday to Monday: Sunday evening in
    // America (06:00 UTC = 22:00 PST / 01:00 EST), Monday morning in Europe;
    // the last full UTC day of the round is a Sunday. The next round starts at once.
    assert_eq!((end - Duration::hours(8)).weekday(), Weekday::Sun);
    assert_eq!((end - Duration::hours(7)).weekday(), Weekday::Sun);
    assert_eq!(end.weekday(), Weekday::Mon);
    assert_eq!(round_end(5, utc(2027, 2, 15, 6, 0), None), end);
    assert_eq!(round_end(8, end, None), end);
}

#[test]
fn short_test_turns_still_work() {
    let t = utc(2027, 1, 18, 6, 0);
    assert_eq!(next_period(t, Some(10)), t + Duration::minutes(10));
    assert_eq!(next_period(t, Some(3)), t + Duration::minutes(10)); // floor of turn.rs
    assert_eq!(round_end(1, t, Some(60)), t + Duration::hours(7));
    assert_eq!(turn_start(t, Some(120)), t - Duration::hours(2));
}

#[test]
fn steps_of_a_change() {
    let names = |turn| steps(turn).into_iter().map(Step::name).collect::<Vec<_>>();
    // End of turn 1: the automatic carry-over choice (K12, W832).
    // W835: the open war decides every turn (§11.5), right after the supply.
    assert_eq!(names(1), ["restock", "turn_awards", "underdog", "supply", "war", "carryover_auto", "next_turn"]);
    // Turns 3 and 5 start with a new choice of side (upstream).
    assert_eq!(names(2), ["restock", "turn_awards", "underdog", "supply", "war", "faction_reset", "next_turn"]);
    assert_eq!(names(4), ["restock", "turn_awards", "underdog", "supply", "war", "faction_reset", "next_turn"]);
    assert_eq!(names(5), ["restock", "turn_awards", "underdog", "supply", "war", "next_turn"]);
    // Round end: awards, war, then carry-over, hall of fame, new turn; no
    // round-end meta map any more (§11.5 replaces the 5-round season war).
    assert_eq!(
        names(8),
        [
            "restock",
            "turn_awards",
            "underdog",
            "supply",
            "war",
            "carryover",
            "hall_of_fame",
            "round_awards",
            "round_close",
            "faction_reset",
            "next_turn"
        ]
    );
    assert_eq!(next_turn(3, 7), (3, 8));
    assert_eq!(next_turn(3, 8), (4, 1));
}

// ---------------------------------------------------------------------------
// Database: the change job

/// Hooks that count their calls and can fail once at one hook.
#[derive(Default)]
pub(super) struct CountingHooks {
    pub fail_at: Option<&'static str>,
    pub turn_awards: AtomicU32,
    pub carryover: AtomicU32,
    pub hall_of_fame: AtomicU32,
    pub round_awards: AtomicU32,
    /// W835: the war step (every turn) and the war opening (every run).
    pub war_turn: AtomicU32,
    pub war_open: AtomicU32,
}

impl CountingHooks {
    fn hit(&self, name: &'static str, n: &AtomicU32) -> Result<(), sqlx::Error> {
        if self.fail_at == Some(name) {
            return Err(sqlx::Error::Protocol(format!("test: {name} fails")));
        }
        n.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl TaktHooks for CountingHooks {
    async fn turn_awards(&self, c: &mut PgConnection, round: i16, turn: i16) -> Result<(), sqlx::Error> {
        ServerHooks.turn_awards(c, round, turn).await?;
        self.hit("turn_awards", &self.turn_awards)
    }
    async fn carryover(&self, _c: &mut PgConnection, _round: i16) -> Result<(), sqlx::Error> {
        self.hit("carryover", &self.carryover)
    }
    async fn hall_of_fame(&self, _c: &mut PgConnection, _round: i16) -> Result<(), sqlx::Error> {
        self.hit("hall_of_fame", &self.hall_of_fame)
    }
    async fn round_awards(&self, c: &mut PgConnection, round: i16) -> Result<(), sqlx::Error> {
        ServerHooks.round_awards(c, round).await?;
        self.hit("round_awards", &self.round_awards)
    }
    async fn war_turn(&self, c: &mut PgConnection, round: i16, turn: i16, turn_end: DateTime<Utc>) -> Result<(), sqlx::Error> {
        // Writes in the step's transaction count once: leave a trace.
        sqlx::query("INSERT INTO audit_log (source, action, detail) VALUES ('w821-test', 'war', $1)")
            .bind(format!("{round}/{turn}/{}", turn_end.timestamp()))
            .execute(c)
            .await?;
        self.hit("war", &self.war_turn)
    }
    async fn war_open(&self, _c: &mut PgConnection, _at: DateTime<Utc>) -> Result<(), sqlx::Error> {
        self.hit("war_open", &self.war_open)
    }
}

pub(super) async fn set_turn(c: &mut PgConnection, round: i16, turn: i16, period: DateTime<Utc>) {
    sqlx::query("INSERT INTO settings (round, turn, \"period\") VALUES ($1, $2, $3)")
        .bind(round)
        .bind(turn)
        .bind(period)
        .execute(c)
        .await
        .unwrap();
}

async fn journal(c: &mut PgConnection, round: i16, turn: i16) -> Vec<String> {
    sqlx::query_scalar("SELECT step FROM takt_step WHERE round = $1 AND turn = $2 ORDER BY done_at, step")
        .bind(round)
        .bind(turn)
        .fetch_all(c)
        .await
        .unwrap()
}

async fn period_of(c: &mut PgConnection, round: i16, turn: i16) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT \"period\" FROM settings WHERE round = $1 AND turn = $2")
        .bind(round)
        .bind(turn)
        .fetch_optional(c)
        .await
        .unwrap()
}

#[tokio::test]
async fn db_turn_change_on_monday_and_only_once() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;

    let end = utc(2027, 1, 18, 6, 0);
    set_turn(c, 9101, 1, end).await;
    let hooks = CountingHooks::default();

    // Sunday evening: not due yet; the round row and a season exist anyway.
    let r = run_change(c, &hooks, None, utc(2027, 1, 18, 5, 59)).await.unwrap();
    assert!(matches!(r, ChangeOutcome::NotDue { round: 9101, turn: 1, .. }), "{r:?}");
    let (season, round, season_round) = current_season_round(c).await.unwrap().unwrap();
    assert_eq!((round, season_round), (9101, 1));
    let row: (DateTime<Utc>, DateTime<Utc>, String) =
        sqlx::query_as("SELECT starts_at, ends_at, status FROM \"round\" WHERE round = 9101")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(row, (utc(2027, 1, 11, 6, 0), utc(2027, 3, 8, 6, 0), "running".to_owned()));

    // Monday 06:00: the change runs every step once.
    let r = run_change(c, &hooks, None, end).await.unwrap();
    assert_eq!(
        r,
        ChangeOutcome::Changed {
            from: (9101, 1),
            to: (9101, 2),
            ran: vec!["restock", "turn_awards", "underdog", "supply", "war", "carryover_auto", "next_turn"]
        }
    );
    assert_eq!(period_of(c, 9101, 2).await, Some(utc(2027, 1, 25, 6, 0)));
    // Again at the same time: the new turn is not due, nothing runs twice.
    let r = run_change(c, &hooks, None, end + Duration::minutes(5)).await.unwrap();
    assert!(matches!(r, ChangeOutcome::NotDue { round: 9101, turn: 2, .. }), "{r:?}");
    assert_eq!(hooks.turn_awards.load(Ordering::SeqCst), 1);
    assert_eq!(journal(c, 9101, 1).await.len(), 7); // with carryover_auto (W832) and war (W835)
    assert_eq!(hooks.war_turn.load(Ordering::SeqCst), 1, "the war decides turn 1");
    assert_eq!(hooks.war_open.load(Ordering::SeqCst), 3, "war opening asked on every run");
    // Same season, still one running round.
    assert_eq!(current_season_round(c).await.unwrap(), Some((season, 9101, 1)));

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_restart_in_the_middle_of_a_round_change() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;

    // Turn 8 of round 9111 ends on Monday 8.3.2027 06:00.
    let end = utc(2027, 3, 8, 6, 0);
    set_turn(c, 9111, 1, utc(2027, 1, 18, 6, 0)).await;
    set_turn(c, 9111, 8, end).await;

    // First run: the war hook fails (server stopped, database error ...).
    let failing = CountingHooks { fail_at: Some("war"), ..Default::default() };
    let err = run_change(c, &failing, None, end + Duration::seconds(30)).await.expect_err("war fails");
    assert!(err.to_string().contains("test: war fails"), "{err}");
    assert_eq!(
        journal(c, 9111, 8).await,
        ["restock", "supply", "turn_awards", "underdog"]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(period_of(c, 9112, 1).await, None, "no new turn before the change is complete");
    let traces: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE source = 'w821-test'")
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(traces, 0, "the failed hook's writes are rolled back");

    // Restart: only the missing steps run, each once.
    let hooks = CountingHooks::default();
    let r = run_change(c, &hooks, None, end + Duration::minutes(2)).await.unwrap();
    assert_eq!(
        r,
        ChangeOutcome::Changed {
            from: (9111, 8),
            to: (9112, 1),
            ran: vec!["war", "carryover", "hall_of_fame", "round_awards", "round_close", "faction_reset", "next_turn"]
        }
    );
    assert_eq!(hooks.turn_awards.load(Ordering::SeqCst), 0);
    assert_eq!(hooks.carryover.load(Ordering::SeqCst), 1);
    assert_eq!(hooks.round_awards.load(Ordering::SeqCst), 1);
    assert_eq!(hooks.war_turn.load(Ordering::SeqCst), 1);
    assert_eq!(failing.turn_awards.load(Ordering::SeqCst) + failing.carryover.load(Ordering::SeqCst), 1);
    let traces: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_log WHERE source = 'w821-test'")
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0], format!("9111/8/{}", end.timestamp()), "{traces:?}");

    // A third run (e.g. a second server instance) changes nothing.
    let r = run_change(c, &hooks, None, end + Duration::minutes(3)).await.unwrap();
    assert!(matches!(r, ChangeOutcome::NotDue { round: 9112, turn: 1, .. }), "{r:?}");

    // Round 9111 is done, round 9112 runs from Monday 06:00 for 8 weeks.
    let rows: Vec<(i16, i16, DateTime<Utc>, DateTime<Utc>, String)> = sqlx::query_as(
        "SELECT round, season_round, starts_at, ends_at, status FROM \"round\" WHERE round IN (9111, 9112) ORDER BY round",
    )
    .fetch_all(&mut *c)
    .await
    .unwrap();
    assert_eq!(rows[0].4, "done");
    assert_eq!(rows[0].3, end);
    assert_eq!((rows[1].1, rows[1].2, rows[1].3, rows[1].4.as_str()), (2, end, utc(2027, 5, 3, 6, 0), "running"));
    assert_eq!(period_of(c, 9112, 1).await, Some(utc(2027, 3, 15, 6, 0)));
    let reset: i64 = sqlx::query_scalar("SELECT count(*) FROM accounts WHERE faction <> 'none'")
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(reset, 0, "a new round starts with a new choice of side (upstream)");

    tx.rollback().await.unwrap();
}

/// W835: §11.5 replaces the 5-round season war; the season (economy between
/// two wipes) ends only with `campaign_reset`, never by the clock.
#[tokio::test]
async fn db_season_goes_on_after_five_rounds() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;

    // Rounds 9121..9124 of a season are done; 9125 is its fifth round.
    let start = utc(2027, 1, 11, 6, 0);
    let season: i32 = sqlx::query_scalar(
        "INSERT INTO season (number, started_at) SELECT coalesce(max(number), 0) + 1, $1 FROM season RETURNING season_id",
    )
    .bind(start)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    for i in 0..4i16 {
        sqlx::query(
            "INSERT INTO \"round\" (round, season_id, season_round, starts_at, ends_at, status)
             VALUES ($1, $2, $3, $4, $4 + INTERVAL '8 weeks', 'done')",
        )
        .bind(9121 + i)
        .bind(season)
        .bind(i + 1)
        .bind(start + Duration::weeks(8 * i as i64))
        .execute(&mut *c)
        .await
        .unwrap();
    }
    let r5_turn1 = start + Duration::weeks(32) + Duration::weeks(1);
    set_turn(c, 9125, 1, r5_turn1).await;
    let end = round_end(1, r5_turn1, None);
    set_turn(c, 9125, 8, end).await;

    let hooks = CountingHooks::default();
    let r = run_change(c, &hooks, None, end).await.unwrap();
    assert!(matches!(r, ChangeOutcome::Changed { to: (9126, 1), .. }), "{r:?}");
    let traces: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_log WHERE source = 'w821-test'")
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(traces, [format!("9125/8/{}", end.timestamp())], "the war decides the last turn like any other");

    let old: (String, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT status, ended_at FROM season WHERE season_id = $1")
            .bind(season)
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(old, ("running".to_owned(), None), "no season end after five rounds");
    let (same, round, season_round) = current_season_round(c).await.unwrap().unwrap();
    assert_eq!((same, round, season_round), (season, 9126, 6));

    tx.rollback().await.unwrap();
}

#[test]
fn change_time_helpers_agree() {
    // Every planned round end is a change time.
    let t = utc(2027, 1, 18, 6, 0);
    assert!(is_change_time(round_end(1, t, None)));
    assert_eq!(round_end(1, t, None).hour(), 6);
}
