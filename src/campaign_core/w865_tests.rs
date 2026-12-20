// SPDX-License-Identifier: AGPL-3.0-only
//! W865 (integration 3b): W852 on integration 3, the measured combat values
//! of W853, the VT choice without unneeded Gen 3, and the open points of
//! W862 (rules only with the pairing, kills bounded). Synthetic data only;
//! database tests as in `tests.rs`.
//!
//! 1. Claims from bot battles with the battle bound by its plan:
//!    `db_w865_claims_from_a_planned_bot_battle_beside_a_human_battle`.
//! 2. Combat values: `w865_start_values_*`, `w865_vt_combat_section_*`,
//!    `w865_tracking_*`, `db_w865_tracking_with_the_elo`.
//! 3. VT choice: `w865_no_gen3_*`, `w865_choice_is_the_oracle`,
//!    `w865_vt_tolerance_*`, `bot_vt_table_of_the_concept_w865`.
//! 4a. `w865_rules_need_paired_results`.
//! 4b. `w865_kills_*`, `db_w865_pay_bound_with_bounded_kills`.

use super::{
    battle::{self, Enemy, SettledPilot},
    battle_tests::{checks_on, own_round},
    bot_plan::*,
    bot_plan_tests::{catalog, input, name, pid, side, vt, vts_case_with, w852_table},
    bot_result::{self, BotRules},
    bot_result_tests::{bot_report, identity, report as report_on, rules, stats as bot_stats, store_plan, uid},
    bot_strength::{PLAN_TOLERANCE_PP_MAX, StrengthTable, table, win_chance},
    checks::{self, Mode, Modes, ServerChecks},
    economy,
    rating::{self, Outcome, RatedBattle, RatedSide},
    takt,
    tests::{core_pool, test_pool},
    vt_combat::{self, CombatValues, VtCombatConfig, shrink, track},
};
use crate::{client::Faction, core_api::ext::Winner};
use chrono::{DateTime, Duration, TimeZone, Utc};
use sqlx::{Acquire, PgConnection};
use std::collections::HashMap;
use uuid::Uuid;

/// A fixed time far from today.
fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 6, 7, 6, 0, 0).unwrap()
}

// ---- 1. Claims from bot battles, battle bound by the plan ------------------------

/// W852 counts the battles against a bot party for the claims, W862 binds a
/// bot result to its battle by the plan. Both hold together: a host alone
/// with bots and a 1 against 1 of other humans on the same map at the same
/// time stay two battles, and the host's bot battle and the humans' battle
/// each count once for the claims of their pilots.
#[tokio::test]
async fn db_w865_claims_from_a_planned_bot_battle_beside_a_human_battle() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let (host, h, r) = (uid(), uid(), uid());
    let key = (round, 2, 1);
    let (wire, plan) = store_plan(c, host, key, sides, 0, [2, 3], t0()).await;
    let now = t0() + Duration::minutes(10);
    report_on(c, key, h, "hsd", "user_points", bot_stats(true, 1), now - Duration::seconds(30)).await;
    report_on(c, key, h, "hsd", "mission_points", vec![60], now - Duration::seconds(30)).await;
    let res = bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, 1, Winner::Side0), now, &BotRules::default()).await;
    assert!(res.unwrap().is_ok());
    report_on(c, key, host, "hsd", "user_points", bot_stats(true, 1), now).await;
    report_on(c, key, host, "hsd", "mission_points", vec![60], now).await;
    report_on(c, key, r, "prf", "user_points", bot_stats(false, 0), now + Duration::seconds(20)).await;
    battle::settle_due_on(c, &cfg, now + Duration::seconds(20 + takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();

    let battles: Vec<(Option<Uuid>, String, bool)> =
        sqlx::query_as("SELECT plan_id, outcome, bot_only FROM battle WHERE round = $1 ORDER BY battle_id").bind(round).fetch_all(&mut *c).await.unwrap();
    assert_eq!(battles.len(), 2, "{battles:?}");
    assert!(battles.contains(&(Some(plan.plan_id), "scored".to_owned(), true)), "{battles:?}");
    assert!(battles.contains(&(None, "scored".to_owned(), false)), "{battles:?}");
    let mut claims: Vec<(Uuid, u8, u32)> =
        economy::claim_battles_by_pilot(c, round, 2).await.unwrap().into_iter().map(|x| (x.0, x.1 as u8, x.2)).collect();
    claims.sort();
    let mut want = vec![(host, Faction::Hsd as u8, 1), (h, Faction::Hsd as u8, 1), (r, Faction::Prf as u8, 1)];
    want.sort();
    assert_eq!(claims, want, "each pilot once, the host by his bot battle");
    // The active pilots stay with the scored battles against humans (W852).
    let mut active: Vec<Uuid> = economy::rated_battles_by_pilot(c, round, 2).await.unwrap().into_iter().map(|x| x.0).collect();
    active.sort();
    let mut humans = vec![h, r];
    humans.sort();
    assert_eq!(active, humans);
    tx.rollback().await.unwrap();
}

// ---- 2. Measured combat values (W853) --------------------------------------------

fn cv() -> &'static VtCombatConfig {
    table().vt_combat.as_ref().expect("[vt_combat]")
}

