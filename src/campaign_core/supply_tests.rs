// SPDX-License-Identifier: AGPL-3.0-only
//! Tests of the supply (W830: K08 circulation, claims, vouchers; K09 convoys,
//! Time of Death) with the tables of KONZEPT_KAMPAGNE.md §3.3 and
//! KONZEPT_KAMPAGNE_VERLAUF.md §4.4/§4.5, and one week in time-lapse.
//!
//! Database tests: one outer transaction, rolled back at the end, round
//! numbers from 9830 up, one after the other (`W821_DB`, like `takt_tests`).

use super::economy::{self, Refusal};
use super::supply::*;
use super::takt;
use super::takt_tests::{CountingHooks, W821_DB, isolate, set_turn, utc};
use super::tests::test_pool;
use crate::client::Faction;
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Rules without a database

/// Round to one decimal like the concept tables.
fn d1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[test]
fn circulation_examples_turn_8() {
    // KONZEPT §3.3 / VERLAUF §4.5: turn 8, sides 60/40, active per turn HSD/PRF;
    // the underdog factor comes from the activity (here: pilots alike busy).
    // (players, HSD, PRF, strong Gen 2 HSD/PRF, Gen 3 HSD/PRF)
    let table = [
        (10, 4, 2, (1.2, 0.7), (0.6, 0.4)),
        (25, 9, 6, (2.7, 2.2), (1.4, 1.2)),
        (50, 18, 12, (5.4, 4.3), (2.9, 2.3)),
    ];
    for (players, hsd, prf, g2, g3) in table {
        let f = economy::underdog_factors(&[(Faction::Hsd, hsd), (Faction::Prf, prf)], 2);
        let ud = |side: Faction| f.iter().find(|x| x.0 as u8 == side as u8).unwrap().2;
        assert_eq!(ud(Faction::Hsd), 1.0);
        assert_eq!(ud(Faction::Prf), 1.2, "{players} players: PRF is the underdog, capped at 1.2");
        let lim = |side, tier, n| circulation_limit(side, tier, n, 8, ud(side));
        assert_eq!(
            (d1(lim(Faction::Hsd, Tier::Gen2Strong, hsd)), d1(lim(Faction::Prf, Tier::Gen2Strong, prf))),
            g2,
            "{players} players strong Gen 2"
        );
        assert_eq!(
            (d1(lim(Faction::Hsd, Tier::Gen3, hsd)), d1(lim(Faction::Prf, Tier::Gen3, prf))),
            g3,
            "{players} players Gen 3"
        );
    }
    // Exact values of the 25-player example: 0.25 x 9 x 1.2, 0.25 x 6 x 1.2 x 1.2,
    // 0.16 x 9 x 1.0, 0.16 x 6 x 1.0 x 1.2.
    let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(close(circulation_limit(Faction::Hsd, Tier::Gen2Strong, 9, 8, 1.0), 2.7));
    assert!(close(circulation_limit(Faction::Prf, Tier::Gen2Strong, 6, 8, 1.2), 2.16));
    assert!(close(circulation_limit(Faction::Hsd, Tier::Gen3, 9, 8, 1.0), 1.44));
    assert!(close(circulation_limit(Faction::Prf, Tier::Gen3, 6, 8, 1.2), 1.152));
    // The underdog factor is capped at 1.2.
    assert!(close(circulation_limit(Faction::Prf, Tier::Gen3, 6, 8, 1.5), 1.152));
}

#[test]
fn rates_and_turn_factors() {
    assert_eq!(rate(Faction::Hsd, Tier::Gen2Strong), 0.25);
    assert_eq!(rate(Faction::Prf, Tier::Gen3), 0.16);
    assert_eq!(rate(Faction::Rb, Tier::Gen2Strong), 0.40); // RB Siegeszug
    assert_eq!(rate(Faction::Jar, Tier::Gen2Strong), 0.25);
    let g2: Vec<f64> = (1..=8).map(|t| turn_factor(Tier::Gen2Strong, t)).collect();
    assert_eq!(g2, [0.0, 0.0, 0.0, 0.0, 0.8, 1.0, 1.1, 1.2]);
    let g3: Vec<f64> = (1..=8).map(|t| turn_factor(Tier::Gen3, t)).collect();
    assert_eq!(g3, [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.8, 1.0]);
    // RB, turn 8, 5 active: 0.40 x 5 x 1.2 = 2.4.
    assert!((circulation_limit(Faction::Rb, Tier::Gen2Strong, 5, 8, 1.0) - 2.4).abs() < 1e-9);
}

#[test]
fn top_up_carries_the_fraction() {
    // econ_sim.py allocate(): limit 2.7 from nothing.
    assert_eq!(top_up_count(2.7, 0.0, 0).0, 2);
    let steps = [(0, 2), (2, 1), (3, 0), (3, 0)];
    let mut carry = 0.0;
    let mut got = Vec::new();
    for (circ, _) in steps {
        let (n, c) = top_up_count(2.7, carry, circ);
        got.push(n);
        carry = c;
    }
    assert_eq!(got, steps.iter().map(|s| s.1).collect::<Vec<_>>());
    assert_eq!(carry, 0.0, "a negative want carries nothing");
    // 0.16 x 25 is 4.000000000000001 or 3.9999999999999996 in floating point: 4.
    assert_eq!(top_up_count(0.16 * 25.0, 0.0, 0).0, 4);
    assert_eq!(top_up_count(4.0 - 1e-12, 0.0, 0).0, 4);
    // Over the limit (a capture brought one more): nothing, no negative carry.
    assert_eq!(top_up_count(1.2, 0.5, 3), (0, 0.0));
}

