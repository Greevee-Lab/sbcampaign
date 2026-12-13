// SPDX-License-Identifier: AGPL-3.0-only
//! W850 tests: trade market of a side (KONZEPT §3.3): rules of an offer and
//! an acceptance (VT for VT, 30 %, hangar 600, side, turn, limits), the
//! board (own side only, no foreign VTs, banned pilots hidden), rights
//! (withdraw only one's own, accept not one's own) and races (two
//! acceptances of one offer, one VT for two offers) on separate connections.
//!
//! Values: the synthetic test values of `hangar_tests` (Gen 1 15, weak Gen 2
//! 40, strong Gen 2 60, Gen 3 85). Rule tests run in one outer transaction
//! (rolled back), rounds 9850..9858 under `W821_DB`; the race test commits
//! its own rows (round 9859, random pilots) and deletes them again.

use super::hangar::init_with;
use super::hangar_tests::test_values;
use super::supply_tests::{clean, own, uid};
use super::takt::Period;
use super::takt_tests::{W821_DB, set_turn, utc};
use super::tests::{test_core, test_pool};
use super::trade_market::{self, MarketRefusal as R, accept, accept_in, board, create, withdraw};
use crate::client::Faction;
use crate::core_api::{
    Provider,
    pilot::{PilotState, TradeCore},
    profile::ProfileCore,
};
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection, PgPool};
use uuid::Uuid;

fn values() {
    init_with(test_values());
}

async fn pilot(c: &mut PgConnection, side: &str) -> Uuid {
    let p = uid();
    sqlx::query("INSERT INTO accounts (xuid, faction) VALUES ($1, $2::faction)").bind(p).bind(side).execute(c).await.unwrap();
    p
}

async fn owner(c: &mut PgConnection, t: i16, s: i64) -> Option<Uuid> {
    sqlx::query_scalar("SELECT xuid FROM garage WHERE \"type\" = $1 AND \"serial\" = $2").bind(t).bind(s).fetch_optional(c).await.unwrap()
}

async fn offer_state(c: &mut PgConnection, h: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT state, reason FROM trade_market WHERE handle = $1").bind(h).fetch_one(c).await.unwrap()
}

async fn sortie(c: &mut PgConnection, t: i16, s: i64) {
    sqlx::query("UPDATE garage SET sortied = true WHERE \"type\" = $1 AND \"serial\" = $2").bind(t).bind(s).execute(c).await.unwrap();
}

fn base() -> DateTime<Utc> {
    utc(2099, 3, 2, 6, 0)
}

const ROUND: i16 = 9850;

async fn setup(c: &mut PgConnection) {
    clean(c).await;
    set_turn(c, ROUND, 2, base() + Duration::days(30)).await;
}

