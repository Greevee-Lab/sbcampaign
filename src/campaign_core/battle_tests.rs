// SPDX-License-Identifier: AGPL-3.0-only
//! W820 K01/K03: pairing table cases (pure) and battles in the database
//! (window, conflict rule, war points of scored battles only, JAR war
//! points, views), plus the shop_drop argument (K03).
//!
//! Database tests use battles in the future (now + 1 day) and a round of
//! their own per run, so that the settlement of other tests running at the
//! same time never touches them and the war tide starts at zero.

use super::{
    battle::{self, Decision, Outcome, Report},
    checks::{Mode, Modes, ServerChecks},
    tests::test_pool,
};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

fn rep(faction: &str, won: Option<bool>) -> Report {
    Report { faction: faction.into(), won, declared_side: None }
}

fn w(f: &str) -> Report {
    rep(f, Some(true))
}

fn l(f: &str) -> Report {
    rep(f, Some(false))
}

fn short(d: &Decision) -> (Outcome, Option<&'static str>, bool, &'static str) {
    (d.outcome, d.winner, d.draw, d.note)
}

#[test]
fn decide_table() {
    use Outcome::*;
    let cases: Vec<(&str, Vec<Report>, (Outcome, Option<&str>, bool, &str))> = vec![
        ("1 gegen 1", vec![w("hsd"), l("prf")], (Scored, Some("hsd"), false, "consistent")),
        ("3 gegen 3", vec![l("prf"), w("hsd"), l("prf"), w("hsd"), w("hsd"), l("prf")], (Scored, Some("hsd"), false, "consistent")),
        ("Meldung fehlt (1 gegen 1)", vec![w("hsd")], (Unpaired, None, false, "one_side")),
        ("Meldung fehlt (3 gegen 3, eine Seite still)", vec![w("hsd"), w("hsd"), w("hsd")], (Unpaired, None, false, "one_side")),
        ("Meldung fehlt (3 gegen 3, ein Pilot)", vec![w("hsd"), w("hsd"), l("prf"), l("prf"), l("prf")], (Scored, Some("hsd"), false, "consistent")),
        ("keine Statistik", vec![rep("hsd", None), rep("prf", None)], (Unpaired, None, false, "no_result")),
        // #205: Sha Wan Hills, HSD 2 gegen PRF 1, alle melden Sieg -> HSD 2:1.
        ("Doppelsieg Mehrheit 2 gegen 1", vec![w("hsd"), w("hsd"), w("prf")], (Scored, Some("hsd"), false, "majority")),
        // #205: Dong Lai River Ford, HSD win win, PRF win loss -> HSD 3:1.
        ("Doppelsieg Mehrheit 2 gegen 2", vec![w("hsd"), w("hsd"), w("prf"), l("prf")], (Scored, Some("hsd"), false, "majority")),
        ("Doppelsieg Gleichstand 1 gegen 1", vec![w("hsd"), w("prf")], (Annulled, None, false, "tie")),
        ("Doppelsieg Gleichstand 3 gegen 3", vec![w("hsd"), w("hsd"), w("hsd"), w("prf"), w("prf"), w("prf")], (Annulled, None, false, "tie")),
        ("Seite uneins, andere verliert", vec![w("hsd"), l("hsd"), l("prf"), l("prf")], (Scored, Some("hsd"), false, "majority")),
        ("Unentschieden", vec![l("hsd"), l("prf")], (Scored, None, true, "draw")),
        ("drei Seiten", vec![w("rb"), l("hsd"), l("prf")], (Scored, Some("rb"), false, "consistent")),
    ];
    for (name, reports, want) in cases {
        let d = battle::decide(&reports);
        assert_eq!(short(&d), want, "{name}");
    }
}

#[test]
fn decide_agreement_and_support() {
    // Majority: the PRF pilot who claimed the win disagrees, the PRF loss agrees.
    let d = battle::decide(&[w("hsd"), w("hsd"), w("prf"), l("prf")]);
    assert_eq!(d.agrees, vec![true, true, false, true]);
    assert_eq!(d.support, vec![("hsd", 3), ("prf", 1)]);
    // Tie: nobody agrees, nothing counts.
    let d = battle::decide(&[w("hsd"), w("prf")]);
    assert_eq!(d.agrees, vec![false, false]);
    // Draw: every loss agrees.
    let d = battle::decide(&[l("hsd"), l("prf")]);
    assert_eq!(d.agrees, vec![true, true]);
}