#[test]
fn claims_split_by_battles_and_underdog() {
    let ud = |f: Faction| if matches!(f, Faction::Prf) { 1.2 } else { 1.0 };
    let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
    // VERLAUF §4.4: 90 % PRF -> +0.9 PRF (x underdog 1.2), +0.1 HSD.
    let inc = claim_increments(&[(Faction::Prf, 9), (Faction::Hsd, 1)], ud);
    assert_eq!(inc.len(), 2);
    assert!(close(inc[0].1, 0.9 * 1.2) && inc[0].0 as u8 == Faction::Prf as u8);
    assert!(close(inc[1].1, 0.1) && inc[1].0 as u8 == Faction::Hsd as u8);
    // One side only: +1 (x underdog), more battles give no more claim.
    assert!(close(claim_increments(&[(Faction::Hsd, 1)], ud)[0].1, 1.0));
    assert!(close(claim_increments(&[(Faction::Hsd, 20)], ud)[0].1, 1.0));
    // Underdog capped at 1.2.
    assert!(close(claim_increments(&[(Faction::Rb, 3)], |_| 1.7)[0].1, 1.2));
    // No battles, or only without a side: nothing.
    assert!(claim_increments(&[], ud).is_empty());
    assert!(claim_increments(&[(Faction::None, 4)], ud).is_empty());
    // JAR gets its share like any side (underdog of JAR is always 1).
    let inc = claim_increments(&[(Faction::Jar, 3), (Faction::Prf, 1)], ud);
    assert!(close(inc[0].1, 0.75) && close(inc[1].1, 0.25 * 1.2));
}

#[test]
fn voucher_valid_72_moves_on_96() {
    let week = Duration::days(7);
    let end = utc(2027, 3, 8, 6, 0); // Monday 06:00 UTC
    // Handed out early in the turn: the turn end is far, after 96 h it moves on.
    let at = utc(2027, 3, 1, 7, 0);
    assert_eq!(voucher_expiry(at, end, week), at + Duration::hours(96));
    // Thursday noon: the turn ends in 90 h, between 72 and 96: valid until the end.
    let at = utc(2027, 3, 4, 12, 0);
    assert_eq!(voucher_expiry(at, end, week), end);
    // Saturday evening: the turn ends in 36 h, the voucher still gets 72 h.
    let at = utc(2027, 3, 6, 18, 0);
    assert_eq!(voucher_expiry(at, end, week), at + Duration::hours(72));
    // Edges: exactly 72 h and exactly 96 h before the end.
    assert_eq!(voucher_expiry(end - Duration::hours(72), end, week), end);
    assert_eq!(voucher_expiry(end - Duration::hours(96), end, week), end);
    // Scaled: a 7-hour turn gives 3 h / 4 h.
    let short = Duration::hours(7);
    let at = utc(2027, 3, 1, 0, 0);
    assert_eq!(voucher_expiry(at, at + short, short), at + Duration::hours(4));
}

#[test]
fn time_of_death_24_h_at_the_full_hour() {
    let week = Duration::days(7);
    let table = [
        (utc(2027, 3, 2, 14, 23), utc(2027, 3, 3, 15, 0)),
        (utc(2027, 3, 2, 14, 0), utc(2027, 3, 3, 14, 0)),
        (utc(2027, 3, 2, 14, 59), utc(2027, 3, 3, 15, 0)),
        (utc(2027, 3, 2, 23, 30), utc(2027, 3, 4, 0, 0)),
    ];
    for (destroyed, due) in table {
        assert_eq!(time_of_death_due(destroyed, week), due, "{destroyed}");
    }
    // One second after the full hour: the next one.
    let t = utc(2027, 3, 2, 14, 0) + Duration::seconds(1);
    assert_eq!(time_of_death_due(t, week), utc(2027, 3, 3, 15, 0));
    let t = utc(2027, 3, 2, 14, 0) + Duration::milliseconds(500);
    assert_eq!(time_of_death_due(t, week), utc(2027, 3, 3, 15, 0));
    // Short turn of 168 minutes: 24 minutes later, at the full minute.
    let short = Duration::minutes(168);
    assert_eq!(time_of_death_due(utc(2027, 3, 2, 14, 0) + Duration::seconds(10), short), utc(2027, 3, 2, 14, 25));
}

#[test]
fn convoy_schedule_rules_and_determinism() {
    let week = Duration::days(7);
    let start = utc(2027, 3, 1, 6, 0);
    let end = start + week;
    let mut counts = [0u32; 4];
    let mut first_hours = Vec::new();
    for i in 0..2000u32 {
        let seed = turn_seed(&format!("secret-{i:032}"), 9830, (i % 8) as i16 + 1);
        let s = convoy_schedule(&seed, start, week);
        assert_eq!(s, convoy_schedule(&seed, start, week), "deterministic");
        counts[s.len()] += 1;
        assert!((2..=3).contains(&s.len()));
        assert!(s.windows(2).all(|w| w[1] - w[0] >= Duration::hours(12)), "12 h apart: {s:?}");
        assert!(s.iter().all(|&t| t >= start && t < end - Duration::hours(1)), "not in the last hour: {s:?}");
        first_hours.push((s[0] - start).num_hours());
    }
    assert!(counts[2] > 800 && counts[3] > 800, "2 and 3 convoys both common: {counts:?}");
    // Random times: the first convoy is not always at the start of the turn.
    assert!(first_hours.iter().any(|&h| h > 48) && first_hours.iter().any(|&h| h < 6));
    // Another secret, round or turn: another schedule.
    let a = convoy_schedule(&turn_seed("x".repeat(40).as_str(), 9830, 5), start, week);
    let b = convoy_schedule(&turn_seed("y".repeat(40).as_str(), 9830, 5), start, week);
    let c = convoy_schedule(&turn_seed("x".repeat(40).as_str(), 9830, 6), start, week);
    assert!(a != b && a != c);
    // A 10-minute test turn keeps the shape.
    let ten = Duration::minutes(10);
    let s = convoy_schedule(&turn_seed("z".repeat(40).as_str(), 1, 1), start, ten);
    assert!(s.windows(2).all(|w| w[1] - w[0] >= Duration::seconds(42)));
    assert!(s.iter().all(|&t| t < start + ten - Duration::seconds(3)));
}

