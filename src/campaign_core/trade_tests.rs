// SPDX-License-Identifier: AGPL-3.0-only
//! VT trade between two pilots (chat room of the Neutral Zone): TradeToken,
//! then TradeVT from both sides with the same token. Only the issuer and the
//! named partner meet, and only VTs the giving side owns change hands.

use super::tests::{global_pool, globals_runtime, session, synthetic_account, synthetic_pilot, test_core};
use crate::{
    client::{Client, ClientError, Faction},
    command::{TRADE_REFUSED, VTEntry, tx::TxCommand},
    core_api::{CampaignCore, Provider, VerifiedBy},
};
use uuid::Uuid;

async fn pilot<C: CampaignCore>(core: &C, test: u32, name: &str, faction: Faction) -> Client {
    let (ours, _theirs) = tokio::io::duplex(64);
    let mut client = session(Box::new(ours));
    let account = synthetic_account(test);
    let resolved = core
        .resolve_identity(Provider::Steelbound, &account.to_string(), VerifiedBy::Ticket, "test")
        .await
        .unwrap();
    assert!(core.open_session(&mut client, &resolved).await.unwrap());
    core.create_pilot(&mut client, name.into(), format!("{name}Tag"), faction, synthetic_pilot(name))
        .await
        .unwrap();
    client
}

