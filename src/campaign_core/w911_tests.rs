// SPDX-License-Identifier: AGPL-3.0-only
//! W911 CAMP-LOBBYKEY: battles by lobby key.
//!
//! The host draws a random 16-byte key per mission, every pilot of the lobby
//! sends it over his own extension connection (`lobby_key`), the gateway
//! puts it on his result reports (`record_result`) and `battle::assign`
//! groups only reports of the same key. These tests show
//!
//! - parallel lobbies on the same map stay apart in every report order and
//!   keep their own winners and war points (the W910 finding);
//! - the key does not weaken the rules against cheating: a wrong (own) key
//!   only separates the cheater's own reports (unpaired, as if he had not
//!   reported), a guessed key reaches nobody, a known foreign key still meets
//!   the majority rule and the once-per-battle rule of its battle;
//! - reports without a key never reach the ledger: the gateway refuses them
//!   (`lobby_key_of` None, audit outcome `no_lobby_key`; protocol test in
//!   `gateway_tests::db_gateway_results_plausibility_annul`), and the schema
//!   has no battle or ledger row without a key;
//! - a rematch of the same lobby (new key) and a server restart (claims and
//!   open battles live in the database);
//! - the claim -> report link: only the pilot's own newest claim inside the
//!   sortie window;
//! - the wire format of the `lobby_key` frame.
//!
//! Synthetic data only.

use super::{
    battle,
    battle_tests::{checks_on, future, own_round, pl},
    checks::Mode,
    tests::test_pool,
    w910_tests::{battles, fight_keyed, lobby_key, tide},
};
use crate::core_api::ext::{LOBBY_KEY_LEN, LobbyKeyClaim, LobbyKeyOutcome};
use crate::gateway_steelbound::ext::{self, FrameType};
use chrono::Duration;
use sqlx::PgPool;
use uuid::Uuid;

/// War points of one pilot's agreeing reports (as the settlement applied them).
async fn applied_war_points(pool: &PgPool, p: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT coalesce(sum((coalesce(applied_points, points))[1]), 0)::bigint FROM gateway_result
         WHERE player_id = $1 AND kind = 'mission_points' AND applied_at IS NOT NULL",
    )
    .bind(p)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Every report order of two keyed 1 against 1 lobbies on the same map in
/// the same window (lobby A won by HSD, lobby B by PRF): two battles, each
/// scored with its own winner, both sides get 60 war points.
#[tokio::test]
async fn db_w911_parallel_lobbies_keyed_every_order() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let orders = [[0usize, 1, 2, 3], [2, 3, 0, 1], [0, 2, 1, 3], [3, 0, 2, 1], [1, 3, 0, 2]];
    let who = [("hsd", true), ("prf", false), ("hsd", false), ("prf", true)];
    for (i, order) in orders.iter().enumerate() {
        let turn = i as i16 + 1;
        let pilots: Vec<Uuid> = (0..4).map(|n| pl(round, 100 + 10 * i as u128 + n)).collect();
        let keys = [lobby_key(), lobby_key()];
        let gap = if i == 4 { 39 } else { 20 };
        for (k, &p) in order.iter().enumerate() {
            let at = t0 + Duration::seconds(gap * k as i64);
            fight_keyed(&pool, (round, turn, 1), pilots[p], who[p].0, who[p].1, at, keys[p / 2]).await;
        }
    }
    battle::settle_due_in(&pool, &c, t0 + Duration::seconds(600), Some(round)).await.unwrap();
    for i in 0..orders.len() as i16 {
        let b = battles(&pool, round, i + 1, 1).await;
        assert_eq!(b.len(), 2, "order {i}: two lobbies, two battles: {b:?}");
        let mut winners: Vec<_> = b.iter().map(|x| (x.1.as_deref(), x.2.as_deref(), x.3.as_deref(), x.4)).collect();
        winners.sort();
        assert_eq!(
            winners,
            vec![(Some("scored"), Some("hsd"), Some("consistent"), 2), (Some("scored"), Some("prf"), Some("consistent"), 2)],
            "order {i}"
        );
        assert_eq!(tide(&pool, round, i + 1, 1).await, (60, 60, 0), "order {i}");
    }
}