/// Offer rules: one table of refusals plus the limits.
#[tokio::test]
async fn db_market_offer_rules() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    setup(c).await;
    let now = base();

    let a = pilot(c, "hsd").await;
    let b = pilot(c, "hsd").await;
    let nobody = pilot(c, "none").await;
    let s11 = own(c, a, Faction::Hsd, 11).await; // 60
    let s0 = own(c, a, Faction::Hsd, 0).await; // 15
    let prf = own(c, a, Faction::Prf, 11).await; // other side
    let busy = own(c, a, Faction::Hsd, 12).await;
    sortie(c, 12, busy).await;
    let unknown = own(c, a, Faction::Hsd, 4).await; // no value configured
    let n11 = own(c, nobody, Faction::Hsd, 11).await;

    let h = create(c, a, (11, s11), 15, now).await.unwrap().expect("60 for 85 is within 30 %");
    assert_eq!(h.simple().to_string().len(), 32);
    let table: Vec<(Uuid, (i16, i64), i16, R)> = vec![
        (a, (11, s11), 12, R::AlreadyOffered),
        (a, (0, s0), 15, R::Values),      // 15 for 85
        (a, (11, prf), 12, R::Side),      // VT on the other side
        (b, (11, s11), 12, R::NotOwned),  // not b's
        (a, (11, 777_777_777), 12, R::NotOwned),
        (a, (12, busy), 11, R::Busy),
        (a, (4, unknown), 11, R::UnknownValue),
        (a, (11, s11), 4, R::UnknownValue),
        (nobody, (11, n11), 12, R::Side), // pilot without a side
    ];
    for (who, give, want, refusal) in table {
        assert_eq!(create(c, who, give, want, now).await.unwrap(), Err(refusal), "{give:?} for {want}");
    }
    // No running turn: after the end of the latest turn.
    assert_eq!(create(c, a, (0, s0), 1, now + Duration::days(31)).await.unwrap(), Err(R::NoTurn));

    // Hangar of the offerer: 600 used, 60 out, 85 in -> 625.
    let full = pilot(c, "hsd").await;
    for _ in 0..36 {
        own(c, full, Faction::Hsd, 0).await;
    }
    let f11 = own(c, full, Faction::Hsd, 11).await;
    assert_eq!(create(c, full, (11, f11), 15, now).await.unwrap(), Err(R::Hangar));
    assert!(create(c, full, (11, f11), 12, now).await.unwrap().is_ok(), "60 for 60 fits");

    // At most 5 open offers; offers that ran out (7 days) no longer count.
    let t = pilot(c, "hsd").await;
    let mut vts = Vec::new();
    for _ in 0..7 {
        vts.push(own(c, t, Faction::Hsd, 12).await);
    }
    for s in &vts[..5] {
        assert!(create(c, t, (12, *s), 11, now).await.unwrap().is_ok());
    }
    assert_eq!(create(c, t, (12, vts[5]), 11, now).await.unwrap(), Err(R::TooMany));
    let later = now + Duration::days(trade_market::OFFER_DAYS) + Duration::minutes(1);
    let again = create(c, t, (12, vts[0]), 11, later).await.unwrap().expect("expired offers free the VT and the limit");
    let n_expired: i64 = sqlx::query_scalar("SELECT count(*) FROM trade_market WHERE from_player = $1 AND state = 'expired'")
        .bind(t)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(n_expired, 5);
    assert_eq!(offer_state(c, again).await.0, "open");
    tx.rollback().await.unwrap();
}