/// The shrinkage: a measured value moves to the prior mean by its sd.
#[test]
fn w865_shrink_formula() {
    // sd 0: the reference keeps its value.
    assert_eq!(shrink(-165.0, 190_800.0, 0.0, 0.0), (0.0, 0.0));
    // Equal prior and measurement variance: half way, sd / sqrt(2).
    let (m, s) = shrink(100.0, 400.0 * 400.0, 300.0, 400.0);
    assert_eq!(m, 200.0);
    assert!((s - 400.0 / 2f64.sqrt()).abs() < 1e-9);
    // A very uncertain measurement stays near the prior, a sure one near itself.
    assert!((shrink(0.0, 1.0e4, 1000.0, 1.0e4).0 - 0.0).abs() < 1.0);
    assert!((shrink(0.0, 1.0e8, 1000.0, 1.0).0 - 1000.0).abs() < 1e-3);
}

/// The built-in start values: W853's measurement shrunk to its generation
/// (prior_tau 420; Gen 1 +11 +- 131, Gen 2 -165 +- 120, Gen 3 +76 +- 275),
/// capped at +-600. The examples of the table's comment come out exactly.
#[test]
fn w865_start_values_of_the_built_in_table() {
    let c = cv();
    assert_eq!(c.version, "w853-w865-2026-12-12");
    let prior = |g: u8| match g {
        1 => (11.0, 131.0),
        2 => (-165.0, 120.0),
        _ => (76.0, 275.0),
    };
    // (name, W853 value, sd, generation, start value to 0.01)
    let rows: [(&str, f64, f64, u8, f64); 9] = [
        ("Maelstrom", 1512.0, 566.0, 2, 460.98),
        ("Prominence M2", 783.0, 455.0, 2, 289.67),
        ("Quasar", 718.0, 492.0, 3, 403.47),
        ("Colt", 456.0, 316.0, 1, 304.56),
        ("Decider Volcanic", 601.0, 459.0, 1, 293.51),
        ("Blade", -519.0, 302.0, 2, -404.51),
        ("Scare Face II", -931.0, 434.0, 2, -550.47),
        ("Behemoth", 700.0, 693.0, 2, 80.95),
        ("m-Vitzh", -226.0, 386.0, 1, -122.92),
    ];
    for (n, x, sd, g, want) in rows {
        let (mu, gsd) = prior(g);
        let p = 420.0f64 * 420.0 + gsd * gsd;
        let (m, s) = shrink(mu, p, x, sd);
        let t = usize::from(vt(n));
        assert_eq!(c.seeds[t], m, "{n}");
        assert_eq!(c.sds[t], s, "{n}");
        assert_eq!((m * 100.0).round() / 100.0, want, "{n}");
    }
    // Vitzh is the reference: 0, no uncertainty, never moves.
    assert_eq!((c.seeds[0], c.sds[0], c.rate_of(0)), (0.0, 0.0, 0.0));
    // The cap: Sheepdog measured -942 +- 353 shrinks to -635.03, capped at -600.
    let (m, _) = shrink(-165.0, 420.0 * 420.0 + 120.0 * 120.0, -942.0, 353.0);
    assert_eq!((m * 100.0).round() / 100.0, -635.03);
    assert_eq!(c.seeds[usize::from(vt("Sheepdog"))], -600.0);
    assert!(c.seeds.iter().all(|v| v.abs() <= 600.0));
    // Not measured (bots never fly them): the generation mean with the prior sd.
    for t in [16u16, 17, 18, 28] {
        assert_eq!(c.seeds[usize::from(t)], -165.0, "Jaralaccs {t}");
        assert_eq!(c.sds[usize::from(t)], (420.0f64 * 420.0 + 120.0 * 120.0).sqrt());
    }
    for t in [3u16, 29] {
        assert_eq!(c.seeds[usize::from(t)], 76.0, "round prize {t}");
        assert_eq!(c.sds[usize::from(t)], (420.0f64 * 420.0 + 275.0 * 275.0).sqrt());
    }
    assert_eq!((c.seeds[4], c.sds[4]), (0.0, 0.0), "type 4 is unused");
    // Cheap and strong beat dear and weak (the user's "efficient models").
    let s = |n: &str| c.seeds[usize::from(vt(n))];
    assert!(s("Decider Volcanic") > s("Prominence M3") && s("Vortex") > s("Regal Dress N"));
}

