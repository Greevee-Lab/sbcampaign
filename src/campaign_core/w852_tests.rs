// SPDX-License-Identifier: AGPL-3.0-only
//! W852 (user decisions 12.12.2026): combat value per VT type tracked like Elo,
//! the efficient bot VT choice, claims from bot battles, the faction of each
//! side in the plan. Synthetic data only; database tests as in `tests.rs`.

use super::{
    battle,
    bot_plan::*,
    // W865: the W852 tests pin the numbers of the W852 table (fixture).
    bot_plan_tests::{c_table, input, name, pid, side, vt, w852_table as table},
    bot_result::{self, BotRules},
    bot_result_tests::{account, bot_report, identity, report, rules, stats, store_plan, uid},
    bot_strength::{StrengthTable, win_chance},
    economy::{self, VtClass},
    rating::{self, Outcome, RatedBattle, RatedSide},
    supply::{self, Tier},
    takt,
    takt_tests::utc,
    tests::{core_pool, test_pool},
    vt_combat::{self, CombatValues, VT_SLOTS, VtCombatConfig, track, vt_class},
};
use crate::{client::Faction, core_api::ext::Winner};
use chrono::Duration;
use sqlx::{Acquire, PgConnection};
use std::collections::HashMap;
use uuid::Uuid;

// ---- Combat values: start values and configuration ---------------------------

/// The classes of `vt_class` are the ones of the shop catalog (K06,
/// `shop.class` in `sql/fork/base_0100_data.sql`).
#[test]
fn vt_class_is_the_class_of_the_shop() {
    let mut seen = 0;
    for f in super::bot_plan_tests::shop_rows() {
        let (Ok(t), Some(class)) = (f[0].parse::<u16>(), VtClass::from_db(&f[8])) else { continue };
        assert_eq!(vt_class(t), Some(class), "type {t}");
        seen += 1;
    }
    assert_eq!(seen, 31);
    assert_eq!(vt_class(4), None, "type 4 is unused");
    assert_eq!(vt_class(32), None);
}

/// The start values of the built-in table: the W828 lineup values x 5/4 (one
/// member of five), Gen 1 = 0; a weak Gen 2 is weaker than a Gen 1.
#[test]
fn start_values_of_the_built_in_table() {
    let cfg = table().vt_combat.clone().expect("[vt_combat]");
    let s = |t: &str| cfg.seeds[usize::from(vt(t))];
    for t in ["Vitzh", "Vortex", "Falchion", "Decider", "Decider Volcanic", "Colt"] {
        assert_eq!(s(t), 0.0, "{t}");
    }
    for t in ["Blade", "Prominence M1", "Scare Face II", "Yellow Jacket", "Rapier", "Maelstrom", "Sheepdog"] {
        assert_eq!(s(t), -458.75, "{t}");
    }
    for t in ["Prominence M2", "Prominence M3", "Garpike", "Siegeszug", "Behemoth"] {
        assert_eq!(s(t), 192.5, "{t}");
    }
    for t in ["Quasar", "Regal Dress N", "Regal Dress A"] {
        assert_eq!(s(t), 213.75, "{t}");
    }
    // The lineups of W828 (4 of the class + 1 Vitzh) give back the measured values.
    let lineup = |ts: [&str; 4]| (ts.iter().map(|t| s(t)).sum::<f64>() + s("Vitzh")) / 5.0;
    assert_eq!(lineup(["Blade", "Prominence M1", "Scare Face II", "Yellow Jacket"]), -367.0);
    assert_eq!(lineup(["Prominence M3", "Garpike", "Siegeszug", "Prominence M2"]), 154.0);
    assert_eq!(lineup(["Quasar", "Regal Dress N", "Regal Dress A", "Quasar"]), 171.0);
    assert!(s("Blade") < s("Vitzh") && s("Vitzh") < s("Garpike") && s("Garpike") < s("Quasar"));
}

