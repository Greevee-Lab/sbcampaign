// SPDX-License-Identifier: AGPL-3.0-only
//! Tests of the hangar, trades and captures (W830: K10).
//!
//! The VT values are synthetic test values per class (Gen 1 15, weak Gen 2
//! 40, strong Gen 2 60, Gen 3 85, ...), not the game's table: the game data
//! stays out of the repository. The concept's own examples (60 for 60 yes,
//! 85 for 10 no) are checked on the rule itself.
//!
//! Database tests: one outer transaction, rolled back at the end, round
//! numbers from 9840 up, one after the other (`W821_DB`).

use super::economy::{self, Refusal};
use super::hangar::*;
use super::supply_tests::{clean, own, uid};
use super::takt_tests::{W821_DB, set_turn, utc};
use super::tests::test_pool;
use crate::client::Faction;
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection};
use std::collections::HashMap;
use uuid::Uuid;

/// Synthetic values per VT type (by class of the catalog).
pub(super) fn test_values() -> HashMap<i16, u32> {
    let mut m = HashMap::new();
    for t in [0, 1, 2, 5, 7, 8, 9, 26, 27, 31] {
        m.insert(t, 15); // Gen 1
    }
    for t in [6, 10, 13, 14, 22, 23, 30] {
        m.insert(t, 40); // weak Gen 2
    }
    for t in [11, 12, 21, 24, 25] {
        m.insert(t, 60); // strong Gen 2
    }
    for t in [15, 19, 20] {
        m.insert(t, 85); // Gen 3
    }
    m.extend([(3, 100), (29, 100), (18, 45), (16, 50), (17, 60), (28, 90)]);
    m
}

fn values() {
    init_with(test_values());
    assert_eq!(space(0), Some(15), "the test values are the configured ones");
}

// ---------------------------------------------------------------------------
// Rules without a database

#[test]
fn trade_values_at_most_30_percent_apart() {
    // KONZEPT §3.3 / VERLAUF §4.3: Prominence M2 (60) for Siegeszug (60) yes,
    // Quasar (85) for Vitzh (10) no; measured on the larger value.
    let table = [
        (60, 60, true),
        (85, 10, false),
        (100, 70, true),
        (70, 100, true),
        (100, 69, false),
        (60, 45, true),  // 25 %
        (60, 40, false), // 33 %
        (0, 10, false),
        (10, 0, false),
    ];
    for (a, b, ok) in table {
        assert_eq!(values_close(a, b), ok, "{a} for {b}");
    }
}

#[test]
fn values_from_the_server_check_table() {
    let t: toml::Table = "[server_checks]\nvt = { \"0\" = [10, 1], \"15\" = [85, 3] }".parse().unwrap();
    let m = parse_space(&t).unwrap();
    assert_eq!((m.get(&0), m.get(&15), m.len()), (Some(&10), Some(&85), 2));
    assert!(parse_space(&toml::Table::new()).unwrap().is_empty());
    let bad: toml::Table = "[server_checks]\nvt = { \"x\" = [10, 1] }".parse().unwrap();
    assert!(parse_space(&bad).is_err());
    let bad: toml::Table = "[server_checks]\nvt = { \"1\" = [0, 1] }".parse().unwrap();
    assert!(parse_space(&bad).is_err());
}

#[test]
fn hangar_capacity_600() {
    values();
    assert_eq!(CAPACITY, 600);
    assert!(fits(585, 15));
    assert!(!fits(586, 15));
    assert!(fits(0, 600));
    assert!(!fits(0, 601));
}

// ---------------------------------------------------------------------------
// Database

async fn fill(c: &mut PgConnection, player: Uuid, faction: Faction, gen1: u32) {
    for _ in 0..gen1 {
        own(c, player, faction, 0).await;
    }
}

