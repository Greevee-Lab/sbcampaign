// SPDX-License-Identifier: AGPL-3.0-only
//! Tests of the campaign economy (W821: K06 catalog and release, K07 purchase
//! limits, K13 underdog and farm brake) and a short time-lapse round.
//!
//! Database tests: one outer transaction, rolled back at the end, round
//! numbers from 9200 up, one after the other (see `takt_tests`).

use super::economy::*;
use super::takt::{self, ChangeOutcome};
use super::takt_tests::{CountingHooks, W821_DB, isolate, set_turn, utc};
use super::tests::test_pool;
use crate::client::Faction;
use crate::command::{self, tx::TxCommand};
use bytes::BytesMut;
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection};
use tokio_util::codec::Encoder;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Rules without a database

#[test]
fn switch_is_off_by_default() {
    assert!(!parse_rules(&toml::Table::new()).enabled);
    let t: toml::Table = "steelbound_rules = true".parse().unwrap();
    assert!(parse_rules(&t).enabled);
}

#[test]
#[should_panic(expected = "true or false")]
fn switch_must_be_a_bool() {
    let t: toml::Table = "steelbound_rules = 1".parse().unwrap();
    parse_rules(&t);
}

#[test]
fn release_by_class_side_and_catalog_turn() {
    use VtClass::*;
    // Class floors (KONZEPT §1): Gen 1 1, weak Gen 2 4, strong Gen 2 5, Gen 3 7.
    assert!(released(Gen1, Faction::Hsd, 1, 1));
    assert!(!released(Gen2Weak, Faction::Hsd, 1, 3));
    assert!(released(Gen2Weak, Faction::Hsd, 4, 4));
    assert!(!released(Gen2Strong, Faction::Prf, 4, 4));
    assert!(released(Gen2Strong, Faction::Prf, 5, 5));
    assert!(!released(Gen3, Faction::Prf, 6, 6));
    assert!(released(Gen3, Faction::Prf, 7, 7));
    // Side floors: RB from 3, JAR from 5.
    assert!(!released(Gen1, Faction::Rb, 1, 2));
    assert!(released(Gen1, Faction::Rb, 1, 3));
    assert!(!released(JarN, Faction::Jar, 1, 4));
    assert!(released(JarN, Faction::Jar, 5, 5));
    // The model's catalog turn (Capcom) can be later than the class floor.
    assert!(!released(Gen2Weak, Faction::Prf, 5, 4)); // Rapier
    assert!(released(Gen2Weak, Faction::Prf, 5, 5));
    // Round prizes and pilots without a side: never.
    for t in 1..=8 {
        assert!(!released(Prize, Faction::Hsd, 1, t));
        assert!(!released(Gen1, Faction::None, 1, t));
    }
}

#[test]
fn weak_gen2_limit_per_turn() {
    // max(2, (battles + 1) / 3): the battle the pilot buys for counts (econ_sim.py).
    let table = [(0, 2), (1, 2), (2, 2), (3, 2), (4, 2), (5, 2), (7, 2), (8, 3), (10, 3), (11, 4), (20, 7)];
    for (b, want) in table {
        assert_eq!(weak_gen2_turn_limit(b), want, "{b} battles");
    }
}

#[test]
fn jar_n_limit_per_turn() {
    // 3 + 1 per 2 battles (Nutzerentscheid 04.12., faction_sim.py).
    let table = [(0, 3), (1, 3), (2, 4), (3, 4), (4, 5), (5, 5), (10, 8)];
    for (b, want) in table {
        assert_eq!(jar_n_turn_limit(b), want, "{b} battles");
    }
}