/// The W910 same-winner layout with keys: two lobbies won by HSD keep 60
/// each, a third lobby won by PRF keeps its win, and a lone winner whose
/// opponent did not report is not paired through another lobby.
#[tokio::test]
async fn db_w911_same_map_same_winner_keyed() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let p = |n| pl(round, n);
    for (base, at) in [(200u128, 0i64), (202, 30)] {
        let k = lobby_key();
        fight_keyed(&pool, (round, 1, 1), p(base), "hsd", true, s(at), k).await;
        fight_keyed(&pool, (round, 1, 1), p(base + 1), "prf", false, s(at + 2), k).await;
    }
    for (base, at, hsd_wins) in [(210u128, 0i64, true), (212, 20, true), (214, 40, false)] {
        let k = lobby_key();
        fight_keyed(&pool, (round, 2, 1), p(base), "hsd", hsd_wins, s(at), k).await;
        fight_keyed(&pool, (round, 2, 1), p(base + 1), "prf", !hsd_wins, s(at + 2), k).await;
    }
    let ka = lobby_key();
    fight_keyed(&pool, (round, 3, 1), p(220), "hsd", true, s(0), ka).await;
    fight_keyed(&pool, (round, 3, 1), p(221), "prf", false, s(2), ka).await;
    fight_keyed(&pool, (round, 3, 1), p(222), "hsd", true, s(30), lobby_key()).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    let b = battles(&pool, round, 1, 1).await;
    assert_eq!(b.len(), 2);
    assert!(b.iter().all(|x| x.1.as_deref() == Some("scored") && x.2.as_deref() == Some("hsd") && x.4 == 2), "{b:?}");
    assert_eq!(tide(&pool, round, 1, 1).await, (120, 0, 0), "each won lobby keeps its war points");
    let b = battles(&pool, round, 2, 1).await;
    assert_eq!(b.len(), 3);
    assert!(b.iter().all(|x| x.3.as_deref() == Some("consistent")), "{b:?}");
    assert_eq!(tide(&pool, round, 2, 1).await, (120, 60, 0), "lobby C keeps its PRF win");
    let b = battles(&pool, round, 3, 1).await;
    assert_eq!(b.len(), 2);
    assert_eq!((b[0].1.as_deref(), b[0].4), (Some("scored"), 2));
    assert_eq!((b[1].1.as_deref(), b[1].3.as_deref(), b[1].4), (Some("unpaired"), Some("one_side"), 1), "lone winner not paired");
    assert_eq!(applied_war_points(&pool, p(222)).await, 0);
}

