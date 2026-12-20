// SPDX-License-Identifier: AGPL-3.0-only
//! Tests of the bot plan (K16), the strength table (K18) and the calibration
//! report (K19): the tables of the Steelbound campaign concept §2.1 and §12.2
//! come out exactly. Synthetic data only; database tests as in `tests.rs`.

use super::{
    bot_plan::*,
    bot_strength::{
        BUILTIN_TABLE, PLAN_TOLERANCE_PP_DEFAULT, StrengthTable, StrengthTableError, VT_DIFF_CAP_DEFAULT, table, win_chance,
    },
    calibration::{self, PlanOutcome, PlayerWindow},
    tests::{core_pool, test_pool},
};
use chrono::{Duration, TimeZone, Utc};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

// ---- Data ------------------------------------------------------------------

/// The shop catalog of the base data (type, side, turn of release, name).
pub(super) fn shop() -> Vec<(u16, String, u16, String)> {
    shop_rows().into_iter().map(|f| (f[0].parse().unwrap(), f[1].clone(), f[6].parse().unwrap(), f[7].clone())).collect()
}

/// The rows of the shop catalog in `sql/fork/base_0100_data.sql`, one per
/// line, columns as text in the order of its INSERT.
pub(super) fn shop_rows() -> Vec<Vec<String>> {
    let sql = include_str!("../../sql/fork/base_0100_data.sql");
    let catalog = sql.split_once("INSERT INTO shop").and_then(|(_, s)| s.split_once("VALUES")).expect("shop catalog").1;
    let catalog = catalog.split_once("ON CONFLICT").expect("end of the shop catalog").0;
    let rows: Vec<Vec<String>> = catalog
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('('))
        .map(|l| l.trim_start_matches('(').trim_end_matches([',', ')']).split(',').map(|x| x.trim().trim_matches('\'').to_owned()).collect())
        .collect();
    assert!(rows.iter().all(|f| f.len() == 11), "11 columns per catalog row");
    rows
}

pub(super) fn catalog() -> Vec<CatalogEntry> {
    shop()
        .into_iter()
        .filter_map(|(t, f, r, _)| Some(CatalogEntry { vt_type: t, side: PlanSide::parse(&f)?, release_turn: r }))
        .collect()
}

pub(super) fn vt(name: &str) -> u16 {
    shop().into_iter().find(|s| s.3 == name).unwrap_or_else(|| panic!("VT {name}")).0
}

pub(super) fn name(t: u16) -> String {
    shop().into_iter().find(|s| s.0 == t).unwrap().3
}

pub(super) fn value(t: u16) -> i32 {
    vt_data(t).unwrap().value
}

pub(super) fn pid(n: u64) -> Uuid {
    Uuid::from_u64_pair(0x7E57, n)
}

/// A lobby side: players with their VT names and Elo, number of bots.
pub(super) fn side(s: PlanSide, humans: &[(&str, f64)], bots: u8, base: u64) -> (PlanSideRequest, Vec<(Uuid, f64)>) {
    let hs: Vec<PlanHuman> =
        humans.iter().enumerate().map(|(i, (v, _))| PlanHuman { player_id: pid(base + i as u64), vt_type: vt(v) }).collect();
    let elo = humans.iter().enumerate().map(|(i, (_, e))| (pid(base + i as u64), *e)).collect();
    (PlanSideRequest { side: s, humans: hs, bot_slots: bots }, elo)
}

pub(super) fn input(turn: u16, a: (PlanSideRequest, Vec<(Uuid, f64)>), b: (PlanSideRequest, Vec<(Uuid, f64)>)) -> PlanInput {
    let elo = a.1.iter().chain(b.1.iter()).copied().collect();
    PlanInput {
        request: BotPlanRequest { turn, sides: [a.0, b.0] },
        elo,
        catalog: catalog(),
        sorties: [HashMap::new(), HashMap::new()],
        combat: None,
    }
}

// ---- K18 strength table ----------------------------------------------------

#[test]
fn strength_table_is_the_w738_curve() {
    let t = StrengthTable::parse(BUILTIN_TABLE).unwrap();
    // W840: c from the bot lab (W828), VT difference per member limited to +-50;
    // W841: plan tolerance 0.5 percentage points; W852: combat values; W865:
    // measured combat values (W853), VT tolerance 2 percentage points; W978:
    // bots against players at least veteran (same curve, other plans).
    assert_eq!(t.version, "w738-pw8-w828-w841-w853-w865-w978-2026-12-20");
    assert_eq!(t.min_strength_vs_humans, 100);
    let cv = t.vt_combat.as_ref().expect("W852: [vt_combat]");
    assert_eq!((cv.version.as_str(), cv.rate, cv.max_drift), ("w853-w865-2026-12-12", 8.0, 400.0));
    assert_eq!((cv.rate_sd_ref, cv.cap), (Some(300.0), 600.0));
    assert_eq!(t.vt_factor, 3.5);
    assert_eq!(t.vt_diff_cap, 50.0);
    assert_eq!(t.plan_tolerance_pp, 0.5);
    assert_eq!(t.vt_tolerance_pp, 2.0);
    let old = w852_table();
    assert_eq!((old.version.as_str(), old.vt_tolerance_pp), ("w738-pw8-w828-w841-w852-2026-12-12", 0.5), "W852 fixture: no VT tolerance");
    // §12.1: recruit 1000, veteran 1379, ace 1465, godlike 1475.
    for (s, e) in [(0, 1000.0), (50, 1088.0), (100, 1379.0), (150, 1465.0), (200, 1465.0), (300, 1475.0)] {
        assert_eq!(t.elo(s), e, "strength {s}");
    }
    // Linear between the points.
    assert!((t.elo(60) - 1146.2).abs() < 1e-9);
    assert!((t.elo(120) - 1413.4).abs() < 1e-9);
    assert_eq!(t.elo(999), 1475.0, "clamped to 300");
    assert_eq!(StrengthTable::grid().count(), 31);
    assert_eq!(table().version, t.version, "loaded table = built-in table");
}