#[test]
fn decide_jar_side() {
    // Team mates: the mercenary won with HSD.
    let d = battle::decide(&[w("hsd"), w("jar"), l("prf")]);
    assert_eq!(short(&d), (Outcome::Scored, Some("hsd"), false, "consistent"));
    assert_eq!(d.sides, vec![Some("hsd"), Some("hsd"), Some("prf")]);
    assert_eq!(d.agrees, vec![true, true, true]);
    // Lost with PRF.
    let d = battle::decide(&[w("hsd"), l("jar"), l("prf")]);
    assert_eq!(d.sides[1], Some("prf"));
    // The game named the side in the war point report.
    let named = Report { faction: "jar".into(), won: Some(true), declared_side: Some("prf".into()) };
    let d = battle::decide(&[l("hsd"), named]);
    assert_eq!(short(&d), (Outcome::Scored, Some("prf"), false, "consistent"));
    // Mercenary alone against HSD: paired, side unknown (party "jar").
    let d = battle::decide(&[l("hsd"), w("jar")]);
    assert_eq!(short(&d), (Outcome::Scored, Some("jar"), false, "consistent"));
    assert_eq!(d.sides, vec![Some("hsd"), None]);
}

// ---- Database ----------------------------------------------------------------

pub(super) fn checks_on(mode: Mode) -> ServerChecks {
    let mut c = ServerChecks { paired_results: true, jar_war_points: true, modes: Modes::all(mode), ..Default::default() };
    // Synthetic VT values (type -> value, generation), not the game's table.
    c.vt.insert(0, (10, 1));
    c.vt.insert(5, (20, 1));
    c.vt.insert(15, (80, 3));
    c
}

/// A round of this run only (the war tide is per round and map).
/// (Windows clocks tick in 100 ns, so the time is divided first; a counter
/// keeps tests of one run apart.)
pub(super) fn own_round() -> i16 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ticks = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() / 100;
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    1000 + ((ticks as u64 + n * 7_919) % 30_000) as i16
}

/// Random part of the synthetic players of this run.
fn run_id() -> u128 {
    static RUN: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    *RUN.get_or_init(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() & 0xFFFF_FFFF_FFFF)
}

pub(super) fn future() -> DateTime<Utc> {
    Utc::now() + Duration::days(1)
}

/// User points: kills (stat3), won (stat6), base captures (stat8).
pub(super) fn stats(won: bool, kills: i64, base_caps: i64) -> Vec<i64> {
    vec![10, 20, kills, kills * 100, 0, i64::from(won), 1, base_caps, 0, 0]
}

/// Insert a ledger row at `at` and assign it to its battle, like the gateway.
pub(super) async fn report(
    pool: &PgPool,
    (round, turn, map): (i16, i16, i16),
    player: Uuid,
    faction: &str,
    kind: &str,
    points: Vec<i64>,
    at: DateTime<Utc>,
    applied: bool,
) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at, applied_at, lobby_key)
         VALUES ($1, $1, $2, $3, $4, $5, $6::faction, $7, $8, CASE WHEN $9 THEN $8 END, decode(repeat('5a', 16), 'hex')) RETURNING result_id",
    )
    .bind(player)
    .bind(kind)
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(faction)
    .bind(points)
    .bind(at)
    .bind(applied)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    battle::assign(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    id
}