#[test]
fn w865_vt_combat_section_is_checked() {
    let base = "version = \"v\"\nrate = 8\nmax_drift = 400\ngen1 = 0\ngen2_weak = -1\ngen2_strong = 1\ngen3 = 2\njar_n = 0\njar_claim = 1\nprize = 2\n";
    let parse = |extra: &str| VtCombatConfig::parse(&format!("{base}{extra}").parse::<toml::Table>().unwrap());
    // W852 format: no sd, every type at `rate`, cap 2000.
    let old = parse("").unwrap();
    assert_eq!((old.rate_sd_ref, old.cap, old.sds), (None, vt_combat::VALUE_MAX, [0.0; vt_combat::VT_SLOTS]));
    assert!((0..32).all(|t| old.rate_of(t) == 8.0));
    // W865 format.
    let new = parse("prior_tau = 300\ngen3_sd = 400\nrate_sd_ref = 250\ncap = 100\nmeasured = [[15, 900, 300], [0, 0, 0]]\n").unwrap();
    let (m, s) = shrink(2.0, 300.0 * 300.0 + 400.0 * 400.0, 900.0, 300.0);
    assert_eq!((new.seeds[15], new.sds[15]), (m.min(100.0), s));
    assert_eq!(new.seeds[15], 100.0, "capped");
    assert_eq!(new.sds[19], 500.0, "unmeasured Gen 3: sqrt(300^2 + 400^2)");
    assert_eq!(new.sds[6], 300.0, "class sd 0: prior_tau");
    assert_eq!(new.rate_of(19), 8.0 * 500.0 / 250.0);
    assert_eq!(new.rate_of(0), 0.0, "measured with sd 0");
    for (extra, why) in [
        ("measured = [[15, 900, 300]]\n", "measured without prior_tau"),
        ("prior_tau = 300\nmeasured = [[15, 900]]\n", "row without sd"),
        ("prior_tau = 300\nmeasured = [[15, 900, -1]]\n", "negative sd"),
        ("prior_tau = 300\nmeasured = [[4, 900, 10]]\n", "unused type"),
        ("prior_tau = 300\nmeasured = [[15, 2001, 10]]\n", "value beyond 2000"),
        ("prior_tau = 300\ntypes = [[15, 1]]\nmeasured = [[15, 900, 10]]\n", "type named twice"),
        ("rate_sd_ref = 300\n", "rate_sd_ref without prior_tau"),
        ("prior_tau = 0\n", "prior_tau 0"),
        ("cap = 0\n", "cap 0"),
        ("cap = 2001\n", "cap beyond 2000"),
        ("gen1_sd = -1\n", "negative class sd"),
    ] {
        assert!(parse(extra).is_err(), "{why}");
    }
}

/// Uncertain types follow faster (rate x sd / rate_sd_ref), still damped,
/// within max_drift of the start value and within the cap; deterministic.
#[test]
fn w865_tracking_by_uncertainty() {
    let c = cv();
    let v = CombatValues::seeds(c);
    let (colt, behemoth, vitzh) = (vt("Colt"), vt("Behemoth"), 0u16);
    assert_eq!(c.rate_of(colt), 8.0 * c.sds[usize::from(colt)] / 300.0);
    assert!(c.rate_of(behemoth) > c.rate_of(colt), "Behemoth +-693 measured follows faster than Colt +-316");
    assert!((0..32u16).all(|t| c.rate_of(t) <= vt_combat::RATE_MAX));
    // An even battle, side 0 (Vitzh + Colt + Behemoth) wins: each type by its rate x 0.5 / 3.
    let steps = track(c, &v, [&[vitzh, colt, behemoth], &[7, 7, 7]], [3, 3], 0.5, Outcome::Won(0));
    let step = |t: u16| steps.iter().find(|s| s.vt_type == t).map(|s| s.after - s.before).unwrap();
    assert_eq!(step(vitzh), 0.0, "the reference stays 0");
    assert!((step(colt) - c.rate_of(colt) * 0.5 / 3.0).abs() < 1e-12);
    assert!((step(behemoth) - c.rate_of(behemoth) * 0.5 / 3.0).abs() < 1e-12);
    assert!((step(7) + c.rate_of(7) * 0.5).abs() < 1e-12, "three Decider lose: 3 shares");
    // Capped: Sheepdog starts at the cap -600 and loses: it stays at -600.
    let sheep = vt("Sheepdog");
    let s = track(c, &v, [&[sheep], &[0]], [1, 1], 0.5, Outcome::Won(1));
    assert_eq!(s.iter().find(|x| x.vt_type == sheep).unwrap().after, -600.0);
    // Within max_drift of the start value.
    let mut far = v.clone();
    far.values[usize::from(colt)] = c.seeds[usize::from(colt)] + 399.0;
    let s = track(c, &far, [&[colt], &[0]], [1, 1], 0.0, Outcome::Won(0));
    assert_eq!(s.iter().find(|x| x.vt_type == colt).unwrap().after, (c.seeds[usize::from(colt)] + 400.0).min(600.0));
    // Deterministic: the same battles give the same bits.
    let run = || {
        let mut x = CombatValues::seeds(c);
        for i in 0..400u32 {
            let a: Vec<u16> = vec![[0, 27, 22, 15, 6][(i % 5) as usize], 0, 31];
            let b: Vec<u16> = vec![7, [11, 24, 20][(i % 3) as usize]];
            let e = 0.3 + f64::from(i % 7) / 10.0;
            let o = if i % 3 == 0 { Outcome::Won(1) } else { Outcome::Won(0) };
            for s in track(c, &x, [&a, &b], [3, 3], e, o) {
                x.values[usize::from(s.vt_type)] = s.after;
            }
        }
        x
    };
    let (a, b) = (run(), run());
    assert_eq!(a.values.map(f64::to_bits), b.values.map(f64::to_bits));
    assert_eq!(a.values[0], 0.0);
    assert!(a.values.iter().zip(c.seeds.iter()).all(|(x, s)| (x - s).abs() <= 400.0 + 1e-9 && x.abs() <= 600.0));
}

