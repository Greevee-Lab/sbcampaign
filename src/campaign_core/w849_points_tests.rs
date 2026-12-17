// SPDX-License-Identifier: AGPL-3.0-only
//! W849 tests: war points like the game (⌊60/n⌋ per human for a win, at most
//! 60 per side and battle, a bot side without humans 60 once, bots on a side
//! with humans 0), the time end decided by points (win, draw, loss), and
//! supply points handed over in a trade (RE W848 §1.1, §2, §3). Synthetic
//! data only.

use super::battle::{self, SIDE_WAR_POINTS_MAX};
use super::bot_plan::{self, PlanHuman, PlanInput, PlanSide, PlanSideRequest};
use super::bot_result::{self, BotRules};
use super::bot_result_tests::{bot_report, catalog, identity, report, rules, stats, store_plan, tide, uid};
use super::checks::{self, Mode, SaveCheck};
use super::takt;
use super::takt_tests::utc;
use super::tests::test_pool;
use crate::core_api::ext::Winner;
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection};
use std::collections::HashMap;
use uuid::Uuid;

/// Wartide map number of (turn, map).
fn wmap(turn: i16, map: i16) -> i16 {
    map + (turn - 1) * 3
}

async fn settle(c: &mut PgConnection, round: i16, at: DateTime<Utc>) -> usize {
    battle::settle_due_on(c, &rules(), at + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap()
}

async fn count_audit(c: &mut PgConnection, action: &str, players: &[Uuid], like: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = $1 AND player_id = ANY($2) AND detail LIKE $3")
        .bind(action)
        .bind(players)
        .bind(like)
        .fetch_one(c)
        .await
        .unwrap()
}

/// ⌊60/n⌋ for n = 1..5 humans of the winning side: the side gets 60 in each
/// battle, the losers 0. Limit 60 per side: two winners who report 60 each
/// book 60 (the second report is capped to 0, audit row).
#[tokio::test]
async fn db_w849_war_points_floor_60_over_n_and_side_limit() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let round = super::battle_tests::own_round();
    let t0 = utc(2027, 6, 7, 10, 0);
    for n in 1..=5i16 {
        let (turn, map) = (1 + (n - 1) / 3, (n - 1) % 3 + 1);
        let at = t0 + Duration::minutes(10 * i64::from(n));
        let per = 60 / i64::from(n);
        for i in 0..n {
            let (w, l) = (uid(), uid());
            let s = at + Duration::seconds(i64::from(i));
            report(c, (round, turn, map), w, "hsd", "user_points", stats(true, 0), s).await;
            report(c, (round, turn, map), w, "hsd", "mission_points", vec![per], s).await;
            report(c, (round, turn, map), l, "prf", "user_points", stats(false, 0), s).await;
            report(c, (round, turn, map), l, "prf", "mission_points", vec![0], s).await;
        }
        settle(c, round, at).await;
        assert_eq!(tide(c, round, wmap(turn, map)).await, (i64::from(n) * per, 0, 0), "n = {n}: {per} each");
        assert_eq!(i64::from(n) * per, SIDE_WAR_POINTS_MAX, "n = {n}");
    }

    // Two winners report 60 each (each within the gateway bound 60): 60.
    let at = t0 + Duration::hours(2);
    let (w1, w2, l) = (uid(), uid(), uid());
    report(c, (round, 3, 1), w1, "hsd", "user_points", stats(true, 0), at).await;
    report(c, (round, 3, 1), w1, "hsd", "mission_points", vec![60], at).await;
    report(c, (round, 3, 1), w2, "hsd", "user_points", stats(true, 0), at + Duration::seconds(1)).await;
    let second = report(c, (round, 3, 1), w2, "hsd", "mission_points", vec![60], at + Duration::seconds(1)).await;
    report(c, (round, 3, 1), l, "prf", "user_points", stats(false, 0), at + Duration::seconds(2)).await;
    settle(c, round, at).await;
    assert_eq!(tide(c, round, wmap(3, 1)).await, (60, 0, 0));
    assert_eq!(count_audit(c, "war_points_capped", &[w1, w2], "%60 -> 0").await, 1);
    let applied: Option<Vec<i64>> =
        sqlx::query_scalar("SELECT applied_points FROM gateway_result WHERE result_id = $1").bind(second).fetch_one(&mut *c).await.unwrap();
    assert_eq!(applied, Some(vec![0]), "booked what fit under the limit");

    // Three winners report 30 each: 30 + 30, the third capped to 0.
    let at = t0 + Duration::hours(3);
    let ws = [uid(), uid(), uid()];
    for (i, w) in ws.iter().enumerate() {
        report(c, (round, 3, 2), *w, "rb", "user_points", stats(true, 0), at + Duration::seconds(i as i64)).await;
        report(c, (round, 3, 2), *w, "rb", "mission_points", vec![30], at + Duration::seconds(i as i64)).await;
    }
    report(c, (round, 3, 2), uid(), "prf", "user_points", stats(false, 0), at + Duration::seconds(5)).await;
    settle(c, round, at).await;
    assert_eq!(tide(c, round, wmap(3, 2)).await, (0, 0, 60));
    tx.rollback().await.unwrap();
}