#[test]
fn strength_table_refuses_broken_files() {
    let ok = "version = \"v1\"\nbase = 1000\npoints = [[0, 0, 1], [300, 400, 1]]\n";
    let t = StrengthTable::parse(ok).unwrap();
    assert_eq!((t.vt_factor, t.vt_diff_cap), (0.0, VT_DIFF_CAP_DEFAULT), "defaults without the fields");
    assert_eq!((t.plan_tolerance_pp, PLAN_TOLERANCE_PP_DEFAULT), (0.5, 0.5), "default tolerance without the field");
    let exact = "version = \"v1\"\nbase = 1000\nplan_tolerance_pp = 0\npoints = [[0, 0], [300, 400]]\n";
    assert_eq!(StrengthTable::parse(exact).unwrap().plan_tolerance_pp, 0.0);
    let capped = "version = \"v1\"\nbase = 1000\nvt_factor = 3.5\nvt_diff_cap = 40\npoints = [[0, 0], [300, 400]]\n";
    assert_eq!(StrengthTable::parse(capped).unwrap().vt_diff_cap, 40.0);
    for (bad, why) in [
        ("base = 1000\npoints = [[0, 0], [300, 400]]", "no version"),
        ("version = \"v1\"\nbase = 1000\npoints = [[0, 0], [200, 400]]", "no 300"),
        ("version = \"v1\"\nbase = 1000\npoints = [[10, 0], [300, 400]]", "no 0"),
        ("version = \"v1\"\nbase = 1000\npoints = [[0, 0], [100, 300], [300, 200]]", "falls"),
        ("version = \"v1\"\nbase = 1000\npoints = [[0, 0], [100, 300], [100, 350], [300, 400]]", "repeats"),
        ("version = \"v1\"\nbase = 1000\npoints = [[0, 0], [301, 400]]", "above 300"),
        ("version = \"v 1\"\nbase = 1000\npoints = [[0, 0], [300, 400]]", "bad version"),
        ("version = \"v1\"\nbase = 1000\nvt_diff_cap = -1\npoints = [[0, 0], [300, 400]]", "negative cap"),
        ("version = \"v1\"\nbase = 1000\nvt_diff_cap = \"50\"\npoints = [[0, 0], [300, 400]]", "cap not a number"),
        ("version = \"v1\"\nbase = 1000\nvt_diff_cap = inf\npoints = [[0, 0], [300, 400]]", "infinite cap"),
        ("version = \"v1\"\nbase = 1000\nplan_tolerance_pp = -0.1\npoints = [[0, 0], [300, 400]]", "negative tolerance"),
        ("version = \"v1\"\nbase = 1000\nplan_tolerance_pp = 5.1\npoints = [[0, 0], [300, 400]]", "tolerance above 5"),
        ("version = \"v1\"\nbase = 1000\nplan_tolerance_pp = \"0.5\"\npoints = [[0, 0], [300, 400]]", "tolerance not a number"),
        ("version = \"v1\"\nbase = 1000\nplan_tolerance_pp = nan\npoints = [[0, 0], [300, 400]]", "tolerance nan"),
        ("not toml [", "not TOML"),
    ] {
        assert!(matches!(StrengthTable::parse(bad), Err(StrengthTableError::Invalid(_))), "{why}");
    }
}

// ---- §12.2 bot strength ----------------------------------------------------

/// The table of the concept's §12.2 examples: the measured curve with c = 0
/// (the table there was computed before the bot lab measured c; with c the
/// Gen-1 VT sums of the two sides differ, HSD 10 against PRF 15/20 per VT).
/// W978: without the minimum strength against players (the concept's
/// numbers); [`concept_table_w978`] has the built-in minimum.
fn concept_table() -> StrengthTable {
    StrengthTable { vt_factor: 0.0, vt_combat: None, min_strength_vs_humans: 0, ..table().clone() }
}

/// W852: the table without `[vt_combat]`: the VT part is `c` x value (the
/// rule of W840 for tables without combat values). W865: from the W852 table
/// (no VT tolerance), so the W840/W852 cases keep their numbers.
pub(super) fn c_table() -> StrengthTable {
    StrengthTable { vt_combat: None, ..w852_table().clone() }
}

/// W865: the strength table of W852 (provisional combat values per class
/// from W828, no `vt_tolerance_pp`) as a fixture: the W852 tests pin its
/// numbers; the built-in table has the measured values of W853.
pub(super) fn w852_table() -> &'static StrengthTable {
    static T: std::sync::OnceLock<StrengthTable> = std::sync::OnceLock::new();
    T.get_or_init(|| StrengthTable::parse(include_str!("../../testdata/bot_strength_w852.toml")).expect("W852 table"))
}

/// One player per entry on side 0 (HSD) / side 1 (PRF), Gen-1 VTs, bots fill
/// up to 3 per side.
fn strength_case(t: &StrengthTable, a: &[f64], b: &[f64]) -> BotPlan {
    let ha: Vec<(&str, f64)> = a.iter().map(|&e| ("Vitzh", e)).collect();
    let hb: Vec<(&str, f64)> = b.iter().map(|&e| ("Falchion", e)).collect();
    let inp = input(
        8,
        side(PlanSide::Hsd, &ha, 3 - a.len() as u8, 1),
        side(PlanSide::Prf, &hb, 3 - b.len() as u8, 10),
    );
    compute_plan(&inp, t, pid(99)).unwrap()
}

#[test]
fn bot_strength_table_of_the_concept() {
    // §12.2: lobby, own bots, opposing bots, win chance 50 % (c = 0 as in the
    // concept, i.e. equal VT sums), with the plan tolerance 0.5 pp (W841).
    let concept = concept_table();
    assert_eq!(concept.plan_tolerance_pp, 0.5);
    let cases: [(&[f64], &[f64], Option<u16>, Option<u16>, f64); 6] = [
        (&[1379.0], &[], Some(100), Some(100), 50.00),
        (&[1150.0], &[], Some(60), Some(60), 50.18),
        (&[1600.0], &[], Some(120), Some(300), 50.09),
        (&[1500.0], &[1300.0], Some(100), Some(300), 50.38),
        (&[1500.0, 1300.0], &[1400.0], Some(110), Some(110), 50.18),
        // W841: before 50 against 110 (50.0 %); within the tolerance the bots
        // nearest to the players' mean 1 550 win.
        (&[1550.0, 1550.0], &[], Some(90), Some(300), 49.80),
    ];
    for (a, b, sa, sb, pct) in cases {
        let p = strength_case(&concept, a, b);
        assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (sa, sb), "{a:?} vs {b:?}");
        assert!((p.win_chance * 100.0 - pct).abs() < 0.005, "{a:?} vs {b:?}: {}", p.win_chance);
    }
    // Tolerance 0 is the rule before W841 (closest win chance to 0.1 pp).
    let exact = StrengthTable { plan_tolerance_pp: 0.0, ..concept_table() };
    let p = strength_case(&exact, &[1550.0, 1550.0], &[]);
    assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (Some(50), Some(110)));
    // Without bots nothing to set, the chance is the players' (§12.1 example: 1450 vs 1350 = 64 %).
    let inp = input(
        8,
        side(PlanSide::Hsd, &[("Vitzh", 1450.0), ("Vitzh", 1450.0), ("Vitzh", 1450.0)], 0, 1),
        side(PlanSide::Prf, &[("Falchion", 1350.0), ("Falchion", 1350.0), ("Falchion", 1350.0)], 0, 10),
    );
    let p = compute_plan(&inp, &concept, pid(1)).unwrap();
    assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (None, None));
    assert!((p.win_chance - 0.64).abs() < 0.001);
    assert!(!p.at_limit);
    // With c = 3.5 the VT sums count: 30 against 60 = -10 per member, D = 100 - 35.
    let p = compute_plan(&inp, &c_table(), pid(1)).unwrap();
    assert!((p.win_chance - win_chance(65.0)).abs() < 1e-12, "{}", p.win_chance);
    // W852: with combat values both are Gen 1 (combat value 0): 64 % again.
    let p = compute_plan(&inp, w852_table(), pid(1)).unwrap();
    assert!((p.win_chance - 0.64).abs() < 0.001, "{}", p.win_chance);
    // W865: measured values, Vitzh 0 against Falchion -94.0 per member: D = 100 + 94.0.
    let p = compute_plan(&inp, table(), pid(1)).unwrap();
    let falchion = table().vt_combat.as_ref().unwrap().seeds[usize::from(vt("Falchion"))];
    assert!((falchion + 94.0086).abs() < 1e-4, "{falchion}");
    assert!((p.win_chance - win_chance(100.0 - falchion)).abs() < 1e-12, "{}", p.win_chance);
}