#[tokio::test]
async fn db_hangar_full_refuses_purchases() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;
    set_turn(c, 9840, 1, utc(2099, 1, 5, 6, 0)).await;

    let p = uid();
    fill(c, p, Faction::Hsd, 39).await; // 585 of 600
    assert_eq!(used(c, p, Faction::Hsd).await.unwrap(), 585);
    // The shop offers what still fits: one Gen 1 (15).
    let offer = economy::shop_offer(c, p, Faction::Hsd).await.unwrap();
    assert!(offer.iter().any(|&(t, l, _)| t == 0 && l == 1), "{offer:?}");
    let (status, got) = economy::buy(c, p, Faction::Hsd, &[0, 0]).await.unwrap();
    assert_eq!((status, got.len()), (economy::VT_ADD_REFUSED, 1));
    assert_eq!(used(c, p, Faction::Hsd).await.unwrap(), 600);
    let check = economy::authorize_purchase(c, p, Faction::Hsd, &[2]).await.unwrap();
    assert_eq!(check.refused, [(2, Refusal::Hangar)]);
    assert!(economy::shop_offer(c, p, Faction::Hsd).await.unwrap().is_empty(), "nothing fits");
    // Destroyed: the place is free at once.
    let (t, s) = got[0];
    super::supply::vt_destroyed(c, p, Faction::Hsd, &[(t, s)], utc(2099, 1, 1, 12, 0), None).await.unwrap();
    assert_eq!(used(c, p, Faction::Hsd).await.unwrap(), 585);
    let check = economy::authorize_purchase(c, p, Faction::Hsd, &[2]).await.unwrap();
    assert_eq!(check.granted, [2]);
    // The other side has its own hangar.
    let check = economy::authorize_purchase(c, p, Faction::Prf, &[5, 7]).await.unwrap();
    assert_eq!(check.granted, [5, 7]);

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_capture_needs_hangar_place() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;
    set_turn(c, 9841, 7, utc(2027, 3, 8, 6, 0)).await;

    let (captor, loser) = (uid(), uid());
    fill(c, captor, Faction::Prf, 36).await; // 540: room for 60, not for 85
    let regal = own(c, loser, Faction::Hsd, 19).await; // Gen 3, 85
    let garpike = own(c, loser, Faction::Hsd, 24).await; // strong Gen 2, 60
    let vitzh = own(c, loser, Faction::Hsd, 0).await; // Gen 1, 15
    let now = utc(2027, 3, 2, 20, 10);
    let got = capture(c, captor, Faction::Prf, &[(19, regal as u32), (24, garpike as u32), (0, vitzh as u32)], now, None)
        .await
        .unwrap();
    // Garpike fits (600), then neither the Regal Dress nor the Vitzh.
    assert_eq!(got, [(24, garpike as u32)]);
    assert_eq!(used(c, captor, Faction::Prf).await.unwrap(), 600);
    let owners: Vec<(i64, Uuid, Faction)> = sqlx::query_as("SELECT \"serial\", xuid, faction FROM garage WHERE \"serial\" = ANY($1) ORDER BY \"serial\"")
        .bind(vec![regal, garpike, vitzh])
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(owners.len(), 1, "VTs without place are lost");
    assert_eq!((owners[0].0, owners[0].1, owners[0].2 as u8), (garpike, captor, Faction::Prf as u8));
    // The Gen 3 without place goes back to HSD's pool by Time of Death; Gen 1 not.
    let tod: Vec<(i64, Faction, DateTime<Utc>)> =
        sqlx::query_as("SELECT \"serial\", faction, due_at FROM time_of_death WHERE \"serial\" = ANY($1) AND state = 'pending'")
            .bind(vec![regal, garpike, vitzh])
            .fetch_all(&mut *c)
            .await
            .unwrap();
    assert_eq!(tod.len(), 1);
    assert_eq!((tod[0].0, tod[0].1 as u8, tod[0].2), (regal, Faction::Hsd as u8, utc(2027, 3, 3, 21, 0)));

    tx.rollback().await.unwrap();
}

async fn owner_of(c: &mut PgConnection, serial: i64) -> (Uuid, u8) {
    let r: (Uuid, Faction) = sqlx::query_as("SELECT xuid, faction FROM garage WHERE \"serial\" = $1").bind(serial).fetch_one(c).await.unwrap();
    (r.0, r.1 as u8)
}

