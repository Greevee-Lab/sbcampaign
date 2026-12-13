// SPDX-License-Identifier: AGPL-3.0-only
//! Tests of the internal Elo (K15): the examples of the Steelbound campaign
//! concept §12.1, the provisional phase and the return after 8 weeks, the
//! core tables and the privacy rule (the Elo is never public). Synthetic data
//! only; database tests as in `tests.rs`.

use super::{
    bot_strength::{table, win_chance},
    public::{PublicConfig, Placeholders, build_all, collect, render, render_pilots},
    rating::*,
    tests::{core_pool, test_pool},
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use std::collections::HashMap;
use uuid::Uuid;

fn pid(n: u64) -> Uuid {
    Uuid::from_u64_pair(0x7E57_E10, n)
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 7, 20, 0, 0).unwrap()
}

fn side(humans: &[Uuid], bots: u8, strength: Option<u16>) -> RatedSide {
    RatedSide { humans: humans.to_vec(), bots, bot_strength: strength, vt_sum: 0, vt_types: Vec::new() }
}

fn battle(id: i64, at: DateTime<Utc>, a: RatedSide, b: RatedSide, outcome: Outcome) -> RatedBattle {
    RatedBattle { battle_id: id, fought_at: at, plan_id: None, sides: [a, b], outcome, human_paired: true }
}

fn established(rating: f64) -> PlayerRating {
    PlayerRating { rating, games: 30, provisional_left: 0, updated_at: Some(t0() - Duration::days(1)) }
}

fn update_of(u: &[RatingUpdate], p: Uuid) -> &RatingUpdate {
    u.iter().find(|x| x.player_id == p).unwrap()
}

// ---- §12.1 examples ----------------------------------------------------------

#[test]
fn elo_examples_of_the_concept() {
    let t = table();
    // Balanced plan (E = 50 %): one player with two veteran bots against three veteran bots.
    let me = pid(1);
    let b = |o| battle(1, t0(), side(&[me], 2, Some(100)), side(&[], 3, Some(100)), o);
    let before = HashMap::from([(me, established(1379.0))]);
    let win = rate_battle(t, &b(Outcome::Won(0)), &before, None).unwrap();
    assert_eq!(win.len(), 1, "bots are anchors, only the player changes");
    assert_eq!(win[0].expected, 0.5);
    assert_eq!(win[0].after - win[0].before, 10.0, "win +10");
    let loss = rate_battle(t, &b(Outcome::Won(1)), &before, None).unwrap();
    assert_eq!(loss[0].after - loss[0].before, -10.0, "loss -10");
    let draw = rate_battle(t, &b(Outcome::Draw), &before, None).unwrap();
    assert_eq!(draw[0].after, draw[0].before, "draw at 50 %: no change");
    // New pilots: +-20 (K 40), starting at the veteran (1379).
    let new = rate_battle(t, &b(Outcome::Won(0)), &HashMap::new(), None).unwrap();
    assert_eq!((new[0].before, new[0].after, new[0].k), (1379.0, 1399.0, 40.0));
    let new = rate_battle(t, &b(Outcome::Won(1)), &HashMap::new(), None).unwrap();
    assert_eq!(new[0].after, 1359.0);

    // Three players per side without bots, mean 1450 against 1350 (E = 64 %):
    // win of the favourites +7, loss -13.
    let a: Vec<Uuid> = (10..13).map(pid).collect();
    let c: Vec<Uuid> = (20..23).map(pid).collect();
    let mut before = HashMap::new();
    for (p, r) in a.iter().zip([1400.0, 1450.0, 1500.0]) {
        before.insert(*p, established(r));
    }
    for (p, r) in c.iter().zip([1300.0, 1350.0, 1400.0]) {
        before.insert(*p, established(r));
    }
    let fav = |o| rate_battle(t, &battle(2, t0(), side(&a, 0, None), side(&c, 0, None), o), &before, None).unwrap();
    let won = fav(Outcome::Won(0));
    let e = update_of(&won, a[0]).expected;
    assert!((e - 0.640).abs() < 0.001, "E = {e}");
    for p in &a {
        let u = update_of(&won, *p);
        assert_eq!((u.after - u.before).round(), 7.0);
    }
    for p in &c {
        let u = update_of(&won, *p);
        assert_eq!((u.after - u.before).round(), -7.0, "the other side loses what the favourites win");
        assert!((u.expected - (1.0 - e)).abs() < 1e-12);
    }
    let lost = fav(Outcome::Won(1));
    for p in &a {
        let u = update_of(&lost, *p);
        assert_eq!((u.after - u.before).round(), -13.0);
    }
}

