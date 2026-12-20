// SPDX-License-Identifier: AGPL-3.0-only
//! W977b tests: the host's VT against his plan at the settlement (pure and
//! in the database), the plan rows kept per host and turn, and the cost of
//! `compute_plan` for the plan limit (1/s, burst 10; ignored test, run in
//! release). Synthetic data only.

use super::battle;
use super::bot_plan::{self, PlanSide};
use super::bot_result::{self, BotRules, HostVt, HostVtRule, host_vt_check, host_vt_rejects, vt_measure};
use super::bot_result_tests::{bot_report, identity, report, rules, stats, store_plan, uid};
use super::takt;
use super::takt_tests::utc;
use super::tests::test_pool;
use crate::core_api::ext::Winner;
use chrono::Duration;
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

const VITZH: u16 = 0;
const M_VITZH: u16 = 1;
const PROMINENCE_M3: u16 = 12;
/// Prominence M2: the plan's measure (combat values W865: Vitzh 0, Prominence
/// M2 +783, Prominence M3 -175) has it far above Vitzh.
const PROMINENCE_M2: u16 = 11;

/// Pure: same, weaker, stronger and unknown with the measure of the built-in
/// table (combat values), and with the VT value.
#[test]
fn w977b_host_vt_check_and_rules() {
    let table = super::bot_strength::table();
    let m = |vt: u16| vt_measure(table, None, vt);
    assert!(m(PROMINENCE_M2).unwrap() > m(VITZH).unwrap(), "combat values: Prominence M2 above Vitzh");
    assert!(m(PROMINENCE_M3).unwrap() < m(VITZH).unwrap(), "combat values: Prominence M3 below Vitzh (measured, W865)");
    assert_eq!(host_vt_check(Some(VITZH), Some(VITZH), m), HostVt::Same);
    assert_eq!(host_vt_check(Some(VITZH), Some(PROMINENCE_M2), m), HostVt::Stronger, "higher");
    assert_eq!(host_vt_check(Some(PROMINENCE_M2), Some(VITZH), m), HostVt::NotStronger, "lower");
    assert_eq!(host_vt_check(Some(VITZH), Some(PROMINENCE_M3), m), HostVt::NotStronger, "a Gen 2 the plan measures lower");
    assert_eq!(host_vt_check(None, Some(PROMINENCE_M2), m), HostVt::Unknown, "no plan VT");
    assert_eq!(host_vt_check(Some(VITZH), None, m), HostVt::Unknown, "no sortie");
    assert_eq!(host_vt_check(Some(VITZH), Some(4), m), HostVt::Unknown, "type 4 is no VT");
    // Without combat values the value decides (Vitzh 10, m-Vitzh 10: not stronger).
    let by_value = |vt: u16| bot_plan::vt_data(vt).map(|v| f64::from(v.value));
    assert_eq!(host_vt_check(Some(VITZH), Some(M_VITZH), by_value), HostVt::NotStronger);
    assert_eq!(host_vt_check(Some(VITZH), Some(PROMINENCE_M3), by_value), HostVt::Stronger);
    // The rules: only a stronger VT is ever rejected; win_void only a win.
    for check in [HostVt::Same, HostVt::NotStronger, HostVt::Unknown] {
        for rule in [HostVtRule::Observe, HostVtRule::Reject, HostVtRule::WinVoid] {
            assert!(!host_vt_rejects(rule, check, true) && !host_vt_rejects(rule, check, false), "{rule:?} {check:?}");
        }
    }
    assert!(!host_vt_rejects(HostVtRule::Observe, HostVt::Stronger, true));
    assert!(host_vt_rejects(HostVtRule::Reject, HostVt::Stronger, false));
    assert!(host_vt_rejects(HostVtRule::WinVoid, HostVt::Stronger, true));
    assert!(!host_vt_rejects(HostVtRule::WinVoid, HostVt::Stronger, false), "a loss with the stronger VT counts");
    // Configuration: default win_void, the three names, nothing else.
    assert_eq!(BotRules::default().host_vt_above_plan, HostVtRule::WinVoid);
    for (name, rule) in [("observe", HostVtRule::Observe), ("reject", HostVtRule::Reject), ("win_void", HostVtRule::WinVoid)] {
        let t: toml::Table = format!("bot_host_vt_above_plan = \"{name}\"").parse().unwrap();
        assert_eq!(BotRules::from_campaign(&t).unwrap().host_vt_above_plan, rule);
        assert_eq!(rule.as_str(), name);
    }
    for bad in ["\"enforce\"", "1", "true"] {
        let t: toml::Table = format!("bot_host_vt_above_plan = {bad}").parse().unwrap();
        assert!(BotRules::from_campaign(&t).unwrap_err().contains("bot_host_vt_above_plan"), "{bad}");
    }
}

/// The host's sortie (as `record_sortie` stores it) linked to his report.
async fn sortie(c: &mut PgConnection, host: Uuid, faction: &str, vt: u16, result_id: i64) {
    sqlx::query(
        "INSERT INTO battle_vt (identity_id, player_id, faction, vt_type, vt_types, result_id, linked_at)
         VALUES ($1, $1, $2::faction, $3, ARRAY[$3]::smallint[], $4, now())",
    )
    .bind(host)
    .bind(faction)
    .bind(vt as i16)
    .bind(result_id)
    .execute(&mut *c)
    .await
    .unwrap();
}