#[test]
fn vt_combat_section_is_checked() {
    let base = "version = \"v\"\nrate = 8\nmax_drift = 400\ngen1 = 0\ngen2_weak = -1\ngen2_strong = 1\ngen3 = 2\njar_n = 0\njar_claim = 1\nprize = 2\n";
    let parse = |extra: &str| VtCombatConfig::parse(&format!("{base}{extra}").parse::<toml::Table>().unwrap());
    let cfg = parse("types = [[15, 250.5]]").unwrap();
    assert_eq!(cfg.seeds[15], 250.5, "a single type overrides its class");
    assert_eq!(cfg.seeds[19], 2.0);
    assert_eq!(cfg.seeds[4], 0.0);
    assert!(parse("types = [[4, 1]]").is_err(), "unused type");
    assert!(parse("types = [[15]]").is_err());
    let bad = |from: &str, to: &str| VtCombatConfig::parse(&base.replace(from, to).parse::<toml::Table>().unwrap()).is_err();
    assert!(bad("rate = 8", "rate = 51"));
    assert!(bad("rate = 8", "rate = -1"));
    assert!(bad("max_drift = 400", "max_drift = 1001"));
    assert!(bad("gen3 = 2", "gen3 = 2001"));
    assert!(bad("gen3 = 2\n", ""), "a class without a value");
    assert!(bad("version = \"v\"", "version = \"\""));
    // In the strength table: a broken section stops the start.
    let table_text = super::bot_strength::BUILTIN_TABLE.replace("rate = 8", "rate = 99");
    assert!(StrengthTable::parse(&table_text).is_err());
    // trim_end: a checkout with CRLF line ends leaves a lone "\r" before the section.
    let without = super::bot_strength::BUILTIN_TABLE.split("\n[vt_combat]").next().unwrap().trim_end().to_owned();
    assert_eq!(StrengthTable::parse(&without).unwrap().vt_combat, None, "without the section: the rule of W840");
}

// ---- Combat values: expectation and tracking ----------------------------------

fn cfg() -> VtCombatConfig {
    table().vt_combat.clone().unwrap()
}

/// With combat values the VT part of D is the combat difference per member,
/// not c x value: Vitzh + 2 Blade bots (value 80) are weaker than 3 Vitzh
/// (value 30).
#[test]
fn expectation_uses_combat_values() {
    let t = table();
    let v = CombatValues::seeds(&cfg());
    let x = vt_combat::combat_term(&v, [&[0, 6, 6], &[0, 0, 0]], 3.0);
    assert_eq!(x, -2.0 * 458.75 / 3.0);
    assert_eq!(rating::vt_part(t, None, [80, 30], [&[0, 6, 6], &[0, 0, 0]], 3.0), x, "None = start values");
    assert_eq!(rating::vt_part(&c_table(), None, [80, 30], [&[0, 6, 6], &[0, 0, 0]], 3.0), 3.5 * 50.0 / 3.0);
    let me = Uuid::from_u128(0x852_0001);
    let side = |humans: Vec<Uuid>, bots: u8, types: Vec<u16>| RatedSide { humans, bots, bot_strength: (bots > 0).then_some(100), vt_sum: 0, vt_types: types };
    let b = RatedBattle {
        battle_id: 1,
        fought_at: utc(2027, 1, 4, 12, 0),
        plan_id: None,
        sides: [side(vec![me], 2, vec![0, 6, 6]), side(vec![], 3, vec![0, 0, 0])],
        outcome: Outcome::Won(0),
        human_paired: false,
    };
    let e = rating::battle_expectation(t, &b, &HashMap::new(), None);
    assert!((e - win_chance(x)).abs() < 1e-12, "{e}");
    // Tracked values change the expectation.
    let mut moved = v.clone();
    moved.values[6] += 30.0;
    let e2 = rating::battle_expectation(t, &b, &HashMap::new(), Some(&moved));
    assert!((e2 - win_chance(x + 20.0)).abs() < 1e-12);
    let u = rating::rate_battle(t, &b, &HashMap::new(), Some(&moved)).unwrap();
    assert!((u[0].expected - e2).abs() < 1e-12);
}