#[test]
fn plan_at_the_limit() {
    // A strong player alone: the opposing bots reach godlike (300).
    let concept = concept_table();
    assert!(strength_case(&concept, &[1600.0], &[]).at_limit);
    assert!(!strength_case(&concept, &[1379.0], &[]).at_limit);
    // A weak player (900): the opposing bots reach the recruit end (0).
    let weak = strength_case(&concept, &[900.0], &[]);
    assert_eq!((weak.sides[0].bot_strength, weak.sides[1].bot_strength), (Some(30), Some(0)));
    assert!(weak.at_limit, "{weak:?}");
    // Players without a rating count as veteran.
    let mut inp = input(8, side(PlanSide::Hsd, &[("Vitzh", 0.0)], 2, 1), side(PlanSide::Prf, &[], 3, 10));
    inp.elo.clear();
    let p = compute_plan(&inp, &concept, pid(3)).unwrap();
    assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (Some(100), Some(100)));
}

// ---- §2.1 / §12.3 bot VTs ----------------------------------------------------

fn vts_case(turn: u16, a: (PlanSide, &[&str], u8), b: (PlanSide, &[&str], u8), plan_id: Uuid) -> BotPlan {
    vts_case_with(table(), turn, a, b, plan_id)
}

pub(super) fn vts_case_with(t: &StrengthTable, turn: u16, a: (PlanSide, &[&str], u8), b: (PlanSide, &[&str], u8), plan_id: Uuid) -> BotPlan {
    let ha: Vec<(&str, f64)> = a.1.iter().map(|v| (*v, 1379.0)).collect();
    let hb: Vec<(&str, f64)> = b.1.iter().map(|v| (*v, 1379.0)).collect();
    compute_plan(&input(turn, side(a.0, &ha, a.2, 1), side(b.0, &hb, b.2, 10)), t, plan_id).unwrap()
}

/// The bots of a side have the VTs (by value, a name may be any type of the
/// same value of the side) and the sums are as in the table.
pub(super) fn assert_bots(p: &BotPlan, i: usize, want: &[&str], sum: i32) {
    let got: Vec<i32> = p.sides[i].bot_vts.iter().map(|&t| value(t)).collect();
    let mut exp: Vec<i32> = want.iter().map(|n| value(vt(n))).collect();
    exp.sort();
    assert_eq!(got, exp, "side {i}: {:?}", p.sides[i].bot_vts.iter().map(|&t| name(t)).collect::<Vec<_>>());
    assert_eq!(p.sides[i].vt_sum, sum, "side {i} sum");
}