#[test]
fn remaining_purchases() {
    let s = |battles, bought, owned| LimitState { battles, bought, owned };
    // Weak Gen 2: turn limit and "2 at the same time".
    assert_eq!(remaining(VtClass::Gen2Weak, s(0, 0, 0)), Some(2));
    assert_eq!(remaining(VtClass::Gen2Weak, s(0, 1, 1)), Some(1));
    assert_eq!(remaining(VtClass::Gen2Weak, s(7, 2, 0)), Some(0)); // both lost, turn limit used
    assert_eq!(remaining(VtClass::Gen2Weak, s(8, 2, 0)), Some(1)); // 8 battles: a third
    assert_eq!(remaining(VtClass::Gen2Weak, s(20, 0, 2)), Some(0)); // two in the garage
    assert_eq!(remaining(VtClass::Gen2Weak, s(20, 0, 1)), Some(1));
    // Jaralaccs N: only the turn limit.
    assert_eq!(remaining(VtClass::JarN, s(2, 3, 9)), Some(1));
    assert_eq!(remaining(VtClass::JarN, s(2, 4, 0)), Some(0));
    // Gen 1 unlimited, claim classes by stock (K08), prizes never.
    assert_eq!(remaining(VtClass::Gen1, s(0, 0, 50)), None);
    assert_eq!(remaining(VtClass::Gen3, s(0, 0, 0)), None);
    assert_eq!(remaining(VtClass::Prize, s(99, 0, 0)), Some(0));
}

#[test]
fn vt_add_refusal_status_is_one_the_game_accepts() {
    // FUN_001204b0 accepts 0 and 2; with fewer VTs than asked the game books
    // back the supply points (FUN_001185a0). Anything else signs out.
    assert_eq!(VT_ADD_REFUSED, 2);
    let check = PurchaseCheck { granted: vec![6], refused: vec![(6, Refusal::Limit)], ..Default::default() };
    assert_eq!(check.status(), 2);
    assert_eq!(PurchaseCheck::default().status(), 0);
    // Wire: u8 status, u16 count (here 0: nothing handed out).
    let mut wire = BytesMut::new();
    command::CampaignCodec.encode(TxCommand::VtAdd { status: 2, vt_list: Vec::new() }, &mut wire).unwrap();
    assert_eq!(u16::from_le_bytes([wire[2], wire[3]]), 0x2042);
    assert_eq!(wire[4], 2);
    assert_eq!(u16::from_le_bytes([wire[5], wire[6]]), 0);
}

#[test]
fn underdog_factor_examples() {
    let f = |act: &[(Faction, u32)], turn| {
        underdog_factors(act, turn).into_iter().map(|(s, _, f)| (s as u8, (f * 10000.0).round() / 10000.0)).collect::<Vec<_>>()
    };
    // 100 against 81 battles: sqrt(100/81) = 10/9.
    assert_eq!(f(&[(Faction::Hsd, 100), (Faction::Prf, 81)], 2), [(1, 1.0), (2, 1.1111)]);
    // 100 against 64: sqrt = 1.25, capped at 1.2.
    assert_eq!(f(&[(Faction::Hsd, 100), (Faction::Prf, 64)], 2), [(1, 1.0), (2, 1.2)]);
    // Concept example sides 9/6 (§3.3): sqrt(1.5) = 1.2247 -> 1.2.
    assert_eq!(f(&[(Faction::Hsd, 9), (Faction::Prf, 6)], 4), [(1, 1.0), (2, 1.2), (3, 1.2)]);
    // RB only from turn 3; JAR never, its battles do not count.
    assert_eq!(f(&[(Faction::Hsd, 50), (Faction::Prf, 50), (Faction::Rb, 40), (Faction::Jar, 500)], 2), [(1, 1.0), (2, 1.0)]);
    assert_eq!(
        f(&[(Faction::Hsd, 50), (Faction::Prf, 50), (Faction::Rb, 40), (Faction::Jar, 500)], 3),
        [(1, 1.0), (2, 1.0), (3, 1.118)]
    );
    // Equal or no activity: nobody is an underdog.
    assert_eq!(f(&[(Faction::Hsd, 7), (Faction::Prf, 7)], 1), [(1, 1.0), (2, 1.0)]);
    assert_eq!(f(&[], 6), [(1, 1.0), (2, 1.0), (3, 1.0)]);
    // A side without a battle gets the maximum.
    assert_eq!(f(&[(Faction::Hsd, 3)], 1), [(1, 1.0), (2, 1.2)]);
}