/// Acceptance rules, the swap and what it closes.
#[tokio::test]
async fn db_market_accept_rules_and_swap() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    setup(c).await;
    let now = base();

    let a = pilot(c, "hsd").await;
    let b = pilot(c, "hsd").await;
    let d = pilot(c, "hsd").await;
    let x = pilot(c, "prf").await;
    let s11 = own(c, a, Faction::Hsd, 11).await;
    let g15 = own(c, b, Faction::Hsd, 15).await;
    let b0 = own(c, b, Faction::Hsd, 0).await;
    let busy15 = own(c, b, Faction::Hsd, 15).await;
    sortie(c, 15, busy15).await;
    let d15 = own(c, d, Faction::Hsd, 15).await;
    let x15 = own(c, x, Faction::Prf, 15).await;
    let xh15 = own(c, x, Faction::Hsd, 15).await; // x's VT on hsd, but x plays prf

    let h = create(c, a, (11, s11), 15, now).await.unwrap().unwrap();
    // b's own offer of the VT he is about to give away.
    let hb = create(c, b, (15, g15), 12, now).await.unwrap().unwrap();

    let table: Vec<(Uuid, i64, R)> = vec![
        (a, s11, R::OwnOffer),
        (x, x15, R::Side),        // acceptor of another side
        (x, xh15, R::Side),       // a VT on the side does not make x a pilot of it
        (b, b0, R::NotWanted),    // Gen 1 for a wanted Gen 3
        (b, 999_999_999, R::NotOwned),
        (b, d15, R::NotOwned),    // d's VT
        (b, busy15, R::Busy),
    ];
    for (who, serial, refusal) in table {
        assert_eq!(accept(c, who, h, serial, now).await.unwrap(), Err(refusal), "serial {serial}");
    }
    assert_eq!(offer_state(c, h).await.0, "open", "acceptor-side refusals leave the offer open");
    assert_eq!(accept(c, b, h, g15, now + Duration::days(31)).await.unwrap(), Err(R::NoTurn));
    assert_eq!(accept(c, b, Uuid::from_u128(7), g15, now).await.unwrap(), Err(R::NoOffer));

    // The swap: each VT stays on hsd and changes owner.
    assert_eq!(accept(c, b, h, g15, now).await.unwrap(), Ok(()));
    assert_eq!(owner(c, 11, s11).await, Some(b));
    assert_eq!(owner(c, 15, g15).await, Some(a));
    let sides: Vec<String> = sqlx::query_scalar("SELECT faction::text FROM garage WHERE (\"type\", \"serial\") IN ((11, $1), (15, $2))")
        .bind(s11)
        .bind(g15)
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(sides, vec!["hsd", "hsd"]);
    let (taker, take): (Option<Uuid>, Option<i64>) =
        sqlx::query_as("SELECT taker, take_serial FROM trade_market WHERE handle = $1").bind(h).fetch_one(&mut *c).await.unwrap();
    assert_eq!((offer_state(c, h).await.0.as_str(), taker, take), ("accepted", Some(b), Some(g15)));
    assert_eq!(offer_state(c, hb).await, ("failed".into(), Some("vt_not_owned".into())), "b's offer of the VT he gave away");
    // A second acceptance: the offer is gone.
    assert_eq!(accept(c, d, h, d15, now).await.unwrap(), Err(R::NoOffer));

    // The offered VT disappears (destroyed): the acceptance closes the offer.
    let a0 = own(c, a, Faction::Hsd, 0).await;
    let d1 = own(c, d, Faction::Hsd, 1).await;
    let h0 = create(c, a, (0, a0), 1, now).await.unwrap().unwrap();
    sqlx::query("DELETE FROM garage WHERE \"type\" = 0 AND \"serial\" = $1").bind(a0).execute(&mut *c).await.unwrap();
    assert_eq!(accept(c, d, h0, d1, now).await.unwrap(), Err(R::NoOffer));
    assert_eq!(offer_state(c, h0).await, ("failed".into(), Some("vt_not_owned".into())));
    assert_eq!(owner(c, 1, d1).await, Some(d), "nothing moved");

    // The offerer's hangar no longer fits (he filled it since): failed.
    let f = pilot(c, "hsd").await;
    let f11 = own(c, f, Faction::Hsd, 11).await;
    let hf = create(c, f, (11, f11), 15, now).await.unwrap().unwrap();
    for _ in 0..35 {
        own(c, f, Faction::Hsd, 0).await; // 60 + 525 = 585; after the swap 585 - 60 + 85 = 610
    }
    let d15b = own(c, d, Faction::Hsd, 15).await;
    assert_eq!(accept(c, d, hf, d15b, now).await.unwrap(), Err(R::NoOffer));
    assert_eq!(offer_state(c, hf).await, ("failed".into(), Some("hangar_full".into())));

    // The acceptor's hangar: 85 offered for 60, acceptor at 600 -> 625.
    let g = pilot(c, "hsd").await;
    let g15o = own(c, g, Faction::Hsd, 15).await;
    let hg = create(c, g, (15, g15o), 11, now).await.unwrap().unwrap();
    let k = pilot(c, "hsd").await;
    for _ in 0..36 {
        own(c, k, Faction::Hsd, 0).await;
    }
    let k11 = own(c, k, Faction::Hsd, 11).await;
    assert_eq!(accept(c, k, hg, k11, now).await.unwrap(), Err(R::Hangar));
    assert_eq!(offer_state(c, hg).await.0, "open", "the acceptor's own hangar does not close the offer");

    // Expiry by time and by the round's end.
    let a1 = own(c, a, Faction::Hsd, 1).await;
    let he = create(c, a, (1, a1), 0, now).await.unwrap().unwrap();
    let d0 = own(c, d, Faction::Hsd, 0).await;
    assert_eq!(accept(c, d, he, d0, now + Duration::days(8)).await.unwrap(), Err(R::Expired));
    assert_eq!(offer_state(c, he).await.0, "expired");
    let a1b = own(c, a, Faction::Hsd, 1).await;
    let hr = create(c, a, (1, a1b), 0, now).await.unwrap().unwrap();
    set_turn(c, ROUND + 1, 1, base() + Duration::days(40)).await;
    assert_eq!(accept(c, d, hr, d0, now).await.unwrap(), Err(R::Expired), "a new round closes the old offers");
    assert_eq!(owner(c, 1, a1b).await, Some(a));
    tx.rollback().await.unwrap();
}