#[test]
fn tracking_is_damped_zero_sum_and_deterministic() {
    let c = cfg();
    let v = CombatValues::seeds(&c);
    // Even battle, side 0 wins: every member of side 0 +rate x 0.5 / 3, side 1 the same down.
    let steps = track(&c, &v, [&[0, 0, 7], &[15, 15, 15]], [3, 3], 0.5, Outcome::Won(0));
    let per = 8.0 * 0.5 / 3.0;
    let got: Vec<(u16, f64)> = steps.iter().map(|s| (s.vt_type, s.after - s.before)).collect();
    assert_eq!(got.len(), 3, "one step per type, sorted");
    assert_eq!((got[0].0, got[1].0, got[2].0), (0, 7, 15));
    assert!((got[0].1 - 2.0 * per).abs() < 1e-12 && (got[1].1 - per).abs() < 1e-12 && (got[2].1 + 3.0 * per).abs() < 1e-12);
    assert!((got[0].1 + got[1].1 + got[2].1).abs() < 1e-12, "zero sum over the members");
    // Damped: a step of a single VT is at most rate / members.
    for o in [Outcome::Won(0), Outcome::Won(1), Outcome::Draw] {
        for e in [0.01, 0.3, 0.5, 0.9] {
            for s in track(&c, &v, [&[19], &[15, 15, 7, 7, 31]], [1, 5], e, o) {
                assert!((s.after - s.before).abs() <= 8.0 + 1e-12);
            }
        }
    }
    // As expected: a favourite that wins moves little, an even draw not at all.
    let fav = track(&c, &v, [&[0], &[7]], [3, 3], 0.8, Outcome::Won(0));
    assert!((fav[0].after - fav[0].before - 8.0 * 0.2 / 3.0).abs() < 1e-12);
    assert!(track(&c, &v, [&[0], &[7]], [3, 3], 0.5, Outcome::Draw).iter().all(|s| s.after == s.before));
    // Members without a known VT count in the share; a type on both sides nets out.
    let s = track(&c, &v, [&[0, 0, 0], &[0, 0, 0]], [4, 4], 0.5, Outcome::Won(0));
    assert_eq!(s.len(), 1);
    assert!((s[0].after - s[0].before).abs() < 1e-12);
    let s = track(&c, &v, [&[7], &[0]], [4, 3], 0.5, Outcome::Won(0));
    assert!((s[1].after - s[1].before - 8.0 * 0.5 / 4.0).abs() < 1e-12, "share 1/4 with 4 members");
    // Bounded: at most max_drift from the start value.
    let mut far = v.clone();
    far.values[15] = 213.75 + 399.0;
    let s = track(&c, &far, [&[15], &[0]], [1, 1], 0.0, Outcome::Won(0));
    assert_eq!(s[1].after, 213.75 + 400.0);
    // Deterministic: the same battles in the same order give the same bits.
    let run = || {
        let mut x = CombatValues::seeds(&c);
        for i in 0..300u32 {
            let a: Vec<u16> = vec![[0, 7, 15, 19, 6][(i % 5) as usize], 0, 31];
            let b: Vec<u16> = vec![7, [12, 24, 20][(i % 3) as usize]];
            let e = 0.3 + f64::from(i % 7) / 10.0;
            let o = if i % 3 == 0 { Outcome::Won(1) } else { Outcome::Won(0) };
            for s in track(&c, &x, [&a, &b], [3, 3], e, o) {
                x.values[usize::from(s.vt_type)] = s.after;
            }
        }
        x
    };
    let (a, b) = (run(), run());
    assert_eq!(a.values.map(f64::to_bits), b.values.map(f64::to_bits));
    assert!(a.values.iter().zip(c.seeds.iter()).all(|(x, s)| (x - s).abs() <= 400.0));
}

