// SPDX-License-Identifier: AGPL-3.0-only
//! W862: the server faults the time lapse W843 found. Synthetic data only.
//!
//! 1. Map 0 (and every map outside `[public] map_base ..= map_base + 2`)
//!    never reaches the war tide, and a battle of a turn the war step decided
//!    already is not booked into the sector score (gateway part in
//!    `gateway_steelbound::tests::w862_only_the_maps_of_the_turn`).
//! 2. Supply points: an unknown mission pay has a small bound (never
//!    `SP_CAP`); a later save before the settlement does not hide an earlier
//!    one.
//! 3. Bot results: `bot_min_battle_secs` at least the battle window; a bot
//!    result is bound to the battle of its plan (host + plan, not map and
//!    time window), a second lobby on the same map stays a battle of its own.
//! 4. The export key on every platform: `public_tests::public_key_created_on_every_platform`.

use super::{
    battle::{self, Enemy, SettledPilot},
    battle_tests::{checks_on, future, own_round, pl, report, stats},
    bot_result::{self, BotRules, MATCH_SPAN_SECS},
    bot_result_tests::{bot_report, identity, report as report_on, rules, stats as bot_stats, store_plan, uid},
    bot_plan::PlanSide,
    checks::{self, Mode, SaveCheck, ServerChecks},
    takt,
    tests::{test_core, test_pool},
};
use crate::core_api::{
    ext::Winner,
    gateway::{GatewayCore, ResultKind, ResultRecord, SORTIE_WINDOW_MINUTES},
};
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection, PgPool};
use uuid::Uuid;

// ---- 1. Map 0 and decided turns -------------------------------------------------

/// War tide of a stored map number (`map + (turn - 1) x 3`).
async fn tide_at(pool: &PgPool, round: i16, stored_map: i16) -> (i32, i32, i32) {
    sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1 AND \"map\" = $2")
        .bind(round)
        .bind(stored_map)
        .fetch_optional(pool)
        .await
        .unwrap()
        .unwrap_or((0, 0, 0))
}

/// 1 against 1, HSD wins and reports 60 war points; both report their stats.
async fn duel(pool: &PgPool, key: (i16, i16, i16), hsd: Uuid, prf: Uuid, at: DateTime<Utc>) {
    report(pool, key, hsd, "hsd", "mission_points", vec![60], at, false).await;
    report(pool, key, hsd, "hsd", "user_points", stats(true, 1, 0), at + Duration::seconds(5), true).await;
    report(pool, key, prf, "prf", "user_points", stats(false, 0, 0), at + Duration::seconds(6), true).await;
}

async fn count_audit(pool: &PgPool, action: &str, like: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = $1 AND detail LIKE $2")
        .bind(action)
        .bind(like)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn w862_map_of_turn() {
    for (base, ok, bad) in [(1i16, [1i16, 2, 3], [0i16, 4]), (0, [0, 1, 2], [3, -1])] {
        assert!(ok.iter().all(|&m| battle::map_of_turn(m, base)), "base {base}");
        assert!(bad.iter().all(|&m| !battle::map_of_turn(m, base)), "base {base}");
    }
}

/// The attack of W843: with an accomplice, a battle on map 0 of turn 3 is
/// stored as `0 + 2 x 3 = 6`, the third sector of turn 2, after turn 2 was
/// decided. Neither that nor a late battle of turn 2 itself moves the
/// sector; a battle of the open turn 3 counts.
#[tokio::test]
async fn db_w862_decided_turn_and_map_0_never_reach_the_war_tide() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let (h, r) = (pl(round, 81), pl(round, 82));
    // The war step of the turn change decided turn 2 (journal row as run_change writes it).
    sqlx::query("INSERT INTO takt_step (round, turn, step) VALUES ($1, 2, $2)")
        .bind(round)
        .bind(takt::Step::War.name())
        .execute(&pool)
        .await
        .unwrap();
    duel(&pool, (round, 2, 3), h, r, t0).await;
    duel(&pool, (round, 3, 0), h, r, t0).await;
    duel(&pool, (round, 3, 1), h, r, t0).await;
    battle::settle_due_in(&pool, &c, t0 + Duration::seconds(400), Some(round)).await.unwrap();

    assert_eq!(tide_at(&pool, round, 3 + 3).await, (0, 0, 0), "turn 2 sector 3 stays as decided");
    assert_eq!(tide_at(&pool, round, 1 + 6).await, (60, 0, 0), "turn 3 is open");
    let closed = |why: &str| format!("battle % round {round} turn % map % {why}");
    assert_eq!(count_audit(&pool, "war_tide_closed", &closed("turn_decided")).await, 1);
    assert_eq!(count_audit(&pool, "war_tide_closed", &closed("bad_map")).await, 1);
    let dropped: Vec<String> = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE action = 'war_points_dropped' AND player_id = $1 ORDER BY audit_id",
    )
    .bind(h)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(dropped.len(), 2, "{dropped:?}");
    assert!(dropped.iter().any(|d| d.ends_with("turn_decided")) && dropped.iter().any(|d| d.ends_with("bad_map")));
    // The battles themselves are scored (pay, Elo); only the war tide is closed.
    let scored: i64 = sqlx::query_scalar("SELECT count(*) FROM battle WHERE round = $1 AND outcome = 'scored'")
        .bind(round)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(scored, 3);
    sqlx::query("DELETE FROM takt_step WHERE round = $1").bind(round).execute(&pool).await.unwrap();
}