/// A cheater sends a key of his own to get away from his opponent's honest
/// report. 1 against 1: both battles are unpaired, nobody gets anything -
/// the same as if the cheater had not reported (today a conflict 1:1 is a
/// tie and annulled: also nothing). 2 against 2: the honest rest of the
/// lobby is still scored; the cheater's own battle is unpaired.
#[tokio::test]
async fn db_w911_wrong_key_only_separates_the_cheater() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let p = |n| pl(round, n);
    // 1 against 1: HSD won honestly, the PRF loser claims the win under his own key.
    let k = lobby_key();
    fight_keyed(&pool, (round, 1, 1), p(300), "hsd", true, s(0), k).await;
    fight_keyed(&pool, (round, 1, 1), p(301), "prf", true, s(5), lobby_key()).await;
    // 2 against 2: HSD (two pilots) won; one PRF pilot reports his loss, the other claims the win under his own key.
    let k = lobby_key();
    fight_keyed(&pool, (round, 2, 1), p(310), "hsd", true, s(0), k).await;
    fight_keyed(&pool, (round, 2, 1), p(311), "hsd", true, s(2), k).await;
    fight_keyed(&pool, (round, 2, 1), p(312), "prf", false, s(4), k).await;
    fight_keyed(&pool, (round, 2, 1), p(313), "prf", true, s(6), lobby_key()).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    let b = battles(&pool, round, 1, 1).await;
    assert_eq!(b.len(), 2);
    assert!(b.iter().all(|x| x.1.as_deref() == Some("unpaired") && x.4 == 1), "{b:?}");
    assert_eq!(tide(&pool, round, 1, 1).await, (0, 0, 0));
    assert_eq!(applied_war_points(&pool, p(301)).await, 0, "the cheater gains nothing");
    let b = battles(&pool, round, 2, 1).await;
    assert_eq!(b.len(), 2);
    assert_eq!((b[0].1.as_deref(), b[0].2.as_deref(), b[0].3.as_deref(), b[0].4), (Some("scored"), Some("hsd"), Some("consistent"), 3));
    assert_eq!((b[1].1.as_deref(), b[1].4), (Some("unpaired"), 1));
    assert_eq!(tide(&pool, round, 2, 1).await, (60, 0, 0));
    assert_eq!(applied_war_points(&pool, p(313)).await, 0);
}

/// A pilot of another lobby on the same map tries to vote in lobby A.
/// With a guessed (random) key he reaches nobody: lobby A is scored alone.
/// With lobby A's real key (only a member can give it to him) he joins its
/// battle, and the rules of a battle hold as before W911: his win claim is
/// outvoted by A's agreeing reports (majority), he gets no war points, and
/// he can file each kind of report only once per battle.
#[tokio::test]
async fn db_w911_foreign_key_meets_the_battle_rules() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let p = |n| pl(round, n);
    // Turn 1: lobby A (HSD won), lobby B (PRF won); B's PRF winner uses a guessed key.
    let (ka, kb) = (lobby_key(), lobby_key());
    fight_keyed(&pool, (round, 1, 1), p(400), "hsd", true, s(0), ka).await;
    fight_keyed(&pool, (round, 1, 1), p(401), "prf", false, s(2), ka).await;
    fight_keyed(&pool, (round, 1, 1), p(402), "hsd", false, s(4), kb).await;
    fight_keyed(&pool, (round, 1, 1), p(403), "prf", true, s(6), lobby_key()).await;
    // Turn 2: the same, but B's PRF winner knows lobby A's key and sends it twice.
    let (ka, kb) = (lobby_key(), lobby_key());
    fight_keyed(&pool, (round, 2, 1), p(410), "hsd", true, s(0), ka).await;
    fight_keyed(&pool, (round, 2, 1), p(411), "prf", false, s(2), ka).await;
    fight_keyed(&pool, (round, 2, 1), p(412), "hsd", false, s(4), kb).await;
    fight_keyed(&pool, (round, 2, 1), p(413), "prf", true, s(6), ka).await;
    fight_keyed(&pool, (round, 2, 1), p(413), "prf", true, s(8), ka).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    let b = battles(&pool, round, 1, 1).await;
    assert_eq!(b.len(), 3, "{b:?}");
    assert_eq!((b[0].1.as_deref(), b[0].2.as_deref(), b[0].3.as_deref(), b[0].4), (Some("scored"), Some("hsd"), Some("consistent"), 2));
    assert!(b[1..].iter().all(|x| x.1.as_deref() == Some("unpaired") && x.4 == 1), "{b:?}");
    assert_eq!(tide(&pool, round, 1, 1).await, (60, 0, 0));

    let b = battles(&pool, round, 2, 1).await;
    // A's battle: HSD win, PRF loss and the intruder's PRF win -> HSD by majority (2 : 1).
    let a = b.iter().find(|x| x.4 == 3).expect("lobby A's battle with the intruder");
    assert_eq!((a.1.as_deref(), a.2.as_deref(), a.3.as_deref()), (Some("scored"), Some("hsd"), Some("majority")));
    assert_eq!(applied_war_points(&pool, p(413)).await, 0, "the intruder's claim disagrees");
    // His second report pair went to a battle of its own (once per kind and battle).
    assert_eq!(b.iter().filter(|x| x.4 == 1).count(), 2, "{b:?}");
    assert_eq!(tide(&pool, round, 2, 1).await, (60, 0, 0));
}