/// The Elo transaction tracks the combat values once per battle, by version
/// (M1, security review 13.12.2026: a paired battle with humans on both
/// sides, bounded per turn).
#[tokio::test]
async fn db_combat_values_tracked_with_the_elo() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    // An own version: the tables are shared with every other test of the run.
    let version = format!("w852-test-{}", uid().simple());
    let mut t = table().clone();
    t.vt_combat.as_mut().unwrap().version = version.clone();
    let cfgv = t.vt_combat.clone().unwrap();
    let me = uid();
    let you = uid();
    for p in [me, you] {
        sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(p).execute(&core).await.unwrap();
    }
    let side = |humans: Vec<Uuid>, bots: u8, types: Vec<u16>| RatedSide { humans, bots, bot_strength: (bots > 0).then_some(100), vt_sum: 0, vt_types: types };
    // Own battle ids too: the core is not rolled back between runs.
    let (hi, lo) = me.as_u64_pair();
    let base = (((hi & 0xFFFF_FFFF) << 12) | ((lo & 0xFF) << 4)) as i64;
    let battle = |id: i64, o: Outcome| RatedBattle {
        battle_id: base + id,
        fought_at: utc(2027, 1, 4, 12, 0) + Duration::minutes(id),
        plan_id: None,
        sides: [side(vec![me], 2, vec![0, 0, 7]), side(vec![you], 2, vec![15, 15, 15])],
        outcome: o,
        human_paired: true,
    };
    let mut conn = core.acquire().await.unwrap();
    let before = vt_combat::load_values(&mut conn, &cfgv).await.unwrap();
    assert_eq!(before, CombatValues::seeds(&cfgv), "a new version starts from its start values");
    let b1 = battle(1, Outcome::Won(0));
    let e0 = rating::battle_expectation(&t, &b1, &HashMap::new(), None);
    assert!(matches!(rating::apply_rated_battle(&core, &t, &b1).await.unwrap(), rating::Applied::Rated(_)));
    // Both battles are in one turn: the bound per turn starts from `before`.
    let want = vt_combat::bound_turn(&cfgv, &before, track(&cfgv, &before, [&[0, 0, 7], &[15, 15, 15]], [3, 3], e0, Outcome::Won(0)));
    let after = vt_combat::load_values(&mut conn, &cfgv).await.unwrap();
    for s in &want {
        assert_eq!(after.get(s.vt_type), s.after, "type {}", s.vt_type);
    }
    assert!(after.get(15) < 213.75 && after.get(0) > 0.0, "the Quasar side lost against the expectation");
    let rows: Vec<(i16, i32)> = sqlx::query_as("SELECT vt_type, games FROM vt_rating WHERE seed_version = $1 ORDER BY vt_type")
        .bind(&version)
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    assert_eq!(rows, [(0, 1), (7, 1), (15, 1)]);
    // Once per battle.
    assert_eq!(rating::apply_rated_battle(&core, &t, &b1).await.unwrap(), rating::Applied::AlreadyRated);
    assert_eq!(vt_combat::load_values(&mut conn, &cfgv).await.unwrap(), after);
    // The next battle starts from the tracked values.
    let b2 = battle(2, Outcome::Won(1));
    let e1 = rating::battle_expectation(
        &t,
        &b2,
        &HashMap::from([(me, rating_of(&core, me).await), (you, rating_of(&core, you).await)]),
        Some(&after),
    );
    rating::apply_rated_battle(&core, &t, &b2).await.unwrap();
    let want = vt_combat::bound_turn(&cfgv, &before, track(&cfgv, &after, [&[0, 0, 7], &[15, 15, 15]], [3, 3], e1, Outcome::Won(1)));
    let again = vt_combat::load_values(&mut conn, &cfgv).await.unwrap();
    for s in &want {
        assert_eq!(again.get(s.vt_type), s.after, "type {}", s.vt_type);
    }
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM vt_rating_event WHERE seed_version = $1").bind(&version).fetch_one(&mut *conn).await.unwrap();
    assert_eq!(events, 6);
    // Another version does not see these rows.
    let other = VtCombatConfig { version: format!("{version}-b"), ..cfgv.clone() };
    assert_eq!(vt_combat::load_values(&mut conn, &other).await.unwrap(), CombatValues::seeds(&other));
    // Never public: the export does not read the tables.
    for src in [include_str!("public.rs"), include_str!("meta_export.rs")] {
        assert!(!src.contains("vt_rating"));
    }
}

