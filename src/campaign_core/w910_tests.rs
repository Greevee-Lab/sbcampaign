// SPDX-License-Identifier: AGPL-3.0-only
//! W910 CAMP-PARALLEL: battles fought at the same time.
//!
//! A battle is every report of the same round, turn and map within the
//! match window of its first report (`battle::assign`). The reports carry
//! no key of the lobby they come from (the original protocol has none), so
//! the server cannot tell two lobbies on the same map apart. These tests pin
//! down what the server does with parallel and overlapping battles:
//!
//! - different maps, other turns, one after the other (window over), the
//!   same pilots again, a restart of the server between the reports: every
//!   battle stays on its own and is scored correctly;
//! - two lobbies on the **same map** inside the window: their reports end up
//!   in ONE battle, whatever order they arrive in. Opposite winners make a
//!   conflict (both battles annulled or one decided against its own
//!   pilots), equal winners share the war points cap of one battle.
//!
//! W911: the reports of these tests carry no lobby key (clients before W911,
//! `[server_checks] lobby_key_required` off); for them the grouping stays as
//! described. The wanted test at the end gives each lobby its key, as
//! Steelbound clients from W911 do, and passes (more in `w911_tests`).
//! Synthetic data only.

use super::{
    battle,
    battle_tests::{checks_on, future, own_round, pl, report, stats},
    checks::Mode,
    tests::test_pool,
};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// The battles of a sector: (battle id, outcome, winner, note, user reports).
pub(super) async fn battles(pool: &PgPool, round: i16, turn: i16, map: i16) -> Vec<(i64, Option<String>, Option<String>, Option<String>, i64)> {
    sqlx::query_as(
        "SELECT b.battle_id, b.outcome, b.winner::text, b.note,
                (SELECT count(*) FROM gateway_result g WHERE g.battle_id = b.battle_id AND g.kind = 'user_points')
         FROM battle b WHERE b.round = $1 AND b.turn = $2 AND b.\"map\" = $3 ORDER BY b.battle_id",
    )
    .bind(round)
    .bind(turn)
    .bind(map)
    .fetch_all(pool)
    .await
    .unwrap()
}

pub(super) async fn tide(pool: &PgPool, round: i16, turn: i16, map: i16) -> (i32, i32, i32) {
    sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1 AND \"map\" = $2")
        .bind(round)
        .bind(map + (turn - 1) * 3)
        .fetch_optional(pool)
        .await
        .unwrap()
        .unwrap_or((0, 0, 0))
}

/// One pilot's two reports of a 1 against 1 like the game sends them: war
/// points ⌊60/1⌋ for a win, 0 for a loss (W849), then the ten stats.
async fn fight(pool: &PgPool, key: (i16, i16, i16), p: Uuid, side: &str, won: bool, at: DateTime<Utc>) {
    report(pool, key, p, side, "mission_points", vec![if won { 60 } else { 0 }], at, false).await;
    report(pool, key, p, side, "user_points", stats(won, i64::from(won), 0), at + Duration::seconds(1), true).await;
}

/// W911: a ledger row with the lobby key the gateway took from the pilot's
/// claim (`record_result`), assigned like the gateway with the switch
/// `lobby_key_required` = `require`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn report_keyed(
    pool: &PgPool,
    (round, turn, map): (i16, i16, i16),
    player: Uuid,
    faction: &str,
    kind: &str,
    points: Vec<i64>,
    at: DateTime<Utc>,
    applied: bool,
    lobby: Option<[u8; 16]>,
    require: bool,
) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at, applied_at, lobby_key)
         VALUES ($1, $1, $2, $3, $4, $5, $6::faction, $7, $8, CASE WHEN $9 THEN $8 END, $10) RETURNING result_id",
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
    .bind(lobby.as_ref().map(|k| &k[..]))
    .fetch_one(pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    battle::assign_with(&mut tx, id, require).await.unwrap();
    tx.commit().await.unwrap();
    id
}