#[test]
fn jar_bonus_only_for_a_win_for_the_underdog() {
    assert_eq!(jar_underdog_bonus(Faction::Jar, 1.111, true), 2000);
    assert_eq!(jar_underdog_bonus(Faction::Jar, 1.111, false), 0);
    assert_eq!(jar_underdog_bonus(Faction::Jar, 1.0, true), 0);
    assert_eq!(jar_underdog_bonus(Faction::Hsd, 1.2, true), 0);
}

#[test]
fn farm_brake_per_sector_and_turn() {
    for n in 1..=6 {
        assert_eq!(farm_divisor(n), 1, "battle {n}");
    }
    for n in 7..=12 {
        assert_eq!(farm_divisor(n), 2, "battle {n}");
    }
    for n in [13, 14, 40] {
        assert_eq!(farm_divisor(n), 4, "battle {n}");
    }
    assert_eq!(farm_points(1000, 6), 1000);
    assert_eq!(farm_points(1000, 7), 500);
    assert_eq!(farm_points(1000, 13), 250);
    assert_eq!(farm_points(5, 13), 1);
    // Sum over 20 battles of 100 war points in one sector: 6x100 + 6x50 + 8x25.
    assert_eq!((1..=20).map(|n| farm_points(100, n)).sum::<i64>(), 1100);
}

// ---------------------------------------------------------------------------
// Database

/// A fresh synthetic id (players, identities) for this run.
fn uid() -> Uuid {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    Uuid::from_u64_pair(0x5738_3231_0000_0000 | (nanos & 0xFFFF_FFFF), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

async fn begin_turn(c: &mut PgConnection, round: i16, turn: i16) {
    // Far in the future: the turn runs during the test.
    set_turn(c, round, turn, utc(2099, 1, 5, 6, 0) + Duration::weeks(turn as i64)).await;
}

/// One rated battle of a pilot (W829): a scored battle of the result pairing
/// (W820, view `battle_scored_pilot`) with the pilot's user_points result.
async fn battle(c: &mut PgConnection, player: Uuid, faction: Faction, round: i16, turn: i16, map: i16) -> i64 {
    let battle_id: i64 = sqlx::query_scalar(
        "INSERT INTO battle (round, turn, \"map\", opened_at, settled_at, outcome, draw, note, lobby_key)
         VALUES ($1, $2, $3, now(), now(), 'scored', true, 'draw', decode(repeat('5a', 16), 'hex')) RETURNING battle_id",
    )
    .bind(round)
    .bind(turn)
    .bind(map)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, battle_id, applied_at, side, lobby_key)
         VALUES ($1, $2, 'user_points', $3, $4, $5, $6, '{0,0,0,0,0,0,0,0,0,0}', $7, now(), $6, decode(repeat('5a', 16), 'hex')) RETURNING result_id",
    )
    .bind(uid())
    .bind(player)
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(faction)
    .bind(battle_id)
    .fetch_one(c)
    .await
    .unwrap()
}

/// A result that is not part of a scored battle (W829): not paired, so it
/// is not a rated battle.
async fn unpaired(c: &mut PgConnection, player: Uuid, faction: Faction, round: i16, turn: i16, map: i16) -> i64 {
    let battle_id: i64 = sqlx::query_scalar(
        "INSERT INTO battle (round, turn, \"map\", opened_at, settled_at, outcome, note, lobby_key)
         VALUES ($1, $2, $3, now(), now(), 'unpaired', 'one_side', decode(repeat('5a', 16), 'hex')) RETURNING battle_id",
    )
    .bind(round)
    .bind(turn)
    .bind(map)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, battle_id, applied_at, side, lobby_key)
         VALUES ($1, $2, 'user_points', $3, $4, $5, $6, '{0,0,0,0,0,0,0,0,0,0}', $7, now(), $6, decode(repeat('5a', 16), 'hex')) RETURNING result_id",
    )
    .bind(uid())
    .bind(player)
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(faction)
    .bind(battle_id)
    .fetch_one(c)
    .await
    .unwrap()
}

