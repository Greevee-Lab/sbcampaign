// SPDX-License-Identifier: AGPL-3.0-only
//! W935 Nachtrag 2: never more than 60 VTs per pilot and side
//! ([`super::hangar::VT_SLOTS`], the slots of the game's VT list).
//!
//! Two parts: the campaign rules' ways into a garage (purchase, shop offer,
//! capture, trade; one outer transaction, rolled back, `W821_DB`), and the
//! upstream commands the global test configuration runs (`loc.toml` keeps the
//! rules off): VtOwned, VtAdd, VtCapture, AwardClaim, the game's trade check.
//!
//! Fillers are VT type 4, which has no synthetic hangar value (it takes no
//! hangar place), so the VT list bound is reached before the hangar of 600.

use super::economy::{self, Refusal};
use super::hangar::*;
use super::hangar_tests::test_values;
use super::supply_tests::{clean, own, uid};
use super::takt_tests::{W821_DB, set_turn, utc};
use super::tests::{global_pool, globals_runtime, session, synthetic_account, synthetic_pilot, test_core, test_pool};
use crate::client::{Client, Faction};
use crate::command::{self, VTEntry, tx::TxCommand};
use crate::core_api::{CampaignCore, Provider, VerifiedBy};
use sqlx::{Acquire, PgConnection, PgPool};
use uuid::Uuid;

/// VT type without a synthetic hangar value.
const FILLER: i16 = 4;

async fn fill(c: &mut PgConnection, player: Uuid, faction: Faction, n: u32) -> Vec<i64> {
    let mut serials = Vec::with_capacity(n as usize);
    for _ in 0..n {
        serials.push(own(c, player, faction, FILLER).await);
    }
    serials
}

#[test]
fn vt_list_holds_60() {
    assert_eq!(VT_SLOTS, 60);
    assert!(slots_fit(59, 1));
    assert!(!slots_fit(60, 1));
    assert!(!slots_fit(59, 2));
    assert!(slots_fit(60, 0));
    assert!(!slots_fit(u32::MAX, 1), "no overflow");
}

#[tokio::test]
async fn db_rules_never_fill_a_vt_list_over_60() {
    let Some(pool) = test_pool().await else { return };
    init_with(test_values());
    assert_eq!(space(FILLER), None, "the filler takes no hangar place");
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;
    set_turn(c, 9935, 1, utc(2099, 1, 5, 6, 0)).await;
    let h = Faction::Hsd;

    // Purchase: 59 VTs, two Gen 1 asked -> one handed out, one refused (Slots).
    let p = uid();
    fill(c, p, h, 59).await;
    assert_eq!(used(c, p, h).await.unwrap(), 0);
    assert_eq!(vt_count(c, p, h).await.unwrap(), 59);
    let offer = economy::shop_offer(c, p, h).await.unwrap();
    assert!(offer.iter().all(|&(_, l, _)| l <= 1), "the shop offers one more VT at most: {offer:?}");
    let (status, got) = economy::buy(c, p, h, &[0, 0]).await.unwrap();
    assert_eq!((status, got.len()), (economy::VT_ADD_REFUSED, 1));
    assert_eq!(vt_count(c, p, h).await.unwrap(), 60);
    let check = economy::authorize_purchase(c, p, h, &[0]).await.unwrap();
    assert_eq!(check.refused, [(0, Refusal::Slots)]);
    assert_eq!(super::checks::refusal_code(Refusal::Slots), "garage_full");
    assert!(economy::shop_offer(c, p, h).await.unwrap().is_empty(), "nothing fits");
    // The other side has its own VT list.
    let check = economy::authorize_purchase(c, p, Faction::Prf, &[5]).await.unwrap();
    assert_eq!(check.granted, [5]);

    // Capture: 59 VTs, two captured -> the first lands, the second is lost
    // (like a capture without hangar place).
    let (captor, loser) = (uid(), uid());
    fill(c, captor, h, 59).await;
    let v1 = own(c, loser, Faction::Prf, 0).await;
    let v2 = own(c, loser, Faction::Prf, 0).await;
    let got = capture(c, captor, h, &[(0, v1 as u32), (0, v2 as u32)], utc(2099, 1, 5, 7, 0), None).await.unwrap();
    assert_eq!(got, [(0, v1 as u32)]);
    assert_eq!(vt_count(c, captor, h).await.unwrap(), 60);

    // Trade: a side with 60 VTs may swap one for one, but not take two for
    // one (values within 30 %: 60 against 15 + 40).
    let (a, b) = (uid(), uid());
    fill(c, a, h, 59).await;
    let a1 = own(c, a, h, 24).await; // 60
    let b1 = own(c, b, h, 0).await; // 15
    let b2 = own(c, b, h, 22).await; // 40
    let b3 = own(c, b, h, 12).await; // 60
    assert_eq!(vt_count(c, a, h).await.unwrap(), 60);
    assert_eq!(trade_allowed(c, (a, h, &[(24, a1 as u32)]), (b, h, &[(12, b3 as u32)])).await, Ok(()));
    assert!(swap_slots(c, (a, h, &[(24, a1)]), (b, h, &[(12, b3)])).await.unwrap());
    assert_eq!(
        trade_allowed(c, (a, h, &[(24, a1 as u32)]), (b, h, &[(0, b1 as u32), (22, b2 as u32)])).await,
        Err("garage_full")
    );
    assert!(!swap_slots(c, (b, h, &[(0, b1), (22, b2)]), (a, h, &[(24, a1)])).await.unwrap(), "mirrored: a still grows");
    // A list over the bound already (data from before it) may still trade
    // as long as it does not grow.
    own(c, a, h, FILLER).await; // 61
    assert!(swap_slots(c, (a, h, &[(24, a1)]), (b, h, &[(12, b3)])).await.unwrap());
    assert!(!swap_slots(c, (a, h, &[]), (b, h, &[(12, b3)])).await.unwrap());

    tx.rollback().await.unwrap();
}