/// Reports without a key: the schema holds no ledger row and no battle
/// without one (the gateway refuses such a report before it is recorded,
/// `gateway_tests`), and no all-zero or short claim is stored.
#[tokio::test]
async fn db_w911_missing_key() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let p = pl(round, 500);
    let no_key = sqlx::query(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points)
         VALUES ($1, $1, 'user_points', $2, 1, 1, 'hsd', '{0,0,0,0,0,0,0,0,0,0}')",
    )
    .bind(p)
    .bind(round)
    .execute(&pool)
    .await;
    assert!(no_key.is_err(), "ledger row without a key");
    let no_key = sqlx::query("INSERT INTO battle (round, turn, \"map\", opened_at) VALUES ($1, 1, 1, now())")
        .bind(round)
        .execute(&pool)
        .await;
    assert!(no_key.is_err(), "battle without a key");
    for bad in [vec![0u8; 16], vec![7u8; 15], vec![7u8; 17]] {
        let r = sqlx::query("INSERT INTO lobby_key_claim (player_id, lobby_key) VALUES ($1, $2)").bind(p).bind(&bad).execute(&pool).await;
        assert!(r.is_err(), "claim {bad:?}");
    }
}

/// The same lobby plays twice on the same map inside the window (quick
/// rematch): the host draws a new key per mission, so two battles with
/// their own winners. A client that wrongly keeps the old key still cannot
/// put a second report of a kind into the first battle.
#[tokio::test]
async fn db_w911_rematch_same_lobby() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Off);
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (h, r) = (pl(round, 600), pl(round, 601));
    let (k1, k2) = (lobby_key(), lobby_key());
    fight_keyed(&pool, (round, 1, 2), h, "hsd", true, s(0), k1).await;
    fight_keyed(&pool, (round, 1, 2), r, "prf", false, s(2), k1).await;
    fight_keyed(&pool, (round, 1, 2), h, "hsd", false, s(60), k2).await;
    fight_keyed(&pool, (round, 1, 2), r, "prf", true, s(62), k2).await;
    // Turn 2: rematch with the old key on both clients.
    fight_keyed(&pool, (round, 2, 2), h, "hsd", true, s(0), k1).await;
    fight_keyed(&pool, (round, 2, 2), r, "prf", false, s(2), k1).await;
    fight_keyed(&pool, (round, 2, 2), h, "hsd", false, s(60), k1).await;
    fight_keyed(&pool, (round, 2, 2), r, "prf", true, s(62), k1).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();
    for turn in [1, 2] {
        let b = battles(&pool, round, turn, 2).await;
        assert_eq!(b.len(), 2, "turn {turn}: {b:?}");
        assert_eq!((b[0].2.as_deref(), b[1].2.as_deref()), (Some("hsd"), Some("prf")), "turn {turn}");
        assert_eq!(tide(&pool, round, turn, 2).await, (60, 60, 0), "turn {turn}");
    }
}