#[test]
fn team_strength_uses_bot_anchors() {
    let t = table();
    // 1 500 + 2 veteran bots against 1 300 + 2 godlike bots: the means decide.
    let a = pid(30);
    let b = pid(31);
    let before = HashMap::from([(a, established(1500.0)), (b, established(1300.0))]);
    let u = rate_battle(t, &battle(3, t0(), side(&[a], 2, Some(100)), side(&[b], 2, Some(300)), Outcome::Won(0)), &before, None).unwrap();
    let ta = (1500.0 + 2.0 * 1379.0) / 3.0;
    let tb = (1300.0 + 2.0 * 1475.0) / 3.0;
    let e = 1.0 / (1.0 + 10f64.powf(-(ta - tb) / 400.0));
    assert!((update_of(&u, a).expected - e).abs() < 1e-12);
    assert!((e - 0.5).abs() < 0.005, "the plan of §12.2 is balanced");
    // With a VT factor c the VT sums count (the bot VT sums are equal here).
    assert_eq!(expectation(1400.0, 1400.0, 0.0, 50.0, [120, 60], 3.0), 0.5);
    assert!(expectation(1400.0, 1400.0, 1.0, 50.0, [120, 60], 3.0) > 0.5);
}

/// The built-in table without `[vt_combat]` (W852): the VT part is `c` x
/// value, the rule of W840 for tables without combat values.
fn c_table() -> super::bot_strength::StrengthTable {
    let mut t = table().clone();
    t.vt_combat = None;
    t
}

/// A side with VT sum `vt` (the other fields as [`side`]).
fn side_vt(humans: &[Uuid], bots: u8, strength: Option<u16>, vt: i32) -> RatedSide {
    RatedSide { vt_sum: vt, ..side(humans, bots, strength) }
}