// ---------------------------------------------------------------------------
// Upstream commands (global configuration: rules off)

async fn pilot(core: &super::SbCampaignCore, test: u32, name: &str, faction: Faction) -> Client {
    let (ours, _theirs) = tokio::io::duplex(64);
    let mut client = session(Box::new(ours));
    let resolved = core
        .resolve_identity(Provider::Steelbound, &synthetic_account(test).to_string(), VerifiedBy::Ticket, "test")
        .await
        .unwrap();
    assert!(core.open_session(&mut client, &resolved).await.unwrap());
    core.create_pilot(&mut client, name.into(), name.into(), faction, synthetic_pilot(name)).await.unwrap();
    client
}

async fn count(pool: &PgPool, client: &Client) -> u32 {
    let mut c = pool.acquire().await.unwrap();
    vt_count(&mut c, client.xuid, client.faction).await.unwrap()
}

/// A committed garage VT (the global tests do not roll back): serial numbers
/// of their own per run, away from [`own`]'s range (rolled back tests).
async fn own_committed(pool: &PgPool, player: Uuid, faction: Faction, vt_type: i16) -> i64 {
    static N: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static BASE: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let base = *BASE.get_or_init(|| {
        let micros = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
        3_000_000_000 + (micros % 1_000_000_000) as i64
    });
    let serial = base + N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction) VALUES ($1, $2, $3, $4)")
        .bind(vt_type)
        .bind(serial)
        .bind(player)
        .bind(faction)
        .execute(pool)
        .await
        .unwrap();
    serial
}

async fn fill_pool(pool: &PgPool, client: &Client, n: u32) -> Vec<i64> {
    let mut serials = Vec::with_capacity(n as usize);
    for _ in 0..n {
        serials.push(own_committed(pool, client.xuid, client.faction, FILLER).await);
    }
    serials
}

#[test]
fn db_upstream_commands_never_fill_a_vt_list_over_60() {
    globals_runtime().block_on(upstream_commands_never_fill_a_vt_list_over_60());
}