/// The gateway path: claims (`record_lobby_key`) and results
/// (`record_result`) with a server restart in between. Only the pilot's own
/// newest claim inside the sortie window is used.
#[tokio::test]
async fn db_w911_claim_link_and_restart() {
    use crate::core_api::gateway::{GatewayCore, ResultKind, ResultRecord};
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let (h, r, x) = (pl(round, 700), pl(round, 701), pl(round, 702));
    let claim = |key| LobbyKeyClaim { key };
    let (k, old, newer) = (lobby_key(), lobby_key(), lobby_key());
    // h: an old claim beyond the window, then the real one. r: the real
    // claim. x: no claim of his own (another pilot's key never applies).
    // y: the claim of his last mission, then a newer one.
    let y = pl(round, 703);
    super::ext::record_lobby_key(&pool, h, &claim(old)).await.unwrap();
    sqlx::query("UPDATE lobby_key_claim SET at = now() - make_interval(mins => $2 + 1) WHERE player_id = $1")
        .bind(h)
        .bind(battle::LOBBY_KEY_WINDOW_MINUTES)
        .execute(&pool)
        .await
        .unwrap();
    super::ext::record_lobby_key(&pool, h, &claim(k)).await.unwrap();
    super::ext::record_lobby_key(&pool, r, &claim(k)).await.unwrap();
    super::ext::record_lobby_key(&pool, y, &claim(old)).await.unwrap();
    sqlx::query("UPDATE lobby_key_claim SET at = now() - interval '30 minutes' WHERE player_id = $1")
        .bind(y)
        .execute(&pool)
        .await
        .unwrap();
    super::ext::record_lobby_key(&pool, y, &claim(newer)).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM lobby_key_claim WHERE player_id = $1")
        .bind(h)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 1, "a new claim drops the pilot's claims beyond the window");
    pool.close().await;

    // "Restart": a fresh pool and core.
    let Some(pool) = test_pool().await else { return };
    let core = super::tests::test_core(&pool).await;
    assert_eq!(core.lobby_key_of(h).await.unwrap(), Some(k), "h: newest claim inside the window");
    assert_eq!(core.lobby_key_of(r).await.unwrap(), Some(k), "r: his claim");
    assert_eq!(core.lobby_key_of(x).await.unwrap(), None, "x: no claim of his own, the gateway refuses his report");
    assert_eq!(core.lobby_key_of(y).await.unwrap(), Some(newer), "y: the newest claim");
    use crate::client::Faction;
    for (p, faction) in [(h, Faction::Hsd), (r, Faction::Prf), (y, Faction::Hsd)] {
        let lobby_key = core.lobby_key_of(p).await.unwrap().unwrap();
        core.record_result(ResultRecord {
            identity_id: p,
            player_id: p,
            kind: ResultKind::UserPoints,
            round: round as u16,
            turn: 1,
            map: 1,
            faction,
            points: vec![1; 10],
            applied: true,
            lobby_key,
        })
        .await
        .unwrap();
    }
    let rows: Vec<(Uuid, Vec<u8>, Option<i64>)> = sqlx::query_as(
        "SELECT player_id, lobby_key, battle_id FROM gateway_result WHERE player_id IN ($1, $2, $3, $4) ORDER BY result_id",
    )
    .bind(h)
    .bind(r)
    .bind(x)
    .bind(y)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[0].0, &rows[0].1[..]), (h, &k[..]));
    assert_eq!((rows[1].0, &rows[1].1[..]), (r, &k[..]));
    assert_eq!((rows[2].0, &rows[2].1[..]), (y, &newer[..]));
    assert_eq!(rows[0].2, rows[1].2, "same key, same battle");
    assert!(rows[2].2 != rows[0].2, "other key, other battle");
    let key: Vec<u8> = sqlx::query_scalar("SELECT lobby_key FROM battle WHERE battle_id = $1")
        .bind(rows[0].2)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(key, k.to_vec());
}

/// The extension core stores a claim also without campaign rules: the key
/// is required for every result report.
#[tokio::test]
async fn db_w911_core_stores_the_claim() {
    use crate::core_api::ext::ExtCore;
    let Some(pool) = test_pool().await else { return };
    let core = super::tests::test_core(&pool).await.with_checks(Box::leak(Box::new(checks_on(Mode::Off))));
    let p = pl(own_round(), 800);
    let ident = super::bot_result_tests::identity(p);
    let out = core.lobby_key(&ident, &LobbyKeyClaim { key: lobby_key() }).await.unwrap();
    assert_eq!(out, LobbyKeyOutcome::Recorded);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM lobby_key_claim WHERE player_id = $1").bind(p).fetch_one(&pool).await.unwrap();
    assert_eq!(n, 1);
}