#[test]
fn convoys_never_in_the_public_export() {
    // The public export (public.rs) reads no supply table; arrived convoys
    // would only be read through `arrived_convoys`.
    let src = include_str!("public.rs");
    for table in ["convoy", "voucher", "time_of_death", "circulation"] {
        assert!(!src.contains(table), "public.rs reads {table}");
    }
}

// ---------------------------------------------------------------------------
// Database helpers

/// Start of a supply test: a snapshot of its own (other tests commit garage
/// rows while this one runs), the tables locked like `takt_tests::isolate`,
/// and no strong Gen 2 / Gen 3 of earlier test runs in the garages (only in
/// this transaction, which is rolled back): the circulation counts exactly
/// what the test creates.
pub(super) async fn clean(c: &mut PgConnection) {
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").execute(&mut *c).await.unwrap();
    isolate(c).await;
    sqlx::query("DELETE FROM garage g USING shop s WHERE s.\"type\" = g.\"type\" AND s.claim_tier IS NOT NULL")
        .execute(c)
        .await
        .unwrap();
}

pub(super) fn uid() -> Uuid {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    Uuid::from_u64_pair(0x5738_3330_0000_0000 | (nanos & 0xFFFF_FFFF), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

/// A garage VT with a serial of its own (far above the shop's counters).
pub(super) async fn own(c: &mut PgConnection, player: Uuid, faction: Faction, vt_type: i16) -> i64 {
    static N: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let serial = 830_000_000 + N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction) VALUES ($1, $2, $3, $4)")
        .bind(vt_type)
        .bind(serial)
        .bind(player)
        .bind(faction)
        .execute(c)
        .await
        .unwrap();
    serial
}

/// `n` rated battles of a pilot: scored battles of the result pairing
/// (W820, view `battle_scored_pilot`; W832 merge, before: bare results).
pub(super) async fn battles(c: &mut PgConnection, player: Uuid, faction: Faction, round: i16, turn: i16, n: u32) {
    for _ in 0..n {
        let battle_id: i64 = sqlx::query_scalar(
            "INSERT INTO battle (round, turn, \"map\", opened_at, settled_at, outcome, draw, note, lobby_key)
             VALUES ($1, $2, 1, now(), now(), 'scored', true, 'draw', decode(repeat('5a', 16), 'hex')) RETURNING battle_id",
        )
        .bind(round)
        .bind(turn)
        .fetch_one(&mut *c)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, battle_id, applied_at, side, lobby_key)
             VALUES ($1, $2, 'user_points', $3, $4, 1, $5, '{0,0,0,0,0,0,0,0,0,0}', $6, now(), $5, decode(repeat('5a', 16), 'hex'))",
        )
        .bind(uid())
        .bind(player)
        .bind(round)
        .bind(turn)
        .bind(faction)
        .bind(battle_id)
        .execute(&mut *c)
        .await
        .unwrap();
    }
}

pub(super) async fn set_claim(c: &mut PgConnection, round: i16, player: Uuid, faction: Faction, tier: Tier, value: f64) {
    sqlx::query(
        "INSERT INTO claim (round, player_id, faction, tier, value) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (round, player_id, faction, tier) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(round)
    .bind(player)
    .bind(faction)
    .bind(tier.as_db())
    .bind(value)
    .execute(c)
    .await
    .unwrap();
}

/// An open voucher held by `player` until far in the future (tests of other
/// modules that need a claim class in the shop).
pub(super) async fn give_voucher(c: &mut PgConnection, round: i16, player: Uuid, faction: Faction, tier: Tier) {
    let at = utc(2099, 1, 1, 0, 0);
    sqlx::query(
        "INSERT INTO voucher (round, turn, faction, tier, source, issued_at, holder, holder_since, expires_at)
         VALUES ($1, 1, $2, $3, 'convoy', $4, $5, $4, $6)",
    )
    .bind(round)
    .bind(faction)
    .bind(tier.as_db())
    .bind(at)
    .bind(player)
    .bind(at + Duration::days(365))
    .execute(c)
    .await
    .unwrap();
}

/// A voucher without holder, then handed out by the claim list.
async fn new_voucher(c: &mut PgConnection, round: i16, turn: i16, faction: Faction, tier: Tier, at: DateTime<Utc>, end: DateTime<Utc>) -> (i64, Option<Uuid>) {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO voucher (round, turn, faction, tier, source, issued_at) VALUES ($1, $2, $3, $4, 'convoy', $5) RETURNING voucher_id",
    )
    .bind(round)
    .bind(turn)
    .bind(faction)
    .bind(tier.as_db())
    .bind(at)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    let holder = assign(c, id, at, end, Duration::days(7)).await.unwrap();
    (id, holder)
}