/// [`fight`] with a lobby key (None: a client without key).
#[allow(clippy::too_many_arguments)]
pub(super) async fn fight_keyed(
    pool: &PgPool,
    key: (i16, i16, i16),
    p: Uuid,
    side: &str,
    won: bool,
    at: DateTime<Utc>,
    lobby: Option<[u8; 16]>,
    require: bool,
) {
    report_keyed(pool, key, p, side, "mission_points", vec![if won { 60 } else { 0 }], at, false, lobby, require).await;
    report_keyed(pool, key, p, side, "user_points", stats(won, i64::from(won), 0), at + Duration::seconds(1), true, lobby, require)
        .await;
}

/// A lobby key for the tests: unique per call (the host draws it at random).
pub(super) fn lobby_key() -> [u8; 16] {
    use sha2::{Digest, Sha256};
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let h = Sha256::new().chain_update(n.to_le_bytes()).chain_update(t.to_le_bytes()).finalize();
    h[..16].try_into().unwrap()
}

/// Two lobbies, both 1 against 1 HSD - PRF: lobby A won by HSD, lobby B won
/// by PRF; `order` = the order of the four pilots' reports (0, 1 = lobby A
/// HSD, PRF; 2, 3 = lobby B HSD, PRF), `gap` = seconds between them.
async fn two_lobbies(pool: &PgPool, key: (i16, i16, i16), base: u128, order: [usize; 4], gap: i64, t0: DateTime<Utc>) -> [Uuid; 4] {
    let round = key.0;
    let pilots = [pl(round, base), pl(round, base + 1), pl(round, base + 2), pl(round, base + 3)];
    let who = [("hsd", true), ("prf", false), ("hsd", false), ("prf", true)];
    for (k, &i) in order.iter().enumerate() {
        fight(pool, key, pilots[i], who[i].0, who[i].1, t0 + Duration::seconds(gap * k as i64)).await;
    }
    pilots
}

// ---- Correct today ---------------------------------------------------------

/// Parallel battles on different maps, in another turn, one after the other
/// on the same map (window over) and a rematch of the same pilots: each is a
/// battle of its own and scored.
#[tokio::test]
async fn db_w910_separate_sectors_and_times_stay_apart() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let p = |n| pl(round, n);

    // Same moment, three maps of turn 2: HSD wins map 1, PRF map 2, HSD map 3.
    for (map, base, hsd_wins) in [(1i16, 10u128, true), (2, 20, false), (3, 30, true)] {
        fight(&pool, (round, 2, map), p(base), "hsd", hsd_wins, s(0)).await;
        fight(&pool, (round, 2, map), p(base + 1), "prf", !hsd_wins, s(2)).await;
    }
    // Turn 3 map 1 at the same moment: another sector.
    fight(&pool, (round, 3, 1), p(40), "hsd", true, s(0)).await;
    fight(&pool, (round, 3, 1), p(41), "prf", false, s(1)).await;
    // Turn 4 map 1: lobby B starts reporting 121 s after lobby A's first
    // report (window over): two battles with opposite winners.
    fight(&pool, (round, 4, 1), p(50), "hsd", true, s(0)).await;
    fight(&pool, (round, 4, 1), p(51), "prf", false, s(1)).await;
    fight(&pool, (round, 4, 1), p(60), "hsd", false, s(121)).await;
    fight(&pool, (round, 4, 1), p(61), "prf", true, s(122)).await;
    // Turn 5 map 2: the same two pilots fight twice inside the window (a
    // quick rematch): a pilot is in a battle at most once per kind.
    fight(&pool, (round, 5, 2), p(70), "hsd", true, s(0)).await;
    fight(&pool, (round, 5, 2), p(71), "prf", false, s(1)).await;
    fight(&pool, (round, 5, 2), p(70), "hsd", false, s(90)).await;
    fight(&pool, (round, 5, 2), p(71), "prf", true, s(91)).await;

    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    for (map, w) in [(1i16, "hsd"), (2, "prf"), (3, "hsd")] {
        let b = battles(&pool, round, 2, map).await;
        assert_eq!(b.len(), 1, "turn 2 map {map}");
        assert_eq!((b[0].1.as_deref(), b[0].2.as_deref(), b[0].4), (Some("scored"), Some(w), 2), "turn 2 map {map}");
    }
    assert_eq!(tide(&pool, round, 2, 1).await, (60, 0, 0));
    assert_eq!(tide(&pool, round, 2, 2).await, (0, 60, 0));
    assert_eq!(tide(&pool, round, 3, 1).await, (60, 0, 0));
    let t4 = battles(&pool, round, 4, 1).await;
    // Lobby A alone is the first battle (its two pilots), the late lobby the second.
    assert_eq!(t4.len(), 2);
    assert_eq!((t4[0].1.as_deref(), t4[0].2.as_deref()), (Some("scored"), Some("hsd")));
    assert_eq!((t4[1].1.as_deref(), t4[1].2.as_deref()), (Some("scored"), Some("prf")));
    assert_eq!(tide(&pool, round, 4, 1).await, (60, 60, 0));
    let t5 = battles(&pool, round, 5, 2).await;
    assert_eq!(t5.len(), 2);
    assert!(t5.iter().all(|b| b.1.as_deref() == Some("scored") && b.4 == 2));
    assert_eq!(tide(&pool, round, 5, 2).await, (60, 60, 0));
}