/// Owner of a VT (type, serial).
async fn owner(pool: &sqlx::PgPool, vt: (u16, u32)) -> Option<Uuid> {
    sqlx::query_scalar("SELECT xuid FROM garage WHERE \"type\" = $1 AND \"serial\" = $2")
        .bind(vt.0 as i16)
        .bind(vt.1 as i64)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// The newest VT of a pilot.
async fn newest_vt(pool: &sqlx::PgPool, xuid: Uuid) -> (u16, u32) {
    let (t, s): (i16, i64) =
        sqlx::query_as("SELECT \"type\", \"serial\" FROM garage WHERE xuid = $1 ORDER BY \"serial\" DESC LIMIT 1")
            .bind(xuid)
            .fetch_one(pool)
            .await
            .unwrap();
    (t as u16, s as u32)
}

/// A pilot's garage (type, serial).
async fn garage_of(pool: &sqlx::PgPool, xuid: Uuid) -> Vec<(u16, u32)> {
    let rows: Vec<(i16, i64)> = sqlx::query_as("SELECT \"type\", \"serial\" FROM garage WHERE xuid = $1 ORDER BY \"serial\"")
        .bind(xuid)
        .fetch_all(pool)
        .await
        .unwrap();
    rows.into_iter().map(|(t, s)| (t as u16, s as u32)).collect()
}

/// W935: a TradeVT answered with the refusal status (nothing moved, no list).
fn refused_vt(r: &Result<TxCommand, ClientError>) -> bool {
    matches!(r, Ok(TxCommand::TradeVT { status: TRADE_REFUSED, vt_list, .. }) if vt_list.is_empty())
}

fn token_of(answer: TxCommand) -> u32 {
    match answer {
        TxCommand::TradeToken { status: 0, token } => token,
        _ => panic!("no token"),
    }
}

#[test]
fn db_trade_swaps_owned_vts_and_refuses_theft() {
    globals_runtime().block_on(trade_swaps_owned_vts_and_refuses_theft());
}

async fn trade_swaps_owned_vts_and_refuses_theft() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let mut a = pilot(&core, 14, "TradeHsd", Faction::Hsd).await;
    let mut b = pilot(&core, 15, "TradePrf", Faction::Prf).await;
    let mut c = pilot(&core, 16, "TradeThief", Faction::Prf).await;

    core.add_vts(&mut a, vec![0]).await.unwrap(); // Vitzh
    // A VT without a stock limit: a limited one would race with the stock
    // check of shop_tests::db_new_pilot_can_buy_a_starting_vt.
    let prf_type: i16 =
        sqlx::query_scalar("SELECT \"type\" FROM shop WHERE faction = 'prf' AND vtlimit IS NULL ORDER BY \"type\" LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    core.add_vts(&mut b, vec![prf_type as u16]).await.unwrap();
    let vt_a = newest_vt(&pool, a.xuid).await;
    let vt_b = newest_vt(&pool, b.xuid).await;

    // A regular trade: A gives its Vitzh for B's VT.
    let token = token_of(core.create_trade_token(&mut a, "TradePrf".into()).await.unwrap());
    let entry = |vt: (u16, u32)| vec![VTEntry::new(vt.0, vt.1)];
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "TradePrf".into(), entry(vt_b), entry(vt_a)),
        core.trade_vts(&mut b, token, "TradeHsd".into(), entry(vt_a), entry(vt_b)),
    );
    assert!(matches!(ra, Ok(TxCommand::TradeVT { status: 0, .. })), "A refused");
    assert!(matches!(rb, Ok(TxCommand::TradeVT { status: 0, .. })), "B refused");
    assert_eq!(owner(&pool, vt_a).await, Some(b.xuid));
    assert_eq!(owner(&pool, vt_b).await, Some(a.xuid));
    // The token is spent for VTs.
    let again = core.trade_vts(&mut a, token, "TradePrf".into(), vec![], vec![]).await;
    assert!(again.is_err(), "token used twice");

    // Theft with an accomplice: B now owns vt_a. A asks for a token with C (another identity), and both
    // report that C gives vt_a to A - but C does not own it.
    let token = token_of(core.create_trade_token(&mut a, "TradeThief".into()).await.unwrap());
    let (ra, rc) = tokio::join!(
        core.trade_vts(&mut a, token, "TradeThief".into(), entry(vt_a), vec![]),
        core.trade_vts(&mut c, token, "TradeHsd".into(), vec![], entry(vt_a)),
    );
    // W935: refused for its content (C does not own the VT), answered in-band on both sides.
    assert!(refused_vt(&ra) && refused_vt(&rc), "theft went through");
    assert_eq!(owner(&pool, vt_a).await, Some(b.xuid), "rolled back");

    // A one-sided claim (upstream accepted it): A claims B's VT, B agrees to nothing in return - swap mismatch.
    // W935 Nachtrag 3 (N3): nobody to blame, both answered in-band.
    let token = token_of(core.create_trade_token(&mut a, "TradePrf".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "TradePrf".into(), entry(vt_a), vec![]),
        later(200, core.trade_vts(&mut b, token, "TradeHsd".into(), vec![], vec![])),
    );
    assert!(refused_vt(&ra) && refused_vt(&rb));
    assert_eq!(owner(&pool, vt_a).await, Some(b.xuid));

    // Nobody can trade with oneself, and a stranger cannot use someone else's token.
    assert!(matches!(
        core.create_trade_token(&mut a, "TradeHsd".into()).await.unwrap(),
        TxCommand::TradeToken { status: 1, .. }
    ));
    let token = token_of(core.create_trade_token(&mut a, "TradePrf".into()).await.unwrap());
    assert!(core.trade_vts(&mut c, token, "TradeHsd".into(), vec![], vec![]).await.is_err());
}

/// W935: a partner that never sends its command (left the room, lost the
/// connection) refuses the trade in-band - the waiting side keeps its
/// session and trades again afterwards.
#[test]
fn db_w935_partner_timeout_is_answered_in_band() {
    globals_runtime().block_on(partner_timeout_is_answered_in_band());
}