async fn battle_of(pool: &PgPool, result_id: i64) -> (i64, Option<String>, Option<String>, bool, Option<String>) {
    sqlx::query_as(
        "SELECT b.battle_id, b.outcome, b.winner::text, b.draw, b.note FROM battle b
         JOIN gateway_result g ON g.battle_id = b.battle_id WHERE g.result_id = $1",
    )
    .bind(result_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn tide(pool: &PgPool, round: i16, turn: i16, map: i16) -> (i32, i32, i32) {
    sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1 AND \"map\" = $2")
        .bind(round)
        .bind(map + (turn - 1) * 3)
        .fetch_optional(pool)
        .await
        .unwrap()
        .unwrap_or((0, 0, 0))
}

/// A synthetic player of this run.
pub(super) fn pl(round: i16, n: u128) -> Uuid {
    Uuid::from_u128(0x5382_0000_0000_0000_0000_0000_0000_0000 | (run_id() << 48) | (n << 16) | u128::from(round as u16))
}

#[tokio::test]
async fn db_battle_pairing_and_war_points() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let p = |n| pl(round, n);
    let (h1, h2, h3, r1, r2, r3) = (p(1), p(2), p(3), p(4), p(5), p(6));
    // W862: only the turn's maps 1..=3 ([public] map_base = 1); the fourth
    // case (tie) plays in turn 4.
    let key = |case: i16| if case < 3 { (round, 2, case + 1) } else { (round, 4, 1) };

    // Map 1: 1 gegen 1, consistent. The winner's 60 count; W849: the
    // loser's 30 do not (the game sends war points only with a win).
    let a = report(&pool, key(0), h1, "hsd", "mission_points", vec![60], s(0), false).await;
    report(&pool, key(0), r1, "prf", "mission_points", vec![30], s(5), false).await;
    report(&pool, key(0), h1, "hsd", "user_points", stats(true, 1, 0), s(10), true).await;
    report(&pool, key(0), r1, "prf", "user_points", stats(false, 0, 0), s(20), true).await;

    // Map 2: 3 gegen 3 with two double wins (majority for HSD); the PRF
    // pilots who claimed the win lose their war points. HSD: 3 x floor(60/3).
    for (i, (pl, f, won, pts)) in [(h1, "hsd", true, 20), (h2, "hsd", true, 20), (h3, "hsd", true, 20), (r1, "prf", true, 20), (r2, "prf", true, 20), (r3, "prf", false, 0)]
        .into_iter()
        .enumerate()
    {
        report(&pool, key(1), pl, f, "mission_points", vec![pts], s(i as i64), false).await;
        report(&pool, key(1), pl, f, "user_points", stats(won, 0, 0), s(30 + i as i64), true).await;
    }

    // Map 3: Meldung fehlt (1 gegen 1, only HSD reported): no war points.
    let m = report(&pool, key(2), h1, "hsd", "mission_points", vec![60], s(0), false).await;
    report(&pool, key(2), h1, "hsd", "user_points", stats(true, 1, 0), s(10), true).await;

    // Turn 4 map 1: Doppelsieg Gleichstand: annulled, audit row, no war points.
    let tie = report(&pool, key(3), h1, "hsd", "user_points", stats(true, 1, 0), s(10), true).await;
    report(&pool, key(3), r1, "prf", "user_points", stats(true, 1, 0), s(12), true).await;
    report(&pool, key(3), h1, "hsd", "mission_points", vec![60], s(1), false).await;
    report(&pool, key(3), r1, "prf", "mission_points", vec![60], s(2), false).await;

    // Turn 3 map 1: außerhalb des Fensters: the PRF report comes 121 s after
    // the HSD report and opens a battle of its own; neither is paired.
    let early = report(&pool, (round, 3, 1), h2, "hsd", "user_points", stats(true, 0, 0), s(0), true).await;
    let late = report(&pool, (round, 3, 1), r2, "prf", "user_points", stats(false, 0, 0), s(121), true).await;
    // At the window's edge (120 s) a report still joins.
    let edge0 = report(&pool, (round, 3, 2), h2, "hsd", "user_points", stats(true, 0, 0), s(0), true).await;
    let edge1 = report(&pool, (round, 3, 2), r2, "prf", "user_points", stats(false, 0, 0), s(120), true).await;
    assert_ne!(battle_of(&pool, early).await.0, battle_of(&pool, late).await.0);
    assert_eq!(battle_of(&pool, edge0).await.0, battle_of(&pool, edge1).await.0);

    // Nothing is settled before the window is over.
    battle::settle_due_in(&pool, &c, s(100), Some(round)).await.unwrap();
    assert_eq!(battle_of(&pool, a).await.1, None);
    assert_eq!(tide(&pool, round, 2, 1).await, (0, 0, 0));
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    assert_eq!(battle_of(&pool, a).await.1.as_deref(), Some("scored"));
    assert_eq!(tide(&pool, round, 2, 1).await, (60, 0, 0));
    let not_won: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'war_points_dropped' AND player_id = $1 AND detail LIKE '%not_won'")
        .bind(r1)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(not_won, 1, "W849: 30 war points of a loss are not booked");
    let b1 = sqlx::query_scalar::<_, i64>("SELECT battle_id FROM gateway_result WHERE round = $1 AND turn = 2 AND \"map\" = 2 LIMIT 1")
        .bind(round)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (outcome, winner, note): (String, Option<String>, String) =
        sqlx::query_as("SELECT outcome, winner::text, note FROM battle WHERE battle_id = $1").bind(b1).fetch_one(&pool).await.unwrap();
    assert_eq!((outcome.as_str(), winner.as_deref(), note.as_str()), ("scored", Some("hsd"), "majority"));
    assert_eq!(tide(&pool, round, 2, 2).await, (60, 0, 0));
    assert_eq!(battle_of(&pool, m).await.1.as_deref(), Some("unpaired"));
    assert_eq!(tide(&pool, round, 2, 3).await, (0, 0, 0));
    let (tie_battle, outcome, ..) = battle_of(&pool, tie).await;
    assert_eq!(outcome.as_deref(), Some("annulled"));
    assert_eq!(tide(&pool, round, 4, 1).await, (0, 0, 0));
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'battle_annulled' AND detail LIKE $1")
        .bind(format!("battle {tie_battle} tie%"))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(audit, 1);
    assert_eq!(battle_of(&pool, early).await.1.as_deref(), Some("unpaired"));
    assert_eq!(battle_of(&pool, late).await.1.as_deref(), Some("unpaired"));
    assert_eq!(battle_of(&pool, edge0).await.1.as_deref(), Some("scored"));

    // War points that did not count stay unapplied.
    let unapplied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gateway_result WHERE round = $1 AND kind = 'mission_points' AND applied_at IS NULL",
    )
    .bind(round)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unapplied, 1 + 2 + 1 + 2); // map 1: the loser's 30 (W849); map 2: two PRF claimants; map 3; the tie: both

    // The views for W822/W823: scored battles and their pilots.
    let scored: i64 = sqlx::query_scalar("SELECT count(*) FROM battle_scored WHERE round = $1").bind(round).fetch_one(&pool).await.unwrap();
    assert_eq!(scored, 3); // turn 2 map 1 and 2, turn 3 map 2
    let pilots: Vec<(String, Option<String>, Option<bool>)> = sqlx::query_as(
        "SELECT faction::text, side::text, won FROM battle_scored_pilot WHERE round = $1 AND turn = 2 AND \"map\" = 2 ORDER BY result_id",
    )
    .bind(round)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(pilots.len(), 6);
    assert!(pilots.iter().all(|(f, s, won)| s.as_deref() == Some(f.as_str()) && *won == Some(f == "hsd")));
}