async fn lose_one(c: &mut PgConnection, player: Uuid, vt_type: i16) {
    sqlx::query("DELETE FROM garage WHERE ctid = (SELECT ctid FROM garage WHERE xuid = $1 AND \"type\" = $2 LIMIT 1)")
        .bind(player)
        .bind(vt_type)
        .execute(c)
        .await
        .unwrap();
}

fn types(offer: &[(u16, u32, u16)]) -> Vec<u16> {
    offer.iter().map(|&(t, _, _)| t).collect()
}

#[tokio::test]
async fn db_catalog_has_classes_and_capcom_prices() {
    let Some(pool) = test_pool().await else { return };
    let rows: Vec<(i16, String, i32)> =
        sqlx::query_as("SELECT \"type\", class, capcom_cost FROM shop ORDER BY \"type\"").fetch_all(&pool).await.unwrap();
    assert_eq!(rows.len(), 31);
    let price = |t: i16| rows.iter().find(|r| r.0 == t).unwrap().2;
    let class = |t: i16| rows.iter().find(|r| r.0 == t).unwrap().1.clone();
    // Capcom prices (eng_data +0xAC), KONZEPT §3.1/§4.
    assert_eq!((price(0), price(8)), (1200, 3000)); // Vitzh, Scare Face
    assert_eq!((price(30), price(14)), (4500, 20000)); // Yellow Jacket, Rapier
    assert_eq!((price(21), price(12)), (7000, 20000)); // Behemoth, Prominence M3
    assert_eq!((price(19), price(15)), (50000, 130000)); // Regal Dress N, Quasar
    assert_eq!((price(18), price(16), price(17), price(28)), (8000, 8500, 20000, 120000)); // JAR N, C, NS-R, Macabre
    // Classes of §3.2.
    let of = |c: &str| rows.iter().filter(|r| r.1 == c).map(|r| r.0).collect::<Vec<_>>();
    assert_eq!(of("gen1"), [0, 1, 2, 5, 7, 8, 9, 26, 27, 31]);
    assert_eq!(of("gen2_weak"), [6, 10, 13, 14, 22, 23, 30]);
    assert_eq!(of("gen2_strong"), [11, 12, 21, 24, 25]);
    assert_eq!(of("gen3"), [15, 19, 20]);
    assert_eq!(of("prize"), [3, 29]);
    assert_eq!((class(18), of("jar_claim")), ("jar_n".to_owned(), vec![16, 17, 28]));
    // The ShopList cost field is the price / 100.
    assert!(rows.iter().all(|r| u32::from(shop_cost(r.2)) * 100 == r.2 as u32));
}