async fn partner_timeout_is_answered_in_band() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let mut a = pilot(&core, 35, "W935Hsd", Faction::Hsd).await;
    let mut b = pilot(&core, 36, "W935Prf", Faction::Prf).await;
    core.add_vts(&mut a, vec![0]).await.unwrap();
    let vt_a = newest_vt(&pool, a.xuid).await;
    let entry = |vt: (u16, u32)| vec![VTEntry::new(vt.0, vt.1)];

    // B never answers: TradeUserInfo and TradeVT of A wait the partner time, then status 1.
    let token = token_of(core.create_trade_token(&mut a, "W935Prf".into()).await.unwrap());
    let ui = core.trade_pilot(&mut a, "W935Prf".into(), token, synthetic_pilot("W935Hsd"), NO_VT).await;
    assert!(matches!(ui, Ok(TxCommand::TradeUserInfo { status: TRADE_REFUSED, .. })), "TradeUserInfo not refused in-band");
    let vt = core.trade_vts(&mut a, token, "W935Prf".into(), vec![], entry(vt_a)).await;
    assert!(refused_vt(&vt), "TradeVT not refused in-band");
    assert_eq!(owner(&pool, vt_a).await, Some(a.xuid));

    // The same pair trades afterwards (a new token): the VT moves.
    let token = token_of(core.create_trade_token(&mut a, "W935Prf".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W935Prf".into(), vec![], entry(vt_a)),
        core.trade_vts(&mut b, token, "W935Hsd".into(), entry(vt_a), vec![]),
    );
    assert!(matches!(ra, Ok(TxCommand::TradeVT { status: 0, .. })), "A refused");
    assert!(matches!(rb, Ok(TxCommand::TradeVT { status: 0, .. })), "B refused");
    assert_eq!(owner(&pool, vt_a).await, Some(b.xuid));
}

// ---- W941 (review of W935) ---------------------------------------------------

/// A pilot record with a VT list (`Pilot+0x3C`) and an item counter.
fn record(name: &str, vts: &[(u16, u32)], item4: u8) -> crate::command::PilotData {
    let mut p = synthetic_pilot(name);
    for (slot, &(t, serial)) in vts.iter().enumerate() {
        let o = 0x3C + slot * 8;
        p[o] = 1;
        p[o + 1] = t as u8;
        p[o + 4..o + 8].copy_from_slice(&serial.to_le_bytes());
    }
    p[crate::campaign_core::items::ITEM_OFFSET + 4] = item4;
    p
}

async fn stored(pool: &sqlx::PgPool, xuid: Uuid) -> Vec<u8> {
    sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1").bind(xuid).fetch_one(pool).await.unwrap()
}

async fn store(pool: &sqlx::PgPool, xuid: Uuid, p: &crate::command::PilotData) {
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(xuid).bind(&p[..]).execute(pool).await.unwrap();
}

fn ui_status(r: &Result<TxCommand, ClientError>) -> Option<u8> {
    match r {
        Ok(TxCommand::TradeUserInfo { status, .. }) => Some(*status),
        _ => None,
    }
}

fn vt_status(r: &Result<TxCommand, ClientError>) -> Option<u8> {
    match r {
        Ok(TxCommand::TradeVT { status, .. }) => Some(*status),
        _ => None,
    }
}

/// W935 Nachtrag 4: the client's announcement in TradeUserInfo.
const VT: Option<bool> = Some(true);
const NO_VT: Option<bool> = Some(false);

fn timing(token: u32, wait_ms: u64, delay_ms: u64) {
    use std::time::Duration;
    crate::command::TRADE_TEST_TIMING
        .lock()
        .unwrap()
        .insert(token, (Duration::from_millis(wait_ms), Duration::from_millis(delay_ms)));
}

async fn later<F: std::future::Future>(ms: u64, f: F) -> F::Output {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    f.await
}

/// W941 M1: the partner arrives just before the waiting side's time is up
/// and books; the waiting side must report the same result (it waits for
/// the booking instead of answering "nothing booked").
#[test]
fn db_w941_timeout_race_reports_the_booking() {
    globals_runtime().block_on(timeout_race_reports_the_booking());
}