/// Rights: withdraw only one's own; the board shows the own side only.
#[tokio::test]
async fn db_market_withdraw_and_board() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    setup(c).await;
    let now = base();

    let a = pilot(c, "hsd").await;
    let b = pilot(c, "hsd").await;
    let x = pilot(c, "prf").await;
    let banned = pilot(c, "hsd").await;
    let s11 = own(c, a, Faction::Hsd, 11).await;
    let s12 = own(c, a, Faction::Hsd, 12).await;
    let ban11 = own(c, banned, Faction::Hsd, 11).await;
    let b15 = own(c, b, Faction::Hsd, 15).await;
    let h = create(c, a, (11, s11), 15, now).await.unwrap().unwrap();
    let h2 = create(c, a, (12, s12), 15, now).await.unwrap().unwrap();
    create(c, banned, (11, ban11), 15, now).await.unwrap().unwrap();
    sqlx::query("UPDATE accounts SET banned = true WHERE xuid = $1").bind(banned).execute(&mut *c).await.unwrap();

    // Withdraw: not someone else's, only once.
    assert_eq!(withdraw(c, b, h2, now).await.unwrap(), Err(R::NoOffer));
    assert_eq!(withdraw(c, a, h2, now).await.unwrap(), Ok(()));
    assert_eq!(withdraw(c, a, h2, now).await.unwrap(), Err(R::NoOffer));
    assert_eq!(accept(c, b, h2, b15, now).await.unwrap(), Err(R::NoOffer), "a withdrawn offer cannot be taken");

    // b (hsd) sees a's open offer, not the banned pilot's, not his own VTs of others.
    let bb = board(c, b, now).await.unwrap();
    assert!(bb.open && bb.side == "hsd" && bb.round == ROUND);
    let others: Vec<Uuid> = bb.offers.iter().map(|o| o.handle).collect();
    assert_eq!(others, vec![h], "{bb:?}");
    assert_eq!(bb.vts.len(), 1);
    assert_eq!((bb.vts[0].vt_type, bb.vts[0].serial, bb.vts[0].offered), (15, b15, false));
    assert_eq!(bb.used, 85);
    // x (prf) sees nothing of hsd.
    let xb = board(c, x, now).await.unwrap();
    assert!(xb.offers.is_empty() && xb.vts.is_empty() && xb.side == "prf");
    // a sees his own offers (open and withdrawn), his VTs with the offered mark.
    let ab = board(c, a, now).await.unwrap();
    let own: Vec<(Uuid, &str)> = ab.offers.iter().map(|o| (o.handle, o.state.as_str())).collect();
    assert_eq!(own, vec![(h2, "cancelled"), (h, "open")]);
    assert!(ab.vts.iter().any(|v| v.serial == s11 && v.offered) && ab.vts.iter().any(|v| v.serial == s12 && !v.offered));
    // A VT that left the offerer's garage hides the offer from others.
    sqlx::query("UPDATE garage SET xuid = $3 WHERE \"type\" = $1 AND \"serial\" = $2").bind(11i16).bind(s11).bind(x).execute(&mut *c).await.unwrap();
    assert!(board(c, b, now).await.unwrap().offers.is_empty());
    // ... and a's own list says why (read only, the row is still open).
    let ab = board(c, a, now).await.unwrap();
    let h_state: Vec<(&str, Option<&str>)> =
        ab.offers.iter().filter(|o| o.handle == h).map(|o| (o.state.as_str(), o.reason.as_deref())).collect();
    assert_eq!(h_state, vec![("failed", Some("vt_not_owned"))]);
    // The new holder (x plays prf, the VT is on hsd: give it to b on hsd) can offer it: the stale
    // offer of a does not block the VT's slot, it is closed now.
    sqlx::query("UPDATE garage SET xuid = $3 WHERE \"type\" = $1 AND \"serial\" = $2").bind(11i16).bind(s11).bind(b).execute(&mut *c).await.unwrap();
    let hb = create(c, b, (11, s11), 15, now).await.unwrap().expect("the VT's slot is free for its new holder");
    assert_eq!(offer_state(c, h).await, ("failed".into(), Some("vt_not_owned".into())));
    assert_eq!(offer_state(c, hb).await.0, "open");
    // After the turn: trading closed, no offers of others.
    let late = board(c, b, now + Duration::days(31)).await.unwrap();
    assert!(!late.open && late.offers.iter().all(|o| o.from_player == b), "only b's own offers after the turn");
    tx.rollback().await.unwrap();
}

