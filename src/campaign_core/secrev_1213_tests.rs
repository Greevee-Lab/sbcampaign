// SPDX-License-Identifier: AGPL-3.0-only
//! Security review 13.12.2026, M1: the combat values of the VT types
//! (`core.vt_rating`) follow only paired battles with humans on both sides,
//! and at most `turn_drift` per turn and type. Synthetic data only; database
//! tests as in `tests.rs` (own start value version per run: the core tables
//! are shared with every other test and not rolled back).
//!
//! - `m1_*`: the pure parts (source flag, bound per turn, table key).
//! - `db_m1_bot_farm_*`: a host farming bot battles (and an unpaired result)
//!   never moves the values; the players' Elo still counts.
//! - `db_m1_paired_*`: two humans who arrange their results move a type at
//!   most `turn_drift` per turn.
//! - The farm through the whole settlement (cap included):
//!   `bot_result_tests::db_bot_result_single_host_cannot_farm`.

use super::{
    battle::{self, ScoredPilot},
    bot_result::BattleBots,
    bot_result_tests::uid,
    bot_strength::table,
    rating::{self, Outcome, RatedBattle, RatedSide},
    takt_tests::utc,
    tests::{core_pool, test_pool},
    vt_combat::{self, CombatValues, TURN_DRIFT_DEFAULT, VtCombatConfig, VtStep, bound_turn, turn_window},
};
use chrono::Duration;
use uuid::Uuid;

fn side(humans: Vec<Uuid>, bots: u8, types: Vec<u16>) -> RatedSide {
    RatedSide { humans, bots, bot_strength: (bots > 0).then_some(100), vt_sum: 0, vt_types: types }
}

/// Battle ids of one test run (256 per player id; the core is not rolled back).
fn id_base(p: Uuid) -> i64 {
    let (hi, lo) = p.as_u64_pair();
    (((hi & 0xFFFF_FFFF) << 16) | ((lo & 0xFF) << 8)) as i64
}

/// The built-in table with an own start value version.
fn own_table(tag: &str) -> (super::bot_strength::StrengthTable, VtCombatConfig) {
    let mut t = table().clone();
    t.vt_combat.as_mut().unwrap().version = format!("{tag}-{}", uid().simple());
    let cfg = t.vt_combat.clone().unwrap();
    (t, cfg)
}

async fn players(core: &sqlx::PgPool, n: usize) -> Vec<Uuid> {
    let mut out = Vec::new();
    for _ in 0..n {
        let p = uid();
        sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(p).execute(core).await.unwrap();
        out.push(p);
    }
    out
}

async fn events_of(core: &sqlx::PgPool, version: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM vt_rating_event WHERE seed_version = $1").bind(version).fetch_one(core).await.unwrap()
}

async fn rating_events_of(core: &sqlx::PgPool, p: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM rating_event WHERE player_id = $1").bind(p).fetch_one(core).await.unwrap()
}

/// The source sets `human_paired`: no bot party and humans on both sides.
#[test]
fn m1_rated_battle_marks_human_pairing() {
    let at = utc(2027, 2, 1, 12, 0);
    let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let sp = |p: Uuid, s: &str| ScoredPilot { player_id: p, side: Some(s.into()), vt_type: Some(0) };
    // Humans against humans, no bots.
    let pvp = battle::rated_battle(1, at, Some("hsd"), false, &[sp(a, "hsd"), sp(b, "prf")], None).unwrap();
    assert!(pvp.human_paired && pvp.tracks_combat_values());
    let bots = |bot_only: bool, count: [u8; 2]| BattleBots {
        plan_id: Uuid::from_u128(42),
        sides: ["hsd".into(), "prf".into()],
        count,
        strength: count.map(|n| (n > 0).then_some(100)),
        vt_sum: [0, 0],
        vt_types: count.map(|n| vec![7; usize::from(n)]),
        bot_only,
    };
    // Humans on both sides with bots beside them (a paired battle, the bots no party).
    let mixed = battle::rated_battle(1, at, Some("prf"), false, &[sp(a, "hsd"), sp(b, "prf"), sp(c, "prf")], Some(&bots(false, [2, 1]))).unwrap();
    assert!(mixed.human_paired && mixed.tracks_combat_values());
    // The bots were a party: never, whatever the sides hold.
    let farm = battle::rated_battle(1, at, Some("hsd"), false, &[sp(a, "hsd")], Some(&bots(true, [2, 3]))).unwrap();
    assert!(!farm.human_paired && !farm.tracks_combat_values());
    // A side without humans never tracks, even if a source set the flag.
    let wrong = RatedBattle { human_paired: true, ..farm.clone() };
    assert!(!wrong.tracks_combat_values());
}