async fn timeout_race_reports_the_booking() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let mut a = pilot(&core, 41, "W941RaceA", Faction::Hsd).await;
    let mut b = pilot(&core, 42, "W941RaceB", Faction::Prf).await;
    core.add_vts(&mut a, vec![0]).await.unwrap();
    let vt_a = newest_vt(&pool, a.xuid).await;
    let entry = |vt: (u16, u32)| vec![VTEntry::new(vt.0, vt.1)];

    // A waits 300 ms; B arrives after 100 ms and books after a further 1 s.
    let token = token_of(core.create_trade_token(&mut a, "W941RaceB".into()).await.unwrap());
    timing(token, 300, 1000);
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W941RaceB".into(), vec![], entry(vt_a)),
        later(100, core.trade_vts(&mut b, token, "W941RaceA".into(), entry(vt_a), vec![])),
    );
    assert_eq!(vt_status(&rb), Some(0), "B booked");
    assert_eq!(vt_status(&ra), Some(0), "A must report the booking, not 'nothing booked'");
    assert_eq!(owner(&pool, vt_a).await, Some(b.xuid));

    // The partner after the end of the wait: both refused, nothing moved.
    let token = token_of(core.create_trade_token(&mut a, "W941RaceB".into()).await.unwrap());
    timing(token, 200, 0);
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut b, token, "W941RaceA".into(), vec![], entry(vt_a)),
        later(400, core.trade_vts(&mut a, token, "W941RaceB".into(), entry(vt_a), vec![])),
    );
    assert_eq!(vt_status(&ra), Some(TRADE_REFUSED));
    assert_eq!(vt_status(&rb), Some(TRADE_REFUSED));
    assert_eq!(owner(&pool, vt_a).await, Some(b.xuid));
}

/// W941 S1: a protocol violation of the partner ends only the partner's
/// command; the honest waiting side is answered in-band.
#[test]
fn db_w941_partner_violation_rejects_only_the_partner() {
    globals_runtime().block_on(partner_violation_rejects_only_the_partner());
}

async fn partner_violation_rejects_only_the_partner() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let mut a = pilot(&core, 43, "W941HonA", Faction::Hsd).await;
    let mut b = pilot(&core, 44, "W941VioB", Faction::Prf).await;
    core.add_vts(&mut a, vec![0]).await.unwrap();
    let vt_a = newest_vt(&pool, a.xuid).await;
    let entry = |vt: (u16, u32)| vec![VTEntry::new(vt.0, vt.1)];

    // A gives vt_a; B reports a different swap (claims a VT nobody gives).
    let token = token_of(core.create_trade_token(&mut a, "W941VioB".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W941VioB".into(), vec![], entry(vt_a)),
        later(200, core.trade_vts(&mut b, token, "W941HonA".into(), entry((vt_a.0, vt_a.1 + 1)), vec![])),
    );
    // W935 Nachtrag 3 (N3): a disagreement cannot be blamed on one side,
    // both are answered in-band.
    assert_eq!(vt_status(&rb), Some(TRADE_REFUSED));
    assert_eq!(vt_status(&ra), Some(TRADE_REFUSED), "the honest side stays");
    assert_eq!(owner(&pool, vt_a).await, Some(a.xuid));

    // A VT twice in the waiting side's own list is its own fault: the arriving side stays.
    let token = token_of(core.create_trade_token(&mut a, "W941VioB".into()).await.unwrap());
    let twice = || vec![VTEntry::new(vt_a.0, vt_a.1), VTEntry::new(vt_a.0, vt_a.1)];
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W941VioB".into(), vec![], twice()),
        later(200, core.trade_vts(&mut b, token, "W941HonA".into(), twice(), vec![])),
    );
    assert!(ra.is_err());
    assert_eq!(vt_status(&rb), Some(TRADE_REFUSED));
    assert_eq!(owner(&pool, vt_a).await, Some(a.xuid));
}

/// W941 M2: a trade is booked whole or not at all. The VT part is seen in
/// the traded pilot records (TradeUserInfo): a VT part that would be refused
/// refuses the whole trade before anything is stored; a pilot part with a VT
/// part waits for TradeVT; without TradeVT nothing is stored.
#[test]
fn db_w941_trade_whole_or_nothing() {
    globals_runtime().block_on(trade_whole_or_nothing());
}

