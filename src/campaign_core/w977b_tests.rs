// SPDX-License-Identifier: AGPL-3.0-only
//! W977b tests: plans handed out again from their row, one planning per host
//! at a time (a late request never supersedes the plan the host was given),
//! the plan rows kept per host and turn, and the cost of `compute_plan` for
//! the plan limit (1/s, burst 10; ignored test, run in release). Synthetic
//! data only.

use super::bot_plan::{self, BotPlanRequest, PlanHuman, PlanLink, PlanSide, PlanSideRequest};
use super::bot_plan_tests::{PLAN_DB, input, side, vt};
use super::bot_result::{self, BotRules};
use super::bot_result_tests::{bot_report, identity, store_plan, uid};
use super::ext::request_key;
use super::takt_tests::utc;
use super::tests::{core_pool, test_pool};
use crate::core_api::ext::{PlanAsk, Winner};
use chrono::Duration;
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

const VITZH: u16 = 0;

/// A stored plan reads back to the same plan (the reuse path hands it out
/// from its row instead of computing it again).
#[test]
fn w977b_plan_reads_back_from_its_row() {
    let table = super::bot_strength::table();
    let inp = input(5, side(PlanSide::Hsd, &[("Vitzh", 1500.0)], 2, 1), side(PlanSide::Prf, &[], 3, 10));
    let plan = bot_plan::compute_plan(&inp, table, Uuid::from_u64_pair(0x977B, 1)).unwrap();
    let back = bot_plan::plan_from_json(&bot_plan::plan_to_json(&plan)).unwrap();
    assert_eq!(back.plan_id, plan.plan_id);
    assert_eq!((back.table_version.as_str(), back.turn, back.at_limit), (plan.table_version.as_str(), plan.turn, plan.at_limit));
    for (a, b) in back.sides.iter().zip(&plan.sides) {
        assert_eq!((a.side, &a.bot_vts, a.bot_strength, a.vt_sum), (b.side, &b.bot_vts, b.bot_strength, b.vt_sum));
        assert!((a.team_elo - b.team_elo).abs() < 1e-9);
    }
    assert!(bot_plan::plan_from_json(&serde_json::json!({"plan_id": "x"})).is_none(), "a broken row is no plan");
}

/// The host alone with bots, linked like the extension channel links it.
fn host_lobby(host: Uuid, turn: u16, host_vt: u16) -> (BotPlanRequest, PlanLink) {
    let req = BotPlanRequest {
        turn,
        sides: [
            PlanSideRequest { side: PlanSide::Hsd, humans: vec![PlanHuman { player_id: host, vt_type: host_vt }], bot_slots: 2 },
            PlanSideRequest { side: PlanSide::Prf, humans: vec![], bot_slots: 3 },
        ],
    };
    let link = PlanLink { request_key: request_key(host, 1, &req), map: 1 };
    (req, link)
}

/// Security review S1: two requests of one host for the same lobby at the
/// same time (a request the client gave up on and its retry, or the lobby
/// request and the start request) are planned one after the other: one new
/// plan, the other gets it again; it stays the host's open plan. W977b (user
/// decision): another VT of the host is the same lobby shape.
#[tokio::test]
async fn db_w977b_one_planning_per_host() {
    let Some(pool) = test_pool().await else { return };
    let _p = PLAN_DB.lock().await;
    let core = core_pool(&pool).await;
    let (_, turn, _) = bot_plan::current_turn(&pool).await.unwrap();
    let turn = u16::try_from(turn).unwrap();
    let host = uid();
    let (req, link) = host_lobby(host, turn, vt("Vitzh"));
    let (req2, link2) = host_lobby(host, turn, vt("Vortex"));
    assert_eq!(link.request_key, link2.request_key, "the host's VT is no part of the shape");
    let table = super::bot_strength::table();
    let (a, b) = tokio::join!(
        bot_plan::bot_plan_linked_again(&pool, &core, table, Some(host), &req, Some(&link), PlanAsk::any()),
        bot_plan::bot_plan_linked_again(&pool, &core, table, Some(host), &req2, Some(&link2), PlanAsk::any()),
    );
    let ((pa, again_a), (pb, again_b)) = (a.unwrap(), b.unwrap());
    assert_eq!(pa.plan_id, pb.plan_id, "the same plan for both");
    assert!(again_a != again_b, "one new plan, one handed out again");
    let rows: Vec<(Uuid, bool)> = sqlx::query_as("SELECT plan_id, superseded_at IS NOT NULL FROM battle_plan WHERE host_player_id = $1")
        .bind(host)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows, vec![(pa.plan_id, false)], "one row, open");
    sqlx::query("DELETE FROM battle_plan WHERE host_player_id = $1").bind(host).execute(&pool).await.unwrap();
}