/// The war step holds the turn lock: a settlement that checks the turn
/// meanwhile waits and then sees the turn decided (no booking between the
/// decision's read of the war tide and its commit).
#[tokio::test]
async fn db_w862_settlement_waits_for_the_war_step() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let mut step = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO takt_step (round, turn, step) VALUES ($1, 5, $2)")
        .bind(round)
        .bind(takt::Step::War.name())
        .execute(&mut *step)
        .await
        .unwrap();
    battle::lock_turn_for_war(&mut step, round, 5).await.unwrap();
    let p = pool.clone();
    let settle = tokio::spawn(async move {
        let mut tx = p.begin().await.unwrap();
        let why = battle::war_tide_closed(&mut tx, round, 5, 1).await.unwrap();
        tx.rollback().await.unwrap();
        why
    });
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!settle.is_finished(), "waits for the war step");
    step.commit().await.unwrap();
    assert_eq!(settle.await.unwrap(), Some("turn_decided"));
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(battle::war_tide_closed(&mut tx, round, 6, 2).await.unwrap(), None, "turn 6 is open");
    assert_eq!(battle::war_tide_closed(&mut tx, round, 6, 0).await.unwrap(), Some("bad_map"));
    tx.rollback().await.unwrap();
    sqlx::query("DELETE FROM takt_step WHERE round = $1").bind(round).execute(&pool).await.unwrap();
}

/// The core refuses a map outside the turn's maps also behind the gateway:
/// no ledger row, an audit row.
#[tokio::test]
async fn db_w862_record_result_only_the_maps_of_the_turn() {
    let Some(pool) = test_pool().await else { return };
    let core = test_core(&pool).await;
    let round = own_round();
    let player = pl(round, 83);
    let record = |map: u8| ResultRecord {
        identity_id: player,
        player_id: player,
        kind: ResultKind::MissionPoints,
        round: round as u16,
        turn: 3,
        map,
        faction: crate::client::Faction::Hsd,
        points: vec![60],
        applied: false,
        lobby_key: [0x5A; 16],
    };
    core.record_result(record(0)).await.unwrap();
    core.record_result(record(4)).await.unwrap();
    core.record_result(record(3)).await.unwrap();
    let maps: Vec<i16> = sqlx::query_scalar("SELECT \"map\" FROM gateway_result WHERE player_id = $1").bind(player).fetch_all(&pool).await.unwrap();
    assert_eq!(maps, vec![3]);
    let refused: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'result_refused' AND player_id = $1 AND detail LIKE '%bad_map%'")
        .bind(player)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(refused, 2);
}

// ---- 2. Supply points ---------------------------------------------------------------

fn settled(won: bool, enemies: Vec<Enemy>, own_vt: Option<i16>) -> SettledPilot {
    SettledPilot { player_id: Uuid::nil(), won: Some(won), points: stats(won, 50, 20), own_vt, enemies, unseen_opponents: 0, fought_secs: None }
}

/// The bound when the pay cannot be computed: base pay and result with the
/// largest item, never the kills or bases of the pilot's own report.
#[test]
fn w862_unknown_pay_has_a_small_bound() {
    let c = checks_on(Mode::Enforce);
    let nobody = settled(true, vec![], Some(0));
    assert_eq!(checks::mission_pay_max(&c, &nobody), None);
    assert_eq!(checks::mission_pay_unknown_max(&c, &nobody), 12_000, "(5 000 + 3 000) x 150 %");
    assert_eq!(checks::mission_pay_unknown_max(&c, &settled(false, vec![], None)), 9_000, "(5 000 + 1 000) x 150 %");
    let unknown_enemy_vts = settled(true, vec![Enemy { vts: vec![], lives: 3 }], Some(0));
    assert_eq!(checks::mission_pay_max(&c, &unknown_enemy_vts), None);
    assert_eq!(checks::mission_pay_unknown_max(&c, &unknown_enemy_vts), 12_000, "50 kills, 20 bases reported: not counted");
    let margins = ServerChecks { pay_margin_pct: 10, pay_margin_abs: 500, ..c.clone() };
    assert_eq!(checks::mission_pay_unknown_max(&margins, &nobody), 12_000 + 1_200 + 500);
    assert!(checks::mission_pay_unknown_max(&c, &nobody) < checks::SP_CAP);
}