/// W920 (review SOLL 3): one claim row per pilot and key. A repeat renews
/// only its time (and is the newest claim again), the core answers
/// `Repeated` for it (no audit row at the gateway).
#[tokio::test]
async fn db_w920_repeat_of_a_key_writes_no_row() {
    use crate::core_api::{ext::ExtCore, gateway::GatewayCore};
    let Some(pool) = test_pool().await else { return };
    let core = super::tests::test_core(&pool).await.with_checks(Box::leak(Box::new(checks_on(Mode::Off))));
    let p = pl(own_round(), 801);
    let ident = super::bot_result_tests::identity(p);
    let (a, b) = (LobbyKeyClaim { key: [0x31; LOBBY_KEY_LEN] }, LobbyKeyClaim { key: [0x52; LOBBY_KEY_LEN] });
    let count = |pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM lobby_key_claim WHERE player_id = $1")
            .bind(p)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(core.lobby_key(&ident, &a).await.unwrap(), LobbyKeyOutcome::Recorded);
    assert_eq!(core.lobby_key(&ident, &a).await.unwrap(), LobbyKeyOutcome::Repeated);
    assert_eq!(core.lobby_key(&ident, &a).await.unwrap(), LobbyKeyOutcome::Repeated);
    assert_eq!(count(pool.clone()).await, 1, "retries of the same key: one row");
    assert_eq!(core.lobby_key(&ident, &b).await.unwrap(), LobbyKeyOutcome::Recorded);
    assert_eq!(core.lobby_key_of(p).await.unwrap(), Some(b.key));
    // W920 addendum 1: a switch back to the older key (A, B, A) is no
    // repeat: it changes the battle of the next result, so it is recorded
    // (audit row at the gateway) and becomes the newest claim again.
    assert_eq!(core.lobby_key(&ident, &a).await.unwrap(), LobbyKeyOutcome::Recorded);
    assert_eq!(core.lobby_key_of(p).await.unwrap(), Some(a.key));
    assert_eq!(count(pool.clone()).await, 2);
    // Now A is the newest: its retry is a repeat again, B back is recorded.
    assert_eq!(core.lobby_key(&ident, &a).await.unwrap(), LobbyKeyOutcome::Repeated);
    assert_eq!(core.lobby_key(&ident, &b).await.unwrap(), LobbyKeyOutcome::Recorded);
    assert_eq!(core.lobby_key_of(p).await.unwrap(), Some(b.key));
    assert_eq!(count(pool.clone()).await, 2);
    // The schema itself refuses a second row of the same key.
    let dup = sqlx::query("INSERT INTO lobby_key_claim (player_id, lobby_key) VALUES ($1, $2)")
        .bind(p)
        .bind(&a.key[..])
        .execute(&pool)
        .await;
    assert!(dup.is_err(), "UNIQUE (player_id, lobby_key)");
    assert_eq!(ext::encode_lobby_key_ack(LobbyKeyOutcome::Repeated), vec![0], "answered like a new key");
}

/// W920 (review KANN 3): `Debug` of a claim never shows the key.
#[test]
fn w920_claim_debug_hides_the_key() {
    let k = LobbyKeyClaim { key: [0xC7, 0x11, 0x5E, 0xA9, 0x00, 0xFF, 0x3D, 0x82, 0x19, 0x64, 0xB0, 0x4F, 0xE2, 0x7A, 0x0C, 0x96] };
    let s = format!("{k:?} {k:#?}");
    let hex: String = k.key.iter().map(|b| format!("{b:02x}")).collect();
    assert!(!s.to_lowercase().contains(&hex), "{s}");
    assert!(!s.contains("199") && !s.contains("[") && !s.contains("key:"), "no byte list: {s}");
    assert!(s.contains(&format!("{:08x}", k.tag())), "{s}");
    let other = LobbyKeyClaim { key: [0x5A; LOBBY_KEY_LEN] };
    assert_ne!(k.tag(), other.tag(), "the tag tells claims apart");
}