/// W852: the lobbies of the §2.1 table with the efficient choice (combat
/// values of the W852 table, equal weights; W865 with the measured values:
/// `w865_tests::bot_vt_table_of_the_concept_w865`): the bots fly the cheapest VTs
/// of their side that reach 50 %. Where the players fly weak Gen 2 (combat
/// value below Gen 1), the other side gets a weak Gen 2 bot to be weaker,
/// because the strengths alone do not reach 50 % (rows 4 and 6).
#[test]
fn bot_vt_table_of_the_concept() {
    use PlanSide::*;
    type Row<'a> = (u16, (PlanSide, &'a [&'a str], u8), (PlanSide, &'a [&'a str], u8), &'a [&'a str], i32, &'a [&'a str], i32, (u16, u16));
    let rows: [Row; 7] = [
        (8, (Hsd, &["Vitzh"], 2), (Prf, &[], 3), &["Vitzh"; 2], 30, &["Decider Volcanic"; 3], 45, (100, 100)),
        (8, (Prf, &["Quasar"], 2), (Hsd, &[], 3), &["Decider Volcanic"; 2], 115, &["Vitzh"; 3], 30, (100, 140)),
        (8, (Hsd, &["Vitzh"], 2), (Prf, &["Quasar"], 2), &["Vitzh"; 2], 30, &["Decider Volcanic"; 2], 115, (130, 90)),
        (6, (Prf, &["Blade", "Prominence M1"], 1), (Hsd, &["Garpike"], 2), &["Decider Volcanic"], 90, &["Vitzh", "Maelstrom"], 105, (140, 50)),
        (7, (Rb, &["Colt"], 2), (Hsd, &["Regal Dress N"], 2), &["Colt"; 2], 42, &["Vitzh"; 2], 90, (130, 90)),
        (5, (Prf, &["Jaralaccs N"], 2), (Hsd, &["Maelstrom", "Scare Face II"], 1), &["Decider Volcanic", "Blade"], 95, &["Vitzh"], 90, (60, 100)),
        (1, (Hsd, &["Vitzh", "Vortex"], 1), (Prf, &["Falchion"], 2), &["Vitzh"], 30, &["Decider"; 2], 60, (100, 100)),
    ];
    for (n, (turn, a, b, bots_a, sum_a, bots_b, sum_b, strengths)) in rows.into_iter().enumerate() {
        let p = vts_case_with(w852_table(), turn, a, b, pid(n as u64 + 1));
        assert_bots(&p, 0, bots_a, sum_a);
        assert_bots(&p, 1, bots_b, sum_b);
        assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (Some(strengths.0), Some(strengths.1)), "row {}", n + 1);
        assert!((p.win_chance - 0.5).abs() <= 0.005 + 1e-9, "row {}: {}", n + 1, p.win_chance);
    }
}

#[test]
fn bot_vts_follow_the_rules() {
    use PlanSide::*;
    for seed in 0..40 {
        // Alone in a Vitzh = only Gen-1 bots, never above the strongest player VT.
        let p = vts_case(8, (Hsd, &["Vitzh"], 2), (Prf, &[], 3), pid(seed));
        for s in &p.sides {
            for &t in &s.bot_vts {
                assert_eq!(vt_data(t).unwrap().generation, 1, "{}", name(t));
            }
        }
        // Only the side's own catalog, released, no prizes, no Jaralaccs.
        let p = vts_case(8, (Rb, &["Colt"], 4), (Hsd, &["Regal Dress A"], 2), pid(seed));
        let cat = catalog();
        for (i, s) in [(0, Rb), (1, Hsd)] {
            for &t in &p.sides[i].bot_vts {
                let c = cat.iter().find(|c| c.vt_type == t).unwrap();
                assert!(c.side == s && c.release_turn <= 8 && !ROUND_PRIZES.contains(&t), "{}", name(t));
            }
        }
    }
    // Turn 1: no Gen 2 at all.
    let cands = candidates(&catalog(), Prf, 1);
    assert_eq!(cands.iter().map(|c| name(c.vt_type)).collect::<Vec<_>>(), ["Falchion", "Decider"]);
    // RB before turn 3: nothing released.
    assert!(candidates(&catalog(), Rb, 2).is_empty());
    let mut inp = input(2, side(Rb, &[("Colt", 1379.0)], 2, 1), side(Hsd, &[("Vitzh", 1379.0)], 2, 10));
    inp.request.sides[0].humans[0].vt_type = vt("Colt");
    assert_eq!(compute_plan(&inp, table(), pid(1)).unwrap_err(), BotPlanError::Invalid("a side with bots has no released VT"));
}

#[test]
fn weights_of_the_campaign() {
    let cands = candidates(&catalog(), PlanSide::Prf, 6);
    // No sorties: equal weights.
    let w = weights(&cands, &HashMap::new());
    assert!(w.values().all(|&x| (x - 1.0 / cands.len() as f64).abs() < 1e-12));
    // §12.3 example (turn 6): PRF flies 40 % Blade, 25 % M1, 20 % Decider, rest spread.
    let counts = HashMap::from([
        (vt("Blade"), 40),
        (vt("Prominence M1"), 25),
        (vt("Decider"), 20),
        (vt("Falchion"), 4),
        (vt("Decider Volcanic"), 3),
        (vt("Rapier"), 3),
        (vt("Prominence M2"), 3),
        (vt("Quasar"), 2), // not a candidate (turn 6), still part of the side's sorties
    ]);
    let w = weights(&cands, &counts);
    assert!((w[&vt("Blade")] - 0.40).abs() < 1e-12);
    assert!((w[&vt("Falchion")] - 0.05).abs() < 1e-12, "Gen 1 at least 5 %");
    assert!((w[&vt("Decider Volcanic")] - 0.05).abs() < 1e-12, "Gen 1 at least 5 %");
    assert!((w[&vt("Rapier")] - 0.03).abs() < 1e-12);
    assert!((w[&vt("Prominence M3")] - MIN_WEIGHT_OTHER).abs() < 1e-12, "never flown");

    // W852: the weights decide between lineups of the same cost and strength.
    // HSD has three Gen-1 types of value 10 (Vitzh, m-Vitzh, Vortex, combat
    // value 0 in the W852 table): without sorties the plan id draws, with the
    // side's sorties the bots fly what HSD flies (Vortex 60 %), the balance
    // unchanged. (W865: with measured values the three differ in strength.)
    let lobby = |counts: HashMap<u16, u32>, id: u64| {
        let mut inp = input(8, side(PlanSide::Hsd, &[("Vitzh", 1379.0)], 2, 1), side(PlanSide::Prf, &[], 3, 10));
        inp.sorties[0] = counts;
        compute_plan(&inp, w852_table(), pid(id)).unwrap()
    };
    let hsd = HashMap::from([(vt("Vortex"), 60), (vt("Vitzh"), 30), (vt("Maelstrom"), 10)]);
    let mut drawn = HashSet::new();
    for id in 0..16 {
        let flat = lobby(HashMap::new(), id);
        let real = lobby(hsd.clone(), id);
        assert!(flat.sides[0].bot_vts.iter().all(|&t| value(t) == 10));
        drawn.extend(flat.sides[0].bot_vts.iter().copied());
        assert_eq!(real.sides[0].bot_vts, [vt("Vortex"); 2], "what HSD flies");
        assert_eq!(
            (real.sides[0].bot_strength, real.sides[1].bot_strength, real.win_chance),
            (flat.sides[0].bot_strength, flat.sides[1].bot_strength, flat.win_chance)
        );
    }
    assert!(drawn.len() > 1, "equal weights: a draw from the plan id, {drawn:?}");
    // A weight never buys a dearer VT: PRF flies Decider (20) most, its bots stay Decider Volcanic (15).
    let mut inp = input(6, side(PlanSide::Prf, &[("Blade", 1379.0)], 2, 1), side(PlanSide::Hsd, &[("Scare Face", 1379.0)], 2, 10));
    inp.sorties[0] = counts;
    let p = compute_plan(&inp, w852_table(), pid(5)).unwrap();
    assert!(p.sides[0].bot_vts.iter().all(|&t| t == vt("Decider Volcanic")), "{p:?}");

    // Window: 7 days back, not before the turn began.
    let now = Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
    assert_eq!(weight_since(now, None), now - Duration::days(7));
    let monday = Utc.with_ymd_and_hms(2026, 12, 7, 6, 0, 0).unwrap();
    assert_eq!(weight_since(now, Some(monday)), monday);
    assert_eq!(weight_since(now, Some(monday - Duration::days(14))), now - Duration::days(7));
}

// ---- W840: VT factor c = 3.5, VT difference limited to +-50 ------------------

/// Three players per side without bots, all 1379, with these VTs.
fn humans_only(a: &str, b: &str) -> BotPlan {
    let inp = input(8, side(PlanSide::Hsd, &[(a, 1379.0); 3], 0, 1), side(PlanSide::Prf, &[(b, 1379.0); 3], 0, 10));
    compute_plan(&inp, &c_table(), pid(5)).unwrap()
}

#[test]
fn plan_uses_c_3_5_with_the_limit() {
    // W840 holds for tables without `[vt_combat]` (W852).
    // The plan carries the table's version (W865: `c_table` is the W852 table).
    let p = humans_only("Regal Dress N", "Falchion");
    assert_eq!(p.table_version, "w738-pw8-w828-w841-w852-2026-12-12");
    assert_eq!(plan_to_json(&p)["table_version"], "w738-pw8-w828-w841-w852-2026-12-12");
    // 210 against 60: 50 per member = 175 Elo (at the limit, still linear).
    assert_eq!((p.sides[0].vt_sum, p.sides[1].vt_sum), (210, 60));
    assert!((p.win_chance - win_chance(175.0)).abs() < 1e-12, "{}", p.win_chance);
    // 210 against 45: 55 per member counts as 50 (without the limit 192.5 Elo).
    let over = humans_only("Regal Dress N", "Decider Volcanic");
    assert_eq!((over.sides[0].vt_sum, over.sides[1].vt_sum), (210, 45));
    assert_eq!(over.win_chance, p.win_chance);
    assert!(over.win_chance < win_chance(192.5));
    // The other way round: -55 counts as -50.
    let under = compute_plan(
        &input(
            8,
            side(PlanSide::Hsd, &[("Vitzh", 1379.0); 3], 0, 1),
            side(PlanSide::Prf, &[("Prominence M3", 1379.0); 3], 0, 10),
        ),
        &c_table(),
        pid(5),
    )
    .unwrap();
    assert_eq!((under.sides[0].vt_sum, under.sides[1].vt_sum), (30, 195));
    assert!((under.win_chance - win_chance(-175.0)).abs() < 1e-12);

    // With bots the strengths also even out the VT difference (K16): turn 1,
    // Gen 1 only, HSD 10 against PRF 20 per VT -> the HSD side gets the
    // stronger bots, the chance stays at 50 %.
    let inp =
        input(1, side(PlanSide::Hsd, &[("Vitzh", 1379.0)], 2, 1), side(PlanSide::Prf, &[("Falchion", 1379.0)], 2, 10));
    let p = compute_plan(&inp, &c_table(), pid(9)).unwrap();
    assert_eq!((p.sides[0].vt_sum, p.sides[1].vt_sum), (30, 60));
    assert!((p.win_chance - 0.5).abs() < 0.001, "{}", p.win_chance);
    assert!(p.sides[0].bot_strength > p.sides[1].bot_strength, "{p:?}");
    // The six lobbies of §12.2 stay at 50 % with c = 3.5 (the strengths differ
    // from the concept's table, which has c = 0).
    let lobbies: [(&[f64], &[f64]); 6] = [
        (&[1379.0], &[]),
        (&[1150.0], &[]),
        (&[1600.0], &[]),
        (&[1500.0], &[1300.0]),
        (&[1500.0, 1300.0], &[1400.0]),
        (&[1550.0, 1550.0], &[]),
    ];
    for (a, b) in lobbies {
        let p = strength_case(&c_table(), a, b);
        assert!((p.win_chance - 0.5).abs() < 0.005, "{a:?} vs {b:?}: {}", p.win_chance);
    }
}

/// W841: Vitzh + 2 bots against Falchion + 2 bots (the W840 probe), turn 1
/// (Gen 1 only, VT sums 30/60) and turn 8 (VT sums 30/50 since W852): bot strengths and
/// win chance (%) with the table's tolerance 0.5 pp and with 0 (before W841).
fn tolerance_case(turn: u16, a: f64, b: f64, t: &StrengthTable, id: u64) -> BotPlan {
    let inp = input(turn, side(PlanSide::Hsd, &[("Vitzh", a)], 2, 1), side(PlanSide::Prf, &[("Falchion", b)], 2, 10));
    compute_plan(&inp, t, pid(id)).unwrap()
}

#[test]
fn plan_tolerance_keeps_bots_near_the_players() {
    let ct = c_table();
    let exact = StrengthTable { plan_tolerance_pp: 0.0, ..c_table() };
    // (turn, Elo HSD, Elo PRF, VT sums, with 0.5 pp, with 0 pp): (strength HSD, strength PRF, win chance %).
    type Pick = (u16, u16, f64);
    let cases: [(u16, f64, f64, (i32, i32), Pick, Pick); 6] = [
        // Two veterans: 130 against 100 instead of 50 against 20 (Steuer-Entscheid 12.12.).
        (1, 1379.0, 1379.0, (30, 60), (130, 100, 49.91), (50, 20, 50.03)),
        (1, 1300.0, 1450.0, (30, 60), (140, 90, 49.95), (140, 90, 49.95)),
        (1, 1500.0, 1379.0, (30, 60), (150, 270, 50.38), (150, 290, 50.00)),
        // Turn 8 (W852: the cheapest bots, HSD Vitzh 10, PRF Decider Volcanic
        // 15, VT sums 30/50): like turn 1 with the smaller VT difference; in the
        // third the weaker PRF bots are within the tolerance and nearer the mean.
        (8, 1379.0, 1379.0, (30, 50), (120, 100, 49.94), (50, 30, 50.02)),
        (8, 1300.0, 1450.0, (30, 50), (130, 90, 49.98), (130, 90, 49.98)),
        (8, 1500.0, 1379.0, (30, 50), (140, 270, 50.41), (140, 290, 50.03)),
    ];
    for (turn, a, b, sums, tol, old) in cases {
        for (t, want) in [(&ct, tol), (&exact, old)] {
            let p = tolerance_case(turn, a, b, t, 9);
            let what = format!("turn {turn}, {a} vs {b}, tolerance {}", t.plan_tolerance_pp);
            assert_eq!((p.sides[0].vt_sum, p.sides[1].vt_sum), sums, "{what}");
            assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (Some(want.0), Some(want.1)), "{what}");
            assert!((p.win_chance * 100.0 - want.2).abs() < 0.005, "{what}: {}", p.win_chance);
            assert!((p.win_chance - 0.5).abs() <= 0.005, "{what}: within 0.5 pp");
        }
    }
    // Determinism: the strength does not depend on the plan id, the same id
    // gives the same plan, and the stored input gives it back.
    let first = tolerance_case(1, 1379.0, 1379.0, &ct, 0);
    for n in 0..16 {
        let p = tolerance_case(1, 1379.0, 1379.0, &ct, n);
        assert_eq!(p, tolerance_case(1, 1379.0, 1379.0, &ct, n));
        assert_eq!((p.sides[0].bot_strength, p.sides[1].bot_strength), (first.sides[0].bot_strength, first.sides[1].bot_strength));
        assert_eq!(p.win_chance, first.win_chance);
        let inp = input(1, side(PlanSide::Hsd, &[("Vitzh", 1379.0)], 2, 1), side(PlanSide::Prf, &[("Falchion", 1379.0)], 2, 10));
        let back = input_from_json(&serde_json::from_str(&input_to_json(&inp).to_string()).unwrap()).unwrap();
        assert_eq!(compute_plan(&back, &ct, pid(n)).unwrap(), p);
    }
}

#[test]
fn plan_with_c_stays_deterministic() {
    use PlanSide::*;
    let lobbies = [
        input(1, side(Hsd, &[("Vitzh", 1379.0)], 2, 1), side(Prf, &[("Falchion", 1379.0)], 2, 10)),
        input(
            8,
            side(Hsd, &[("Regal Dress N", 1500.0), ("Vitzh", 1300.0)], 1, 1),
            side(Prf, &[("Decider Volcanic", 1400.0)], 2, 10),
        ),
        input(8, side(Hsd, &[("Regal Dress N", 1379.0); 3], 0, 1), side(Prf, &[("Decider Volcanic", 1379.0); 3], 0, 10)),
    ];
    for inp in &lobbies {
        for n in 0..16 {
            let a = compute_plan(inp, table(), pid(n)).unwrap();
            assert_eq!(a, compute_plan(inp, table(), pid(n)).unwrap(), "same input and plan id = same plan");
            assert_eq!(a.table_version, table().version);
            let back = input_from_json(&serde_json::from_str(&input_to_json(inp).to_string()).unwrap()).unwrap();
            assert_eq!(compute_plan(&back, table(), pid(n)).unwrap(), a, "the stored input gives the same plan");
        }
    }
}

// ---- Determinism, checks ---------------------------------------------------

#[test]
fn plan_is_deterministic_from_its_id() {
    use PlanSide::*;
    // W865: the W852 table, where Vitzh, m-Vitzh and Vortex are equal (combat
    // value 0), so the plan id has something to draw.
    let table = w852_table;
    let inp = input(8, side(Hsd, &[("Vitzh", 1420.0)], 2, 1), side(Prf, &[("Falchion", 1300.0)], 2, 10));
    let mut seen = std::collections::HashSet::new();
    for n in 0..64 {
        let a = compute_plan(&inp, table(), pid(n)).unwrap();
        let b = compute_plan(&inp, table(), pid(n)).unwrap();
        assert_eq!(a, b, "same input and plan id = same plan");
        assert_eq!(a.plan_id, pid(n));
        assert_eq!(a.table_version, table().version);
        // Only the type between VTs of the same value may differ.
        assert_eq!(a.sides[0].vt_sum, compute_plan(&inp, table(), pid(0)).unwrap().sides[0].vt_sum);
        seen.insert(a.sides[0].bot_vts.clone());
    }
    // Vitzh, m-Vitzh and Vortex have the same value: the plan id draws between them.
    assert!(seen.len() > 1, "{seen:?}");
    // The stored input gives the same plan back.
    let back = input_from_json(&serde_json::from_str(&input_to_json(&inp).to_string()).unwrap()).unwrap();
    assert_eq!(compute_plan(&back, table(), pid(7)).unwrap(), compute_plan(&inp, table(), pid(7)).unwrap());
}

#[test]
fn bad_requests_are_refused() {
    use PlanSide::*;
    let ok = input(8, side(Hsd, &[("Vitzh", 1379.0)], 2, 1), side(Prf, &[], 3, 10)).request;
    assert!(check_request(&ok).is_ok());
    let mut r = ok.clone();
    r.sides[1].side = Hsd;
    assert!(check_request(&r).is_err(), "same side twice");
    let mut r = ok.clone();
    r.sides[0].bot_slots = 1;
    assert!(check_request(&r).is_err(), "2 members");
    let mut r = ok.clone();
    r.sides[1].bot_slots = 6;
    assert!(check_request(&r).is_err(), "6 members");
    let mut r = ok.clone();
    r.sides[0].humans.clear();
    r.sides[0].bot_slots = 3;
    assert!(check_request(&r).is_err(), "only bots");
    let mut r = ok.clone();
    r.sides[1].humans.push(r.sides[0].humans[0]);
    r.sides[1].bot_slots = 2;
    assert!(check_request(&r).is_err(), "player twice");
    let mut r = ok.clone();
    r.sides[0].humans[0].vt_type = 4;
    assert!(check_request(&r).is_err(), "unknown VT (Dammy)");
    let mut r = ok;
    r.turn = 0;
    assert!(check_request(&r).is_err(), "turn 0");
}

// ---- K19 calibration ---------------------------------------------------------

#[test]
fn calibration_summary() {
    let plans = [
        PlanOutcome { win_chance: 0.42, at_limit: false, outcome: Some(1.0) },
        PlanOutcome { win_chance: 0.44, at_limit: true, outcome: Some(0.0) },
        PlanOutcome { win_chance: 0.50, at_limit: false, outcome: Some(0.5) },
        PlanOutcome { win_chance: 0.53, at_limit: false, outcome: Some(1.0) },
        PlanOutcome { win_chance: 0.51, at_limit: true, outcome: None },
    ];
    let players: Vec<PlayerWindow> =
        (0..11).map(|i| PlayerWindow { rating: 1000.0 + 50.0 * f64::from(i), wins: f64::from(i % 3), games: 2 }).collect();
    let s = calibration::summarize(&plans, &players);
    assert_eq!((s.plans, s.rated_plans, s.at_limit), (5, 4, 2));
    assert_eq!(s.bands.iter().map(|b| (b.from_pct, b.plans)).collect::<Vec<_>>(), [(40, 2), (50, 2)]);
    assert!((s.bands[0].predicted - 0.43).abs() < 1e-12 && (s.bands[0].actual - 0.5).abs() < 1e-12);
    assert!((s.bands[1].actual - 0.75).abs() < 1e-12);
    // 11 players: 2, 2, 2, 2, 3 (the rest in the strongest fifth), weakest first.
    let f: Vec<_> = s.fifths.iter().map(|f| f.unwrap()).collect();
    assert_eq!(f.iter().map(|f| f.players).collect::<Vec<_>>(), [2, 2, 2, 2, 3]);
    assert_eq!((f[0].elo_min, f[4].elo_max), (1000.0, 1500.0));
    assert!((f[0].win_rate - 0.25).abs() < 1e-12, "wins 0 + 1 of 4 battles");
    // Few players: empty fifths stay empty.
    let s = calibration::summarize(&[], &players[..3]);
    assert_eq!(s.fifths.iter().filter(|f| f.is_some()).count(), 3);
    assert!(s.bands.is_empty());
    assert_eq!(calibration::band_of(1.0), 19);
    assert_eq!(calibration::band_of(0.0), 0);

    // The week runs from Monday 06:00 UTC (turn change) to the next.
    let thu = Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
    let (from, to) = calibration::last_week(thu);
    assert_eq!((from, to), (Utc.with_ymd_and_hms(2026, 11, 30, 6, 0, 0).unwrap(), Utc.with_ymd_and_hms(2026, 12, 7, 6, 0, 0).unwrap()));
    let early = Utc.with_ymd_and_hms(2026, 12, 7, 5, 59, 0).unwrap();
    assert_eq!(calibration::last_week(early).1, Utc.with_ymd_and_hms(2026, 11, 30, 6, 0, 0).unwrap());
    let text = calibration::render(from, to, "v1", &s, &s);
    assert!(text.contains("admin only") && text.contains("| Elo fifth"));
}

// ---- Database ----------------------------------------------------------------

/// W835: tests that commit bot plans and Elo events of the current week hold
/// this lock, so the calibration report sees a stable week.
pub(super) static PLAN_DB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn db_bot_plan_is_stored_and_recomputed() {
    let Some(pool) = test_pool().await else { return };
    let _p = PLAN_DB.lock().await;
    let core = core_pool(&pool).await;
    let (_, turn, _) = current_turn(&pool).await.unwrap();
    let turn = u16::try_from(turn).unwrap();
    let tag = unique();
    let a = PlanHuman { player_id: Uuid::from_u64_pair(0x7E57_0001, tag), vt_type: vt("Vitzh") };
    let b = PlanHuman { player_id: Uuid::from_u64_pair(0x7E57_0002, tag), vt_type: vt("Falchion") };
    let req = BotPlanRequest {
        turn,
        sides: [
            PlanSideRequest { side: PlanSide::Hsd, humans: vec![a], bot_slots: 2 },
            PlanSideRequest { side: PlanSide::Prf, humans: vec![b], bot_slots: 2 },
        ],
    };
    let plan = bot_plan(&pool, &core, table(), Some(a.player_id), &req).await.unwrap();
    assert_eq!(plan.turn, turn);
    assert_eq!(plan.table_version, table().version);
    let (n, version, chance, limit, host): (i64, String, f64, bool, Option<Uuid>) = sqlx::query_as(
        "SELECT count(*) OVER (), table_version, win_chance, at_limit, host_player_id FROM battle_plan WHERE plan_id = $1",
    )
    .bind(plan.plan_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((n, version.as_str(), limit, host), (1, table().version.as_str(), plan.at_limit, Some(a.player_id)));
    assert!((chance - plan.win_chance).abs() < 1e-12);
    // Two veterans without a rating, Gen 1 against Gen 1 (W852: with the
    // combat values tracked in this database by the other tests). Before W978
    // the bot strengths evened out the difference to 50 % within the plan
    // tolerance; now both bot sides face a player and start at 100, so the
    // weaker side's bots may reach 300 first: 50 % or at the limit (since the
    // review of W978 "at the limit" at the floor only beyond the tolerance, so
    // this no longer passes for every plan at 100).
    let fair = (plan.win_chance - 0.5).abs() * 100.0 < table().plan_tolerance_pp + 0.05;
    assert!(fair || plan.at_limit, "{plan:?}");
    assert!(plan.sides.iter().all(|s| s.bot_strength.is_some_and(|s| s >= 100)), "{plan:?}");

    // Recompute from the stored input: the same plan.
    let (stored, again) = recompute_stored_plan(&pool, table(), plan.plan_id).await.unwrap();
    for k in ["plan_id", "table_version", "turn", "at_limit", "sides"] {
        if k == "sides" {
            for i in 0..2 {
                assert_eq!(stored[k][i]["bot_vts"], again[k][i]["bot_vts"]);
                assert_eq!(stored[k][i]["bot_strength"], again[k][i]["bot_strength"]);
            }
        } else {
            assert_eq!(stored[k], again[k], "{k}");
        }
    }
    assert!((stored["win_chance"].as_f64().unwrap() - again["win_chance"].as_f64().unwrap()).abs() < 1e-12);
    let other = StrengthTable { version: "other".into(), ..table().clone() };
    assert!(matches!(recompute_stored_plan(&pool, &other, plan.plan_id).await, Err(BotPlanError::TableVersion(..))));
    assert_eq!(recompute_stored_plan(&pool, table(), Uuid::nil()).await.unwrap_err(), BotPlanError::NotFound);

    // The host's turn must be the campaign turn.
    let mut stale = req.clone();
    stale.turn = turn + 1;
    assert!(matches!(bot_plan(&pool, &core, table(), None, &stale).await, Err(BotPlanError::TurnMismatch(..))));

    // Sorties of a side since a time (far in the future, so only this test's rows count).
    let since = Utc::now() + Duration::days(36_500);
    for (t, f) in [(vt("Blade"), "prf"), (vt("Blade"), "prf"), (vt("Decider"), "prf"), (vt("Vitzh"), "hsd")] {
        sqlx::query(
            "INSERT INTO battle_vt (sortied_at, identity_id, player_id, faction, vt_type, vt_types)
             VALUES ($1, $2, $3, $4::faction, $5, ARRAY[$5])",
        )
        .bind(since + Duration::seconds(1))
        .bind(Uuid::from_u64_pair(0x7E57_0003, tag))
        .bind(Uuid::from_u64_pair(0x7E57_0004, tag))
        .bind(f)
        .bind(t as i16)
        .execute(&pool)
        .await
        .unwrap();
    }
    let prf = load_sorties(&pool, PlanSide::Prf, since).await.unwrap();
    assert_eq!(prf, HashMap::from([(vt("Blade"), 2), (vt("Decider"), 1)]));
    sqlx::query("DELETE FROM battle_vt WHERE sortied_at > $1").bind(since).execute(&pool).await.unwrap();

    // The catalog of the campaign is the shop: no Jaralaccs side, prizes are filtered by the plan.
    let cat = load_catalog(&pool, Default::default()).await.unwrap();
    assert!(cat.len() >= 25 && cat.iter().all(|c| c.vt_type != 16 && c.vt_type != 18));
}

/// A unique number per test run (no random generator in the dependencies).
fn unique() -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    t ^ (u64::from(std::process::id()) << 40)
}

#[tokio::test]
async fn db_calibration_report_is_written_for_admins() {
    let Some(pool) = test_pool().await else { return };
    let _p = PLAN_DB.lock().await;
    let core = core_pool(&pool).await;
    let (_, turn, _) = current_turn(&pool).await.unwrap();
    let tag = unique();
    let a = Uuid::from_u64_pair(0x7E57_0011, tag);
    let req = BotPlanRequest {
        turn: u16::try_from(turn).unwrap(),
        sides: [
            PlanSideRequest { side: PlanSide::Hsd, humans: vec![PlanHuman { player_id: a, vt_type: vt("Vitzh") }], bot_slots: 2 },
            PlanSideRequest { side: PlanSide::Prf, humans: vec![], bot_slots: 3 },
        ],
    };
    let plan = bot_plan(&pool, &core, table(), Some(a), &req).await.unwrap();
    // The rated battle of the plan: side 0 won.
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(a).execute(&core).await.unwrap();
    let battle = super::rating::RatedBattle {
        battle_id: (tag & 0x7FFF_FFFF_FFFF) as i64,
        fought_at: Utc::now(),
        plan_id: Some(plan.plan_id),
        sides: [
            super::rating::RatedSide { humans: vec![a], bots: 2, bot_strength: plan.sides[0].bot_strength, vt_sum: plan.sides[0].vt_sum, vt_types: Vec::new() },
            super::rating::RatedSide { humans: vec![], bots: 3, bot_strength: plan.sides[1].bot_strength, vt_sum: plan.sides[1].vt_sum, vt_types: Vec::new() },
        ],
        outcome: super::rating::Outcome::Won(0),
        human_paired: false,
    };
    super::rating::apply_rated_battle(&core, table(), &battle).await.unwrap();

    // The week that holds now (report run a week later).
    let dir = std::env::temp_dir().join(format!("sbcampaign-w823-calibration-{tag}"));
    let now = Utc::now() + Duration::days(7);
    let path = calibration::write_report(&pool, &core, &dir, now).await.unwrap();
    assert_eq!(path, calibration::report_path(&dir, calibration::last_week(now).0));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("admin only, never public") && text.contains(&table().version));
    let week = text.split("## Since the start").next().unwrap();
    assert!(week.contains("| 50-55 % |") || week.contains("| 45-50 % |"), "{week}");
    assert!(!text.contains(&a.to_string()), "no player ids in the report");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
    }
    std::fs::remove_dir_all(&dir).unwrap();
    sqlx::query("DELETE FROM core.rating_event WHERE player_id = $1").bind(a).execute(&core).await.unwrap();
    sqlx::query("DELETE FROM core.rating WHERE player_id = $1").bind(a).execute(&core).await.unwrap();
}