fn pilot_with(sp: i64) -> Vec<u8> {
    let mut d = vec![0u8; 1816];
    checks::set_sp(&mut d, sp);
    d
}

async fn new_account(pool: &PgPool, c: &ServerChecks, player: Uuid, sp: i64, now: DateTime<Utc>) {
    sqlx::query("INSERT INTO accounts (xuid, faction, pilot) VALUES ($1, 'hsd', $2)")
        .bind(player)
        .bind(pilot_with(sp))
        .execute(pool)
        .await
        .unwrap();
    // W919: a first save no longer sets the account; open it with `sp`.
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, $2)").bind(player).bind(sp).execute(pool).await.unwrap();
    assert_eq!(checks::check_save(pool, c, player, &pilot_with(sp), now).await.unwrap(), SaveCheck::Ok);
}

async fn save(pool: &PgPool, c: &ServerChecks, player: Uuid, sp: i64, now: DateTime<Utc>) -> SaveCheck {
    let data = pilot_with(sp);
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(player).bind(&data).execute(pool).await.unwrap();
    checks::check_save(pool, c, player, &data, now).await.unwrap()
}

async fn stored_sp(pool: &PgPool, player: Uuid) -> i64 {
    let pilot: Vec<u8> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1").bind(player).fetch_one(pool).await.unwrap();
    checks::sp_of(&pilot).unwrap()
}

async fn sp_audits(pool: &PgPool, player: Uuid, action: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT detail FROM audit_log WHERE player_id = $1 AND action = $2 ORDER BY audit_id")
        .bind(player)
        .bind(action)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn bound(pool: &PgPool, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT bound FROM sp_account WHERE player_id = $1").bind(player).fetch_one(pool).await.unwrap()
}

/// W843: a battle nobody pairs (no opponent known) set the bound to
/// `SP_CAP`, so the save with 900 000 000 during it stayed. Now the bound
/// grows by 12 000 and the save is corrected.
#[tokio::test]
async fn db_w862_unknown_pay_does_not_open_the_account() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Enforce);
    let round = own_round();
    let me = pl(round, 84);
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    new_account(&pool, &c, me, 5_000, s(-10)).await;
    report(&pool, (round, 1, 1), me, "hsd", "mission_points", vec![60], s(0), false).await;
    assert_eq!(save(&pool, &c, me, 900_000_000, s(2)).await, SaveCheck::Pending);
    report(&pool, (round, 1, 1), me, "hsd", "user_points", stats(true, 99, 50), s(3), true).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    assert_eq!(sp_audits(&pool, me, "sp_pay_unknown").await.len(), 1);
    assert!(sp_audits(&pool, me, "sp_pay_unknown").await[0].ends_with("credited 12000"));
    let over = sp_audits(&pool, me, "sp_over_bound").await;
    assert_eq!(over, vec!["reported 900000000 allowed 17000".to_owned()]);
    assert_eq!(stored_sp(&pool, me).await, 17_000);
    assert_eq!(bound(&pool, me).await, 17_000);
}