/// The bound per turn (pure): at most `turn_drift` from the base; a value
/// already outside the band only moves back towards it.
#[test]
fn m1_bound_per_turn() {
    let cfg = table().vt_combat.clone().unwrap();
    assert_eq!(cfg.turn_drift, TURN_DRIFT_DEFAULT);
    let mut base = CombatValues::seeds(&cfg);
    base.values[27] = 100.0;
    let step = |before: f64, after: f64| vec![VtStep { vt_type: 27, before, after }];
    let after = |b: f64, a: f64| bound_turn(&cfg, &base, step(b, a))[0].after;
    assert_eq!(after(100.0, 104.0), 104.0, "inside the band");
    assert_eq!(after(108.0, 115.0), 110.0, "up to base + 10");
    assert_eq!(after(92.0, 80.0), 90.0, "down to base - 10");
    assert_eq!(after(130.0, 135.0), 130.0, "outside: not further out");
    assert_eq!(after(130.0, 120.0), 120.0, "outside: back towards the band");
    assert_eq!(after(130.0, 60.0), 90.0, "but not beyond it");
    // Other types keep their own base.
    let s = bound_turn(&cfg, &base, vec![VtStep { vt_type: 0, before: 0.0, after: 30.0 }]);
    assert_eq!(s[0].after, base.get(0) + TURN_DRIFT_DEFAULT);
    // The turn: Monday 06:00 UTC to Monday 06:00 UTC.
    assert_eq!(turn_window(utc(2027, 1, 6, 12, 0)), (utc(2027, 1, 4, 6, 0), utc(2027, 1, 11, 6, 0)));
    assert_eq!(turn_window(utc(2027, 1, 4, 6, 0)).0, utc(2027, 1, 4, 6, 0));
    assert_eq!(turn_window(utc(2027, 1, 4, 5, 59)).1, utc(2027, 1, 4, 6, 0));
}

/// Table key `turn_drift`: default 10, 0..1000.
#[test]
fn m1_turn_drift_of_the_table() {
    let base = "version = \"v\"\nrate = 8\nmax_drift = 400\ngen1 = 0\ngen2_weak = -1\ngen2_strong = 1\ngen3 = 2\njar_n = 0\njar_claim = 1\nprize = 2\n";
    let parse = |extra: &str| VtCombatConfig::parse(&format!("{base}{extra}").parse::<toml::Table>().unwrap());
    assert_eq!(parse("").unwrap().turn_drift, TURN_DRIFT_DEFAULT);
    assert_eq!(parse("turn_drift = 4\n").unwrap().turn_drift, 4.0);
    assert_eq!(parse("turn_drift = 0\n").unwrap().turn_drift, 0.0);
    assert!(parse("turn_drift = -1\n").is_err());
    assert!(parse("turn_drift = 1001\n").is_err());
    assert!(parse("turn_drift = \"x\"\n").is_err());
}