#[tokio::test]
async fn db_release_table_per_turn_and_side() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    sqlx::query("UPDATE shop SET vtstock = vtlimit").execute(&mut *c).await.unwrap();
    let pilot = uid();
    // Strong Gen 2 and Gen 3 only with a voucher (W830, K08): the pilot holds
    // one of every side and tier, so the whole released catalog shows.
    for side in [Faction::Hsd, Faction::Prf, Faction::Rb, Faction::Jar] {
        for tier in super::supply::Tier::ALL {
            super::supply_tests::give_voucher(c, 9201, pilot, side, tier).await;
        }
    }
    let other = uid();
    begin_turn(c, 9201, 8).await;
    let claim_types = [11, 12, 15, 16, 17, 19, 20, 21, 24, 25, 28];
    for side in [Faction::Hsd, Faction::Prf, Faction::Rb, Faction::Jar] {
        let offer = shop_offer(c, other, side).await.unwrap();
        assert!(!types(&offer).iter().any(|t| claim_types.contains(t)), "{side} without a voucher: {offer:?}");
    }
    sqlx::query("DELETE FROM settings WHERE round = 9201").execute(&mut *c).await.unwrap();

    // New types per turn (Capcom catalog, KONZEPT §1/§3.2); prizes never.
    let new: [(Faction, [&[u16]; 8]); 4] = [
        (Faction::Hsd, [&[0, 2], &[8], &[1, 9], &[13], &[21, 22], &[24], &[19, 20], &[]]),
        (Faction::Prf, [&[5, 7], &[31], &[], &[6, 10], &[11, 14], &[12], &[15], &[]]),
        (Faction::Rb, [&[], &[], &[26, 27], &[30], &[23], &[25], &[], &[]]),
        (Faction::Jar, [&[], &[], &[], &[], &[16, 18], &[17], &[28], &[]]),
    ];
    for turn in 1..=8i16 {
        begin_turn(c, 9201, turn).await;
        for (side, per_turn) in &new {
            let mut want: Vec<u16> = per_turn[..turn as usize].iter().flat_map(|v| v.iter().copied()).collect();
            want.sort();
            let offer = shop_offer(c, pilot, *side).await.unwrap();
            assert_eq!(types(&offer), want, "{side} turn {turn}");
            assert!(!types(&offer).contains(&3) && !types(&offer).contains(&29), "prize in the shop");
        }
    }
    // Prices in the offer: Capcom / 100; Gen 1 and weak Gen 2 per pilot.
    // Gen 1 is limited only by the hangar (W830: 600 / 15 with the test values).
    super::hangar::init_with(super::hangar_tests::test_values());
    let hsd = shop_offer(c, pilot, Faction::Hsd).await.unwrap();
    assert!(hsd.contains(&(0, 40, 12)), "{hsd:?}");
    assert!(hsd.contains(&(13, 2, 60)), "{hsd:?}");
    let jar = shop_offer(c, pilot, Faction::Jar).await.unwrap();
    assert!(jar.contains(&(18, 3, 80)), "{jar:?}");
    assert!(shop_offer(c, pilot, Faction::None).await.unwrap().is_empty());

    // Purchases outside the release, of the other side, of a prize.
    let check = authorize_purchase(c, pilot, Faction::Hsd, &[3, 7, 0, 99]).await.unwrap();
    assert_eq!(check.granted, [0]);
    assert_eq!(
        check.refused,
        [(3, Refusal::Prize), (7, Refusal::NotInCatalog), (99, Refusal::NotInCatalog)]
    );
    begin_turn(c, 9202, 4).await;
    let check = authorize_purchase(c, pilot, Faction::Prf, &[14, 11, 6]).await.unwrap();
    assert_eq!(check.granted, [6]);
    assert_eq!(check.refused, [(14, Refusal::NotReleased), (11, Refusal::NotReleased)]);
    assert_eq!(check.status(), VT_ADD_REFUSED);

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_weak_gen2_limits_at_the_edges() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    let pilot = uid();
    begin_turn(c, 9211, 4).await;

    // No battle yet: 2 purchases, 2 at the same time; a third is refused.
    let (status, got) = buy(c, pilot, Faction::Prf, &[6, 6, 6]).await.unwrap();
    assert_eq!((status, got.len()), (2, 2));
    let offer = shop_offer(c, pilot, Faction::Prf).await.unwrap();
    assert!(!types(&offer).contains(&6), "limit 0 hides the VT: {offer:?}");

    // Both lost in 7 battles: the turn limit is still 2 -> refused.
    lose_one(c, pilot, 6).await;
    lose_one(c, pilot, 6).await;
    for _ in 0..7 {
        battle(c, pilot, Faction::Prf, 9211, 4, 1).await;
    }
    let (status, got) = buy(c, pilot, Faction::Prf, &[10]).await.unwrap();
    assert_eq!((status, got.len()), (2, 0));
    // The 8th battle opens a third purchase (and only one).
    battle(c, pilot, Faction::Prf, 9211, 4, 2).await;
    let (status, got) = buy(c, pilot, Faction::Prf, &[10, 10]).await.unwrap();
    assert_eq!((status, got.len()), (2, 1));
    let (status, got) = buy(c, pilot, Faction::Prf, &[7, 7]).await.unwrap();
    assert_eq!((status, got.len()), (0, 2), "Gen 1 has no limit");

    // At the same time: 20 battles allow 7 purchases, the garage only 2.
    for _ in 0..12 {
        battle(c, pilot, Faction::Prf, 9211, 4, 3).await;
    }
    let (status, got) = buy(c, pilot, Faction::Prf, &[6, 6]).await.unwrap();
    assert_eq!((status, got.len()), (2, 1), "one in the garage, one more allowed");
    lose_one(c, pilot, 10).await;
    let (status, got) = buy(c, pilot, Faction::Prf, &[6]).await.unwrap();
    assert_eq!((status, got.len()), (0, 1));

    // Counters per side and per turn.
    let other = authorize_purchase(c, pilot, Faction::Hsd, &[13, 13]).await.unwrap();
    assert_eq!(other.granted.len(), 2, "HSD has its own counter and garage");
    begin_turn(c, 9211, 5).await;
    lose_one(c, pilot, 6).await;
    let next = authorize_purchase(c, pilot, Faction::Prf, &[6, 6]).await.unwrap();
    assert_eq!(next.granted.len(), 1, "new turn, garage still holds one");
    let counted: Vec<(i16, i32)> = sqlx::query_as(
        "SELECT turn, bought FROM purchase_count WHERE player_id = $1 AND faction = 'prf' AND class = 'gen2_weak' ORDER BY turn",
    )
    .bind(pilot)
    .fetch_all(&mut *c)
    .await
    .unwrap();
    assert_eq!(counted, [(4, 5), (5, 1)]);

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_jar_n_limit_at_2_3_4_battles() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    begin_turn(c, 9221, 5).await;

    for (battles, limit) in [(0u32, 3usize), (2, 4), (3, 4), (4, 5)] {
        let pilot = uid();
        for _ in 0..battles {
            battle(c, pilot, Faction::Jar, 9221, 5, 1).await;
        }
        let offer = shop_offer(c, pilot, Faction::Jar).await.unwrap();
        assert!(offer.contains(&(18, limit as u32, 80)), "{battles} battles: {offer:?}");
        let (status, got) = buy(c, pilot, Faction::Jar, &[18; 6]).await.unwrap();
        assert_eq!((status, got.len()), (2, limit), "{battles} battles");
        // Another battle as a mercenary of another side does not count for JAR.
        battle(c, pilot, Faction::Hsd, 9221, 5, 1).await;
        let (status, got) = buy(c, pilot, Faction::Jar, &[18]).await.unwrap();
        assert_eq!((status, got.len()), (2, 0));
    }

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_underdog_and_farm_numbers_from_results() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;

    // Turn 3: HSD 100, PRF 81, RB 25 pilot battles, JAR 30; one annulled HSD
    // result and (W829) unpaired PRF results that do not count.
    let (h, p, r, j) = (uid(), uid(), uid(), uid());
    for (who, side, n) in [(h, Faction::Hsd, 101), (p, Faction::Prf, 81), (r, Faction::Rb, 25), (j, Faction::Jar, 30)] {
        for i in 0..n {
            battle(c, who, side, 9231, 3, (i % 3) as i16 + 1).await;
        }
    }
    sqlx::query(
        "UPDATE gateway_result SET annulled_at = now()
         WHERE result_id = (SELECT max(result_id) FROM gateway_result WHERE player_id = $1)",
    )
    .bind(h)
    .execute(&mut *c)
    .await
    .unwrap();
    for i in 0..5 {
        unpaired(c, p, Faction::Prf, 9231, 3, (i % 3) as i16 + 1).await;
    }
    assert_eq!(rated_battles(c, p, Faction::Prf, 9231, 3).await.unwrap(), 81);
    let stored = store_underdog(c, (9231, 3), (9231, 4)).await.unwrap();
    assert_eq!(stored.iter().map(|x| x.1).collect::<Vec<_>>(), [100, 81, 25]);
    assert_eq!(underdog_factor(c, 9231, 4, Faction::Hsd).await.unwrap(), 1.0);
    assert!((underdog_factor(c, 9231, 4, Faction::Prf).await.unwrap() - 10.0 / 9.0).abs() < 1e-9);
    assert_eq!(underdog_factor(c, 9231, 4, Faction::Rb).await.unwrap(), 1.2);
    assert_eq!(underdog_factor(c, 9231, 4, Faction::Jar).await.unwrap(), 1.0);
    assert_eq!(underdog_factor(c, 9231, 5, Faction::Prf).await.unwrap(), 1.0, "no row: 1");
    // Again: same rows (idempotent).
    store_underdog(c, (9231, 3), (9231, 4)).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM underdog WHERE round = 9231").fetch_one(&mut *c).await.unwrap();
    assert_eq!(rows, 3);

    // Farm brake numbers: 14 battles of one pilot in sector 2, 2 in sector 3.
    // W829: an unpaired battle in between is no rated battle and has no number.
    let f = uid();
    let mut ids = Vec::new();
    let mut lone = 0;
    for i in 0..14 {
        if i == 3 {
            lone = unpaired(c, f, Faction::Prf, 9231, 3, 2).await;
        }
        ids.push(battle(c, f, Faction::Prf, 9231, 3, 2).await);
    }
    assert_eq!(farm_battle_number(c, lone).await.unwrap(), None);
    let other_sector = battle(c, f, Faction::Prf, 9231, 3, 3).await;
    let next_turn = battle(c, f, Faction::Prf, 9231, 4, 2).await;
    for (id, want) in [(ids[0], 1), (ids[5], 6), (ids[6], 7), (ids[12], 13), (other_sector, 1), (next_turn, 1)] {
        assert_eq!(farm_battle_number(c, id).await.unwrap(), Some(want));
    }
    assert_eq!(farm_battle_number(c, -1).await.unwrap(), None);
    let divisors: Vec<i64> = {
        let mut v = Vec::new();
        for &id in &ids {
            v.push(farm_divisor(farm_battle_number(&mut *c, id).await.unwrap().unwrap()));
        }
        v
    };
    assert_eq!(divisors, [1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 4, 4]);

    tx.rollback().await.unwrap();
}