/// A plan with the given humans per side (`store_plan` has the host alone).
async fn store_plan_with(
    c: &mut PgConnection,
    host: Uuid,
    (round, turn, map): (i16, i16, i16),
    sides: [PlanSide; 2],
    humans: [Vec<Uuid>; 2],
    bots: [u8; 2],
    created: DateTime<Utc>,
) -> (u64, bot_plan::BotPlan) {
    let side = |i: usize| PlanSideRequest {
        side: sides[i],
        humans: humans[i].iter().map(|&p| PlanHuman { player_id: p, vt_type: if i == 0 { 0 } else { 7 } }).collect(),
        bot_slots: bots[i],
    };
    let request = bot_plan::BotPlanRequest { turn: turn as u16, sides: [side(0), side(1)] };
    let input = PlanInput { request, elo: HashMap::new(), catalog: catalog(), sorties: [HashMap::new(), HashMap::new()], combat: None };
    let plan_id = loop {
        let id: Uuid = sqlx::query_scalar("SELECT gen_random_uuid()").fetch_one(&mut *c).await.unwrap();
        if bot_plan::wire_id_of(id) != 0 {
            break id;
        }
    };
    let plan = bot_plan::compute_plan(&input, super::bot_strength::table(), plan_id).unwrap();
    sqlx::query(
        "INSERT INTO battle_plan (plan_id, created_at, host_player_id, round, turn, table_version, win_chance, at_limit,
                                  input, plan, wire_id, request_key, \"map\")
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::jsonb, $10::jsonb, $11, 'test', $12)",
    )
    .bind(plan_id)
    .bind(created)
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(&plan.table_version)
    .bind(plan.win_chance)
    .bind(plan.at_limit)
    .bind(bot_plan::input_to_json(&input).to_string())
    .bind(bot_plan::plan_to_json(&plan).to_string())
    .bind(bot_plan::wire_id_of(plan_id) as i64)
    .bind(map)
    .execute(&mut *c)
    .await
    .unwrap();
    (bot_plan::wire_id_of(plan_id), plan)
}

/// Bot status and the battle's winner/draw of a host's plan.
async fn outcome_of(c: &mut PgConnection, plan_wire: u64, host: Uuid) -> (String, Option<String>, Option<String>, Option<bool>) {
    sqlx::query_as(
        "SELECT r.status, b.outcome, b.winner::text, b.draw FROM bot_result r
         JOIN battle_plan p ON p.plan_id = r.plan_id LEFT JOIN battle b ON b.battle_id = r.battle_id
         WHERE p.wire_id = $1 AND r.host_player_id = $2",
    )
    .bind(plan_wire as i64)
    .bind(host)
    .fetch_one(c)
    .await
    .unwrap()
}