/// The Elo transaction tracks the measured values with the rate per type.
#[tokio::test]
async fn db_w865_tracking_with_the_elo() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let version = format!("w865-test-{}", uid().simple());
    let mut t = table().clone();
    t.vt_combat.as_mut().unwrap().version = version.clone();
    let cfgv = t.vt_combat.clone().unwrap();
    let me = uid();
    let you = uid();
    for p in [me, you] {
        sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(p).execute(&core).await.unwrap();
    }
    let (hi, lo) = me.as_u64_pair();
    let battle_id = (((hi & 0xFFFF_FFFF) << 12) | ((lo & 0xFF) << 4)) as i64 + 1;
    let side = |humans: Vec<Uuid>, bots: u8, types: Vec<u16>| RatedSide { humans, bots, bot_strength: (bots > 0).then_some(100), vt_sum: 0, vt_types: types };
    let b = RatedBattle {
        battle_id,
        fought_at: t0(),
        plan_id: None,
        sides: [side(vec![me], 2, vec![0, 27, 27]), side(vec![you], 2, vec![15, 15, 7])],
        outcome: Outcome::Won(0),
        human_paired: true,
    };
    let e0 = rating::battle_expectation(&t, &b, &HashMap::new(), None);
    assert!(matches!(rating::apply_rated_battle(&core, &t, &b).await.unwrap(), rating::Applied::Rated(_)));
    let seeds = CombatValues::seeds(&cfgv);
    let want = vt_combat::bound_turn(&cfgv, &seeds, track(&cfgv, &seeds, [&[0, 27, 27], &[7, 15, 15]], [3, 3], e0, Outcome::Won(0)));
    let mut conn = core.acquire().await.unwrap();
    let after = vt_combat::load_values(&mut conn, &cfgv).await.unwrap();
    for s in &want {
        assert_eq!(after.get(s.vt_type), s.after, "type {}", s.vt_type);
    }
    assert_eq!(after.get(0), 0.0, "Vitzh stays 0");
    assert!(after.get(27) > cfgv.seeds[27] && after.get(15) < cfgv.seeds[15]);
}

// ---- 3. VT choice without unneeded Gen 3 -------------------------------------------

fn gen3(p: &BotPlan) -> usize {
    p.sides.iter().flat_map(|s| s.bot_vts.iter()).filter(|&&t| vt_data(t).unwrap().generation == 3).count()
}

fn names(p: &BotPlan, i: usize) -> Vec<String> {
    p.sides[i].bot_vts.iter().map(|&t| name(t)).collect()
}

/// The example of W852: three players with Elo 1 550 (HSD, Vitzh) without
/// bots of their own against three PRF bots. With the W852 rule a Quasar
/// came because two Prominence M2 stayed at 48.7 / 51.2 %; with the VT
/// tolerance (2 pp) no Gen 3 comes, in the W852 table and in the built-in one.
#[test]
fn w865_no_gen3_for_three_players_at_1550() {
    let lobby = input(8, side(PlanSide::Hsd, &[("Vitzh", 1550.0); 3], 0, 1), side(PlanSide::Prf, &[], 3, 10));
    let before = compute_plan(&lobby, w852_table(), pid(1)).unwrap();
    assert_eq!(gen3(&before), 1, "W852 rule: {:?}", names(&before, 1));
    assert!(names(&before, 1).contains(&"Quasar".to_owned()));
    let wide = StrengthTable { vt_tolerance_pp: 2.0, ..w852_table().clone() };
    for (t, what) in [(&wide, "W852 values"), (table(), "W853 values")] {
        for id in 0..8 {
            let p = compute_plan(&lobby, t, pid(id)).unwrap();
            assert_eq!(gen3(&p), 0, "{what}: {:?}", names(&p, 1));
            assert!((p.win_chance - 0.5).abs() * 100.0 <= 2.0 + 1e-9, "{what}: {}", p.win_chance);
        }
    }
    // W852 values with the tolerance: two Prominence M2 at 51.2 % instead of a Quasar.
    let p = compute_plan(&lobby, &wide, pid(1)).unwrap();
    assert_eq!(names(&p, 1).iter().filter(|n| *n == "Prominence M2").count(), 2, "{:?}", names(&p, 1));
    assert!((p.win_chance * 100.0 - 51.19).abs() < 0.01, "{}", p.win_chance);
    // Built-in table: cheap bots reach 50 % within the plan tolerance (50.21 %).
    let p = compute_plan(&lobby, table(), pid(1)).unwrap();
    assert!((p.win_chance - 0.5).abs() * 100.0 <= table().plan_tolerance_pp + 1e-9, "{}", p.win_chance);
    // A Gen 3 still comes when nothing else comes within 2 pp: 3 x 1 800.
    let strong = input(8, side(PlanSide::Hsd, &[("Vitzh", 1800.0); 3], 0, 1), side(PlanSide::Prf, &[], 3, 10));
    let p = compute_plan(&strong, table(), pid(1)).unwrap();
    assert_eq!(gen3(&p), 1, "{:?}", names(&p, 1));
}