async fn rating_of(core: &sqlx::PgPool, p: Uuid) -> rating::PlayerRating {
    let (r, g, pl, at): (f64, i32, i16, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("SELECT rating, games, provisional_left, updated_at FROM rating WHERE player_id = $1").bind(p).fetch_one(core).await.unwrap();
    rating::PlayerRating { rating: r, games: g, provisional_left: pl, updated_at: Some(at) }
}

// ---- The efficient bot VT choice ---------------------------------------------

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

/// Independent check (brute force, the whole strength grid per pair): the
/// smallest (distance beyond the tolerance, Gen-3 bots, bot value sum) any
/// pair of lineups reaches.
fn oracle(inp: &PlanInput, t: &StrengthTable) -> (i64, u32, i32) {
    let values = t.combat_seeds();
    let req = &inp.request;
    let vet = t.veteran();
    let elo = |s: &PlanSideRequest| -> Vec<f64> { s.humans.iter().map(|h| (inp.elo.get(&h.player_id).copied().unwrap_or(vet) * 1000.0).round() / 1000.0).collect() };
    let size = req.sides.iter().map(|s| s.humans.len() + usize::from(s.bot_slots)).sum::<usize>() as f64 / 2.0;
    // Per side: distinct (gen3, value, combat or value sum) -> lineup.
    let mut per_side: Vec<Vec<(u32, i32, f64)>> = Vec::new();
    for s in &req.sides {
        let mut seen: Vec<(u32, i32, f64)> = Vec::new();
        for l in lineups(&candidates(&inp.catalog, s.side, req.turn), usize::from(s.bot_slots)) {
            let g3 = l.iter().filter(|v| v.generation == 3).count() as u32;
            let val: i32 = l.iter().map(|v| v.value).sum();
            let all: Vec<u16> = s.humans.iter().map(|h| h.vt_type).chain(l.iter().map(|v| v.vt_type)).collect();
            let strength = match &values {
                Some(c) => c.sum(&all),
                None => f64::from(all.iter().map(|&x| vt_data(x).unwrap().value).sum::<i32>()),
            };
            if !seen.iter().any(|e| e.0 == g3 && e.1 == val && (e.2 - strength).abs() < 1e-9) {
                seen.push((g3, val, strength));
            }
        }
        per_side.push(seen);
    }
    let (ea, eb) = (elo(&req.sides[0]), elo(&req.sides[1]));
    // W978: a bot side facing players starts at the table's minimum.
    let grid = |i: usize| -> Vec<f64> {
        let floor = if req.sides[1 - i].humans.is_empty() { 0 } else { t.min_strength_vs_humans };
        if req.sides[i].bot_slots == 0 { vec![0.0] } else { StrengthTable::grid().filter(|&s| s >= floor).map(|s| t.elo(s)).collect() }
    };
    let mut best = (i64::MAX, u32::MAX, i32::MAX);
    for a in &per_side[0] {
        for b in &per_side[1] {
            let x = match &values {
                Some(_) => (a.2 - b.2) / size,
                None => rating::vt_term(t.vt_factor, t.vt_diff_cap, [a.2 as i32, b.2 as i32], size),
            };
            let mut off = i64::MAX;
            for x0 in grid(0) {
                for x1 in grid(1) {
                    let d = rating::team_strength(&ea, req.sides[0].bot_slots, x0) - rating::team_strength(&eb, req.sides[1].bot_slots, x1);
                    let p = win_chance(d + x);
                    off = off.min((((p - 0.5).abs() * 100.0 - t.plan_tolerance_pp).max(0.0) * 10.0).round() as i64);
                }
            }
            best = best.min((off, a.0 + b.0, a.1 + b.1));
        }
    }
    best
}

/// The plan's (distance beyond the tolerance, Gen-3 bots, bot value sum).
fn plan_key(p: &BotPlan, t: &StrengthTable) -> (i64, u32, i32) {
    let bots = p.sides.iter().flat_map(|s| s.bot_vts.iter()).map(|&x| vt_data(x).unwrap());
    let g3 = bots.clone().filter(|v| v.generation == 3).count() as u32;
    let off = (((p.win_chance - 0.5).abs() * 100.0 - t.plan_tolerance_pp).max(0.0) * 10.0).round() as i64;
    (off, g3, bots.map(|v| v.value).sum())
}

/// SplitMix64 for the random lobbies (fixed seed, the same lobbies every run).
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

#[test]
fn efficient_choice_is_the_cheapest_lineup_that_reaches_the_strength() {
    use PlanSide::*;
    // Alone in a Vitzh: the cheapest VT of each side (HSD 10, PRF Decider Volcanic 15).
    let p = compute_plan(&input(8, side(Hsd, &[("Vitzh", 1379.0)], 2, 1), side(Prf, &[], 3, 10)), table(), pid(1)).unwrap();
    assert!(p.sides[0].bot_vts.iter().all(|&t| vt_data(t).unwrap().value == 10), "{p:?}");
    assert_eq!(p.sides[1].bot_vts, [vt("Decider Volcanic"); 3]);
    assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength, p.win_chance), (Some(100), Some(100), 0.5));
    // A player in a Quasar: the bots stay cheap, the strengths balance (§2.1 before W852: Prominence M1 + Quasar).
    let p = compute_plan(&input(8, side(Prf, &[("Quasar", 1379.0)], 2, 1), side(Hsd, &[], 3, 10)), table(), pid(2)).unwrap();
    assert_eq!(p.sides[0].bot_vts, [vt("Decider Volcanic"); 2]);
    assert!(p.sides[1].bot_vts.iter().all(|&t| vt_data(t).unwrap().value == 10));
    assert!(reaches(&p), "{}", p.win_chance);
    // Brute force: in fixed and random lobbies the plan is the smallest
    // (distance from 50 % beyond the tolerance, Gen 3, value sum), with
    // combat values and with c x value.
    let mut lobbies: Vec<PlanInput> = vec![
        input(8, side(Hsd, &[("Vitzh", 1550.0); 3], 0, 1), side(Prf, &[], 3, 10)),
        input(8, side(Hsd, &[("Vitzh", 1660.0); 3], 0, 1), side(Prf, &[], 3, 10)),
        input(8, side(Hsd, &[("Vitzh", 1680.0); 3], 0, 1), side(Prf, &[], 3, 10)),
        input(6, side(Prf, &[("Blade", 1379.0), ("Prominence M1", 1379.0)], 1, 1), side(Hsd, &[("Garpike", 1379.0)], 2, 10)),
        input(7, side(Rb, &[("Colt", 1500.0)], 2, 1), side(Hsd, &[("Regal Dress N", 1300.0)], 2, 10)),
    ];
    let mut rng = Rng(0x852);
    let cat = super::bot_plan_tests::catalog();
    for _ in 0..24 {
        let turn = 1 + rng.below(8) as u16;
        let pairs: Vec<(PlanSide, PlanSide)> = if turn >= 3 {
            vec![(Hsd, Prf), (Prf, Hsd), (Rb, Hsd), (Prf, Rb)]
        } else {
            vec![(Hsd, Prf), (Prf, Hsd)]
        };
        let (a, b) = pairs[rng.below(pairs.len())];
        let humans = |s: PlanSide, n: usize, rng: &mut Rng| -> Vec<(String, f64)> {
            let own: Vec<u16> = cat.iter().filter(|c| c.side == s && c.release_turn <= turn).map(|c| c.vt_type).filter(|t| !ROUND_PRIZES.contains(t)).collect();
            (0..n).map(|_| (name(own[rng.below(own.len())]), 1100.0 + rng.below(61) as f64 * 10.0)).collect()
        };
        let na = 1 + rng.below(3);
        let nb = rng.below(3);
        let (ha, hb) = (humans(a, na, &mut rng), humans(b, nb, &mut rng));
        let ra: Vec<(&str, f64)> = ha.iter().map(|(n, e)| (n.as_str(), *e)).collect();
        let rb: Vec<(&str, f64)> = hb.iter().map(|(n, e)| (n.as_str(), *e)).collect();
        let size = 3 + rng.below(2);
        lobbies.push(input(turn, side(a, &ra, (size - na) as u8, 1), side(b, &rb, (size - nb) as u8, 10)));
    }
    let ct = c_table();
    for (n, inp) in lobbies.iter().enumerate() {
        for t in [table(), &ct] {
            let p = compute_plan(inp, t, pid(n as u64)).unwrap();
            assert_eq!(plan_key(&p, t), oracle(inp, t), "lobby {n} (combat values: {})", t.vt_combat.is_some());
        }
    }
}