/// Time end (end code 6) as the game decides it (W849, K32 + K17): one host
/// with 2 bots against 3 bots. More points: a win (the host's side 60); equal
/// points: a draw (nobody gets war points); fewer points: a loss (the bot side
/// without humans 60 once). The old client sent a draw for every time end:
/// with a host who won on points that contradicts his own report and is
/// rejected (the battle stays unpaired, no war points).
#[tokio::test]
async fn db_w849_time_end_win_draw_loss() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let round = super::battle_tests::own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = utc(2027, 6, 14, 6, 0);
    // (case, map, bots' winner, host won, host war points, tide, bot status, winner, draw)
    type Case = (&'static str, i16, Winner, bool, i64, (i64, i64, i64), &'static str, Option<&'static str>, Option<bool>);
    let cases: [Case; 4] = [
        ("Zeitende, mehr Punkte: Sieg", 1, Winner::Side0, true, 60, (60, 0, 0), "counted", Some("hsd"), Some(false)),
        ("Zeitende, Punktgleichstand: Unentschieden", 2, Winner::Draw, false, 0, (0, 0, 0), "counted", None, Some(true)),
        ("Zeitende, weniger Punkte: Niederlage", 3, Winner::Side1, false, 0, (0, 60, 0), "counted", Some("prf"), Some(false)),
        ("alter Client: Unentschieden trotz Sieg des Hosts", 1, Winner::Draw, true, 60, (0, 0, 0), "rejected", None, Some(false)),
    ];
    for (i, (name, map, winner, host_won, war, want_tide, want_status, want_winner, want_draw)) in cases.into_iter().enumerate() {
        let host = uid();
        let turn = if i == 3 { 3 } else { 2 };
        let created = t0 + Duration::minutes(30 * i as i64);
        let (wire, plan) = store_plan(c, host, (round, turn, map), sides, 0, [2, 3], created).await;
        let at = created + Duration::minutes(8);
        let taken = bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, map, winner), at, &BotRules::default()).await.unwrap();
        assert!(taken.is_ok(), "{name}: {taken:?}");
        report(c, (round, turn, map), host, "hsd", "user_points", stats(host_won, i64::from(host_won)), at).await;
        report(c, (round, turn, map), host, "hsd", "mission_points", vec![war], at).await;
        settle(c, round, at).await;
        assert_eq!(tide(c, round, wmap(turn, map)).await, want_tide, "{name}");
        let (status, outcome, w, draw) = outcome_of(c, wire, host).await;
        assert_eq!(status, want_status, "{name}");
        if want_status == "counted" {
            assert_eq!((outcome.as_deref(), w.as_deref(), draw), (Some("scored"), want_winner, want_draw), "{name}");
        } else {
            let note: Option<String> = sqlx::query_scalar(
                "SELECT note FROM bot_result r JOIN battle_plan p ON p.plan_id = r.plan_id WHERE p.wire_id = $1",
            )
            .bind(wire as i64)
            .fetch_one(&mut *c)
            .await
            .unwrap();
            assert_eq!((note.as_deref(), outcome.as_deref()), (Some("host_disagrees"), Some("unpaired")), "{name}");
        }
    }
    tx.rollback().await.unwrap();
}

/// A mixed side (humans and bots) never gets more than 60: (a) two humans and
/// two bots against five bots, both humans report 60: fixed ⌊60/2⌋ each, the
/// bots 0; (b) one human and two bots on each side: the winner's 60, the bots
/// 0, the loser's 20 are dropped (no win).
#[tokio::test]
async fn db_w849_mixed_side_at_most_60() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let round = super::battle_tests::own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = utc(2027, 6, 21, 6, 0);

    // (a) bot-only (no human opponent).
    let (host, mate) = (uid(), uid());
    let (wire, plan) = store_plan_with(c, host, (round, 2, 1), sides, [vec![host, mate], vec![]], [2, 3], t0).await;
    let at = t0 + Duration::minutes(8);
    assert!(bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, 1, Winner::Side0), at, &BotRules::default()).await.unwrap().is_ok());
    for p in [host, mate] {
        report(c, (round, 2, 1), p, "hsd", "user_points", stats(true, 1), at).await;
        report(c, (round, 2, 1), p, "hsd", "mission_points", vec![60], at).await;
    }
    settle(c, round, at).await;
    assert_eq!(outcome_of(c, wire, host).await.0, "counted");
    assert_eq!(tide(c, round, wmap(2, 1)).await, (60, 0, 0), "30 + 30, bots 0");
    let bot_points: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(b.war_points), 0)::bigint FROM bot_result_bot b JOIN bot_result r ON r.result_id = b.result_id
         JOIN battle_plan p ON p.plan_id = r.plan_id WHERE p.wire_id = $1",
    )
    .bind(wire as i64)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(bot_points, 0);

    // (b) humans on both sides.
    let (host, foe) = (uid(), uid());
    let created = t0 + Duration::hours(1);
    let (wire, plan) = store_plan_with(c, host, (round, 2, 2), sides, [vec![host], vec![foe]], [2, 2], created).await;
    let at = created + Duration::minutes(8);
    assert!(bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, 2, Winner::Side0), at, &BotRules::default()).await.unwrap().is_ok());
    report(c, (round, 2, 2), host, "hsd", "user_points", stats(true, 1), at).await;
    report(c, (round, 2, 2), host, "hsd", "mission_points", vec![60], at).await;
    report(c, (round, 2, 2), foe, "prf", "user_points", stats(false, 0), at + Duration::seconds(3)).await;
    report(c, (round, 2, 2), foe, "prf", "mission_points", vec![20], at + Duration::seconds(3)).await;
    settle(c, round, at).await;
    assert_eq!(outcome_of(c, wire, host).await.0, "counted");
    assert_eq!(tide(c, round, wmap(2, 2)).await, (60, 0, 0));
    assert_eq!(count_audit(c, "war_points_dropped", &[foe], "%not_won").await, 1);
    tx.rollback().await.unwrap();
}