/// §12.1 with the measured factor c = 3.5 (W828) and the limit of the VT
/// difference per member at +-50 value points (W840).
#[test]
fn vt_factor_example_of_the_concept_with_c_3_5() {
    let t = &c_table();
    assert_eq!((t.vt_factor, t.vt_diff_cap), (3.5, 50.0));
    // W828: 10 value points per member = 35 Elo, about 5 percentage points.
    let e = expectation(1379.0, 1379.0, t.vt_factor, t.vt_diff_cap, [60, 30], 3.0);
    assert!((e - win_chance(35.0)).abs() < 1e-12);
    assert!((e - 0.5502).abs() < 1e-4, "{e}");

    // §12.1 example, three players per side without bots, mean 1450 against
    // 1350: equal VT sums -> E = 64 %, +7 / -13 as without c.
    let a: Vec<Uuid> = (50..53).map(pid).collect();
    let c: Vec<Uuid> = (60..63).map(pid).collect();
    let mut before = HashMap::new();
    for (p, r) in a.iter().zip([1400.0, 1450.0, 1500.0]) {
        before.insert(*p, established(r));
    }
    for (p, r) in c.iter().zip([1300.0, 1350.0, 1400.0]) {
        before.insert(*p, established(r));
    }
    let fav = |vt: [i32; 2], o| {
        rate_battle(t, &battle(5, t0(), side_vt(&a, 0, None, vt[0]), side_vt(&c, 0, None, vt[1]), o), &before, None).unwrap()
    };
    let won = fav([90, 90], Outcome::Won(0));
    let u = update_of(&won, a[0]);
    assert!((u.expected - 0.640).abs() < 0.001, "E = {}", u.expected);
    assert_eq!((u.after - u.before).round(), 7.0);
    // The favourites fly 10 value points more per member (120 against 90):
    // D = 100 + 3.5 x 10 = 135 -> E = 68.5 %, win +6.3, loss -13.7 (K 20).
    let won = fav([120, 90], Outcome::Won(0));
    let lost = fav([120, 90], Outcome::Won(1));
    let e = 1.0 / (1.0 + 10f64.powf(-135.0 / 400.0));
    assert!((e - 0.6851).abs() < 1e-4, "{e}");
    for p in &a {
        let (w, l) = (update_of(&won, *p), update_of(&lost, *p));
        assert!((w.expected - e).abs() < 1e-12, "{}", w.expected);
        assert!((w.after - w.before - 20.0 * (1.0 - e)).abs() < 1e-9);
        assert!((l.after - l.before + 20.0 * e).abs() < 1e-9);
        assert_eq!(((10.0 * (w.after - w.before)).round(), (10.0 * (l.after - l.before)).round()), (63.0, -137.0));
    }
    // The other way round the VT difference favours the weaker side.
    let u = fav([90, 120], Outcome::Won(0));
    assert!((update_of(&u, a[0]).expected - win_chance(100.0 - 35.0)).abs() < 1e-12);
}

#[test]
fn vt_difference_is_limited_to_50_per_member() {
    let t = &c_table();
    let ex = |vt: [i32; 2], size: f64| expectation(1400.0, 1400.0, t.vt_factor, t.vt_diff_cap, vt, size);
    // Up to the limit linear: 48 per member (the largest measured, W828) = 168 Elo.
    assert!((ex([144, 0], 3.0) - win_chance(3.5 * 48.0)).abs() < 1e-12);
    assert!((ex([150, 0], 3.0) - win_chance(175.0)).abs() < 1e-12);
    // A difference of 60 per member counts as 50, both ways and for any size.
    assert_eq!(ex([180, 0], 3.0), ex([150, 0], 3.0));
    assert_eq!(ex([0, 180], 3.0), ex([0, 150], 3.0));
    assert_eq!(ex([300, 0], 5.0), ex([250, 0], 5.0));
    assert!((ex([0, 300], 5.0) - win_chance(-175.0)).abs() < 1e-12);
    assert!(ex([180, 0], 3.0) < win_chance(3.5 * 60.0), "without the limit it would be 210 Elo");
    assert_eq!(vt_term(3.5, 50.0, [180, 0], 3.0), 175.0);
    assert_eq!(vt_term(3.5, 50.0, [-180, 0], 3.0), -175.0);
    assert_eq!(vt_term(0.0, 50.0, [180, 0], 3.0), 0.0, "c = 0: no VT term");
    assert_eq!(vt_term(3.5, 50.0, [180, 0], 0.0), 0.0, "no members: no VT term");

    // The same in the Elo update (K15): a battle with 60 per member is rated
    // like one with 50.
    let me = pid(70);
    let before = HashMap::from([(me, established(1379.0))]);
    let rate = |vt: [i32; 2]| {
        let b = battle(7, t0(), side_vt(&[me], 2, Some(100), vt[0]), side_vt(&[], 3, Some(100), vt[1]), Outcome::Won(1));
        rate_battle(t, &b, &before, None).unwrap().remove(0)
    };
    let (sixty, fifty) = (rate([200, 20]), rate([170, 20]));
    assert_eq!((sixty.expected, sixty.after), (fifty.expected, fifty.after));
    assert!((fifty.expected - win_chance(175.0)).abs() < 1e-12);
    assert!((fifty.after - (1379.0 - 20.0 * win_chance(175.0))).abs() < 1e-9);
}