// ---------------------------------------------------------------------------
// Time-lapse: one round of 8 turns with 10-minute turns

#[tokio::test]
async fn db_time_lapse_round_with_purchases_and_underdog() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    sqlx::query("UPDATE shop SET vtstock = vtlimit").execute(&mut *c).await.unwrap();

    let minutes = Some(10);
    let t0: DateTime<Utc> = utc(2027, 1, 18, 6, 0);
    set_turn(c, 9241, 1, t0).await;
    let hooks = CountingHooks::default();
    // Six synthetic pilots: 3 HSD (busy), 2 PRF, 1 RB from turn 3, 1 JAR from turn 5.
    let hsd: Vec<Uuid> = (0..3).map(|_| uid()).collect();
    let prf: Vec<Uuid> = (0..2).map(|_| uid()).collect();
    let (rb, jar) = (uid(), uid());

    let mut now = t0 - Duration::minutes(10);
    let mut log = Vec::new();
    for turn in 1..=8i16 {
        let period = takt::latest_period(c).await.unwrap().unwrap();
        assert_eq!((period.round, period.turn), (9241, turn));
        // Battles during the turn: HSD 6 each, PRF 4 each, RB 3, JAR 4.
        let mut plan: Vec<(Uuid, Faction, u32)> = hsd.iter().map(|&p| (p, Faction::Hsd, 6)).collect();
        plan.extend(prf.iter().map(|&p| (p, Faction::Prf, 4)));
        if turn >= 3 {
            plan.push((rb, Faction::Rb, 3));
        }
        if turn >= 5 {
            plan.push((jar, Faction::Jar, 4));
        }
        let mut bought = Vec::new();
        for &(p, side, n) in &plan {
            for b in 0..n {
                battle(c, p, side, 9241, turn, (b % 3) as i16 + 1).await;
            }
            // Each pilot tries to buy the best of the shop twice.
            let offer = shop_offer(c, p, side).await.unwrap();
            if let Some(&(best, _, _)) = offer.iter().max_by_key(|&&(_, _, cost)| cost) {
                let (_, got) = buy(c, p, side, &[best, best]).await.unwrap();
                bought.push((side as u8, best, got.len()));
            }
        }
        let factors: Vec<(u8, f64)> = {
            let mut v = Vec::new();
            for side in [Faction::Hsd, Faction::Prf, Faction::Rb] {
                v.push((side as u8, underdog_factor(c, 9241, turn, side).await.unwrap()));
            }
            v
        };
        log.push(format!("turn {turn}: underdog {factors:?}, purchases (side, type, granted) {bought:?}"));

        // Not due one minute before the end, due at the end.
        now += Duration::minutes(10);
        let r = takt::run_change(c, &hooks, minutes, now - Duration::minutes(1)).await.unwrap();
        assert!(matches!(r, ChangeOutcome::NotDue { .. }), "{r:?}");
        let r = takt::run_change(c, &hooks, minutes, now).await.unwrap();
        assert!(matches!(r, ChangeOutcome::Changed { .. }), "turn {turn}: {r:?}");
    }
    for line in &log {
        println!("{line}");
    }

    // 8 turns, then round 9242 turn 1, 80 minutes after the start of turn 1.
    let p = takt::latest_period(c).await.unwrap().unwrap();
    assert_eq!((p.round, p.turn), (9242, 1));
    assert_eq!(p.period, t0 + Duration::minutes(80));
    let rounds: Vec<(i16, String, DateTime<Utc>)> =
        sqlx::query_as("SELECT round, status, ends_at FROM \"round\" WHERE round IN (9241, 9242) ORDER BY round")
            .fetch_all(&mut *c)
            .await
            .unwrap();
    assert_eq!(rounds[0], (9241, "done".to_owned(), t0 + Duration::minutes(70)));
    assert_eq!((rounds[1].1.as_str(), rounds[1].2), ("running", t0 + Duration::minutes(150)));
    assert_eq!(hooks.turn_awards.load(std::sync::atomic::Ordering::SeqCst), 8);
    assert_eq!(hooks.round_awards.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(hooks.war_turn.load(std::sync::atomic::Ordering::SeqCst), 8, "the war decides every turn (W835)");

    // PRF (8 battles a turn against HSD's 18): underdog sqrt(18/8) = 1.5 -> 1.2
    // from turn 2; RB (3) gets 1.2 from turn 4 (measured in turn 3).
    for (turn, side, want) in [
        (1, Faction::Prf, 1.0),
        (2, Faction::Prf, 1.2),
        (2, Faction::Hsd, 1.0),
        (3, Faction::Rb, 1.0), // RB not at war in turn 2
        (4, Faction::Rb, 1.2),
    ] {
        assert_eq!(underdog_factor(c, 9241, turn, side).await.unwrap(), want, "turn {turn} {side}");
    }
    // Limited stock (claim classes until K08) is never oversold.
    let oversold: i64 = sqlx::query_scalar("SELECT count(*) FROM shop WHERE vtstock < 0").fetch_one(&mut *c).await.unwrap();
    assert_eq!(oversold, 0);
    // Purchases: weak Gen 2 at most 2 per turn (6 battles -> 2) and 2 at the same time.
    let weak: Vec<(i16, i32)> = sqlx::query_as(
        "SELECT turn, max(bought) FROM purchase_count WHERE round = 9241 AND class = 'gen2_weak' GROUP BY turn ORDER BY turn",
    )
    .fetch_all(&mut *c)
    .await
    .unwrap();
    assert!(weak.iter().all(|&(t, b)| t >= 4 && b <= 2), "{weak:?}");
    let most: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(n), 0) FROM (SELECT count(*) AS n FROM garage g JOIN shop s USING (\"type\")
         WHERE s.class = 'gen2_weak' AND g.xuid = ANY($1) GROUP BY g.xuid, g.faction) x",
    )
    .bind(hsd.iter().chain(prf.iter()).chain([&rb]).copied().collect::<Vec<_>>())
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert!(most <= 2, "weak Gen 2 at the same time: {most}");

    tx.rollback().await.unwrap();
}