#[tokio::test]
async fn db_trade_by_offer_and_acceptance() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;
    set_turn(c, 9842, 6, utc(2099, 1, 5, 6, 0)).await;

    let (a, b) = (uid(), uid());
    let garpike = own(c, a, Faction::Hsd, 24).await; // 60
    let vitzh = own(c, a, Faction::Hsd, 0).await; // 15
    let weak = own(c, a, Faction::Hsd, 13).await; // 40
    let m3 = own(c, b, Faction::Prf, 12).await; // 60
    let quasar = own(c, b, Faction::Prf, 15).await; // 85
    let jar_n = own(c, b, Faction::Jar, 18).await; // 45

    // Values: 60 for 60 yes; 15 for 85 no; 40 for 60 (33 %) no; 60 for 45 (25 %) yes.
    let t0 = utc(2027, 3, 2, 9, 0);
    let id = offer(c, a, b, (24, garpike), (12, m3), t0).await.unwrap().unwrap();
    assert_eq!(offer(c, a, b, (0, vitzh), (15, quasar), t0).await.unwrap(), Err(TradeRefusal::Values));
    assert_eq!(offer(c, a, b, (13, weak), (12, m3), t0).await.unwrap(), Err(TradeRefusal::Values));
    let id_jar = offer(c, a, b, (24, garpike), (18, jar_n), t0).await.unwrap().unwrap();
    // Only own VTs, only for the partner's VTs.
    assert_eq!(offer(c, a, b, (12, m3), (24, garpike), t0).await.unwrap(), Err(TradeRefusal::NotOwned));
    // The same offer twice: the first one stands.
    assert_eq!(offer(c, a, b, (24, garpike), (12, m3), t0).await.unwrap(), Err(TradeRefusal::NoOffer));
    assert_eq!(open_offers(c, b, t0).await.unwrap().len(), 2);

    // b is online 30 hours later: the wrong pilot cannot accept, b can.
    let t1 = t0 + Duration::hours(30);
    assert_eq!(accept(c, id, a, t1).await.unwrap(), Err(TradeRefusal::NoOffer));
    assert_eq!(accept(c, id, b, t1).await.unwrap(), Ok(()));
    // Each VT lands on the side of the VT its new owner gave.
    assert_eq!(owner_of(c, garpike).await, (b, Faction::Prf as u8));
    assert_eq!(owner_of(c, m3).await, (a, Faction::Hsd as u8));
    // The other offer with the Garpike cannot work any more.
    let st: (String, Option<String>) = sqlx::query_as("SELECT state, reason FROM trade_offer WHERE offer_id = $1")
        .bind(id_jar)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(st, ("failed".to_owned(), Some("vt_not_owned".to_owned())));

    // Hangar full at the acceptance: the offer fails, nothing moves.
    let (cc, d) = (uid(), uid());
    let nsr = own(c, cc, Faction::Jar, 17).await; // 60
    let d_n = own(c, d, Faction::Jar, 18).await; // 45
    let id2 = offer(c, cc, d, (17, nsr), (18, d_n), t1).await.unwrap().unwrap();
    fill(c, d, Faction::Jar, 37).await; // 555 + 45 = 600; after the swap 615
    assert_eq!(accept(c, id2, d, t1 + Duration::hours(1)).await.unwrap(), Err(TradeRefusal::Hangar));
    assert_eq!(owner_of(c, nsr).await, (cc, Faction::Jar as u8));
    let st: (String, Option<String>) = sqlx::query_as("SELECT state, reason FROM trade_offer WHERE offer_id = $1")
        .bind(id2)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(st, ("failed".to_owned(), Some("hangar_full".to_owned())));

    // Expired after 7 days; declined by the receiver; VT gone before acceptance.
    let (e, f) = (uid(), uid());
    let e1 = own(c, e, Faction::Hsd, 21).await; // 60
    let f1 = own(c, f, Faction::Hsd, 24).await; // 60
    let f2 = own(c, f, Faction::Hsd, 11).await; // 60
    let old = offer(c, e, f, (21, e1), (24, f1), t0).await.unwrap().unwrap();
    assert_eq!(accept(c, old, f, t0 + Duration::days(7)).await.unwrap(), Err(TradeRefusal::Expired));
    let no = offer(c, e, f, (21, e1), (11, f2), t1).await.unwrap().unwrap();
    assert!(withdraw(c, no, f, t1).await.unwrap());
    assert_eq!(accept(c, no, f, t1).await.unwrap(), Err(TradeRefusal::NoOffer));
    let gone = offer(c, e, f, (21, e1), (24, f1), t1).await.unwrap().unwrap();
    super::supply::vt_destroyed(c, e, Faction::Hsd, &[(21, e1 as u32)], t1, None).await.unwrap();
    assert_eq!(accept(c, gone, f, t1 + Duration::hours(2)).await.unwrap(), Err(TradeRefusal::NotOwned));
    assert!(open_offers(c, f, t1 + Duration::hours(2)).await.unwrap().is_empty());

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_game_trade_follows_the_same_rule() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;
    set_turn(c, 9843, 6, utc(2099, 1, 5, 6, 0)).await;

    let (a, b) = (uid(), uid());
    let g = own(c, a, Faction::Hsd, 24).await as u32; // 60
    let v = own(c, a, Faction::Hsd, 0).await as u32; // 15
    let m = own(c, b, Faction::Hsd, 12).await as u32; // 60
    let q = own(c, b, Faction::Hsd, 15).await as u32; // 85
    let h = Faction::Hsd;
    // VT for VT: nothing for something is refused.
    assert_eq!(trade_allowed(c, (a, h, &[(24, g)]), (b, h, &[])).await, Err("vt_for_vt_only"));
    // 60 + 15 = 75 for 85: 12 % apart, allowed; 15 for 85 not.
    assert_eq!(trade_allowed(c, (a, h, &[(24, g), (0, v)]), (b, h, &[(15, q)])).await, Ok(()));
    assert_eq!(trade_allowed(c, (a, h, &[(0, v)]), (b, h, &[(15, q)])).await, Err("values_apart"));
    assert_eq!(trade_allowed(c, (a, h, &[(24, g)]), (b, h, &[(12, m)])).await, Ok(()));
    // Only own VTs.
    assert_eq!(trade_allowed(c, (a, h, &[(12, m)]), (b, h, &[(24, g)])).await, Err("vt_not_owned"));

    tx.rollback().await.unwrap();
}