#[test]
fn provisional_phase_and_return_after_eight_weeks() {
    let t = table();
    let me = pid(40);
    let mut r: Option<PlayerRating> = None;
    let mut at = t0();
    let play = |r: &mut Option<PlayerRating>, at: DateTime<Utc>| -> f64 {
        let before: HashMap<Uuid, PlayerRating> = r.iter().map(|x| (me, *x)).collect();
        let u = rate_battle(t, &battle(4, at, side(&[me], 2, Some(100)), side(&[], 3, Some(100)), Outcome::Won(0)), &before, None)
            .unwrap()
            .remove(0);
        *r = Some(PlayerRating { rating: u.after, games: u.games, provisional_left: u.provisional_left, updated_at: Some(at) });
        u.k
    };
    // K 40 for the first 10 battles, then 20.
    let ks: Vec<f64> = (0..12)
        .map(|_| {
            at += Duration::hours(1);
            play(&mut r, at)
        })
        .collect();
    assert_eq!(ks, [[40.0; 10].as_slice(), &[20.0, 20.0]].concat());
    assert_eq!(r.unwrap().games, 12);
    // 55 days without a battle: still established.
    at += Duration::days(55);
    assert_eq!(play(&mut r, at), 20.0);
    // 8 weeks without a battle: 5 battles provisional again.
    at += Duration::days(56);
    let ks: Vec<f64> = (0..7)
        .map(|_| {
            let k = play(&mut r, at);
            at += Duration::hours(1);
            k
        })
        .collect();
    assert_eq!(ks, [40.0, 40.0, 40.0, 40.0, 40.0, 20.0, 20.0]);
    // A returning player still provisional keeps the larger count.
    let p = PlayerRating { rating: 1379.0, games: 2, provisional_left: 8, updated_at: Some(t0()) };
    assert_eq!(p.provisional_at(t0() + Duration::days(100)), 8);
    assert_eq!(p.provisional_at(t0() + Duration::days(1)), 8);
}

#[test]
fn bad_battles_are_refused() {
    let t = table();
    let a = pid(50);
    let cases = [
        battle(5, t0(), side(&[a], 2, Some(100)), side(&[a], 2, Some(100)), Outcome::Won(0)),
        battle(5, t0(), side(&[], 3, Some(100)), side(&[], 3, Some(100)), Outcome::Won(0)),
        battle(5, t0(), side(&[a], 2, None), side(&[], 3, Some(100)), Outcome::Won(0)),
        battle(5, t0(), side(&[a], 2, Some(301)), side(&[], 3, Some(100)), Outcome::Won(0)),
        battle(5, t0(), side(&[a], 2, Some(100)), side(&[], 0, None), Outcome::Won(0)),
        battle(5, t0(), side(&[a], 2, Some(100)), side(&[], 3, Some(100)), Outcome::Won(2)),
    ];
    for b in cases {
        assert!(matches!(rate_battle(t, &b, &HashMap::new(), None), Err(RatingError::Invalid(5, _))), "{b:?}");
    }
}

// ---- Database ----------------------------------------------------------------

/// A synthetic core player (and, with `name`, a campaign account with a
/// display name and a leaderboard row, so that the export shows the pilot).
async fn player(pool: &sqlx::PgPool, name: Option<&str>, round: i16) -> Uuid {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = (t ^ SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_mul(7919)) & 0xFFFF_FFFF_FFFF;
    let p = Uuid::from_u64_pair(0x7E57_E1_0000, n);
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(p).execute(pool).await.unwrap();
    if let Some(name) = name {
        sqlx::query("INSERT INTO accounts (xuid, xname, faction) VALUES ($1, 'SbcEloTest', 'hsd')")
            .bind(p)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO core.display_name (player_id, name, name_key, skeleton) VALUES ($1, $2, $3, $3)")
            .bind(p)
            .bind(name)
            .bind(name.to_lowercase())
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO leaderboard (xuid, faction, round, turn, \"map\", stat1, stat2, stat3, stat4, stat5, stat6, stat7, stat8, stat9, stat10)
             VALUES ($1, 'hsd', $2, 1, 0, 10, 20, 3, 500, 1, 1, 1, 0, 0, 0)",
        )
        .bind(p)
        .bind(round)
        .execute(pool)
        .await
        .unwrap();
    }
    p
}