#[test]
fn w865_vt_tolerance_of_the_table() {
    let t = table();
    assert_eq!((t.plan_tolerance_pp, t.vt_tolerance_pp), (0.5, 2.0));
    let base = "version = \"v1\"\nbase = 1000\npoints = [[0, 0], [300, 400]]\n";
    let parse = |extra: &str| StrengthTable::parse(&format!("{base}{extra}"));
    assert_eq!(parse("").unwrap().vt_tolerance_pp, 0.5, "missing: the plan tolerance (W852 rule)");
    assert_eq!(parse("plan_tolerance_pp = 1\n").unwrap().vt_tolerance_pp, 1.0);
    assert_eq!(parse("vt_tolerance_pp = 2\n").unwrap().vt_tolerance_pp, 2.0);
    assert!(parse("vt_tolerance_pp = 0.4\n").is_err(), "below the plan tolerance");
    assert!(parse(&format!("vt_tolerance_pp = {}\n", PLAN_TOLERANCE_PP_MAX + 0.1)).is_err());
    assert!(parse("vt_tolerance_pp = \"2\"\n").is_err());
    assert!(parse("vt_tolerance_pp = nan\n").is_err());
}

/// Every multiset of `n` VTs from `cands`.
fn lineups(cands: &[VtData], n: usize) -> Vec<Vec<VtData>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for (i, v) in cands.iter().enumerate() {
        for mut rest in lineups(&cands[i..], n - 1) {
            rest.insert(0, *v);
            out.push(rest);
        }
    }
    out
}

fn beyond(p: f64, tol: f64) -> i64 {
    (((p - 0.5).abs() * 100.0 - tol).max(0.0) * 10.0).round() as i64
}

/// Independent check (brute force over every pair of lineups and the whole
/// strength grid): the smallest (distance beyond the VT tolerance, Gen-3
/// bots, distance beyond the plan tolerance, bot value sum).
fn oracle(inp: &PlanInput, t: &StrengthTable) -> (i64, u32, i64, i32) {
    let values = t.combat_seeds().expect("combat values");
    let req = &inp.request;
    let vet = t.veteran();
    let elo = |s: &PlanSideRequest| -> Vec<f64> { s.humans.iter().map(|h| (inp.elo.get(&h.player_id).copied().unwrap_or(vet) * 1000.0).round() / 1000.0).collect() };
    let size = req.sides.iter().map(|s| s.humans.len() + usize::from(s.bot_slots)).sum::<usize>() as f64 / 2.0;
    let per_side: Vec<Vec<(u32, i32, f64)>> = req
        .sides
        .iter()
        .map(|s| {
            lineups(&candidates(&inp.catalog, s.side, req.turn), usize::from(s.bot_slots))
                .into_iter()
                .map(|l| {
                    let all: Vec<u16> = s.humans.iter().map(|h| h.vt_type).chain(l.iter().map(|v| v.vt_type)).collect();
                    (l.iter().filter(|v| v.generation == 3).count() as u32, l.iter().map(|v| v.value).sum(), values.sum(&all))
                })
                .collect()
        })
        .collect();
    let (ea, eb) = (elo(&req.sides[0]), elo(&req.sides[1]));
    // W978: a bot side facing players starts at the table's minimum.
    let grid = |i: usize| -> Vec<f64> {
        let floor = if req.sides[1 - i].humans.is_empty() { 0 } else { t.min_strength_vs_humans };
        if req.sides[i].bot_slots == 0 { vec![0.0] } else { StrengthTable::grid().filter(|&s| s >= floor).map(|s| t.elo(s)).collect() }
    };
    let mut best = (i64::MAX, u32::MAX, i64::MAX, i32::MAX);
    for a in &per_side[0] {
        for b in &per_side[1] {
            let x = (a.2 - b.2) / size;
            let mut off = (i64::MAX, i64::MAX);
            for x0 in grid(0) {
                for x1 in grid(1) {
                    let d = rating::team_strength(&ea, req.sides[0].bot_slots, x0) - rating::team_strength(&eb, req.sides[1].bot_slots, x1);
                    let p = win_chance(d + x);
                    off = off.min((beyond(p, t.vt_tolerance_pp), beyond(p, t.plan_tolerance_pp)));
                }
            }
            best = best.min((off.0, a.0 + b.0, off.1, a.1 + b.1));
        }
    }
    best
}

fn plan_key(p: &BotPlan, t: &StrengthTable) -> (i64, u32, i64, i32) {
    let bots = p.sides.iter().flat_map(|s| s.bot_vts.iter()).map(|&x| vt_data(x).unwrap());
    let g3 = bots.clone().filter(|v| v.generation == 3).count() as u32;
    (beyond(p.win_chance, t.vt_tolerance_pp), g3, beyond(p.win_chance, t.plan_tolerance_pp), bots.map(|v| v.value).sum())
}