/// A core identity of the pilot, inside the test's transaction.
async fn identity_of(c: &mut PgConnection, p: Uuid, suspended: bool) {
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(p).execute(&mut *c).await.unwrap();
    sqlx::query(
        "INSERT INTO core.identity (provider_id, external_id, player_id, verified_by, suspended)
         VALUES ('steelbound', $1, $2, 'admin', $3)",
    )
    .bind((100_000_000 + (p.as_u64_pair().1 % 800_000_000)).to_string())
    .bind(p)
    .bind(suspended)
    .execute(&mut *c)
    .await
    .unwrap();
}

/// Security review 13.12.2026, N1: the acceptance checks the offerer too. An
/// offer of a banned pilot, of a pilot with a suspended identity or of a
/// pilot who left the offer's side is closed as failed (reason `suspended` /
/// `wrong_side`), nothing moves, the acceptor gets `no_offer`; the board does
/// not show such offers. A side change closes the pilot's offers of the old
/// side (`close_off_side`, called by SetUserFaction / DelUserInfo).
#[tokio::test]
async fn db_market_offerer_banned_suspended_or_moved() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    setup(c).await;
    let now = base();

    let b = pilot(c, "hsd").await;
    let mut b15 = Vec::new();
    for _ in 0..4 {
        b15.push(own(c, b, Faction::Hsd, 15).await);
    }
    identity_of(c, b, false).await;
    // Four offerers, each with one offer of a Gen 2 strong (60) for a Gen 3 (85).
    async fn offer(c: &mut PgConnection, now: DateTime<Utc>) -> (Uuid, i64, Uuid) {
        let p = pilot(c, "hsd").await;
        identity_of(c, p, false).await;
        let s = own(c, p, Faction::Hsd, 11).await;
        let h = create(c, p, (11, s), 15, now).await.unwrap().unwrap();
        (p, s, h)
    }
    let (banned, ban11, hban) = offer(c, now).await;
    let (sus, sus11, hsus) = offer(c, now).await;
    let (moved, mov11, hmov) = offer(c, now).await;
    let (honest, hon11, hhon) = offer(c, now).await;
    sqlx::query("UPDATE accounts SET banned = true WHERE xuid = $1").bind(banned).execute(&mut *c).await.unwrap();
    sqlx::query("UPDATE core.identity SET suspended = true WHERE player_id = $1").bind(sus).execute(&mut *c).await.unwrap();
    // Moved by a way that does not close the offers (an admin's SQL): the check holds anyway.
    sqlx::query("UPDATE accounts SET faction = 'prf' WHERE xuid = $1").bind(moved).execute(&mut *c).await.unwrap();

    // The board of b shows only the honest offer.
    let shown: Vec<Uuid> = board(c, b, now).await.unwrap().offers.iter().map(|o| o.handle).collect();
    assert_eq!(shown, vec![hhon], "no offer of a banned, suspended or moved pilot");

    // The handles are known (the offerer's answer of `create`): an acceptance fails.
    for (h, from, vt, why, serial) in [
        (hban, banned, ban11, "suspended", b15[0]),
        (hsus, sus, sus11, "suspended", b15[1]),
        (hmov, moved, mov11, "wrong_side", b15[2]),
    ] {
        assert_eq!(accept(c, b, h, serial, now).await.unwrap(), Err(R::NoOffer), "{why}");
        assert_eq!(offer_state(c, h).await, ("failed".into(), Some(why.into())));
        assert_eq!((owner(c, 11, vt).await, owner(c, 15, serial).await), (Some(from), Some(b)), "nothing moved ({why})");
        assert_eq!(accept(c, b, h, serial, now).await.unwrap(), Err(R::NoOffer), "closed for good");
    }
    // The honest offer still works.
    assert_eq!(accept(c, b, hhon, b15[3], now).await.unwrap(), Ok(()));
    assert_eq!((owner(c, 11, hon11).await, owner(c, 15, b15[3]).await), (Some(b), Some(honest)));

    // A side change closes the offers of the old side, and only those.
    let sw = pilot(c, "hsd").await;
    let mut hs = Vec::new();
    for _ in 0..2 {
        let s = own(c, sw, Faction::Hsd, 11).await;
        hs.push(create(c, sw, (11, s), 15, now).await.unwrap().unwrap());
    }
    assert_eq!(trade_market::close_off_side(c, sw, now).await.unwrap(), 0, "still on hsd: nothing closed");
    assert_eq!(offer_state(c, hs[0]).await.0, "open");
    sqlx::query("UPDATE accounts SET faction = 'prf' WHERE xuid = $1").bind(sw).execute(&mut *c).await.unwrap();
    let p11 = own(c, sw, Faction::Prf, 11).await;
    let hp = create(c, sw, (11, p11), 15, now).await.unwrap().unwrap();
    assert_eq!(trade_market::close_off_side(c, sw, now).await.unwrap(), 2);
    for h in &hs {
        assert_eq!(offer_state(c, *h).await, ("failed".into(), Some("wrong_side".into())));
    }
    assert_eq!(offer_state(c, hp).await.0, "open", "the offer of the new side stays");
    // Without a side (DelUserInfo): all of them.
    sqlx::query("UPDATE accounts SET faction = 'none' WHERE xuid = $1").bind(sw).execute(&mut *c).await.unwrap();
    assert_eq!(trade_market::close_off_side(c, sw, now).await.unwrap(), 1);
    assert_eq!(offer_state(c, hp).await, ("failed".into(), Some("wrong_side".into())));
    tx.rollback().await.unwrap();
}