/// W977b (review): without a token of the new-plan limit only the open plan
/// of the same shape is handed out (a lookup); a new shape is refused (busy).
/// A lobby request that arrived before the host's start request was served
/// never replaces the start plan (stale); one that arrived later may.
#[tokio::test]
async fn db_w977b_new_plan_limit_and_start_plan_kept() {
    let Some(pool) = test_pool().await else { return };
    let _p = PLAN_DB.lock().await;
    let core = core_pool(&pool).await;
    let (_, turn, _) = bot_plan::current_turn(&pool).await.unwrap();
    let turn = u16::try_from(turn).unwrap();
    let table = super::bot_strength::table();
    let host = uid();
    let (a, link_a) = host_lobby(host, turn, vt("Vitzh"));
    let mut b = a.clone();
    b.sides[1].bot_slots = 4; // another lobby shape (one more bot slot)
    let link_b = PlanLink { request_key: request_key(host, 1, &b), map: 1 };
    let no_new = PlanAsk { new_ok: false, ..PlanAsk::any() };
    let plan = |r, l, k| bot_plan::bot_plan_linked_again(&pool, &core, table, Some(host), r, Some(l), k);
    assert_eq!(plan(&a, &link_a, no_new).await.err(), Some(bot_plan::BotPlanError::Busy), "a new plan needs a token");
    let (pa, again) = plan(&a, &link_a, PlanAsk::any()).await.unwrap();
    assert!(!again);
    let (pa2, again) = plan(&a, &link_a, no_new).await.unwrap();
    assert!(again && pa2.plan_id == pa.plan_id, "the same shape again without a token");
    // A lobby request taken before the start request (shape b), served after it.
    let early = PlanAsk::any();
    let start = PlanAsk { start: true, ..PlanAsk::any() };
    let (ps, _) = plan(&a, &link_a, start).await.unwrap();
    assert_eq!(ps.plan_id, pa.plan_id);
    assert_eq!(plan(&b, &link_b, early).await.err(), Some(bot_plan::BotPlanError::Stale), "older than the start request");
    let open: Vec<Uuid> = sqlx::query_scalar("SELECT plan_id FROM battle_plan WHERE host_player_id = $1 AND superseded_at IS NULL")
        .bind(host)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(open, vec![ps.plan_id], "the start plan stays the host's open plan");
    // A request taken after the start request (the next lobby) is served as usual.
    let (pb, again) = plan(&b, &link_b, PlanAsk::any()).await.unwrap();
    assert!(!again && pb.plan_id != ps.plan_id);
    sqlx::query("DELETE FROM battle_plan WHERE host_player_id = $1").bind(host).execute(&pool).await.unwrap();
}

/// Delta review W977b SOLL 2: pruning keeps a host whose lock was cloned but
/// not yet locked (a planning about to start) and drops idle ones.
#[test]
fn w977b_prune_keeps_held_hosts() {
    let mut m: std::collections::HashMap<Uuid, std::sync::Arc<tokio::sync::Mutex<bot_plan::HostPlanning>>> = Default::default();
    let (held, idle) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let pending = m.entry(held).or_default().clone();
    m.entry(idle).or_default();
    bot_plan::prune_host_locks(&mut m);
    assert!(m.contains_key(&held) && !m.contains_key(&idle));
    drop(pending);
    bot_plan::prune_host_locks(&mut m);
    assert!(m.is_empty());
}

/// W977b: a host's plan rows per turn stay bounded (superseded plans without
/// result or battle beyond the newest 16 are deleted when a new one is
/// made); open plans and plans with a result stay.
#[tokio::test]
async fn db_w977b_plan_rows_per_turn_bounded() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let round = super::battle_tests::own_round();
    let host = uid();
    let t0 = utc(2027, 5, 7, 6, 0);
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let mut plans = Vec::new();
    for i in 0..24 {
        plans.push(store_plan(c, host, (round, 2, 1), sides, VITZH, [2, 3], t0 + Duration::seconds(i)).await);
    }
    // The oldest one has a result (stays), all but the newest are superseded.
    let (w0, p0) = &plans[0];
    let r = bot_report(*w0, p0, sides, 1, Winner::Side0);
    assert!(bot_result::take_on(c, &identity(host), &r, t0 + Duration::minutes(20), &BotRules::default()).await.unwrap().is_ok());
    let newest = plans.last().unwrap().1.plan_id;
    sqlx::query("UPDATE battle_plan SET superseded_at = now() WHERE host_player_id = $1 AND plan_id <> $2").bind(host).bind(newest).execute(&mut *c).await.unwrap();
    bot_plan::drop_old_plans_on(c, host, round, 2).await.unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT plan_id FROM battle_plan WHERE host_player_id = $1").bind(host).fetch_all(&mut *c).await.unwrap();
    assert_eq!(left.len() as i64, bot_plan::PLANS_KEPT_PER_TURN + 1, "16 newest + the one with a result");
    assert!(left.contains(&p0.plan_id) && left.contains(&newest));
    tx.rollback().await.unwrap();
}

/// W977b: cost of `compute_plan` for the plan limit. Unfavourable lobbies
/// with the full shop catalog of a late turn and the combat values of the
/// built-in table. `cargo test --release --no-default-features
/// w977b_compute_plan_cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn w977b_compute_plan_cost() {
    let table = super::bot_strength::table();
    let lobbies = [
        ("1 human + 4 bots vs 5 bots", input(99, side(PlanSide::Hsd, &[("Vitzh", 1500.0)], 4, 1), side(PlanSide::Prf, &[], 5, 10))),
        ("1 + 4 vs 1 + 4", input(99, side(PlanSide::Hsd, &[("Vitzh", 1500.0)], 4, 1), side(PlanSide::Prf, &[("Decider", 1400.0)], 4, 10))),
        ("1 + 2 vs 3 bots", input(99, side(PlanSide::Hsd, &[("Vitzh", 1500.0)], 2, 1), side(PlanSide::Prf, &[], 3, 10))),
    ];
    for (name, inp) in lobbies {
        let _ = bot_plan::compute_plan(&inp, table, Uuid::from_u64_pair(0x5977, 0xB)).unwrap();
        let n = 20u32;
        let t = std::time::Instant::now();
        for i in 0..n {
            let _ = bot_plan::compute_plan(&inp, table, Uuid::from_u64_pair(0x5977, u64::from(i) + 1)).unwrap();
        }
        println!("W977B compute_plan {name}: {:?} per plan ({n} runs)", t.elapsed() / n);
    }
}