/// The second way (W843): a save with 900 000 000 during an open battle,
/// a purchase against it, then a normal save before the settlement. The
/// normal save used to replace the waiting one; now the earlier save is
/// compared too and audited, the stored record (the newest save) is checked
/// as before.
#[tokio::test]
async fn db_w862_later_save_does_not_hide_an_earlier_one() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Enforce);
    let round = own_round();
    let me = pl(round, 85);
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    new_account(&pool, &c, me, 5_000, s(-10)).await;
    report(&pool, (round, 1, 2), me, "hsd", "mission_points", vec![60], s(0), false).await;
    assert_eq!(save(&pool, &c, me, 900_000_000, s(1)).await, SaveCheck::Pending);
    checks::purchase_done(&pool, &c, me, 3_000).await.unwrap();
    assert_eq!(save(&pool, &c, me, 6_000, s(3)).await, SaveCheck::Pending);
    let (peak, peak_spent): (Option<i64>, i64) =
        sqlx::query_as("SELECT pending_peak, pending_peak_spent FROM sp_account WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
    assert_eq!((peak, peak_spent), (Some(900_000_000), 3_000), "the earlier save is kept");
    report(&pool, (round, 1, 2), me, "hsd", "user_points", stats(true, 0, 0), s(4), true).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    // Bound: 5 000 - 3 000 purchase, raised to the floor 5 000, + 12 000 (no opponent).
    let over = sp_audits(&pool, me, "sp_over_bound").await;
    assert_eq!(over, vec!["reported 900000000 allowed 20000 earlier_save".to_owned()]);
    assert_eq!(stored_sp(&pool, me).await, 6_000, "the newest save fits and stays");
    let (peak, reported): (Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT pending_peak, pending_reported FROM sp_account WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
    assert_eq!((peak, reported), (None, None));

    // A higher newer save covers the earlier one: no peak is kept.
    report(&pool, (round, 2, 1), me, "hsd", "mission_points", vec![60], s(1000), false).await;
    assert_eq!(save(&pool, &c, me, 7_000, s(1001)).await, SaveCheck::Pending);
    assert_eq!(save(&pool, &c, me, 8_000, s(1002)).await, SaveCheck::Pending);
    let peak: Option<i64> = sqlx::query_scalar("SELECT pending_peak FROM sp_account WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
    assert_eq!(peak, None);
}

/// The same with a sortie that never gets a result: the waiting save is no
/// longer pending after the sortie window, the next save is checked at
/// once, and the waiting one with it.
#[tokio::test]
async fn db_w862_waiting_save_without_result_is_checked_with_the_next() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Enforce);
    let round = own_round();
    let me = pl(round, 86);
    let t0 = Utc::now();
    new_account(&pool, &c, me, 5_000, t0).await;
    sqlx::query("INSERT INTO battle_vt (identity_id, player_id, faction, vt_type, vt_types, sortied_at) VALUES ($1, $1, 'hsd', 0, '{0}', $2)")
        .bind(me)
        .bind(t0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(save(&pool, &c, me, 900_000_000, t0 + Duration::seconds(5)).await, SaveCheck::Pending);
    let later = t0 + Duration::minutes(i64::from(SORTIE_WINDOW_MINUTES) + 1);
    assert_eq!(save(&pool, &c, me, 5_000, later).await, SaveCheck::Ok);
    let over = sp_audits(&pool, me, "sp_over_bound").await;
    assert_eq!(over, vec!["reported 900000000 allowed 5000 earlier_save".to_owned()]);
}

// ---- 3. Bot results ------------------------------------------------------------------

#[test]
fn w862_bot_min_battle_secs_at_least_the_window() {
    assert_eq!(MATCH_SPAN_SECS, 250, "2 x 120 s + 10 s grace");
    let parse = |n: i64| BotRules::from_campaign(&format!("bot_min_battle_secs = {n}").parse().unwrap());
    assert!(parse(40).is_err(), "the time lapse W843 ran with 40");
    assert!(parse(MATCH_SPAN_SECS - 1).is_err());
    assert_eq!(parse(MATCH_SPAN_SECS).unwrap().min_battle_secs, MATCH_SPAN_SECS);
    assert_eq!(BotRules::default().min_battle_secs, 300);
}

async fn status_note(c: &mut PgConnection, plan: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, note FROM bot_result WHERE plan_id = $1").bind(plan).fetch_one(c).await.unwrap()
}

/// Lauf 2 of the time lapse (W862): a host alone with bots and a human
/// 1 against 1 on the same map at the same time. The humans' reports came
/// before and after the host's; before, all were one battle and the host's
/// valid result was rejected there (`more_humans_than_plan`,
/// `side_not_in_plan`). Now the plan's battle has the host alone, the
/// result counts, the humans' battle is scored on its own.
#[tokio::test]
async fn db_w862_bot_lobby_and_human_battle_on_one_map() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = takt_tests_utc();
    let (host, h, r) = (uid(), uid(), uid());
    let (wire, plan) = store_plan(c, host, (round, 2, 1), sides, 0, [2, 3], t0).await;
    let now = t0 + Duration::minutes(10);
    let key = (round, 2, 1);
    // The humans of the other lobby: one HSD (same side as the host), one PRF.
    report_on(c, key, h, "hsd", "user_points", bot_stats(true, 1), now - Duration::seconds(30)).await;
    report_on(c, key, h, "hsd", "mission_points", vec![60], now - Duration::seconds(30)).await;
    assert!(bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, 1, Winner::Side0), now, &BotRules::default()).await.unwrap().is_ok());
    report_on(c, key, host, "hsd", "user_points", bot_stats(true, 1), now).await;
    report_on(c, key, host, "hsd", "mission_points", vec![60], now).await;
    report_on(c, key, r, "prf", "user_points", bot_stats(false, 0), now + Duration::seconds(20)).await;
    battle::settle_due_on(c, &cfg, now + Duration::seconds(20 + takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();

    let battles: Vec<(i64, Option<Uuid>, String)> =
        sqlx::query_as("SELECT battle_id, plan_id, outcome FROM battle WHERE round = $1 ORDER BY battle_id").bind(round).fetch_all(&mut *c).await.unwrap();
    assert_eq!(battles.len(), 2, "{battles:?}");
    let plan_battle = battles.iter().find(|b| b.1 == Some(plan.plan_id)).expect("the plan's battle");
    let other = battles.iter().find(|b| b.1.is_none()).expect("the humans' battle");
    assert_eq!((plan_battle.2.as_str(), other.2.as_str()), ("scored", "scored"));
    let players = |id: i64| sqlx::query_scalar::<_, Uuid>("SELECT DISTINCT player_id FROM gateway_result WHERE battle_id = $1").bind(id);
    assert_eq!(players(plan_battle.0).fetch_all(&mut *c).await.unwrap(), vec![host]);
    let mut humans = players(other.0).fetch_all(&mut *c).await.unwrap();
    humans.sort();
    let mut want = vec![h, r];
    want.sort();
    assert_eq!(humans, want);
    assert_eq!(status_note(c, plan.plan_id).await, ("counted".to_owned(), None));

    // A plan with map 0 (with map_base 1 not a map of the turn): the host's
    // report on map 2 is not its battle, the result stays out (before, a
    // plan map 0 matched every map).
    let host2 = uid();
    let (w0, p0) = store_plan(c, host2, (round, 3, 0), sides, 0, [2, 3], t0).await;
    assert!(bot_result::take_on(c, &identity(host2), &bot_report(w0, &p0, sides, 0, Winner::Side1), now, &BotRules::default()).await.unwrap().is_ok());
    report_on(c, (round, 3, 2), host2, "hsd", "user_points", bot_stats(false, 0), now + Duration::seconds(20)).await;
    battle::settle_due_on(c, &cfg, now + Duration::seconds(20 + takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    assert_eq!(status_note(c, p0.plan_id).await.0, "pending");
    let outcome: String = sqlx::query_scalar("SELECT outcome FROM battle WHERE round = $1 AND turn = 3").bind(round).fetch_one(&mut *c).await.unwrap();
    assert_eq!(outcome, "unpaired");
    tx.rollback().await.unwrap();
}

/// A mixed lobby: the plan's humans per side join the host's battle, a
/// third human of a full side does not (pure rule of `fits_plan`).
#[test]
fn w862_fits_plan() {
    let plan = bot_result::PlanFacts {
        plan_id: Uuid::nil(),
        host: Uuid::from_u128(1),
        created_at: takt_tests_utc(),
        round: 1,
        turn: 3,
        map: 1,
        sides: ["hsd", "prf"],
        humans: [2, 1],
        bot_vts: [vec![], vec![]],
        strength: [None, None],
        superseded: false,
    };
    let m = |v: &[(u128, &str)]| v.iter().map(|&(p, f)| (Uuid::from_u128(p), f.to_owned())).collect::<Vec<_>>();
    assert!(bot_result::fits_plan(&plan, &m(&[(1, "hsd"), (2, "hsd"), (3, "prf")])));
    assert!(bot_result::fits_plan(&plan, &m(&[(1, "hsd"), (1, "hsd"), (2, "jar")])), "one report each kind, a mercenary in a free place");
    assert!(!bot_result::fits_plan(&plan, &m(&[(1, "hsd"), (2, "hsd"), (4, "hsd")])), "a third HSD");
    assert!(!bot_result::fits_plan(&plan, &m(&[(3, "prf"), (5, "prf")])), "a second PRF");
    assert!(!bot_result::fits_plan(&plan, &m(&[(1, "hsd"), (6, "rb")])), "a side not in the plan");
    assert!(!bot_result::fits_plan(&plan, &m(&[(1, "hsd"), (2, "hsd"), (3, "prf"), (7, "jar")])), "no place left for a mercenary");
}

/// A fixed time far from today (the plans' creation).
fn takt_tests_utc() -> DateTime<Utc> {
    super::takt_tests::utc(2027, 4, 5, 6, 0)
}