async fn trade_whole_or_nothing() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let mut a = pilot(&core, 45, "W941MixA", Faction::Hsd).await;
    let mut b = pilot(&core, 46, "W941MixB", Faction::Hsd).await;
    core.add_vts(&mut b, vec![0]).await.unwrap();
    let vt_b = newest_vt(&pool, b.xuid).await;
    let entry = |vt: (u16, u32)| vec![VTEntry::new(vt.0, vt.1)];
    // Stored: A holds 3 of item 4, B its VT.
    let a0 = record("W941MixA", &[], 3);
    let b0 = record("W941MixB", &[vt_b], 0);
    store(&pool, a.xuid, &a0).await;
    store(&pool, b.xuid, &b0).await;

    // 1. Items for a VT B does not own (a cheat's offer): refused whole at TradeUserInfo.
    let fake = (vt_b.0, vt_b.1 ^ 0x00FF_0000);
    let token = token_of(core.create_trade_token(&mut a, "W941MixB".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W941MixB".into(), token, record("W941MixA", &[fake], 0), VT),
        later(100, core.trade_pilot(&mut b, "W941MixA".into(), token, record("W941MixB", &[vt_b], 3), VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)));
    assert_eq!(stored(&pool, a.xuid).await, a0.to_vec(), "nothing stored for A");
    assert_eq!(stored(&pool, b.xuid).await, b0.to_vec(), "nothing stored for B");

    // 2. Items for B's VT, B never sends TradeVT: held, then nothing stored.
    let token = token_of(core.create_trade_token(&mut a, "W941MixB".into()).await.unwrap());
    timing(token, 300, 0);
    let a1 = record("W941MixA", &[vt_b], 0);
    let b1 = record("W941MixB", &[], 3);
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W941MixB".into(), token, a1, VT),
        later(100, core.trade_pilot(&mut b, "W941MixA".into(), token, b1, VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(0), Some(0)));
    assert_eq!(stored(&pool, a.xuid).await, a0.to_vec(), "pilot part held, not stored");
    let ra = core.trade_vts(&mut a, token, "W941MixB".into(), entry(vt_b), vec![]).await;
    assert_eq!(vt_status(&ra), Some(TRADE_REFUSED));
    assert_eq!(stored(&pool, a.xuid).await, a0.to_vec(), "VT part refused: nothing stored for A");
    assert_eq!(stored(&pool, b.xuid).await, b0.to_vec(), "VT part refused: nothing stored for B");
    assert_eq!(owner(&pool, vt_b).await, Some(b.xuid));

    // 3. The same trade with TradeVT from both: pilot part and VT part booked together.
    let token = token_of(core.create_trade_token(&mut a, "W941MixB".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W941MixB".into(), token, a1, VT),
        later(100, core.trade_pilot(&mut b, "W941MixA".into(), token, b1, VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(0), Some(0)));
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W941MixB".into(), entry(vt_b), vec![]),
        later(100, core.trade_vts(&mut b, token, "W941MixA".into(), vec![], entry(vt_b))),
    );
    assert_eq!((vt_status(&ra), vt_status(&rb)), (Some(0), Some(0)));
    assert_eq!(stored(&pool, a.xuid).await, a1.to_vec());
    assert_eq!(stored(&pool, b.xuid).await, b1.to_vec());
    assert_eq!(owner(&pool, vt_b).await, Some(a.xuid));

    // 4. W935 Nachtrag 4: a pure item trade (both announce no VT part, no
    //    VT in the records, B gives A one item back) is booked at once - no
    //    waiting; a TradeVT moving VTs afterwards is refused.
    let a2 = record("W941MixA", &[vt_b], 1);
    let b2 = record("W941MixB", &[], 2);
    let token = token_of(core.create_trade_token(&mut a, "W941MixB".into()).await.unwrap());
    let t0 = std::time::Instant::now();
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W941MixB".into(), token, a2, NO_VT),
        later(100, core.trade_pilot(&mut b, "W941MixA".into(), token, b2, NO_VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(0), Some(0)));
    assert!(t0.elapsed() < std::time::Duration::from_millis(2000), "booked without a waiting time");
    assert_eq!(stored(&pool, a.xuid).await, a2.to_vec(), "booked at once");
    assert_eq!(stored(&pool, b.xuid).await, b2.to_vec());
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W941MixB".into(), vec![], entry(vt_b)),
        later(100, core.trade_vts(&mut b, token, "W941MixA".into(), entry(vt_b), vec![])),
    );
    assert_eq!((vt_status(&ra), vt_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)));
    assert_eq!(owner(&pool, vt_b).await, Some(a.xuid));

    //    The same item trade without an announcement on one side (a game
    //    without the Steelbound client), or with contradicting ones, or with
    //    both announcing no VT part while a record received a VT: refused
    //    whole on both sides, nothing stored.
    let a3 = record("W941MixA", &[vt_b], 2);
    let b3 = record("W941MixB", &[], 1);
    for (ann_a, ann_b, rec_b) in [(NO_VT, None, b3), (None, None, b3), (VT, NO_VT, b3), (NO_VT, VT, b3), (NO_VT, NO_VT, record("W941MixB", &[fake], 1))] {
        let token = token_of(core.create_trade_token(&mut a, "W941MixB".into()).await.unwrap());
        let (ra, rb) = tokio::join!(
            core.trade_pilot(&mut a, "W941MixB".into(), token, a3, ann_a),
            later(100, core.trade_pilot(&mut b, "W941MixA".into(), token, rec_b, ann_b)),
        );
        assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)), "{ann_a:?} {ann_b:?}");
        assert_eq!(stored(&pool, a.xuid).await, a2.to_vec(), "nothing stored for A");
        assert_eq!(stored(&pool, b.xuid).await, b2.to_vec(), "nothing stored for B");
    }

    // 5. A full VT list on the receiving side no longer hides the VT part:
    //    B (60 VTs) gives an item for A's VT. B's game finds no slot, so no
    //    VT is seen in the records; both announce it, the pilot part is held
    //    and TradeVT refuses the VT part (garage full): nothing stored.
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction) SELECT 4, 2034761728 + g, $1, 'hsd'::faction FROM generate_series(0, 59) g")
        .bind(b.xuid)
        .execute(&pool)
        .await
        .unwrap();
    let full: Vec<(u16, u32)> = garage_of(&pool, b.xuid).await;
    assert_eq!(full.len(), 60);
    let b_full = record("W941MixB", &full, 2);
    store(&pool, b.xuid, &b_full).await;
    let token = token_of(core.create_trade_token(&mut a, "W941MixB".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W941MixB".into(), token, record("W941MixA", &[], 2), VT),
        later(100, core.trade_pilot(&mut b, "W941MixA".into(), token, record("W941MixB", &full, 1), VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(0), Some(0)), "held for TradeVT");
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W941MixB".into(), vec![], entry(vt_b)),
        later(100, core.trade_vts(&mut b, token, "W941MixA".into(), entry(vt_b), vec![])),
    );
    assert_eq!((vt_status(&ra), vt_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)));
    assert_eq!(stored(&pool, a.xuid).await, a2.to_vec());
    assert_eq!(stored(&pool, b.xuid).await, b_full.to_vec());
    assert_eq!(owner(&pool, vt_b).await, Some(a.xuid));
}