#[tokio::test]
async fn db_rating_is_applied_once_in_the_core() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let t = table();
    let a = player(&pool, None, 0).await;
    let b = player(&pool, None, 0).await;
    let id = (Utc::now().timestamp_nanos_opt().unwrap() & 0x7FFF_FFFF_FFFF) as i64;
    let at = Utc::now() - Duration::days(200);
    let plan = Uuid::from_u64_pair(0x7E57_91A4, id as u64);

    // 1 against 1 with bots: both new (veteran), a wins.
    let mut first = battle(id, at, side(&[a], 2, Some(100)), side(&[b], 2, Some(100)), Outcome::Won(0));
    first.plan_id = Some(plan);
    let Applied::Rated(u) = apply_rated_battle(&core, t, &first).await.unwrap() else { panic!("not rated") };
    assert_eq!(u.len(), 2);
    assert_eq!(apply_rated_battle(&core, t, &first).await.unwrap(), Applied::AlreadyRated, "once per battle");

    let row: (f64, i32, i16, DateTime<Utc>) =
        sqlx::query_as("SELECT rating, games, provisional_left, updated_at FROM rating WHERE player_id = $1")
            .bind(a)
            .fetch_one(&core)
            .await
            .unwrap();
    assert_eq!((row.0, row.1, row.2), (1399.0, 1, 9));
    assert!((row.3 - at).num_milliseconds().abs() < 1);
    let ev: Vec<(i64, i16, f64, f64, f64, f64, i16, Option<Uuid>)> = sqlx::query_as(
        "SELECT battle_id, side, rating_before, rating_after, expected, result, k, plan_id
         FROM rating_event WHERE battle_id = $1 ORDER BY side",
    )
    .bind(id)
    .fetch_all(&core)
    .await
    .unwrap();
    assert_eq!(ev, [
        (id, 0, 1379.0, 1399.0, 0.5, 1.0, 40, Some(plan)),
        (id, 1, 1379.0, 1359.0, 0.5, 0.0, 40, Some(plan)),
    ]);

    // Battles are applied in time order; nine more battles end the provisional phase of a.
    let later: Vec<RatedBattle> = (1..=10)
        .rev()
        .map(|i| battle(id + i, at + Duration::hours(i), side(&[a], 2, Some(100)), side(&[], 3, Some(100)), Outcome::Draw))
        .collect();
    let done = apply_rated_battles(&core, t, &later).await.unwrap();
    let ks: Vec<f64> = done
        .iter()
        .map(|d| match d {
            Applied::Rated(u) => u[0].k,
            Applied::AlreadyRated => 0.0,
        })
        .collect();
    assert_eq!(ks, [[40.0; 9].as_slice(), &[20.0]].concat(), "oldest first: 9 provisional, then K 20");
    let (games, prov): (i32, i16) = sqlx::query_as("SELECT games, provisional_left FROM rating WHERE player_id = $1")
        .bind(a)
        .fetch_one(&core)
        .await
        .unwrap();
    assert_eq!((games, prov), (11, 0));

    // 8 weeks later: provisional again (5).
    let back = battle(id + 20, at + Duration::days(70), side(&[a], 2, Some(100)), side(&[], 3, Some(100)), Outcome::Won(0));
    let Applied::Rated(u) = apply_rated_battle(&core, t, &back).await.unwrap() else { panic!("not rated") };
    assert_eq!((u[0].k, u[0].provisional_left), (40.0, 4));
    let elo = load_ratings(&core, &[a, b, pid(999)]).await.unwrap();
    assert_eq!(elo.len(), 2, "players without a rated battle are missing (= veteran)");
}