// ---------------------------------------------------------------------------
// Races (committed rows, separate connections)

const RACE_ROUND: i16 = 9859;
/// Pilots of the race test: a uuid range of their own (prefix 57383530).
const RACE_PREFIX: u64 = 0x5738_3530_0000_0000;
/// VT serials of the race test: a range of their own.
const RACE_SERIAL: i64 = 850_000_000;

/// Committed rows of an earlier, aborted race test (a panic skips the cleanup at the end).
async fn race_clean(pool: &PgPool) {
    sqlx::query("DELETE FROM trade_market WHERE round = $1").bind(RACE_ROUND).execute(pool).await.unwrap();
    sqlx::query("DELETE FROM garage WHERE \"serial\" >= $1 AND \"serial\" < $1 + 1000000")
        .bind(RACE_SERIAL)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM accounts WHERE xuid >= $1 AND xuid <= $2")
        .bind(Uuid::from_u64_pair(RACE_PREFIX, 0))
        .bind(Uuid::from_u64_pair(RACE_PREFIX | 0xFFFF_FFFF, u64::MAX))
        .execute(pool)
        .await
        .unwrap();
}

async fn commit_pilot(pool: &PgPool, side: &str) -> Uuid {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    let p = Uuid::from_u64_pair(RACE_PREFIX | (nanos & 0xFFFF_FFFF), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    sqlx::query("INSERT INTO accounts (xuid, faction) VALUES ($1, $2::faction)").bind(p).bind(side).execute(pool).await.unwrap();
    p
}

async fn commit_vt(pool: &PgPool, p: Uuid, f: Faction, t: i16) -> i64 {
    static N: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let serial = RACE_SERIAL + N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction) VALUES ($1, $2, $3, $4)")
        .bind(t)
        .bind(serial)
        .bind(p)
        .bind(f)
        .execute(pool)
        .await
        .unwrap();
    serial
}

