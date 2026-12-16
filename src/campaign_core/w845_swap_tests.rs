// SPDX-License-Identifier: AGPL-3.0-only
//! W845 (K34): a side change under the campaign rules, the way the game reloads
//! after the transfer. With the W515 client patch the game goes to the CAMPAIGN
//! menu after SetUserFaction status 0 and asks again for the pilot and the
//! garage (VtOwned, no rules branch: `faction_swap_tests` covers the garage per
//! side); the shop then asks ShopList (`economy::shop_offer` under the rules)
//! and buys with VtAdd (`checks::add_vts`). Each connection carries the side
//! from the database, so a reconnect after the transfer is a client of the new
//! side. Checked here: the shop offer, the purchase limits and the refusal
//! status follow the new side, and coming back finds the old side as it was.

use super::{
    checks::{self, Mode, Modes, ServerChecks},
    economy::{self, SteelboundRules},
    takt_tests::{W821_DB, isolate, set_turn, utc},
    tests::{session, test_pool},
};
use crate::{
    client::{Client, Faction},
    command::tx::TxCommand,
};
use chrono::Utc;
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

fn rules_observe() -> ServerChecks {
    ServerChecks { paired_results: true, modes: Modes::all(Mode::Observe), rules: SteelboundRules { enabled: true }, ..Default::default() }
}

/// A connection of the pilot on one side (the game opens one per transaction).
fn connect(player: Uuid, faction: Faction) -> (Client, tokio::io::DuplexStream) {
    let (ours, theirs) = tokio::io::duplex(64);
    let mut client = session(Box::new(ours));
    client.xuid = player;
    client.faction = faction;
    (client, theirs)
}

fn vt_add(tx: &TxCommand) -> (u8, Vec<u16>) {
    match tx {
        TxCommand::VtAdd { status, vt_list } => (*status, vt_list.iter().map(|v| v.id()).collect()),
        _ => panic!("not a VtAdd answer"),
    }
}

fn offered(offer: &[(u16, u32, u16)], vt: u16) -> Option<u32> {
    offer.iter().find(|&&(t, _, _)| t == vt).map(|&(_, limit, _)| limit)
}

async fn garage(c: &mut PgConnection, player: Uuid, faction: Faction) -> Vec<i16> {
    // The query of VtOwned (command::vt_owned), on the test transaction.
    sqlx::query_scalar("SELECT \"type\" FROM garage WHERE sortied = false AND faction = $2 AND xuid = $1 ORDER BY \"type\"")
        .bind(player)
        .bind(faction)
        .fetch_all(c)
        .await
        .unwrap()
}

#[tokio::test]
async fn db_side_change_reloads_shop_and_limits_of_the_new_side() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    set_turn(c, 9245, 4, utc(2099, 1, 5, 6, 0)).await;
    let now = Utc::now();
    let cfg = rules_observe();
    let pilot = Uuid::from_u64_pair(0x5738_3435_0000_0001, now.timestamp_micros() as u64);

    // HSD, turn 4, no battle yet: two weak Gen 2 (Scare Face II, type 13) and a Gen 1 (Vitzh, 0).
    let (mut hsd, _p1) = connect(pilot, Faction::Hsd);
    let r = checks::add_vts(c, &cfg, &mut hsd, vec![13, 13, 0], now).await.unwrap();
    assert_eq!(vt_add(&r), (0, vec![13, 13, 0]));
    // The weak Gen 2 limit of HSD is used: ShopList hides it, a third is refused with status 2.
    let offer = economy::shop_offer(c, pilot, Faction::Hsd).await.unwrap();
    assert_eq!(offered(&offer, 13), None, "{offer:?}");
    let r = checks::add_vts(c, &cfg, &mut hsd, vec![13], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![]));

    // Transfer to PRF; the reload is a new connection of the PRF side.
    let (mut prf, _p2) = connect(pilot, Faction::Prf);
    assert_eq!(garage(c, pilot, Faction::Prf).await, Vec::<i16>::new(), "the PRF garage is empty");
    // PRF has its own catalog and counter: the Blade (6) is offered with 2, nothing of HSD.
    let offer = economy::shop_offer(c, pilot, Faction::Prf).await.unwrap();
    assert_eq!(offered(&offer, 6), Some(2), "{offer:?}");
    assert_eq!((offered(&offer, 13), offered(&offer, 0)), (None, None), "HSD types are not in the PRF shop");
    assert!(offer.iter().all(|&(t, _, _)| t != 15), "Gen 3 (Quasar) is not released in turn 4");
    let r = checks::add_vts(c, &cfg, &mut prf, vec![6, 6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![6, 6]), "third one over the PRF limit");
    assert_eq!(garage(c, pilot, Faction::Prf).await, vec![6, 6]);

    // Back to HSD: the HSD garage and its used limit are as they were.
    let (mut hsd, _p3) = connect(pilot, Faction::Hsd);
    assert_eq!(garage(c, pilot, Faction::Hsd).await, vec![0, 13, 13]);
    let offer = economy::shop_offer(c, pilot, Faction::Hsd).await.unwrap();
    assert_eq!(offered(&offer, 13), None);
    assert!(offered(&offer, 0).is_some(), "Gen 1 stays on offer");
    let r = checks::add_vts(c, &cfg, &mut hsd, vec![13, 0], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![0]), "Scare Face II refused, Vitzh handed out");

    // Counters per side and class, nothing booked for the refusals.
    let counted: Vec<(String, i32)> = sqlx::query_as(
        "SELECT faction::text, bought FROM purchase_count WHERE player_id = $1 AND class = 'gen2_weak' ORDER BY faction::text",
    )
    .bind(pilot)
    .fetch_all(&mut *c)
    .await
    .unwrap();
    assert_eq!(counted, [("hsd".to_owned(), 2), ("prf".to_owned(), 2)]);

    tx.rollback().await.unwrap();
}