/// The plan reaches 50 % within the plan tolerance (W841: 0.5 pp, counted to
/// 0.1 pp).
fn reaches(p: &BotPlan) -> bool {
    ((((p.win_chance - 0.5).abs() * 100.0 - table().plan_tolerance_pp).max(0.0)) * 10.0).round() == 0.0
}

#[test]
fn gen3_only_when_needed() {
    use PlanSide::*;
    let three = |elo: f64, id: u64| compute_plan(&input(8, side(Hsd, &[("Vitzh", elo); 3], 0, 1), side(Prf, &[], 3, 10)), table(), pid(id)).unwrap();
    let gen3 = |p: &BotPlan| p.sides[1].bot_vts.iter().filter(|&&t| vt_data(t).unwrap().generation == 3).count();
    for id in 0..8 {
        // Three veterans: Gen 1 bots are enough.
        let p = three(1379.0, id);
        assert!(p.sides[1].bot_vts.iter().all(|&t| vt_data(t).unwrap().generation == 1), "{p:?}");
        // 3 x 1 660: three strong Gen 2 reach 50 % (49.5 %), no Gen 3.
        let p = three(1660.0, id);
        assert_eq!(gen3(&p), 0, "{p:?}");
        assert_eq!(p.sides[1].bot_vts, [vt("Prominence M2"); 3]);
        assert!(reaches(&p));
        // 3 x 1 680: strong Gen 2 at godlike stay at 48.2 %; with one Gen 3
        // 49.2 %; two Gen 3 reach it, a third would not be needed.
        let p = three(1680.0, id);
        assert_eq!(gen3(&p), 2, "{p:?}");
        assert!(reaches(&p), "{}", p.win_chance);
        // 3 x 1 720: not reachable at all: three Gen 3 at godlike come closest.
        let p = three(1720.0, id);
        assert_eq!(p.sides[1].bot_vts, [vt("Quasar"); 3]);
        assert!(p.at_limit && p.win_chance > 0.54);
    }
    // Turn 6 (no Gen 3 released yet): the strongest Gen 2 instead, at the limit.
    let p = compute_plan(&input(6, side(Hsd, &[("Vitzh", 1720.0); 3], 0, 1), side(Prf, &[], 3, 10)), table(), pid(1)).unwrap();
    assert_eq!(gen3(&p), 0);
    assert!(p.at_limit);
}