/// A restart of the server between the reports: open battles live in the
/// database, reports after the restart still find them, and the settlement
/// (a new connection pool, as after the restart) scores them once.
#[tokio::test]
async fn db_w910_restart_between_reports() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (h, r) = (pl(round, 80), pl(round, 81));
    fight(&pool, (round, 1, 1), h, "hsd", true, s(0)).await;
    pool.close().await;
    // "Restart": a fresh pool, the PRF report comes 60 s later.
    let Some(pool) = test_pool().await else { return };
    fight(&pool, (round, 1, 1), r, "prf", false, s(60)).await;
    // Too early: nothing settled. Then a settlement after the window.
    assert_eq!(battle::settle_due_in(&pool, &c, s(100), Some(round)).await.unwrap(), 0);
    pool.close().await;
    let Some(pool) = test_pool().await else { return };
    assert_eq!(battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap(), 1);
    assert_eq!(battle::settle_due_in(&pool, &c, s(500), Some(round)).await.unwrap(), 0, "settled once");
    let b = battles(&pool, round, 1, 1).await;
    assert_eq!(b.len(), 1);
    assert_eq!((b[0].1.as_deref(), b[0].2.as_deref(), b[0].4), (Some("scored"), Some("hsd"), 2));
    assert_eq!(tide(&pool, round, 1, 1).await, (60, 0, 0));
}

// ---- Today's behaviour on the same map (the W910 finding) ------------------

/// Two lobbies on the same map inside the window, opposite winners: every
/// order of the four reports gives ONE battle with four pilots. Two wins
/// and two losses on each side are a tie: the battle is annulled, neither
/// lobby counts (no war points, no Elo, missing from every list). This is
/// what made the battle of Alpha/Bravo disappear in the W908 run.
#[tokio::test]
async fn db_w910_same_map_opposite_winners_merge_today() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let orders = [[0, 1, 2, 3], [2, 3, 0, 1], [0, 2, 1, 3], [3, 0, 2, 1], [1, 3, 0, 2]];
    for (i, order) in orders.iter().enumerate() {
        // Each order in its own turn, the reports 20 s apart; in the last
        // order 39 s apart (the last report 118 s after the first, just
        // inside the window).
        let gap = if i == 4 { 39 } else { 20 };
        two_lobbies(&pool, (round, i as i16 + 1, 1), 100 + 10 * i as u128, *order, gap, t0).await;
    }
    battle::settle_due_in(&pool, &c, t0 + Duration::seconds(600), Some(round)).await.unwrap();
    for i in 0..orders.len() as i16 {
        let b = battles(&pool, round, i + 1, 1).await;
        assert_eq!(b.len(), 1, "order {i}: the two lobbies share one battle");
        assert_eq!((b[0].1.as_deref(), b[0].3.as_deref(), b[0].4), (Some("annulled"), Some("tie"), 4), "order {i}");
        assert_eq!(tide(&pool, round, i + 1, 1).await, (0, 0, 0), "order {i}");
    }
}