async fn commit_offer(pool: &PgPool, from: Uuid, give: (i16, i64), want: i16, now: DateTime<Utc>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO trade_market (round, side, from_player, give_type, give_serial, want_type, created_at, expires_at)
         VALUES ($1, 'hsd', $2, $3, $4, $5, $6, $7) RETURNING handle",
    )
    .bind(RACE_ROUND)
    .bind(from)
    .bind(give.0)
    .bind(give.1)
    .bind(want)
    .bind(now)
    .bind(now + Duration::days(7))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn race_accept(pool: &PgPool, turn: Period, who: Uuid, h: Uuid, serial: i64, now: DateTime<Utc>) -> Result<(), R> {
    let mut c = pool.acquire().await.unwrap();
    accept_in(&mut c, Some(turn), who, h, serial, now).await.unwrap()
}

/// Two pilots accept one offer at the same time: exactly one swap. One pilot
/// gives the same VT for two offers at the same time: exactly one swap.
#[tokio::test]
async fn db_market_races_have_one_winner() {
    let Some(pool) = test_pool().await else { return };
    values();
    let _g = W821_DB.lock().await;
    race_clean(&pool).await;
    let now = Utc::now();
    let turn = Period { round: RACE_ROUND, turn: 1, period: now + Duration::days(3) };
    let mut players = Vec::new();
    for i in 0..8 {
        // Two acceptors for one offer.
        let a = commit_pilot(&pool, "hsd").await;
        let b = commit_pilot(&pool, "hsd").await;
        let c = commit_pilot(&pool, "hsd").await;
        players.extend([a, b, c]);
        let sa = commit_vt(&pool, a, Faction::Hsd, 11).await;
        let sb = commit_vt(&pool, b, Faction::Hsd, 12).await;
        let sc = commit_vt(&pool, c, Faction::Hsd, 12).await;
        let h = commit_offer(&pool, a, (11, sa), 12, now).await;
        let (rb, rc) = tokio::join!(race_accept(&pool, turn, b, h, sb, now), race_accept(&pool, turn, c, h, sc, now));
        let mut conn = pool.acquire().await.unwrap();
        let won = match (rb, rc) {
            (Ok(()), Err(R::NoOffer)) => (b, sb, c, sc),
            (Err(R::NoOffer), Ok(())) => (c, sc, b, sb),
            other => panic!("run {i}: not exactly one winner: {other:?}"),
        };
        assert_eq!(owner(&mut conn, 11, sa).await, Some(won.0), "run {i}");
        assert_eq!(owner(&mut conn, 12, won.1).await, Some(a), "run {i}");
        assert_eq!(owner(&mut conn, 12, won.3).await, Some(won.2), "run {i}: the loser keeps his VT");

        // One VT, two offers at once.
        let o1 = commit_pilot(&pool, "hsd").await;
        let o2 = commit_pilot(&pool, "hsd").await;
        let t = commit_pilot(&pool, "hsd").await;
        players.extend([o1, o2, t]);
        let s1 = commit_vt(&pool, o1, Faction::Hsd, 11).await;
        let s2 = commit_vt(&pool, o2, Faction::Hsd, 21).await;
        let st = commit_vt(&pool, t, Faction::Hsd, 12).await;
        let h1 = commit_offer(&pool, o1, (11, s1), 12, now).await;
        let h2 = commit_offer(&pool, o2, (21, s2), 12, now).await;
        let (r1, r2) = tokio::join!(race_accept(&pool, turn, t, h1, st, now), race_accept(&pool, turn, t, h2, st, now));
        let gave_to = match (r1, r2) {
            (Ok(()), Err(R::NotOwned)) => o1,
            (Err(R::NotOwned), Ok(())) => o2,
            other => panic!("run {i}: one VT went twice or not at all: {other:?}"),
        };
        assert_eq!(owner(&mut conn, 12, st).await, Some(gave_to), "run {i}");
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM trade_market WHERE handle = ANY($1) AND state = 'accepted'")
            .bind(vec![h1, h2])
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(n, 1, "run {i}");
    }
    // Clean up the committed rows.
    assert_eq!(players.len(), 48);
    race_clean(&pool).await;
}