async fn upstream_commands_never_fill_a_vt_list_over_60() {
    let Some(pool) = global_pool().await else { return };
    assert!(!crate::get_config().steelbound_rules.enabled, "loc.toml keeps the rules off");
    let core = test_core(&pool).await;

    // VtOwned lists 60 at most, also for a garage over the bound.
    let mut a = pilot(&core, 51, "SlotsA", Faction::Hsd).await;
    fill_pool(&pool, &a, 61).await;
    match command::vt_owned(&mut a).await.unwrap() {
        TxCommand::VtOwned { status: 0, vt_list } => assert_eq!(vt_list.len(), 60),
        other => panic!("unexpected {other}"),
    }

    // VtAdd: 59 VTs, two asked -> refused whole (status 2, nothing stored);
    // one asked -> handed out.
    let mut b = pilot(&core, 52, "SlotsB", Faction::Hsd).await;
    fill_pool(&pool, &b, 59).await;
    match command::vt_add(&mut b, vec![0, 0]).await.unwrap() {
        TxCommand::VtAdd { status, vt_list } => assert_eq!((status, vt_list.len()), (economy::VT_ADD_REFUSED, 0)),
        other => panic!("unexpected {other}"),
    }
    assert_eq!(count(&pool, &b).await, 59);
    match command::vt_add(&mut b, vec![0]).await.unwrap() {
        TxCommand::VtAdd { status: 0, vt_list } => assert_eq!(vt_list.len(), 1),
        other => panic!("unexpected {other}"),
    }
    assert_eq!(count(&pool, &b).await, 60);
    // A caller holding the pilot's lock on its own connection (the server
    // checks' purchase): the bound is checked without taking it again (the
    // first version waited for that caller forever).
    {
        let mut conn = pool.acquire().await.unwrap();
        let mut held = conn.begin().await.unwrap();
        lock_pilot(&mut held, b.xuid).await.unwrap();
        let answer = tokio::time::timeout(std::time::Duration::from_secs(20), command::vt_add_lock_held(&mut b, vec![0]))
            .await
            .expect("no wait for the caller's own lock")
            .unwrap();
        match answer {
            TxCommand::VtAdd { status, vt_list } => assert_eq!((status, vt_list.len()), (economy::VT_ADD_REFUSED, 0)),
            other => panic!("unexpected {other}"),
        }
        held.rollback().await.unwrap();
    }

    // VtCapture: 59 VTs, two captured -> one lands, the other stays with its owner.
    let mut c = pilot(&core, 53, "SlotsC", Faction::Hsd).await;
    let loser = pilot(&core, 54, "SlotsD", Faction::Prf).await;
    fill_pool(&pool, &c, 59).await;
    let l1 = own_committed(&pool, loser.xuid, Faction::Prf, 0).await;
    let l2 = own_committed(&pool, loser.xuid, Faction::Prf, 0).await;
    let list = vec![VTEntry::new(0, l1 as u32), VTEntry::new(0, l2 as u32)];
    match command::vt_capture(&mut c, "SlotsD".into(), list).await.unwrap() {
        TxCommand::VtCapture { status: 0, vt_list, .. } => assert_eq!(vt_list.len(), 1),
        other => panic!("unexpected {other}"),
    }
    assert_eq!(count(&pool, &c).await, 60);
    assert_eq!(count(&pool, &loser).await, 1, "the VT without a slot stays with its owner");

    // AwardClaim with a full VT list: refused, the award stays open; after a
    // slot is free the claim works.
    let mut d = pilot(&core, 55, "SlotsE", Faction::Hsd).await;
    let round: i16 = 9935;
    sqlx::query("DELETE FROM awards WHERE xuid = $1").bind(d.xuid).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO awards (xuid, round, turn, rank1) VALUES ($1, $2, 6, 1)")
        .bind(d.xuid)
        .bind(round)
        .execute(&pool)
        .await
        .unwrap();
    let vt = command::award_vt(crate::get_config(), d.faction, 6, 1);
    let serials = fill_pool(&pool, &d, 60).await;
    match core.claim_award(&mut d, round as u16, 6, vec![vt], synthetic_pilot("SlotsE")).await.unwrap() {
        TxCommand::AwardClaim { status, vt_list } => assert_eq!((status, vt_list.len()), (1, 0)),
        other => panic!("unexpected {other}"),
    }
    assert_eq!(count(&pool, &d).await, 60);
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM awards WHERE xuid = $1 AND round = $2 AND turn = 6")
        .bind(d.xuid)
        .bind(round)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(open, 1, "the award stays open");
    sqlx::query("DELETE FROM garage WHERE \"serial\" = $1").bind(serials[0]).execute(&pool).await.unwrap();
    match core.claim_award(&mut d, round as u16, 6, vec![vt], synthetic_pilot("SlotsE")).await.unwrap() {
        TxCommand::AwardClaim { status, vt_list } => assert_eq!((status, vt_list.len()), (0, 1)),
        other => panic!("unexpected {other}"),
    }
    assert_eq!(count(&pool, &d).await, 60);

    // The test pilots' garages go again (the database is shared by runs).
    for p in [&a, &b, &c, &loser, &d] {
        sqlx::query("DELETE FROM garage WHERE xuid = $1").bind(p.xuid).execute(&pool).await.unwrap();
    }
}