/// Supply points handed over in a trade (RE W848 §4.3 item 3) move on the
/// accounts; a trade that is not conserved moves nothing; the giver cannot
/// hand over more than his bound.
#[tokio::test]
async fn db_w849_trade_moves_supply_points() {
    let Some(pool) = test_pool().await else { return };
    let c = super::battle_tests::checks_on(Mode::Enforce);
    let (a, b) = (uid(), uid());
    let now = Utc::now() + Duration::days(3);
    let pilot = |sp: i64| {
        let mut p = vec![0u8; checks::SP_OFFSET + 8];
        checks::set_sp(&mut p, sp);
        p
    };
    // Accounts of 20 000 and 5 000 (W919: a first save no longer sets them).
    for (p, sp) in [(a, 20_000i64), (b, 5_000)] {
        sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, $2)").bind(p).bind(sp).execute(&pool).await.unwrap();
    }
    let bound = |p: Uuid| {
        let pool = pool.clone();
        async move { sqlx::query_scalar::<_, i64>("SELECT bound FROM sp_account WHERE player_id = $1").bind(p).fetch_one(&pool).await.unwrap() }
    };
    let trade = |sides: [(Uuid, Option<i64>, Option<i64>); 2], c: checks::ServerChecks| {
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            let moved = checks::credit_trade(&mut tx, &c, sides).await.unwrap();
            tx.commit().await.unwrap();
            moved
        }
    };
    // A hands B 5 000.
    assert_eq!(trade([(a, Some(20_000), Some(15_000)), (b, Some(5_000), Some(10_000))], c.clone()).await, 5_000);
    assert_eq!((bound(a).await, bound(b).await), (15_000, 10_000));
    assert_eq!(checks::check_save(&pool, &c, b, &pilot(10_000), now).await.unwrap(), SaveCheck::Ok, "the receiver's save fits");
    // Not conserved (B gains, A loses nothing): nothing moves, the save is over.
    assert_eq!(trade([(a, Some(15_000), Some(15_000)), (b, Some(10_000), Some(30_000))], c.clone()).await, 0);
    assert_eq!(
        checks::check_save(&pool, &c, b, &pilot(30_000), now).await.unwrap(),
        SaveCheck::OverBound { reported: 30_000, allowed: 10_000 }
    );
    // The giver claims more than his bound: only the bound moves, and (W919
    // Nachtrag 5) not his floor of 5 000 (he has no VT).
    assert_eq!(trade([(a, Some(40_000), Some(0)), (b, Some(10_000), Some(50_000))], c.clone()).await, 10_000);
    assert_eq!((bound(a).await, bound(b).await), (5_000, 20_000));
    // Checks off: nothing.
    assert_eq!(trade([(a, Some(1_000), Some(0)), (b, Some(0), Some(1_000))], checks::ServerChecks::default()).await, 0);
}