#[test]
fn weak_gen2_is_never_a_reinforcement() {
    use PlanSide::*;
    let weak = |t: u16| vt_class(t) == Some(VtClass::Gen2Weak);
    // Strong players without bots of their own: the bots must be stronger; a
    // weak Gen 2 (cheaper than a strong one, but weaker than a Gen 1) never comes.
    for turn in 4..=8u16 {
        for elo in [1450.0, 1500.0, 1550.0, 1600.0, 1650.0, 1700.0] {
            for (a, b) in [(Hsd, Prf), (Prf, Hsd), (Rb, Hsd)] {
                let human = match a {
                    Hsd => "Vitzh",
                    Prf => "Falchion",
                    Rb => "Colt",
                };
                let p = compute_plan(&input(turn, side(a, &[(human, elo); 3], 0, 1), side(b, &[], 3, 10)), table(), pid(turn.into())).unwrap();
                assert!(!p.sides[1].bot_vts.iter().any(|&t| weak(t)), "turn {turn}, {elo}: {:?}", p.sides[1].bot_vts.iter().map(|&t| name(t)).collect::<Vec<_>>());
            }
        }
    }
    // Turn 4: only weak Gen 2 besides Gen 1 -> the bots stay Gen 1 (at the limit).
    let p = compute_plan(&input(4, side(Hsd, &[("Vitzh", 1550.0); 3], 0, 1), side(Prf, &[], 3, 10)), table(), pid(4)).unwrap();
    assert!(p.sides[1].bot_vts.iter().all(|&t| vt_data(t).unwrap().generation == 1), "{p:?}");
    assert!(p.at_limit);
    // With c x value (no combat values) a weak Gen 2 would be the cheap reinforcement.
    let c = compute_plan(&input(4, side(Hsd, &[("Vitzh", 1550.0); 3], 0, 1), side(Prf, &[], 3, 10)), &c_table(), pid(4)).unwrap();
    assert!(c.sides[1].bot_vts.iter().any(|&t| weak(t)), "{c:?}");
}

// ---- The faction of each side --------------------------------------------------