/// Convoys of the turn after its end: the test controls every top-up itself.
async fn no_convoys(c: &mut PgConnection, round: i16, turn: i16, end: DateTime<Utc>) {
    for n in 1..=2i16 {
        sqlx::query("INSERT INTO convoy (round, turn, n, arrives_at) VALUES ($1, $2, $3, $4)")
            .bind(round)
            .bind(turn)
            .bind(n)
            .bind(end + Duration::days(n as i64))
            .execute(&mut *c)
            .await
            .unwrap();
    }
}

async fn voucher_row(c: &mut PgConnection, id: i64) -> (String, Option<Uuid>, Option<DateTime<Utc>>, Vec<Uuid>) {
    sqlx::query_as("SELECT state, holder, expires_at, passed FROM voucher WHERE voucher_id = $1")
        .bind(id)
        .fetch_one(c)
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// Database

#[tokio::test]
async fn db_claims_credited_by_the_turn_change() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;

    let end = utc(2027, 3, 8, 6, 0);
    set_turn(c, 9830, 2, end).await;
    // Underdog of turn 2 (measured in turn 1): PRF 1.2.
    sqlx::query("INSERT INTO underdog (round, turn, faction, activity, factor) VALUES (9830, 2, 'prf', 4, 1.2), (9830, 2, 'hsd', 9, 1.0)")
        .execute(&mut *c)
        .await
        .unwrap();
    let (a, b, j, idle) = (uid(), uid(), uid(), uid());
    battles(c, a, Faction::Prf, 9830, 2, 9).await; // 90 % PRF
    battles(c, a, Faction::Hsd, 9830, 2, 1).await;
    battles(c, b, Faction::Hsd, 9830, 2, 12).await; // busy: still +1
    battles(c, j, Faction::Jar, 9830, 2, 2).await;
    // An earlier claim stays and grows.
    set_claim(c, 9830, b, Faction::Hsd, Tier::Gen3, 2.5).await;

    let r = takt::run_change(c, &CountingHooks::default(), None, end).await.unwrap();
    assert!(matches!(r, takt::ChangeOutcome::Changed { ref ran, .. } if ran.contains(&"supply")), "{r:?}");
    let close = |x: f64, y: f64| (x - y).abs() < 1e-9;
    for tier in Tier::ALL {
        assert!(close(claim_value(c, 9830, a, Faction::Prf, tier).await.unwrap(), 0.9 * 1.2));
        assert!(close(claim_value(c, 9830, a, Faction::Hsd, tier).await.unwrap(), 0.1));
        assert!(close(claim_value(c, 9830, j, Faction::Jar, tier).await.unwrap(), 1.0));
        assert_eq!(claim_value(c, 9830, idle, Faction::Hsd, tier).await.unwrap(), 0.0);
    }
    assert!(close(claim_value(c, 9830, b, Faction::Hsd, Tier::Gen2Strong).await.unwrap(), 1.0));
    assert!(close(claim_value(c, 9830, b, Faction::Hsd, Tier::Gen3).await.unwrap(), 3.5));
    // The launcher's place: b first, a second on the HSD Gen 3 list.
    assert_eq!(claim_place(c, 9830, b, Faction::Hsd, Tier::Gen3).await.unwrap(), Some((1, 2)));
    assert_eq!(claim_place(c, 9830, a, Faction::Hsd, Tier::Gen3).await.unwrap(), Some((2, 2)));
    assert_eq!(claim_place(c, 9830, idle, Faction::Hsd, Tier::Gen3).await.unwrap(), None);
    // The turn change rolled the convoys of turn 3 (2 or 3, in turn 3).
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM convoy WHERE round = 9830 AND turn = 3 AND arrives_at >= $1 AND arrives_at < $2")
        .bind(end)
        .bind(end + Duration::days(7))
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert!((2..=3).contains(&n), "{n}");

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_voucher_72_96_hand_on_and_purchase() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;

    // Round 9831, turn 7 (Gen 3 released): Monday 1.3. to Monday 8.3.2027.
    let end = utc(2027, 3, 8, 6, 0);
    set_turn(c, 9831, 7, end).await;
    no_convoys(c, 9831, 7, end).await;
    let (a, b, cc) = (uid(), uid(), uid());
    set_claim(c, 9831, a, Faction::Hsd, Tier::Gen3, 3.0).await;
    set_claim(c, 9831, b, Faction::Hsd, Tier::Gen3, 2.0).await;
    set_claim(c, 9831, cc, Faction::Hsd, Tier::Gen3, 1.0).await;
    set_claim(c, 9831, a, Faction::Hsd, Tier::Gen2Strong, 3.0).await;

    // Monday 07:00: the highest claim gets it, for 96 h.
    let t0 = utc(2027, 3, 1, 7, 0);
    let (v, holder) = new_voucher(c, 9831, 7, Faction::Hsd, Tier::Gen3, t0, end).await;
    assert_eq!(holder, Some(a));
    assert_eq!(voucher_row(c, v).await.2, Some(t0 + Duration::hours(96)));
    // In the shop: a sees Regal Dress N/A (19, 20) with limit 1, b does not.
    let offer_a = economy::shop_offer(c, a, Faction::Hsd).await.unwrap();
    assert!(offer_a.iter().any(|&(t, l, _)| t == 19 && l == 1), "{offer_a:?}");
    let offer_b = economy::shop_offer(c, b, Faction::Hsd).await.unwrap();
    assert!(!offer_b.iter().any(|&(t, _, _)| t == 19 || t == 20), "{offer_b:?}");
    // A second voucher of the tier goes to the next (one per pilot).
    let (v2, holder2) = new_voucher(c, 9831, 7, Faction::Hsd, Tier::Gen3, t0, end).await;
    assert_eq!(holder2, Some(b));

    // 95 h: still a's. 96 h: it moves on; b holds one already, so cc gets it.
    let t = tick(c, t0 + Duration::hours(95), None).await.unwrap();
    assert_eq!((t.moved, t.lapsed), (0, 0));
    assert_eq!(t.next_due, Some(t0 + Duration::hours(96)));
    let t = tick(c, t0 + Duration::hours(96), None).await.unwrap();
    assert_eq!(t.moved, 2, "both vouchers were handed out at t0");
    let (state, h, exp, passed) = voucher_row(c, v).await;
    assert_eq!((state.as_str(), passed), ("open", vec![a]));
    // Friday 07:00: the turn ends in 71 h, the new holder still gets 72 h.
    let moved_at = t0 + Duration::hours(96);
    assert_eq!(exp, Some(moved_at + Duration::hours(72)));
    let (_, h2, _, passed2) = voucher_row(c, v2).await;
    assert_eq!(passed2, vec![b]);
    // a passed v; v2 (passed by b) goes to a or cc, v to the other one.
    let mut holders = vec![h.unwrap(), h2.unwrap()];
    holders.sort();
    let mut want = vec![a, cc];
    want.sort();
    assert_eq!(holders, want);
    assert_ne!(h, Some(a), "never back to an earlier holder");

    // Buying with the voucher: granted, voucher used, claim 0; a keeps its claim.
    let buyer = h.unwrap();
    let before_a = claim_value(c, 9831, a, Faction::Hsd, Tier::Gen3).await.unwrap();
    let check = economy::authorize_purchase(c, buyer, Faction::Hsd, &[19, 20]).await.unwrap();
    assert_eq!(check.granted, [19]);
    assert_eq!(check.refused, [(20, Refusal::NoVoucher)], "one voucher, one VT");
    assert_eq!(voucher_row(c, v).await.0, "used");
    assert_eq!(claim_value(c, 9831, buyer, Faction::Hsd, Tier::Gen3).await.unwrap(), 0.0);
    // Strong Gen 2 claim untouched by a Gen 3 purchase.
    assert_eq!(claim_value(c, 9831, a, Faction::Hsd, Tier::Gen2Strong).await.unwrap(), 3.0);
    let other = if buyer == a { cc } else { a };
    assert_eq!(claim_value(c, 9831, other, Faction::Hsd, Tier::Gen3).await.unwrap(), if other == a { before_a } else { 1.0 });
    // Without a voucher: refused.
    let check = economy::authorize_purchase(c, b, Faction::Hsd, &[19]).await.unwrap();
    assert_eq!(check.refused, [(19, Refusal::NoVoucher)]);

    // v2 expires again with nobody left: lapsed.
    let (_, _, exp2, _) = voucher_row(c, v2).await;
    let t = tick(c, exp2.unwrap(), None).await.unwrap();
    let (state2, h2b, _, passed2b) = voucher_row(c, v2).await;
    if t.lapsed == 1 {
        assert_eq!((state2.as_str(), h2b), ("lapsed", None));
    } else {
        // It went to the one of a/cc who had not held it yet.
        assert_eq!(passed2b.len(), 2);
        assert_eq!(state2, "open");
    }

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_time_of_death_and_capture() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;

    // Round 9832, turn 6 (strong Gen 2 released; HSD Garpike 24, Behemoth 21).
    let end = utc(2027, 3, 8, 6, 0);
    set_turn(c, 9832, 6, end).await;
    no_convoys(c, 9832, 6, end).await;
    // 4 active HSD pilots: limit 0.25 x 4 x 1.0 = 1.
    let pilots: Vec<Uuid> = (0..4).map(|_| uid()).collect();
    for (i, &p) in pilots.iter().enumerate() {
        battles(c, p, Faction::Hsd, 9832, 6, 2).await;
        set_claim(c, 9832, p, Faction::Hsd, Tier::Gen2Strong, 4.0 - i as f64).await;
    }
    let owner = pilots[0];
    let garpike = own(c, owner, Faction::Hsd, 24).await;
    let vitzh = own(c, owner, Faction::Hsd, 0).await;
    assert_eq!(in_circulation(c, 9832, Faction::Hsd, Tier::Gen2Strong).await.unwrap(), 1);

    // Destroyed Tuesday 14:23 -> back Wednesday 15:00; Gen 1 never.
    let destroyed = utc(2027, 3, 2, 14, 23);
    let n = vt_destroyed(c, owner, Faction::Hsd, &[(24, garpike as u32), (0, vitzh as u32)], destroyed, None).await.unwrap();
    assert_eq!(n, 2);
    let due: Vec<(i16, DateTime<Utc>, String)> =
        sqlx::query_as("SELECT \"type\", due_at, state FROM time_of_death WHERE \"serial\" = ANY($1)")
            .bind(vec![garpike, vitzh])
            .fetch_all(&mut *c)
            .await
            .unwrap();
    assert_eq!(due, [(24, utc(2027, 3, 3, 15, 0), "pending".to_owned())]);
    // Still in circulation while it is on its way back: no extra voucher.
    assert_eq!(in_circulation(c, 9832, Faction::Hsd, Tier::Gen2Strong).await.unwrap(), 1);
    // VtDel again (a repeated frame): nothing new.
    assert_eq!(vt_destroyed(c, owner, Faction::Hsd, &[(24, garpike as u32)], destroyed, None).await.unwrap(), 0);

    let t = tick(c, utc(2027, 3, 3, 14, 59), None).await.unwrap();
    assert_eq!((t.returned, t.issued), (0, 0));
    assert_eq!(t.next_due, Some(utc(2027, 3, 3, 15, 0)));
    let t = tick(c, utc(2027, 3, 3, 15, 0), None).await.unwrap();
    assert_eq!((t.returned, t.issued), (1, 1));
    // The voucher went to the highest claim: the owner who lost it (4.0).
    let held: Vec<(Uuid, String)> = sqlx::query_as("SELECT holder, source FROM voucher WHERE round = 9832 AND state = 'open'")
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(held, [(owner, "time_of_death".to_owned())]);

    // A destroyed strong Gen 2 that is captured before its return: no return.
    let behemoth = own(c, pilots[1], Faction::Hsd, 21).await;
    vt_destroyed(c, pilots[1], Faction::Hsd, &[(21, behemoth as u32)], utc(2027, 3, 3, 16, 0), None).await.unwrap();
    let captor = uid();
    let got = super::hangar::capture(c, captor, Faction::Prf, &[(21, behemoth as u32)], utc(2027, 3, 3, 16, 5), None).await.unwrap();
    assert_eq!(got, [(21, behemoth as u32)]);
    let st: String = sqlx::query_scalar("SELECT state FROM time_of_death WHERE \"serial\" = $1").bind(behemoth).fetch_one(&mut *c).await.unwrap();
    assert_eq!(st, "captured");
    let t = tick(c, utc(2027, 3, 4, 17, 0), None).await.unwrap();
    assert_eq!(t.returned, 0);
    // The captured VT counts on the captor's side now.
    assert_eq!(in_circulation(c, 9832, Faction::Prf, Tier::Gen2Strong).await.unwrap(), 1);
    // Destroyed again by its new owner: a new return, for PRF.
    vt_destroyed(c, captor, Faction::Prf, &[(21, behemoth as u32)], utc(2027, 3, 5, 9, 0), None).await.unwrap();
    let r: (String, Faction, DateTime<Utc>) =
        sqlx::query_as("SELECT state, faction, due_at FROM time_of_death WHERE \"serial\" = $1").bind(behemoth).fetch_one(&mut *c).await.unwrap();
    assert_eq!((r.0.as_str(), r.1 as u8, r.2), ("pending", Faction::Prf as u8, utc(2027, 3, 6, 9, 0)));

    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn db_convoys_secret_deterministic_and_turn_8_example() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;

    // Round 9833: turn 7 measures the underdog, turn 8 runs. 25 players,
    // 9 HSD / 6 PRF active, 10 idle (KONZEPT §3.3 example).
    let start7 = utc(2027, 3, 1, 6, 0);
    set_turn(c, 9833, 7, start7 + Duration::days(7)).await;
    let hsd: Vec<Uuid> = (0..9).map(|_| uid()).collect();
    let prf: Vec<Uuid> = (0..6).map(|_| uid()).collect();
    let _idle: Vec<Uuid> = (0..10).map(|_| uid()).collect();
    for &p in &hsd {
        battles(c, p, Faction::Hsd, 9833, 7, 2).await;
    }
    for &p in &prf {
        battles(c, p, Faction::Prf, 9833, 7, 2).await;
    }
    let r = takt::run_change(c, &CountingHooks::default(), None, start7 + Duration::days(7)).await.unwrap();
    assert!(matches!(r, takt::ChangeOutcome::Changed { to: (9833, 8), .. }), "{r:?}");
    assert_eq!(economy::underdog_factor(c, 9833, 8, Faction::Prf).await.unwrap(), 1.2);
    let start8 = start7 + Duration::days(7);
    let end8 = start8 + Duration::days(7);

    // The schedule of turn 8 was rolled by the change; rolling again gives the same.
    let sched: Vec<DateTime<Utc>> = sqlx::query_scalar("SELECT arrives_at FROM convoy WHERE round = 9833 AND turn = 8 ORDER BY n")
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert!((2..=3).contains(&sched.len()));
    assert_eq!(ensure_schedule(c, 9833, 8, start8, Duration::days(7)).await.unwrap(), sched);
    // Deterministic from the secret and the turn: the same times computed again.
    let secret: String = sqlx::query_scalar("SELECT secret FROM convoy_seed WHERE round = 9833").fetch_one(&mut *c).await.unwrap();
    assert_eq!(convoy_schedule(&turn_seed(&secret, 9833, 8), start8, Duration::days(7)), sched);
    // Secret until arrival: nothing listed, no seed published.
    assert!(arrived_convoys(c, 9833, 8).await.unwrap().is_empty());
    assert_eq!(published_turn_seed(c, 9833, 8, sched[0]).await.unwrap(), None);
    let t = tick(c, sched[0] - Duration::seconds(1), None).await.unwrap();
    assert_eq!((t.convoys, t.issued), (0, 0));
    assert_eq!(t.next_due, Some(sched[0]));
    assert!(arrived_convoys(c, 9833, 8).await.unwrap().is_empty());

    // The first convoy: every side and tier topped up to the limit of the example.
    // Turn 8 has no battles yet: active pilots of turn 7 count.
    for &p in hsd.iter().chain(prf.iter()) {
        let side = if hsd.contains(&p) { Faction::Hsd } else { Faction::Prf };
        set_claim(c, 9833, p, side, Tier::Gen2Strong, 1.0).await;
        set_claim(c, 9833, p, side, Tier::Gen3, 1.0).await;
    }
    let t = tick(c, sched[0], None).await.unwrap();
    assert_eq!(t.convoys, 1);
    let circ: Vec<(Faction, String, f64, i32, f64)> = sqlx::query_as(
        "SELECT faction, tier, \"limit\", active, carry FROM circulation WHERE round = 9833 ORDER BY faction, tier",
    )
    .fetch_all(&mut *c)
    .await
    .unwrap();
    let get = |f: Faction, tier: &str| circ.iter().find(|r| r.0 as u8 == f as u8 && r.1 == tier).map(|r| (d1(r.2), r.3, r.4)).unwrap();
    assert_eq!((get(Faction::Hsd, "gen2_strong").0, get(Faction::Prf, "gen2_strong").0), (2.7, 2.2));
    assert_eq!((get(Faction::Hsd, "gen3").0, get(Faction::Prf, "gen3").0), (1.4, 1.2));
    assert_eq!((get(Faction::Hsd, "gen2_strong").1, get(Faction::Prf, "gen3").1), (9, 6));
    // RB and JAR without active pilots: limit 0; RB has no Gen 3 at all.
    assert_eq!(get(Faction::Rb, "gen2_strong").0, 0.0);
    assert!(circ.iter().all(|r| !(r.0 as u8 == Faction::Rb as u8 && r.1 == "gen3")));
    let issued: Vec<(Faction, String, i64)> = sqlx::query_as(
        "SELECT faction, tier, count(*) FROM voucher WHERE round = 9833 GROUP BY faction, tier ORDER BY faction, tier",
    )
    .fetch_all(&mut *c)
    .await
    .unwrap();
    let n = |f: Faction, tier: &str| issued.iter().find(|r| r.0 as u8 == f as u8 && r.1 == tier).map(|r| r.2).unwrap_or(0);
    // floor(2.7) = 2, floor(2.16) = 2, floor(1.44) = 1, floor(1.152) = 1.
    assert_eq!(
        (n(Faction::Hsd, "gen2_strong"), n(Faction::Prf, "gen2_strong"), n(Faction::Hsd, "gen3"), n(Faction::Prf, "gen3")),
        (2, 2, 1, 1)
    );
    assert_eq!(t.issued, 6);
    // Arrived: listed now; the seed only after the turn.
    let arrived = arrived_convoys(c, 9833, 8).await.unwrap();
    assert_eq!(arrived, [(1, sched[0], 6)]);
    assert_eq!(published_turn_seed(c, 9833, 8, end8 - Duration::seconds(1)).await.unwrap(), None);
    let seed = published_turn_seed(c, 9833, 8, end8).await.unwrap().unwrap();
    assert_eq!(seed.len(), 64);

    // The second convoy: the fractions carried (0.7, 0.16, 0.44, 0.152) add up.
    let t = tick(c, sched[1], None).await.unwrap();
    assert_eq!(t.convoys, 1);
    // HSD strong: 2.7 + 0.7 - 2 = 1.4 -> 1 more; PRF strong 2.16 + 0.16 - 2 = 0.32 -> 0.
    assert_eq!(get_issued(c, 9833, Faction::Hsd, "gen2_strong").await, 3);
    assert_eq!(get_issued(c, 9833, Faction::Prf, "gen2_strong").await, 2);

    tx.rollback().await.unwrap();
}