// ---- W935 Nachtrag 3 (review W943) -------------------------------------------

/// N1: a VT part must not hide behind a serial the victim's stored record or
/// garage holds. A cheater (B) offers a VT with the id of a VT of the victim
/// (A) for A's items; nothing may be booked, both stay in the session.
#[test]
fn db_w935_n1_vt_part_cannot_hide() {
    globals_runtime().block_on(vt_part_cannot_hide());
}

async fn vt_part_cannot_hide() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let mut a = pilot(&core, 9351, "W935N1A", Faction::Hsd).await;
    let mut b = pilot(&core, 9352, "W935N1B", Faction::Hsd).await;
    let mut c = pilot(&core, 9353, "W935N1C", Faction::Hsd).await;
    core.add_vts(&mut a, vec![0]).await.unwrap();
    let vt_a = newest_vt(&pool, a.xuid).await;
    core.add_vts(&mut b, vec![0]).await.unwrap();
    let vt_b = newest_vt(&pool, b.xuid).await;
    core.add_vts(&mut c, vec![0]).await.unwrap();
    let vt_x = newest_vt(&pool, c.xuid).await;
    let entry = |vt: (u16, u32)| vec![VTEntry::new(vt.0, vt.1)];
    // Stored: A holds 3 of item 4 and its VT, plus vt_x handed over by
    // market/hangar since its last save (now C's); B its VT.
    let a0 = record("W935N1A", &[vt_a, vt_x], 3);
    let b0 = record("W935N1B", &[vt_b], 0);
    store(&pool, a.xuid, &a0).await;
    store(&pool, b.xuid, &b0).await;
    let (ax, bx, cx) = (a.xuid, b.xuid, c.xuid);
    let unchanged = || async {
        assert_eq!(stored(&pool, ax).await, a0.to_vec(), "nothing stored for A");
        assert_eq!(stored(&pool, bx).await, b0.to_vec(), "nothing stored for B");
        assert_eq!(owner(&pool, vt_a).await, Some(ax));
        assert_eq!(owner(&pool, vt_b).await, Some(bx));
        assert_eq!(owner(&pool, vt_x).await, Some(cx));
    };

    // 1. W943's attack: B "gives" a VT with the id of vt_x (in A's stored
    //    record, no longer A's): A's game lists it as received and announces
    //    a VT part. Seen, refused whole at TradeUserInfo (B does not own it);
    //    B denying the VT part contradicts A: refused as well.
    for ann_b in [VT, NO_VT] {
        let token = token_of(core.create_trade_token(&mut a, "W935N1B".into()).await.unwrap());
        let (ra, rb) = tokio::join!(
            core.trade_pilot(&mut a, "W935N1B".into(), token, record("W935N1A", &[vt_a, vt_x], 0), VT),
            later(100, core.trade_pilot(&mut b, "W935N1A".into(), token, record("W935N1B", &[vt_b], 3), ann_b)),
        );
        assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)), "{ann_b:?}");
        unchanged().await;
    }

    // 2. B "gives" a VT with the id of A's own vt_a, A keeps vt_a: A's list
    //    holds it twice, the second is received. Refused whole.
    let token = token_of(core.create_trade_token(&mut a, "W935N1B".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W935N1B".into(), token, record("W935N1A", &[vt_a, vt_a], 0), VT),
        later(100, core.trade_pilot(&mut b, "W935N1A".into(), token, record("W935N1B", &[vt_b], 3), VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)));
    unchanged().await;

    // 3. The hidden receipt (W935 Nachtrag 3): A offers vt_a + items, B
    //    "gives" a VT with the id of vt_a and hides vt_a in its own record:
    //    A's list is unchanged, no VT part visible. A's game announces the VT
    //    part (VTs among the trade objects); B cannot suppress that:
    //    - B denies it or sends no announcement: refused at TradeUserInfo;
    //    - B announces it too: held; TradeVT moves the same VT both ways:
    //      refused; B never sends TradeVT: A's TradeVT times out.
    //    Nothing is booked in any case, no waiting time decides.
    for ann_b in [NO_VT, None] {
        let token = token_of(core.create_trade_token(&mut a, "W935N1B".into()).await.unwrap());
        let (ra, rb) = tokio::join!(
            core.trade_pilot(&mut a, "W935N1B".into(), token, record("W935N1A", &[vt_a], 0), VT),
            later(100, core.trade_pilot(&mut b, "W935N1A".into(), token, record("W935N1B", &[vt_b], 3), ann_b)),
        );
        assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)), "{ann_b:?}");
        unchanged().await;
    }
    let token = token_of(core.create_trade_token(&mut a, "W935N1B".into()).await.unwrap());
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W935N1B".into(), token, record("W935N1A", &[vt_a], 0), VT),
        later(100, core.trade_pilot(&mut b, "W935N1A".into(), token, record("W935N1B", &[vt_b], 3), VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(0), Some(0)), "held, answered");
    unchanged().await;
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W935N1B".into(), entry(vt_a), entry(vt_a)),
        later(100, core.trade_vts(&mut b, token, "W935N1A".into(), entry(vt_a), entry(vt_a))),
    );
    assert_eq!((vt_status(&ra), vt_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)), "both stay");
    unchanged().await;

    let token = token_of(core.create_trade_token(&mut a, "W935N1B".into()).await.unwrap());
    timing(token, 300, 0);
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W935N1B".into(), token, record("W935N1A", &[vt_a], 0), VT),
        later(100, core.trade_pilot(&mut b, "W935N1A".into(), token, record("W935N1B", &[vt_b], 3), VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(0), Some(0)));
    let ra = core.trade_vts(&mut a, token, "W935N1B".into(), entry(vt_a), entry(vt_a)).await;
    assert_eq!(vt_status(&ra), Some(TRADE_REFUSED));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    unchanged().await;

    // 4. An honest VT for VT plus items afterwards is still booked whole.
    let token = token_of(core.create_trade_token(&mut a, "W935N1B".into()).await.unwrap());
    let a1 = record("W935N1A", &[vt_b], 0);
    let b1 = record("W935N1B", &[vt_a], 3);
    let (ra, rb) = tokio::join!(
        core.trade_pilot(&mut a, "W935N1B".into(), token, a1, VT),
        later(100, core.trade_pilot(&mut b, "W935N1A".into(), token, b1, VT)),
    );
    assert_eq!((ui_status(&ra), ui_status(&rb)), (Some(0), Some(0)));
    let (ra, rb) = tokio::join!(
        core.trade_vts(&mut a, token, "W935N1B".into(), entry(vt_b), entry(vt_a)),
        later(100, core.trade_vts(&mut b, token, "W935N1A".into(), entry(vt_a), entry(vt_b))),
    );
    assert_eq!((vt_status(&ra), vt_status(&rb)), (Some(0), Some(0)));
    assert_eq!(stored(&pool, a.xuid).await, a1.to_vec());
    assert_eq!(stored(&pool, b.xuid).await, b1.to_vec());
    assert_eq!(owner(&pool, vt_a).await, Some(b.xuid));
    assert_eq!(owner(&pool, vt_b).await, Some(a.xuid));
}