// ---------------------------------------------------------------------------
// Core boundary (lookup like W838)

fn rules(on: bool) -> &'static super::checks::ServerChecks {
    Box::leak(Box::new(super::checks::ServerChecks {
        rules: super::economy::SteelboundRules { enabled: on },
        ..Default::default()
    }))
}

/// Unknown user -> no player and nothing created; rules off; suspended.
#[tokio::test]
async fn db_market_lookup_read_only_suspended_and_rules() {
    let Some(pool) = test_pool().await else { return };
    values();
    let ext = format!("{}", 3_850_000_000u64 + (uid().as_u64_pair().1 % 40_000_000) + (std::process::id() as u64 % 1000) * 10_000);
    let on = test_core(&pool).await.with_checks(rules(true));
    let off = test_core(&pool).await.with_checks(rules(false));
    let h = Uuid::from_u128(0x5738_3530);
    assert_eq!(on.trade_board(Provider::Steelbound, &ext).await.unwrap().state, PilotState::NoPlayer);
    assert_eq!(on.trade_create(Provider::Steelbound, &ext, (0, 1), 1).await.unwrap().status, "no_player");
    assert_eq!(on.trade_accept(Provider::Steelbound, &ext, h, 1).await.unwrap().status, "no_player");
    assert_eq!(on.trade_withdraw(Provider::Steelbound, &ext, h).await.unwrap().status, "no_player");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM core.identity WHERE provider_id = 'steelbound' AND external_id = $1")
        .bind(&ext)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0, "trade calls create no identity");

    on.resolve(Provider::Steelbound, &ext, "w850-test").await.unwrap();
    assert_eq!(off.trade_board(Provider::Steelbound, &ext).await.unwrap().state, PilotState::RulesOff);
    assert_eq!(off.trade_create(Provider::Steelbound, &ext, (0, 1), 1).await.unwrap().status, "rules_off");
    let v = on.trade_board(Provider::Steelbound, &ext).await.unwrap();
    assert_eq!(v.state, PilotState::Ok);
    assert!(v.vts.is_empty() && v.offers.iter().all(|o| !o.own));
    assert!(v.values.contains(&(15, 85)) && v.values.contains(&(0, 15)) && !v.values.iter().any(|&(t, _)| t == 4));
    let o = on.trade_create(Provider::Steelbound, &ext, (0, 1), 1).await.unwrap();
    assert!(["no_turn", "wrong_side"].contains(&o.status), "{o:?}");
    assert!(o.player_id.is_some() && o.handle.is_empty());
    assert_eq!(on.trade_withdraw(Provider::Steelbound, &ext, h).await.unwrap().status, "no_offer");

    on.set_identity_suspended(Provider::Steelbound, &ext, true).await.unwrap();
    assert_eq!(on.trade_board(Provider::Steelbound, &ext).await.unwrap().state, PilotState::Suspended);
    assert_eq!(on.trade_accept(Provider::Steelbound, &ext, h, 1).await.unwrap().status, "suspended");
}