async fn get_issued(c: &mut PgConnection, round: i16, f: Faction, tier: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM voucher WHERE round = $1 AND faction = $2 AND tier = $3")
        .bind(round)
        .bind(f)
        .bind(tier)
        .fetch_one(c)
        .await
        .unwrap()
}

/// One week (turn 8) in time-lapse, hour by hour: 25 players, 9 HSD / 6 PRF
/// active; pilots with a voucher buy (every second one lets it lapse), lose
/// a claim VT once a day, Time of Death brings it back.
#[tokio::test]
async fn db_week_time_lapse() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    clean(c).await;

    let start7 = utc(2027, 3, 1, 6, 0);
    set_turn(c, 9834, 7, start7 + Duration::days(7)).await;
    let hsd: Vec<Uuid> = (0..9).map(|_| uid()).collect();
    let prf: Vec<Uuid> = (0..6).map(|_| uid()).collect();
    let side_of = |p: Uuid| if hsd.contains(&p) { Faction::Hsd } else { Faction::Prf };
    let all: Vec<Uuid> = hsd.iter().chain(prf.iter()).copied().collect();
    for &p in &all {
        battles(c, p, side_of(p), 9834, 7, 3).await;
    }
    // A fixed secret: the same convoy times in every run.
    sqlx::query("INSERT INTO convoy_seed (round, secret) VALUES (9834, 'w830-week-time-lapse-fixed-secret-0001')")
        .execute(&mut *c)
        .await
        .unwrap();
    let hooks = CountingHooks::default();
    takt::run_change(c, &hooks, None, start7 + Duration::days(7)).await.unwrap();
    let start = start7 + Duration::days(7);
    let end = start + Duration::days(7);

    // Strong Gen 2 / Gen 3 model per side and tier.
    let model = |f: Faction, tier: Tier| match (f as u8, tier) {
        (1, Tier::Gen2Strong) => 24i16, // Garpike
        (1, Tier::Gen3) => 19,          // Regal Dress N
        (_, Tier::Gen2Strong) => 12,    // Prominence M3
        (_, Tier::Gen3) => 15,          // Quasar
    };
    let mut bought = 0u32;
    let mut destroyed = 0u32;
    let mut stats = Tick::default();
    let mut max_hold_hours = 0i64;
    for h in 0..=168i64 {
        let now = start + Duration::hours(h);
        // A battle a day for everybody (at 18:00).
        if h % 24 == 12 {
            for &p in &all {
                battles(c, p, side_of(p), 9834, 8, 1).await;
            }
        }
        let t = tick(c, now, None).await.unwrap();
        stats.issued += t.issued;
        stats.convoys += t.convoys;
        stats.returned += t.returned;
        stats.moved += t.moved;
        stats.lapsed += t.lapsed;
        stats.assigned += t.assigned;
        // Holders buy at once, except every second pilot (index odd) who waits it out.
        let held: Vec<(i64, Uuid, Faction, String, DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
            "SELECT voucher_id, holder, faction, tier, holder_since, expires_at FROM voucher
             WHERE round = 9834 AND state = 'open' AND holder IS NOT NULL ORDER BY voucher_id",
        )
        .fetch_all(&mut *c)
        .await
        .unwrap();
        for (_, p, f, tier, since, exp) in held {
            let hold = (exp - since).num_hours();
            assert!(hold <= 96 && (hold >= 72 || exp == end), "held {hold} h");
            max_hold_hours = max_hold_hours.max(hold);
            let idx = all.iter().position(|&q| q == p).unwrap();
            if idx % 2 == 0 {
                let tier = Tier::from_db(&tier).unwrap();
                let (status, got) = economy::buy(c, p, f, &[model(f, tier) as u16]).await.unwrap();
                assert_eq!((status, got.len()), (0, 1), "a voucher buys one VT");
                bought += 1;
                assert_eq!(claim_value(c, 9834, p, f, tier).await.unwrap(), 0.0, "a purchase sets the claim to 0");
            }
        }
        // Once a day (at 20:00) every owned claim VT is lost.
        if h % 24 == 14 {
            let lost: Vec<(Uuid, Faction, i16, i64)> = sqlx::query_as(
                "SELECT g.xuid, g.faction, g.\"type\", g.\"serial\" FROM garage g JOIN shop s USING (\"type\")
                 WHERE g.xuid = ANY($1) AND s.claim_tier IS NOT NULL",
            )
            .bind(&all)
            .fetch_all(&mut *c)
            .await
            .unwrap();
            for (p, f, ty, s) in lost {
                vt_destroyed(c, p, f, &[(ty as u16, s as u32)], now, None).await.unwrap();
                destroyed += 1;
            }
        }
        // Invariants every hour: one open voucher per pilot and tier, the
        // circulation never above the limit (+ the carried fraction).
        let dup: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT 1 FROM voucher WHERE round = 9834 AND state = 'open' AND holder IS NOT NULL
             GROUP BY faction, tier, holder HAVING count(*) > 1) x",
        )
        .fetch_one(&mut *c)
        .await
        .unwrap();
        assert_eq!(dup, 0);
        for f in [Faction::Hsd, Faction::Prf] {
            for tier in Tier::ALL {
                let lim: Option<f64> = sqlx::query_scalar("SELECT \"limit\" FROM circulation WHERE round = 9834 AND faction = $1 AND tier = $2")
                    .bind(f)
                    .bind(tier.as_db())
                    .fetch_optional(&mut *c)
                    .await
                    .unwrap();
                let circ = in_circulation(c, 9834, f, tier).await.unwrap();
                assert!(f64::from(circ) <= lim.unwrap_or(0.0) + 1.0, "{f} {tier:?}: {circ} over {lim:?} at hour {h}");
            }
        }
    }
    println!(
        "week: convoys {}, vouchers issued {}, Time of Death returns {}, moved on {}, lapsed {}, bought {bought}, destroyed {destroyed}, longest hold {max_hold_hours} h",
        stats.convoys, stats.issued, stats.returned, stats.moved, stats.lapsed
    );
    assert!((2..=3).contains(&stats.convoys));
    assert!(stats.returned >= 5, "daily turnover by Time of Death");
    assert!(stats.moved >= 1, "vouchers move on after 96 h");
    assert!(stats.issued > 7, "more pieces than the limit pass through a week");
    assert!((72..=96).contains(&max_hold_hours));
    // Nothing bought without a voucher: every claim VT has a used voucher.
    let used: i64 = sqlx::query_scalar("SELECT count(*) FROM voucher WHERE round = 9834 AND state = 'used'").fetch_one(&mut *c).await.unwrap();
    assert_eq!(used, i64::from(bought));

    // The turn change into round 9835: claims of turn 8 credited, the old
    // round's vouchers and returns closed by the next tick.
    let r = takt::run_change(c, &hooks, None, end).await.unwrap();
    assert!(matches!(r, takt::ChangeOutcome::Changed { to: (9835, 1), .. }), "{r:?}");
    let t = tick(c, end + Duration::minutes(1), None).await.unwrap();
    assert_eq!(t.issued, 0, "no claim tier in turn 1");
    let open: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM voucher WHERE round = 9834 AND state = 'open')
              + (SELECT count(*) FROM time_of_death WHERE round = 9834 AND state = 'pending')",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(open, 0);

    tx.rollback().await.unwrap();
}