/// A host farming bot battles (all won, also far over any cap) and an
/// unpaired result never move the combat values; his Elo still counts.
#[tokio::test]
async fn db_m1_bot_farm_and_unpaired_never_move_combat_values() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let (t, cfg) = own_table("m1-farm");
    let p = players(&core, 2).await;
    let (host, other) = (p[0], p[1]);
    let ids = id_base(host);
    let t0 = utc(2028, 3, 6, 7, 0);
    for i in 0..30 {
        let b = RatedBattle {
            battle_id: ids + i,
            fought_at: t0 + Duration::minutes(10 * i),
            plan_id: None,
            sides: [side(vec![host], 4, vec![0, 15, 15, 15, 15]), side(vec![], 5, vec![7, 7, 7, 7, 7])],
            outcome: Outcome::Won(0),
            human_paired: false,
        };
        assert!(matches!(rating::apply_rated_battle(&core, &t, &b).await.unwrap(), rating::Applied::Rated(_)));
    }
    // Unpaired between two humans (a source that did not pair it).
    let b = RatedBattle {
        battle_id: ids + 100,
        fought_at: t0 + Duration::hours(10),
        plan_id: None,
        sides: [side(vec![host], 0, vec![15]), side(vec![other], 0, vec![7])],
        outcome: Outcome::Won(0),
        human_paired: false,
    };
    rating::apply_rated_battle(&core, &t, &b).await.unwrap();
    assert_eq!(events_of(&core, &cfg.version).await, 0, "no step of any type");
    let mut conn = core.acquire().await.unwrap();
    assert_eq!(vt_combat::load_values(&mut conn, &cfg).await.unwrap(), CombatValues::seeds(&cfg), "still the start values");
    // The players' Elo counts every battle (user decision 12.12.2026).
    assert_eq!(rating_events_of(&core, host).await, 31);
    assert_eq!(rating_events_of(&core, other).await, 1);
}

/// Two humans who arrange their results: within one turn a type moves at most
/// `turn_drift` (10) from its value at the turn's first battle; the next turn
/// may add at most another 10.
#[tokio::test]
async fn db_m1_paired_battles_bounded_per_turn() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let (t, cfg) = own_table("m1-paired");
    let p = players(&core, 2).await;
    let (me, you) = (p[0], p[1]);
    let ids = id_base(me);
    let seeds = CombatValues::seeds(&cfg);
    let mut conn = core.acquire().await.unwrap();
    let battle = |i: i64, at| RatedBattle {
        battle_id: ids + i,
        fought_at: at,
        plan_id: None,
        sides: [side(vec![me], 0, vec![27]), side(vec![you], 0, vec![15])],
        outcome: Outcome::Won(0),
        human_paired: true,
    };
    // Turn 1 (Monday 06:00 .. next Monday 06:00): 20 arranged wins.
    let t1 = utc(2028, 3, 6, 7, 0);
    let first = battle(0, t1);
    rating::apply_rated_battle(&core, &t, &first).await.unwrap();
    let v1 = vt_combat::load_values(&mut conn, &cfg).await.unwrap();
    assert!(v1.get(27) > seeds.get(27) && v1.get(15) < seeds.get(15), "a paired battle moves the values");
    for i in 1..20 {
        rating::apply_rated_battle(&core, &t, &battle(i, t1 + Duration::hours(i))).await.unwrap();
    }
    let v = vt_combat::load_values(&mut conn, &cfg).await.unwrap();
    assert_eq!(v.get(27), seeds.get(27) + cfg.turn_drift, "at the bound of the turn");
    assert_eq!(v.get(15), seeds.get(15) - cfg.turn_drift);
    assert_eq!(events_of(&core, &cfg.version).await, 40, "every battle is recorded");
    // Turn 2: again at most 10 further.
    let t2 = t1 + Duration::days(7);
    for i in 20..40 {
        rating::apply_rated_battle(&core, &t, &battle(i, t2 + Duration::hours(i - 20))).await.unwrap();
    }
    let v2 = vt_combat::load_values(&mut conn, &cfg).await.unwrap();
    assert!(v2.get(27) > v.get(27) && v2.get(27) <= seeds.get(27) + 2.0 * cfg.turn_drift + 1e-9, "{}", v2.get(27));
    assert!(v2.get(15) < v.get(15) && v2.get(15) >= seeds.get(15) - 2.0 * cfg.turn_drift - 1e-9, "{}", v2.get(15));
    // A late battle of turn 1 does not push turn 1's types beyond its band.
    rating::apply_rated_battle(&core, &t, &battle(40, t1 + Duration::days(6))).await.unwrap();
    let v3 = vt_combat::load_values(&mut conn, &cfg).await.unwrap();
    assert_eq!((v3.get(27), v3.get(15)), (v2.get(27), v2.get(15)), "already outside turn 1's band: not further out");
}