async fn audit_rows(c: &mut PgConnection, host: Uuid) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT detail, outcome FROM audit_log WHERE source = 'server-checks' AND action = 'bot_host_vt_above_plan' AND player_id = $1 ORDER BY audit_id")
        .bind(host)
        .fetch_all(c)
        .await
        .unwrap()
}

/// One host with 2 bots against 3 bots, plan made for `planned`, flown
/// `flown`; the bots' winner `winner`. Returns (bot_result status, battle
/// outcome, audit rows of the host).
async fn settle_case(c: &mut PgConnection, cfg: &super::checks::ServerChecks, turn: i16, planned: u16, flown: Option<u16>, winner: Winner) -> (String, String, usize) {
    let round = super::battle_tests::own_round();
    let host = uid();
    let t0 = utc(2027, 5, 6, 6, 0) + Duration::hours(i64::from(turn));
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let (wire, plan) = store_plan(c, host, (round, turn, 1), sides, planned, [2, 3], t0).await;
    let now = t0 + Duration::minutes(20);
    let r = bot_report(wire, &plan, sides, 1, winner);
    assert!(bot_result::take_on(c, &identity(host), &r, now, &BotRules::default()).await.unwrap().is_ok());
    let won = winner == Winner::Side0;
    let id = report(c, (round, turn, 1), host, "hsd", "user_points", stats(won, 1), now).await;
    if let Some(vt) = flown {
        sortie(c, host, "hsd", vt, id).await;
    }
    battle::settle_due_on(c, cfg, now + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM bot_result WHERE host_player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    let outcome: String = sqlx::query_scalar("SELECT b.outcome FROM battle b JOIN bot_result r ON r.plan_id = b.plan_id WHERE r.host_player_id = $1")
        .bind(host)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    (status, outcome, audit_rows(c, host).await.len())
}

/// In the database: the settlement compares the VT of the host's sortie with
/// the plan. Higher: audit row, a win is not counted (win_void), a loss is;
/// same and lower: counted without a row; reject and observe as configured.
#[tokio::test]
async fn db_w977b_host_vt_against_plan() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    assert_eq!(cfg.bots.host_vt_above_plan, HostVtRule::WinVoid);
    let counted = ("counted".to_owned(), "scored".to_owned());
    let rejected = ("rejected".to_owned(), "unpaired".to_owned());
    let case = |s: (String, String, usize)| ((s.0, s.1), s.2);
    // Same VT, lower VT, unknown VT (no sortie): counted, no audit row.
    assert_eq!(case(settle_case(c, &cfg, 2, VITZH, Some(VITZH), Winner::Side0).await), (counted.clone(), 0), "same");
    assert_eq!(case(settle_case(c, &cfg, 3, PROMINENCE_M2, Some(VITZH), Winner::Side0).await), (counted.clone(), 0), "lower");
    assert_eq!(case(settle_case(c, &cfg, 4, VITZH, None, Winner::Side0).await), (counted.clone(), 0), "no sortie");
    // Higher (win_void): a win is rejected, a loss counts; both audited.
    assert_eq!(case(settle_case(c, &cfg, 5, VITZH, Some(PROMINENCE_M2), Winner::Side0).await), (rejected.clone(), 1), "higher, win");
    assert_eq!(case(settle_case(c, &cfg, 6, VITZH, Some(PROMINENCE_M2), Winner::Side1).await), (counted.clone(), 1), "higher, loss");
    let rows: Vec<(String,)> = sqlx::query_as("SELECT note FROM bot_result WHERE status = 'rejected' AND note = 'host_vt_above_plan'")
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "the rejection names the reason");
    // reject: a loss is rejected as well; observe: counted, audited.
    let mut strict = rules();
    strict.bots.host_vt_above_plan = HostVtRule::Reject;
    assert_eq!(case(settle_case(c, &strict, 7, VITZH, Some(PROMINENCE_M2), Winner::Side1).await), (rejected.clone(), 1), "reject, loss");
    let mut observe = rules();
    observe.bots.host_vt_above_plan = HostVtRule::Observe;
    let (s, o, n) = settle_case(c, &observe, 8, VITZH, Some(PROMINENCE_M2), Winner::Side0).await;
    assert_eq!(((s, o), n), (counted, 1), "observe");
    tx.rollback().await.unwrap();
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
    use super::bot_plan_tests::{input, side};
    let table = super::bot_strength::table();
    let lobbies = [
        ("1 human + 4 bots vs 5 bots", input(99, side(PlanSide::Hsd, &[("Vitzh", 1500.0)], 4, 1), side(PlanSide::Prf, &[], 5, 10))),
        ("1 + 4 vs 1 + 4", input(99, side(PlanSide::Hsd, &[("Vitzh", 1500.0)], 4, 1), side(PlanSide::Prf, &[("Decider", 1400.0)], 4, 10))),
        ("1 + 2 vs 3 bots", input(99, side(PlanSide::Hsd, &[("Vitzh", 1500.0)], 2, 1), side(PlanSide::Prf, &[], 3, 10))),
    ];
    for (name, inp) in lobbies {
        let id = Uuid::from_u64_pair(0x5977, 0xB);
        let _ = bot_plan::compute_plan(&inp, table, id).unwrap();
        let n = 20u32;
        let t = std::time::Instant::now();
        for i in 0..n {
            let _ = bot_plan::compute_plan(&inp, table, Uuid::from_u64_pair(0x5977, u64::from(i) + 1)).unwrap();
        }
        let per = t.elapsed() / n;
        println!("W977B compute_plan {name}: {per:?} per plan ({n} runs)");
    }
}