#[tokio::test]
async fn db_battle_jar_war_points() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (h, j, r) = (pl(round, 11), pl(round, 12), pl(round, 13));
    // The mercenary fights with HSD and wins; his report names JAR. Two
    // humans on the HSD side: floor(60/2) each; the loser gets 0.
    report(&pool, (round, 5, 1), h, "hsd", "mission_points", vec![30], s(0), false).await;
    report(&pool, (round, 5, 1), j, "jar", "mission_points", vec![30], s(1), false).await;
    report(&pool, (round, 5, 1), r, "prf", "mission_points", vec![0], s(2), false).await;
    let jr = report(&pool, (round, 5, 1), j, "jar", "user_points", stats(true, 1, 0), s(10), true).await;
    report(&pool, (round, 5, 1), h, "hsd", "user_points", stats(true, 0, 0), s(11), true).await;
    report(&pool, (round, 5, 1), r, "prf", "user_points", stats(false, 0, 0), s(12), true).await;
    // Mercenary alone against PRF: paired, but his side is unknown.
    report(&pool, (round, 5, 2), j, "jar", "mission_points", vec![60], s(0), false).await;
    report(&pool, (round, 5, 2), j, "jar", "user_points", stats(true, 1, 0), s(10), true).await;
    report(&pool, (round, 5, 2), r, "prf", "user_points", stats(false, 0, 0), s(12), true).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    assert_eq!(tide(&pool, round, 5, 1).await, (60, 0, 0));
    let side: Option<String> = sqlx::query_scalar("SELECT side::text FROM gateway_result WHERE result_id = $1").bind(jr).fetch_one(&pool).await.unwrap();
    assert_eq!(side.as_deref(), Some("hsd"));
    assert_eq!(tide(&pool, round, 5, 2).await, (0, 0, 0));
    let dropped: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'war_points_dropped' AND player_id = $1 AND detail LIKE '%jar_side_unknown'")
        .bind(j)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(dropped, 1);
}

/// War points applied at once (paired_results off) are not applied again.
#[tokio::test]
async fn db_battle_applied_rows_stay() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let s = |sec: i64| future() + Duration::seconds(sec);
    let (h, r) = (pl(round, 21), pl(round, 22));
    report(&pool, (round, 1, 0), h, "hsd", "mission_points", vec![100], s(0), true).await;
    report(&pool, (round, 1, 0), h, "hsd", "user_points", stats(true, 0, 0), s(1), true).await;
    report(&pool, (round, 1, 0), r, "prf", "user_points", stats(false, 0, 0), s(2), true).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();
    assert_eq!(tide(&pool, round, 1, 0).await, (0, 0, 0));
}