// ---- W978: minimum strength against players ----------------------------------

/// The concept's table (c = 0) with the built-in minimum strength against
/// players (100).
fn concept_table_w978() -> StrengthTable {
    StrengthTable { min_strength_vs_humans: table().min_strength_vs_humans, ..concept_table() }
}

/// The built-in table without the minimum (the plans before W978).
fn table_before_w978() -> StrengthTable {
    StrengthTable { min_strength_vs_humans: 0, ..table().clone() }
}

/// The strengths of a plan.
fn strengths(p: &BotPlan) -> (Option<u16>, Option<u16>) {
    (p.sides[0].bot_strength, p.sides[1].bot_strength)
}

#[test]
fn w978_min_strength_vs_humans_parses() {
    let points = "points = [[0, 0], [300, 400]]\n";
    let with = |line: &str| StrengthTable::parse(&format!("version = \"v1\"\nbase = 1000\n{line}\n{points}"));
    assert_eq!(with("").unwrap().min_strength_vs_humans, 0, "missing = 0, the rule before W978");
    for ok in [0u16, 10, 100, 300] {
        assert_eq!(with(&format!("min_strength_vs_humans = {ok}")).unwrap().min_strength_vs_humans, ok);
    }
    for (bad, why) in [("15", "not a multiple of 10"), ("310", "above 300"), ("-10", "negative"), ("100.0", "not an integer"), ("\"100\"", "a string")] {
        assert!(
            matches!(with(&format!("min_strength_vs_humans = {bad}")), Err(StrengthTableError::Invalid(_))),
            "{why}"
        );
    }
    assert_eq!(table().min_strength_vs_humans, 100, "built-in table: veteran (user decision 20.12.)");
    assert_eq!(w852_table().min_strength_vs_humans, 0, "W852 fixture: no minimum");
    assert_eq!(StrengthTable::grid_from(100).collect::<Vec<_>>().len(), 21);
    assert_eq!((table().floor(true), table().floor(false)), (100, 0));
}