/// N3: a swap the two lists disagree on is answered in-band on both sides,
/// whoever sent first.
#[test]
fn db_w935_n3_swap_mismatch_both_stay() {
    globals_runtime().block_on(swap_mismatch_both_stay());
}

async fn swap_mismatch_both_stay() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let mut a = pilot(&core, 9354, "W935N3A", Faction::Hsd).await;
    let mut b = pilot(&core, 9355, "W935N3B", Faction::Prf).await;
    core.add_vts(&mut a, vec![0]).await.unwrap();
    let vt_a = newest_vt(&pool, a.xuid).await;
    let entry = |vt: (u16, u32)| vec![VTEntry::new(vt.0, vt.1)];
    // The cheater (B) sends first with a wrong list, the honest A second.
    for (first_b, label) in [(true, "cheater first"), (false, "honest first")] {
        let token = token_of(core.create_trade_token(&mut a, "W935N3B".into()).await.unwrap());
        let wrong = entry((vt_a.0, vt_a.1 + 1));
        let (ra, rb) = if first_b {
            tokio::join!(
                later(200, core.trade_vts(&mut a, token, "W935N3B".into(), vec![], entry(vt_a))),
                core.trade_vts(&mut b, token, "W935N3A".into(), wrong, vec![]),
            )
        } else {
            tokio::join!(
                core.trade_vts(&mut a, token, "W935N3B".into(), vec![], entry(vt_a)),
                later(200, core.trade_vts(&mut b, token, "W935N3A".into(), wrong, vec![])),
            )
        };
        assert_eq!((vt_status(&ra), vt_status(&rb)), (Some(TRADE_REFUSED), Some(TRADE_REFUSED)), "{label}");
        assert_eq!(owner(&pool, vt_a).await, Some(a.xuid), "{label}");
    }
}