#[test]
fn plan_names_the_faction_of_each_side() {
    use PlanSide::*;
    for (a, b) in [(Hsd, Prf), (Prf, Hsd), (Rb, Prf), (Hsd, Rb)] {
        let inp = input(5, side(a, &[("Vitzh", 1379.0)], 2, 1), side(b, &[], 3, 10));
        let p = compute_plan(&inp, table(), pid(1)).unwrap();
        assert_eq!((p.sides[0].side, p.sides[1].side), (a, b));
        let j = plan_to_json(&p);
        assert_eq!((j["sides"][0]["side"].as_str(), j["sides"][1]["side"].as_str()), (Some(a.as_str()), Some(b.as_str())));
        // The wire plan carries them (frame version 2).
        let w = super::ext::wire_plan(&p).unwrap();
        let f = |s: PlanSide| match s {
            Hsd => crate::core_api::ext::SideFaction::Hsd,
            Prf => crate::core_api::ext::SideFaction::Prf,
            Rb => crate::core_api::ext::SideFaction::Rb,
        };
        assert_eq!([w.sides[0].faction, w.sides[1].faction], [f(a), f(b)]);
    }
    // The stored input keeps the combat values of the plan, so it is recomputed exactly.
    let mut inp = input(8, side(Hsd, &[("Vitzh", 1379.0)], 2, 1), side(Prf, &[("Quasar", 1379.0)], 2, 10));
    let mut v = table().combat_seeds().unwrap();
    v.values[usize::from(vt("Quasar"))] = 250.125;
    inp.combat = Some(v.clone());
    let back = input_from_json(&serde_json::from_str(&input_to_json(&inp).to_string()).unwrap()).unwrap();
    assert_eq!(back.combat, Some(v));
    assert_eq!(compute_plan(&back, table(), pid(3)).unwrap(), compute_plan(&inp, table(), pid(3)).unwrap());
    let seeds = compute_plan(&PlanInput { combat: None, ..inp.clone() }, table(), pid(3)).unwrap();
    assert_ne!(seeds.win_chance, compute_plan(&inp, table(), pid(3)).unwrap().win_chance, "the tracked values count");
    assert_eq!(VT_SLOTS, 32);
}

// ---- Claims from bot battles ------------------------------------------------------

/// User decision 12.12.2026: battles against a bot party count for the claims
/// (active turn, split by side), up to the cap of 6 per host and turn.
#[tokio::test]
async fn db_claims_count_bot_battles_up_to_the_cap() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let host = uid();
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(host).execute(&core).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    account(c, host, "hsd").await;
    let cfg = rules();
    let round = super::battle_tests::own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = utc(2027, 5, 10, 6, 0);
    for i in 0..7i64 {
        let created = t0 + Duration::minutes(15 * i);
        let (wire, plan) = store_plan(c, host, (round, 2, 1), sides, 0, [4, 5], created).await;
        let r = bot_report(wire, &plan, sides, 1, Winner::Side0);
        let at = created + Duration::minutes(6);
        assert!(bot_result::take_on(c, &identity(host), &r, at, &BotRules::default()).await.unwrap().is_ok());
        report(c, (round, 2, 1), host, "hsd", "user_points", stats(true, 2), at + Duration::seconds(2)).await;
        battle::settle_due_on(c, &cfg, at + Duration::seconds(2 + takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    }
    // The 7th battle is over the cap: 6 count.
    let rows: Vec<(Uuid, u8, u32)> = economy::claim_battles_by_pilot(c, round, 2).await.unwrap().into_iter().map(|r| (r.0, r.1 as u8, r.2)).collect();
    assert_eq!(rows, [(host, Faction::Hsd as u8, 6)]);
    assert!(economy::rated_battles_by_pilot(c, round, 2).await.unwrap().is_empty(), "active pilots: scored battles only");
    assert!(economy::rated_battles_by_side(c, round, 2).await.unwrap().is_empty(), "underdog activity: scored battles only");
    // The turn change credits the claim: one active turn, all on HSD, x underdog (none measured: 1).
    assert_eq!(supply::credit_claims(c, round, 2).await.unwrap(), 1);
    for tier in Tier::ALL {
        assert_eq!(supply::claim_value(c, round, host, Faction::Hsd, tier).await.unwrap(), 1.0);
        assert_eq!(supply::claim_value(c, round, host, Faction::Prf, tier).await.unwrap(), 0.0);
    }
    // A turn without battles credits nothing.
    assert_eq!(supply::credit_claims(c, round, 3).await.unwrap(), 0);
    tx.rollback().await.unwrap();
}