#[test]
fn w978_concept_table_never_below_the_minimum_against_players() {
    let t = concept_table_w978();
    let lobbies: Vec<(Vec<f64>, Vec<f64>)> = vec![
        (vec![1379.0], vec![]),
        (vec![1150.0], vec![]),
        (vec![1600.0], vec![]),
        (vec![1500.0], vec![1300.0]),
        (vec![1500.0, 1300.0], vec![1400.0]),
        (vec![1550.0, 1550.0], vec![]),
        (vec![900.0], vec![]),
        (vec![1100.0], vec![1700.0]),
        (vec![1200.0, 1200.0], vec![]),
    ];
    for (a, b) in &lobbies {
        let p = strength_case(&t, a, b);
        // Side 1 always faces the players of side 0; side 0 faces players
        // only when side 1 has some.
        let s1 = p.sides[1].bot_strength.unwrap();
        assert!(s1 >= 100, "{a:?} vs {b:?}: {p:?}");
        if !b.is_empty() {
            assert!(p.sides[0].bot_strength.unwrap() >= 100, "{a:?} vs {b:?}: {p:?}");
        }
        // Expectation and team strengths follow the chosen strengths (c = 0:
        // D is the team difference alone).
        let team = |h: &[f64], i: usize| {
            super::rating::team_strength(h, 3 - h.len() as u8, p.sides[i].bot_strength.map_or(0.0, |s| t.elo(s)))
        };
        assert!((p.sides[0].team_elo - team(a, 0)).abs() < 1e-9, "{a:?} vs {b:?}");
        assert!((p.sides[1].team_elo - team(b, 1)).abs() < 1e-9, "{a:?} vs {b:?}");
        assert!((p.win_chance - win_chance(p.sides[0].team_elo - p.sides[1].team_elo)).abs() < 1e-12, "{a:?} vs {b:?}");
    }
    // The concept's rows where the opposing bots were below 100 (60 / 90
    // against 300 / ...) now start at 100; rows already at 100 or above keep
    // their strengths.
    assert_eq!(strengths(&strength_case(&t, &[1379.0], &[])), (Some(100), Some(100)));
    assert_eq!(strengths(&strength_case(&t, &[1600.0], &[])), (Some(120), Some(300)));
    assert_eq!(strengths(&strength_case(&t, &[1500.0], &[1300.0])), (Some(100), Some(300)));
    assert_eq!(strengths(&strength_case(&t, &[1500.0, 1300.0], &[1400.0])), (Some(110), Some(110)));
    let weak = strength_case(&t, &[1150.0], &[]);
    assert_eq!(weak.sides[1].bot_strength, Some(100), "before W978: 60 against 60");
    // With minimum 0 the concept's table is unchanged (bot_strength_table_of_the_concept).
    assert_eq!(strengths(&strength_case(&concept_table(), &[1150.0], &[])), (Some(60), Some(60)));
}