/// SplitMix64 for the random lobbies (fixed seed).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// The plan is the brute-force minimum of (beyond 2 pp, Gen 3, beyond 0.5 pp,
/// value sum) in fixed and random lobbies, with the built-in table and with
/// the W852 values plus the VT tolerance. So a Gen 3 comes only when no
/// lineup with fewer Gen 3 comes within 2 pp.
#[test]
fn w865_choice_is_the_oracle() {
    use PlanSide::*;
    let mut lobbies: Vec<PlanInput> = [1450.0, 1550.0, 1600.0, 1680.0, 1720.0, 1800.0]
        .iter()
        .map(|&e| input(8, side(Hsd, &[("Vitzh", e); 3], 0, 1), side(Prf, &[], 3, 10)))
        .collect();
    lobbies.push(input(8, side(Prf, &[("Falchion", 1700.0); 3], 0, 1), side(Hsd, &[], 3, 10)));
    lobbies.push(input(6, side(Prf, &[("Blade", 1379.0), ("Prominence M1", 1379.0)], 1, 1), side(Hsd, &[("Garpike", 1379.0)], 2, 10)));
    let mut rng = Rng(0x865);
    let cat = catalog();
    for _ in 0..24 {
        let turn = 1 + rng.below(8) as u16;
        let pairs: Vec<(PlanSide, PlanSide)> = if turn >= 3 { vec![(Hsd, Prf), (Prf, Hsd), (Rb, Hsd), (Prf, Rb)] } else { vec![(Hsd, Prf), (Prf, Hsd)] };
        let (a, b) = pairs[rng.below(pairs.len())];
        let humans = |s: PlanSide, n: usize, rng: &mut Rng| -> Vec<(String, f64)> {
            let own: Vec<u16> = cat.iter().filter(|c| c.side == s && c.release_turn <= turn).map(|c| c.vt_type).filter(|t| !ROUND_PRIZES.contains(t)).collect();
            (0..n).map(|_| (name(own[rng.below(own.len())]), 1100.0 + rng.below(81) as f64 * 10.0)).collect()
        };
        let na = 1 + rng.below(3);
        let nb = rng.below(3);
        let (ha, hb) = (humans(a, na, &mut rng), humans(b, nb, &mut rng));
        let ra: Vec<(&str, f64)> = ha.iter().map(|(n, e)| (n.as_str(), *e)).collect();
        let rb: Vec<(&str, f64)> = hb.iter().map(|(n, e)| (n.as_str(), *e)).collect();
        let size = 3 + rng.below(2);
        lobbies.push(input(turn, side(a, &ra, (size - na) as u8, 1), side(b, &rb, (size - nb) as u8, 10)));
    }
    let wide = StrengthTable { vt_tolerance_pp: 2.0, ..w852_table().clone() };
    for (n, inp) in lobbies.iter().enumerate() {
        for (t, what) in [(table(), "built-in"), (&wide, "W852 values + VT tolerance")] {
            let p = compute_plan(inp, t, pid(n as u64)).unwrap();
            assert_eq!(plan_key(&p, t), oracle(inp, t), "lobby {n} ({what})");
        }
    }
}