/// Wire format of `lobby_key` (16 bytes) and its answer.
#[test]
fn w911_lobby_key_frame() {
    let k = LobbyKeyClaim { key: [0xA5; LOBBY_KEY_LEN] };
    let p = ext::encode_lobby_key(&k);
    assert_eq!(p, vec![0xA5; 16]);
    assert_eq!(ext::parse_lobby_key(&p), Some(k));
    assert_eq!(ext::parse_lobby_key(&p[..15]), None, "short");
    assert_eq!(ext::parse_lobby_key(&[]), None, "empty");
    let mut long = p.clone();
    long.push(0);
    assert_eq!(ext::parse_lobby_key(&long), None, "trailing byte");
    let zero = ext::encode_lobby_key(&LobbyKeyClaim { key: [0; LOBBY_KEY_LEN] });
    assert_eq!(ext::parse_lobby_key(&zero), None, "all-zero key");
    assert_eq!(FrameType::from_u8(0x04), Some(FrameType::LobbyKey));
    assert!(FrameType::LobbyKey.is_request());
    assert_eq!(FrameType::from_u8(0x84), Some(FrameType::LobbyKeyAck));
    assert!(!FrameType::LobbyKeyAck.is_request(), "the answer is never a request");
    assert_eq!(ext::encode_lobby_key_ack(LobbyKeyOutcome::Recorded), vec![0]);
    let f = ext::encode(FrameType::LobbyKey, 9, &p);
    let (frame, used) = ext::decode(&f).unwrap().unwrap();
    assert_eq!((frame.kind, frame.request_id, used), (FrameType::LobbyKey, 9, 12 + 16));
}

/// W911 (user decision on W910, "in this or the last turn"): the active
/// pilots of turn 1 include the last turn of the round before; later turns
/// count this and the previous turn of the round only. Rounds of their own
/// (negative, never used by a campaign), rolled back.
#[tokio::test]
async fn db_w911_active_pilots_over_the_round_change() {
    let Some(pool) = test_pool().await else { return };
    let mut tx = pool.begin().await.unwrap();
    let r: i16 = -9911;
    sqlx::query("DELETE FROM leaderboard WHERE round IN ($1, $1 - 1)").bind(r).execute(&mut *tx).await.unwrap();
    let last = super::public::TURNS_PER_ROUND;
    let p = |n| pl(r, n);
    for (who, side, round, turn) in [(p(1), "hsd", r - 1, last), (p(2), "prf", r - 1, last), (p(3), "rb", r - 1, last - 1), (p(4), "hsd", r, 1)] {
        sqlx::query("INSERT INTO leaderboard (xuid, faction, round, turn, \"map\") VALUES ($1, $2::faction, $3, $4, 1)")
            .bind(who)
            .bind(side)
            .bind(round)
            .bind(turn)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    let s = |v: &[(&str, i64)]| v.iter().map(|(f, n)| (f.to_string(), *n)).collect::<Vec<_>>();
    for (round, turn, want, why) in [
        (r, 1, s(&[("hsd", 2), ("prf", 1)]), "turn 1: also the last turn of the round before"),
        (r, 2, s(&[("hsd", 1)]), "turn 2: this round only"),
        (r, 3, s(&[]), "turn 3: nobody"),
        (r - 1, last, s(&[("hsd", 1), ("prf", 1), ("rb", 1)]), "last turn: this and the turn before"),
    ] {
        let mut got = super::public::active_by_side(&mut tx, round, turn).await.unwrap();
        got.sort();
        assert_eq!(got, want, "{why}");
    }
    tx.rollback().await.unwrap();
}