/// Two lobbies on the same map, both won by HSD: one battle (2 against 2 for
/// the Elo instead of two 1 against 1), and the side cap of one battle (60)
/// takes the second lobby's war points. With a third lobby won by PRF in the
/// same window, the majority decides for HSD and the PRF winners of the
/// third lobby lose their war points (their own result "disagrees").
#[tokio::test]
async fn db_w910_same_map_same_winner_merge_today() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let p = |n| pl(round, n);
    for (base, at) in [(200u128, 0i64), (202, 30)] {
        fight(&pool, (round, 1, 1), p(base), "hsd", true, s(at)).await;
        fight(&pool, (round, 1, 1), p(base + 1), "prf", false, s(at + 2)).await;
    }
    // Turn 2: lobbies A and B won by HSD, lobby C won by PRF.
    for (base, at, hsd_wins) in [(210u128, 0i64, true), (212, 20, true), (214, 40, false)] {
        fight(&pool, (round, 2, 1), p(base), "hsd", hsd_wins, s(at)).await;
        fight(&pool, (round, 2, 1), p(base + 1), "prf", !hsd_wins, s(at + 2)).await;
    }
    // Turn 3: lobby A complete, of lobby B only the HSD winner reported (his
    // opponent left): he is paired by lobby A's PRF report.
    fight(&pool, (round, 3, 1), p(220), "hsd", true, s(0)).await;
    fight(&pool, (round, 3, 1), p(221), "prf", false, s(2)).await;
    fight(&pool, (round, 3, 1), p(222), "hsd", true, s(30)).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    let b = battles(&pool, round, 1, 1).await;
    assert_eq!(b.len(), 1);
    assert_eq!((b[0].1.as_deref(), b[0].2.as_deref(), b[0].3.as_deref(), b[0].4), (Some("scored"), Some("hsd"), Some("consistent"), 4));
    assert_eq!(tide(&pool, round, 1, 1).await, (60, 0, 0), "two won lobbies, war points of one");
    let b = battles(&pool, round, 2, 1).await;
    assert_eq!(b.len(), 1);
    assert_eq!((b[0].1.as_deref(), b[0].2.as_deref(), b[0].3.as_deref(), b[0].4), (Some("scored"), Some("hsd"), Some("majority"), 6));
    assert_eq!(tide(&pool, round, 2, 1).await, (60, 0, 0), "lobby C's PRF win is lost");
    let b = battles(&pool, round, 3, 1).await;
    assert_eq!(b.len(), 1);
    assert_eq!((b[0].1.as_deref(), b[0].4), (Some("scored"), 3), "the unpaired HSD winner of lobby B is scored");
}

// ---- Wanted behaviour (fails until lobbies can be told apart) --------------

/// Wanted: two lobbies on the same map at the same time are two battles,
/// each scored with its own winner; both sides get their war points.
/// W911: switched on; each lobby reports with its own lobby key.
#[tokio::test]
async fn db_w910_same_map_parallel_lobbies_wanted() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let key = (round, 1, 1);
    let pilots = [pl(round, 300), pl(round, 301), pl(round, 302), pl(round, 303)];
    let who = [("hsd", true), ("prf", false), ("hsd", false), ("prf", true)];
    let lobbies = [lobby_key(), lobby_key()];
    for (k, &i) in [0usize, 2, 1, 3].iter().enumerate() {
        let at = t0 + Duration::seconds(20 * k as i64);
        fight_keyed(&pool, key, pilots[i], who[i].0, who[i].1, at, Some(lobbies[i / 2]), false).await;
    }
    battle::settle_due_in(&pool, &c, t0 + Duration::seconds(400), Some(round)).await.unwrap();
    let b = battles(&pool, round, 1, 1).await;
    assert_eq!(b.len(), 2, "two lobbies, two battles: {b:?}");
    assert!(b.iter().all(|x| x.1.as_deref() == Some("scored") && x.4 == 2), "{b:?}");
    assert_eq!(tide(&pool, round, 1, 1).await, (60, 60, 0));
}