#[test]
fn w978_prf_player_against_bots_no_longer_gets_strength_10() {
    // A PRF player (Blade, Elo 1200) with 3 own bots against 4 RB bots, turn
    // 8; and a PRF player (Prominence M3, Elo 1450) with 2 own bots against 4
    // RB bots, turn 6: before W978 the opposing bots got strength 10.
    for (turn, vt_name, elo, own, want_before, want) in
        [(8u16, "Blade", 1200.0, 3u8, (Some(70), Some(10)), (Some(130), Some(120))), (6, "Prominence M3", 1450.0, 2, (Some(60), Some(10)), (Some(130), Some(150)))]
    {
        let inp = input(turn, side(PlanSide::Prf, &[(vt_name, elo)], own, 1), side(PlanSide::Rb, &[], 4, 10));
        let before = compute_plan(&inp, &table_before_w978(), pid(5)).unwrap();
        assert_eq!(strengths(&before), want_before, "{vt_name}");
        let p = compute_plan(&inp, table(), pid(5)).unwrap();
        assert_eq!(strengths(&p), want, "{vt_name}");
        assert!(p.sides[1].bot_strength.unwrap() >= 100);
        // Still a fair battle: within the plan tolerance of 50 %.
        assert!((p.win_chance - 0.5).abs() <= table().plan_tolerance_pp / 100.0, "{vt_name}: {}", p.win_chance);
        assert!(!p.at_limit, "{vt_name}");
        assert_eq!(p.table_version, table().version);
    }
}