/// K03: shop_drop gets the number of drops per turn (original C server:
/// `CALL shop_drop(turn, DROP_COUNT)`); a missing VT comes back with chance
/// missing / 28 per drop. The Rust port passed 1/28: every drop a sure +1.
/// Runs on a temporary copy of `shop` (it shadows the real table in this
/// session), so shop tests running at the same time are not disturbed.
#[tokio::test]
async fn db_shop_drop_argument() {
    // W829: the fix comes with the campaign rules; without them (the running
    // season) the upstream argument stays.
    use crate::campaign_core::economy::SteelboundRules;
    let on = SteelboundRules { enabled: true };
    assert_eq!(crate::service::shop_drop_interval_arg(28, on), 28.0);
    assert_eq!(crate::service::shop_drop_interval_arg(28, SteelboundRules::default()), 1.0 / 28.0);
    let Some(pool) = test_pool().await else { return };
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("CREATE TEMP TABLE shop (LIKE public.shop INCLUDING ALL) ON COMMIT DROP").execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO shop SELECT * FROM public.shop").execute(&mut *tx).await.unwrap();
    let Some(ty): Option<i16> = sqlx::query_scalar(
        "SELECT \"type\" FROM shop WHERE vtlimit IS NOT NULL AND vtlimit > 1 AND turn <= 8
         AND \"type\" NOT IN (3, 15, 19, 20, 28, 29) ORDER BY \"type\" LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await
    .unwrap() else {
        return;
    };
    sqlx::query("SELECT setseed(0.42)").execute(&mut *tx).await.unwrap();
    // Before: every drop refills.
    assert_eq!(drops(&mut tx, ty, 1.0 / 28.0).await, 280);
    // After: about 1 in 28 (expected 10 of 280).
    let fixed = drops(&mut tx, ty, crate::service::shop_drop_interval_arg(28, on)).await;
    assert!((1..=30).contains(&fixed), "restocked {fixed} of 280");
    tx.rollback().await.unwrap();
}

/// 280 drops with one VT missing each time; how often it came back.
async fn drops(conn: &mut sqlx::PgConnection, ty: i16, arg: f32) -> i32 {
    let mut restocked = 0;
    for _ in 0..280 {
        sqlx::query("UPDATE shop SET vtstock = vtlimit - 1 WHERE \"type\" = $1").bind(ty).execute(&mut *conn).await.unwrap();
        sqlx::query("CALL shop_drop(8::smallint, $1)").bind(arg).execute(&mut *conn).await.unwrap();
        let full: bool = sqlx::query_scalar("SELECT vtstock = vtlimit FROM shop WHERE \"type\" = $1")
            .bind(ty)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        restocked += i32::from(full);
    }
    restocked
}

/// K03: the gateway refuses JAR war points unless [server_checks] turns them on.
#[test]
fn jar_mission_points_plausibility() {
    use crate::{command::rx::RxCommand, gateway_steelbound::limits};
    let jar = RxCommand::AddMissionPoint { round: 1, turn: 5, map: 1, points: 10, faction: crate::client::Faction::Jar };
    let off = limits::Plausibility::default();
    assert_eq!(limits::check(&off, &jar, Some((1, 5)), crate::client::Faction::Jar), Err("bad_faction"));
    let on = limits::Plausibility { jar_mission_points: true, ..Default::default() };
    assert_eq!(limits::check(&on, &jar, Some((1, 5)), crate::client::Faction::Jar), Ok(()));
}

/// The gateway's ledger call: every result gets its battle; war points
/// that wait for the pairing are not applied.
#[tokio::test]
async fn db_record_result_assigns_battle() {
    use crate::core_api::gateway::{GatewayCore, ResultKind, ResultRecord};
    let Some(pool) = test_pool().await else { return };
    let core = super::tests::test_core(&pool).await;
    let round = own_round();
    let player = pl(round, 61);
    for (kind, points, applied) in [(ResultKind::MissionPoints, vec![10], false), (ResultKind::UserPoints, vec![1; 10], true)] {
        core.record_result(ResultRecord {
            identity_id: player,
            player_id: player,
            kind,
            round: round as u16,
            turn: 1,
            map: 1,
            faction: crate::client::Faction::Hsd,
            points,
            applied,
            lobby_key: [0x5A; 16],
        })
        .await
        .unwrap();
    }
    let rows: Vec<(String, Option<i64>, bool)> = sqlx::query_as(
        "SELECT kind, battle_id, applied_at IS NOT NULL FROM gateway_result WHERE player_id = $1 ORDER BY result_id",
    )
    .bind(player)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].1.is_some() && rows[0].1 == rows[1].1, "one battle for both reports");
    assert_eq!((rows[0].2, rows[1].2), (false, true));
}