#[tokio::test]
async fn db_rating_lives_in_the_core_without_cross_links() {
    let Some(pool) = test_pool().await else { return };
    let q = |sql: &'static str| sqlx::query_scalar::<_, bool>(sql).fetch_one(&pool);
    assert!(q("SELECT to_regclass('core.rating') IS NOT NULL AND to_regclass('core.rating_event') IS NOT NULL").await.unwrap());
    assert!(q("SELECT to_regclass('public.rating') IS NULL AND to_regclass('public.battle_plan') IS NOT NULL").await.unwrap());
    // No foreign key between core and campaign in either direction (a season
    // reset empties the campaign alone; the core survives it).
    let cross: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint c JOIN pg_class r ON r.oid = c.confrelid
         WHERE c.contype = 'f' AND c.connamespace <> r.relnamespace
           AND c.conrelid IN ('core.rating'::regclass, 'core.rating_event'::regclass, 'public.battle_plan'::regclass)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(cross, 0);
}

// ---- Privacy: the Elo is never public ----------------------------------------

#[test]
fn public_export_does_not_read_elo_or_plans() {
    let src = include_str!("public.rs").to_lowercase();
    let words: std::collections::HashSet<&str> = src.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
    for word in ["rating", "ratings", "rating_event", "battle_plan", "bot_plan", "elo", "win_chance", "bot_strength"] {
        assert!(!words.contains(word), "public.rs mentions {word}: the Elo and the bot plans must never be exported");
    }
}

#[tokio::test]
async fn db_elo_not_in_the_public_export() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let round = 2000 + (Utc::now().timestamp_subsec_nanos() % 28000) as i16;
    let name = format!("Elo Pilot {}", Utc::now().timestamp_subsec_micros() % 100_000);
    let a = player(&pool, Some(&name), round).await;
    // A distinctive rating and a stored plan.
    sqlx::query("INSERT INTO core.rating (player_id, rating, games, provisional_left, updated_at) VALUES ($1, 1234.5678, 3, 7, now())")
        .bind(a)
        .execute(&core)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO battle_plan (plan_id, host_player_id, round, turn, table_version, win_chance, at_limit, input, plan)
         VALUES ($1, $2, $3, 1, 'v-test', 0.4321, false, '{\"elo\": 1234.5678}', '{}')",
    )
    .bind(Uuid::from_u64_pair(0x7E57_91A5, a.as_u64_pair().1))
    .bind(a)
    .bind(round)
    .execute(&pool)
    .await
    .unwrap();

    let root: toml::Table = r#"
        [campaign]
        turn_days = 7
        [ticket]
        campaign = "steelbound-s1"
        [public]
        name = "Steelbound Campaign"
        season = "Season 1"
        leaderboard_size = 50
        battles = 50
        map_base = 0
    "#
    .parse()
    .unwrap();
    let cfg = PublicConfig::from_toml(&root).unwrap();
    let snap = collect(&pool, cfg.battles, Some(round)).await.unwrap();
    let (doc, pilots) = build_all(&cfg, &snap, &mut Placeholders::new(&[7u8; 32], "test"));
    let mut text = String::from_utf8(render(&doc).unwrap()).unwrap();
    for (_, file) in render_pilots(&pilots).unwrap() {
        text.push_str(&String::from_utf8(file).unwrap());
    }
    assert!(text.contains(&name), "the pilot is in the export");
    let lower = text.to_lowercase();
    for marker in ["1234.5678", "0.4321", "\"elo\"", "\"rating\"", "rating_", "provisional", "win_chance", "plan_id", "bot_strength"] {
        assert!(!lower.contains(marker), "{marker} in the public export");
    }
    sqlx::query("DELETE FROM core.rating WHERE player_id = $1").bind(a).execute(&core).await.unwrap();
}