#[test]
fn w978_own_bots_against_a_bot_side_may_stay_below_the_minimum() {
    // A player's own bots face a side without players: their grid starts at 0.
    let inp = input(1, side(PlanSide::Hsd, &[("Vitzh", 1100.0)], 2, 1), side(PlanSide::Prf, &[], 3, 10));
    let p = compute_plan(&inp, table(), pid(5)).unwrap();
    assert_eq!(strengths(&p), (Some(40), Some(110)));
    assert!(!p.at_limit);
    // A strong player alone (concept table): the opposing bots reach 300, the
    // own bots go down to balance.
    let p = strength_case(&concept_table_w978(), &[2000.0], &[]);
    assert!(p.sides[0].bot_strength.unwrap() < 100 && p.sides[1].bot_strength.unwrap() >= 100, "{p:?}");
    // Players on both sides: all bots face players.
    let inp = input(8, side(PlanSide::Hsd, &[("Vitzh", 1379.0), ("Vitzh", 1379.0)], 1, 1), side(PlanSide::Prf, &[("Falchion", 1379.0)], 2, 10));
    let before = compute_plan(&inp, &table_before_w978(), pid(5)).unwrap();
    let p = compute_plan(&inp, table(), pid(5)).unwrap();
    assert_eq!((strengths(&before), strengths(&p)), ((Some(120), Some(80)), (Some(100), Some(100))));
}

#[test]
fn w978_at_limit_at_the_floor_of_the_side() {
    // One HSD veteran with 2 own bots against 3 PRF bots, turn 4: the PRF bots
    // sit at their floor 100 (before W978 70), but the plan is fair (49.6 %):
    // not at the limit (review W978, SOLL 1).
    let inp = input(4, side(PlanSide::Hsd, &[("Vitzh", 1379.0)], 2, 1), side(PlanSide::Prf, &[], 3, 10));
    let before = compute_plan(&inp, &table_before_w978(), pid(5)).unwrap();
    assert_eq!(strengths(&before), (Some(140), Some(70)));
    assert!(!before.at_limit);
    let p = compute_plan(&inp, table(), pid(5)).unwrap();
    assert_eq!(strengths(&p), (Some(110), Some(100)));
    assert!((p.win_chance - 0.5).abs() * 100.0 <= table().plan_tolerance_pp, "{p:?}");
    assert!(!p.at_limit, "{p:?}");
    // Two strong players with 1 bot against 3 players (c = 0): their bot
    // would need less than 100, the floor holds it there, the other side has
    // no bots to even it out and the plan misses 50 %: at the limit by the
    // floor alone (not at 0 or 300).
    let p = strength_case(&concept_table_w978(), &[1700.0, 1700.0], &[1500.0, 1500.0, 1500.0]);
    assert_eq!(strengths(&p), (Some(100), None), "{p:?}");
    assert!((p.win_chance - 0.5).abs() * 100.0 > table().plan_tolerance_pp, "{p:?}");
    assert!(p.at_limit, "{p:?}");
    // Own bots at 100 against a bot side are not at their floor (0).
    let inp = input(4, side(PlanSide::Prf, &[("Falchion", 1379.0)], 2, 1), side(PlanSide::Hsd, &[], 3, 10));
    let p = compute_plan(&inp, table(), pid(5)).unwrap();
    assert_eq!(strengths(&p), (Some(100), Some(110)));
    assert!(!p.at_limit, "{p:?}");
    // The concept's weak player (900): both ends.
    let weak = strength_case(&concept_table_w978(), &[900.0], &[]);
    assert!(weak.at_limit && weak.sides[1].bot_strength.unwrap() >= 100, "{weak:?}");
}