/// The lobbies of the concept's §2.1 table with the measured values (W865),
/// equal weights: cheap, strong Gen 1 (Decider Volcanic, Vortex, Colt) fly
/// almost everywhere, no Gen 3, every row within the plan tolerance.
#[test]
fn bot_vt_table_of_the_concept_w865() {
    use PlanSide::*;
    type Row<'a> = (u16, (PlanSide, &'a [&'a str], u8), (PlanSide, &'a [&'a str], u8), &'a [&'a str], &'a [&'a str], (u16, u16), f64);
    let rows: [Row; 7] = [
        (8, (Hsd, &["Vitzh"], 2), (Prf, &[], 3), &["Vitzh", "Vortex"], &["Decider Volcanic"; 3], (140, 70), 50.30),
        (8, (Prf, &["Quasar"], 2), (Hsd, &[], 3), &["Decider Volcanic"; 2], &["Vortex"; 3], (90, 140), 49.58),
        (8, (Hsd, &["Vitzh"], 2), (Prf, &["Quasar"], 2), &["Vortex"; 2], &["Decider Volcanic"; 2], (270, 70), 49.50),
        (6, (Prf, &["Blade", "Prominence M1"], 1), (Hsd, &["Garpike"], 2), &["Decider Volcanic"], &["Vitzh", "Vortex"], (120, 100), 49.50),
        (7, (Rb, &["Colt"], 2), (Hsd, &["Regal Dress N"], 2), &["Colt"; 2], &["Vortex"; 2], (50, 140), 50.15),
        (5, (Prf, &["Jaralaccs N"], 2), (Hsd, &["Maelstrom", "Scare Face II"], 1), &["Decider Volcanic"; 2], &["Vortex"], (80, 130), 50.08),
        (1, (Hsd, &["Vitzh", "Vortex"], 1), (Prf, &["Falchion"], 2), &["Vitzh"], &["Falchion"; 2], (40, 290), 50.52),
    ];
    // W978: the rows of W865 without the minimum strength against players
    // (the built-in table has 100; checked after the rows).
    let w865_rule = StrengthTable { min_strength_vs_humans: 0, ..table().clone() };
    for (n, (turn, a, b, bots_a, bots_b, strengths, pct)) in rows.into_iter().enumerate() {
        let p = vts_case_with(&w865_rule, turn, a, b, pid(1));
        let sorted = |i: usize| {
            let mut v = names(&p, i);
            v.sort();
            v
        };
        let want = |w: &[&str]| {
            let mut v: Vec<String> = w.iter().map(|s| s.to_string()).collect();
            v.sort();
            v
        };
        assert_eq!((sorted(0), sorted(1)), (want(bots_a), want(bots_b)), "row {}", n + 1);
        assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (Some(strengths.0), Some(strengths.1)), "row {}", n + 1);
        assert!((p.win_chance * 100.0 - pct).abs() < 0.005, "row {}: {}", n + 1, p.win_chance);
        assert_eq!(gen3(&p), 0, "row {}", n + 1);
        // The value sums of the table (players + bots).
        let sum = |i: usize, humans: &[&str]| humans.iter().map(|h| vt_data(vt(h)).unwrap().value).sum::<i32>() + p.sides[i].bot_vts.iter().map(|&t| vt_data(t).unwrap().value).sum::<i32>();
        assert_eq!((p.sides[0].vt_sum, p.sides[1].vt_sum), (sum(0, a.1), sum(1, b.1)), "row {}", n + 1);
    }
    // W978, built-in table: no bot side facing players below 100; still no Gen 3.
    for (n, (turn, a, b, ..)) in rows.into_iter().enumerate() {
        let p = vts_case_with(table(), turn, a, b, pid(1));
        assert!(p.sides[1].bot_strength.unwrap() >= 100, "row {}: {p:?}", n + 1);
        if !b.1.is_empty() {
            assert!(p.sides[0].bot_strength.unwrap() >= 100, "row {}: {p:?}", n + 1);
        }
        assert_eq!(gen3(&p), 0, "row {}", n + 1);
    }
}

// ---- 4a. Campaign rules only with the pairing ----------------------------------------

#[test]
fn w865_rules_need_paired_results() {
    let parse = |s: &str| ServerChecks::from_toml(&s.parse::<toml::Table>().unwrap());
    for (cfg, why) in [
        ("[campaign]\nsteelbound_rules = true\n", "rules without [server_checks]"),
        ("[campaign]\nsteelbound_rules = true\n[server_checks]\nmode = \"observe\"\n", "rules without paired_results"),
        ("[campaign]\nsteelbound_rules = true\n[server_checks]\npaired_results = false\n", "paired_results = false"),
    ] {
        let err = parse(cfg).unwrap_err();
        assert!(err.contains("paired_results"), "{why}: {err}");
    }
    let ok = parse("[campaign]\nsteelbound_rules = true\n[server_checks]\npaired_results = true\n").unwrap();
    assert!(ok.rules.enabled && ok.paired_results);
    // Without the rules nothing changes (upstream, a running season).
    assert!(!parse("[campaign]\n").unwrap().paired_results);
    assert!(parse("[campaign]\nsteelbound_rules = false\n[server_checks]\nmode = \"enforce\"\n").is_ok());
    // The complete example of the rules has the pairing.
    let example: toml::Table = include_str!("../../deploy/config/steelbound-rules.toml.example").parse().unwrap();
    assert!(ServerChecks::from_toml(&example).is_ok());
}

// ---- 4b. Kills bounded by the opponents and the time ----------------------------------

fn settled(kills: i64, enemies: &[(&[i16], i64)], unseen: i64, secs: Option<i64>) -> SettledPilot {
    SettledPilot {
        player_id: Uuid::nil(),
        won: Some(true),
        points: super::battle_tests::stats(true, kills, 0),
        own_vt: Some(0),
        enemies: enemies.iter().map(|(v, l)| Enemy { vts: v.to_vec(), lives: *l }).collect(),
        unseen_opponents: unseen,
        fought_secs: secs,
    }
}

#[test]
fn w865_kills_bounded_by_the_opponents_and_the_time() {
    assert_eq!((checks::LIFE_SECS_MIN, checks::FOUGHT_SECS_MAX, checks::OPPONENTS_MAX), (30, 7_200, 5));
    // A planned battle (no unseen opponent), three bots with 3 lives each:
    // at most 9 kills after 10 minutes (each bot 1 + 600 / 30 = 21 by time).
    assert_eq!(checks::kills_max(&settled(5_000, &[(&[0], 3), (&[0], 3), (&[0], 3)], 0, Some(600))), 9);
    // After 40 seconds a bot can have lost at most 2 VTs (1 + 40 / 30).
    assert_eq!(checks::kills_max(&settled(5_000, &[(&[0], 3), (&[0], 3), (&[0], 3)], 0, Some(40))), 6);
    // Reported losses of 1 000 do not lift it beyond the time.
    assert_eq!(checks::kills_max(&settled(5_000, &[(&[0], 1_000)], 0, Some(300))), 11);
    // Without a plan: 1 known opponent + 4 free places of the other side by time.
    assert_eq!(checks::kills_max(&settled(5_000, &[(&[0, 0], 2)], 4, Some(90))), 2 + 4 * 4);
    // No sortie time: the sortie window (120 min).
    assert_eq!(checks::kills_max(&settled(5_000, &[(&[0], 1)], 0, None)), 1);
    assert_eq!(checks::kills_max(&settled(5_000, &[(&[0], 500)], 0, None)), 241);
    assert_eq!(checks::lives_by_time(&settled(0, &[], 0, Some(-5))), 1, "a clock skew is no life");

    // The pay bound: the absurd report counts with the bound, the honest one in full.
    let c = checks_on(Mode::Enforce);
    let bots = [(&[0i16][..], 3), (&[0][..], 3), (&[0][..], 3)];
    let capped = checks::mission_pay_max(&c, &settled(5_000, &bots, 0, Some(600))).unwrap();
    let honest = checks::mission_pay_max(&c, &settled(9, &bots, 0, Some(600))).unwrap();
    assert_eq!(capped, honest);
    // (8 000 + 9 x 500 + 500 x (9 lives + 3 opponents)) x 1.5
    assert_eq!(honest, (8_000 + 9 * 500 + 500 * 12) * 3 / 2);
    // Before W865 the own report counted: 5 000 kills x 500.
    assert!(capped < (8_000 + 5_000 * 500 + 500 * 12) * 3 / 2);
}

/// No real game is cut: for honest battles (every kill is a lost life of an
/// opponent, at most one life per 30 s, every opponent reported or an unseen
/// place) the game's pay with the largest item stays within the bound.
#[test]
fn w865_kills_bound_keeps_honest_battles() {
    let c = checks_on(Mode::Enforce);
    let pay = |kills: i64, lost: &[i64]| -> i64 {
        // The game's pay: kills x 500 + damage share 500 per destroyed VT (Gen 1 against Gen 1), item 150 %.
        let t = 8_000 + kills * 500 + lost.iter().sum::<i64>() * 500;
        (t * 3 / 2).max(5_000)
    };
    // (case, kills, enemies (VTs, lives), unseen places, seconds, VTs lost by the opponents)
    let cases: [(&str, i64, Vec<(Vec<i16>, i64)>, i64, i64, Vec<i64>); 5] = [
        ("1 gegen 1, Gegner verliert 3 von 3 VTs in 10 min", 3, vec![(vec![0, 0, 0], 3)], 4, 600, vec![3]),
        ("Bot-Gefecht 1 gegen 3 Bots, je 2 Verluste", 6, vec![(vec![0], 3), (vec![0], 3), (vec![0], 3)], 0, 900, vec![2, 2, 2]),
        ("2 gegen 2, ein Gegner ohne Meldung mit 4 Verlusten in 5 min", 5, vec![(vec![0], 1)], 4, 300, vec![1, 4]),
        ("schnell: 2 Verluste in 61 s", 2, vec![(vec![0, 0], 2)], 4, 61, vec![2]),
        ("5 gegen 5, alle gemeldet, Pilot holt 10 Abschüsse", 10, vec![(vec![0, 0], 2); 5], 0, 1_800, vec![2; 5]),
    ];
    for (name, kills, enemies, unseen, secs, lost) in cases {
        let e: Vec<(&[i16], i64)> = enemies.iter().map(|(v, l)| (v.as_slice(), *l)).collect();
        let p = settled(kills, &e, unseen, Some(secs));
        assert!(kills <= checks::kills_max(&p), "{name}");
        let bound = checks::mission_pay_max(&c, &p).unwrap();
        // The unseen opponent's damage share is not part of the bound (W849); the kill is.
        let known_lost: Vec<i64> = lost.iter().take(enemies.len()).copied().collect();
        assert!(pay(kills, &known_lost) <= bound, "{name}: game {} > bound {bound}", pay(kills, &known_lost));
    }
}

/// The settlement hands the time and the unseen places to the pay check: a
/// host with two bots against three bots of his plan reports 5 kills 10 s
/// after his sortie (the result passes the cross-check: 5 + 2 bot kills, 6
/// bot losses + 1 own). By time a bot can have lost one VT, so 3 kills count.
#[tokio::test]
async fn db_w865_pay_bound_with_bounded_kills() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let mut cfg = ServerChecks { modes: Modes::all(Mode::Enforce), ..rules() };
    for t in [0i16, 1, 2, 7, 8, 9, 26, 27] {
        cfg.vt.insert(t, (10, 1));
    }
    let round = own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let host = uid();
    let key = (round, 2, 1);
    let (wire, plan) = store_plan(c, host, key, sides, 0, [2, 3], t0()).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 5000)").bind(host).execute(&mut *c).await.unwrap();
    let now = t0() + Duration::minutes(10);
    let res = bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, 1, Winner::Side0), now, &BotRules::default()).await;
    assert!(res.unwrap().is_ok());
    let mine = report_on(c, key, host, "hsd", "user_points", bot_stats(true, 5), now).await;
    report_on(c, key, host, "hsd", "mission_points", vec![60], now).await;
    sqlx::query(
        "INSERT INTO battle_vt (identity_id, player_id, faction, vt_type, vt_types, sortied_at, result_id)
         VALUES ($1, $1, 'hsd', 0, '{0}', $2, $3)",
    )
    .bind(host)
    .bind(now - Duration::seconds(10))
    .bind(mine)
    .execute(&mut *c)
    .await
    .unwrap();
    battle::settle_due_on(c, &cfg, now + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM bot_result WHERE plan_id = $1").bind(plan.plan_id).fetch_one(&mut *c).await.unwrap();
    assert_eq!(status, "counted");
    let bound: i64 = sqlx::query_scalar("SELECT bound FROM sp_account WHERE player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    // 3 enemy bots, each 2 losses reported (lives 3), by time 1 + 10 / 30 = 1:
    // (8 000 + 3 kills x 500 + 500 x (3 lives + 3 opponents)) x 1.5; before
    // W865 (8 000 + 5 x 500 + 500 x (9 + 3)) x 1.5 = 24 750.
    assert_eq!(bound, 5_000 + (8_000 + 3 * 500 + 500 * 6) * 3 / 2);
    tx.rollback().await.unwrap();
}
