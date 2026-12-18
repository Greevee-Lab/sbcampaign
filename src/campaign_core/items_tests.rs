// SPDX-License-Identifier: AGPL-3.0-only
//! W924 (K22, #269): item drops rolled by the server and the item account.
//! Pure: configuration, roll, pool, pick, tier, counters. Database: the roll
//! per pilot and key at the mission end (W932 M1: newest claim only, minimum
//! claim age, one open roll per pilot, same answer again while open, no roll
//! for a settled key or another turn), the settlement (win confirmed, loss/unpaired/no report
//! refused, account raised once), the save check (waits for the battle,
//! corrects above the account in `enforce`, only audits in `observe`,
//! lowers the account), new and deleted pilots.

use crate::campaign_core::{
    battle,
    battle_tests::{own_round, pl, stats},
    checks::{Mode, Modes, ServerChecks},
    checks_tests::{audits, sortie},
    items::{self, ItemDrops, RollOutcome, SaveCheck, ITEM_COUNT, ITEM_OFFSET},
    tests::test_pool,
};
use crate::client::Faction;
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

fn parse(s: &str) -> Result<ItemDrops, String> {
    ItemDrops::from_toml(&s.parse::<toml::Table>().unwrap())
}

/// A small made-up table (not the game's): item 0 from turn 1 weight 3,
/// item 1 from turn 1 weight 1, item 5 from turn 4, item 7 from tier 9.
fn table(mode: Mode, chance: u16) -> ItemDrops {
    ItemDrops { enabled: true, mode, chance, items: vec![(0, 3, 1), (1, 1, 1), (5, 2, 4), (7, 1, 9)] }
}

#[test]
fn w924_config() {
    assert_eq!(parse("").unwrap(), ItemDrops::default());
    assert!(!parse("").unwrap().enabled);
    let c = parse("[item_drops]\nitems = { \"3\" = [200, 1], \"0\" = [100, 4] }").unwrap();
    assert!(c.enabled);
    assert_eq!(c.mode, Mode::Observe, "default observe");
    assert_eq!(c.chance, items::CHANCE_GAME, "default: the game's 9 of 256");
    assert_eq!(c.items, vec![(0, 100, 4), (3, 200, 1)], "sorted by item");
    let c = parse("[item_drops]\nmode = \"enforce\"\nchance = 256\nitems = { \"29\" = [1, 9] }").unwrap();
    assert_eq!((c.mode, c.chance), (Mode::Enforce, 256));
    for bad in [
        "[item_drops]\nitems = {}",
        "[item_drops]",
        "[item_drops]\nmode = \"on\"\nitems = { \"0\" = [1, 1] }",
        "[item_drops]\nchance = 257\nitems = { \"0\" = [1, 1] }",
        "[item_drops]\nchance = -1\nitems = { \"0\" = [1, 1] }",
        "[item_drops]\nitems = { \"30\" = [1, 1] }",
        "[item_drops]\nitems = { \"x\" = [1, 1] }",
        "[item_drops]\nitems = { \"0\" = [0, 1] }",
        "[item_drops]\nitems = { \"0\" = [1, 0] }",
        "[item_drops]\nitems = { \"0\" = [1, 10] }",
        "[item_drops]\nitems = { \"0\" = [1] }",
        "[item_drops]\nitem = { \"0\" = [1, 1] }",
        "item_drops = 1",
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
    // Part of the server checks (one configuration read at start).
    let sc = ServerChecks::from_toml(&"[item_drops]\nitems = { \"0\" = [1, 1] }".parse::<toml::Table>().unwrap()).unwrap();
    assert!(sc.items.enabled);
}

#[test]
fn w924_roll_pool_pick_tier() {
    let c = table(Mode::Enforce, items::CHANCE_GAME);
    // The game: (rand() & 0xFF) <= 8, 9 of 256.
    assert_eq!((0..=255u8).filter(|&b| c.hits(b)).count(), 9);
    assert!(c.hits(8) && !c.hits(9));
    assert_eq!((0..=255u8).filter(|&b| table(Mode::Off, 256).hits(b)).count(), 256);
    assert_eq!((0..=255u8).filter(|&b| table(Mode::Off, 0).hits(b)).count(), 0);
    // Pool by tier, pick by weight in index order.
    assert_eq!(c.pool(1).collect::<Vec<_>>(), vec![(0, 3), (1, 1)]);
    assert_eq!(c.pool(4).count(), 3);
    assert_eq!(c.pool(9).count(), 4);
    assert_eq!(c.pool(0).count(), 0);
    assert_eq!(c.pick(0, 5), None, "empty pool");
    assert_eq!((0..4).map(|r| c.pick(1, r)).collect::<Vec<_>>(), vec![Some(0), Some(0), Some(0), Some(1)]);
    assert_eq!(c.pick(1, 4), Some(0), "modulo the weight sum");
    // Tier 4: weights 3, 1, 2 (sum 6).
    assert_eq!((0..6).map(|r| c.pick(4, r).unwrap()).collect::<Vec<_>>(), vec![0, 0, 0, 1, 5, 5]);
    assert_eq!(c.pick(9, 6), Some(7));
    assert_eq!(c.pick(9, u32::MAX), c.pick(9, u32::MAX % 7));
    // Tier = turn; the last turn of a round 9 (decision §7.2).
    assert_eq!((1..=8).map(items::tier_of).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6, 7, 9]);
    assert_eq!(items::tier_of(0), 0);
}

#[test]
fn w924_counters() {
    let mut p = vec![0u8; 1816];
    p[ITEM_OFFSET] = 2;
    p[ITEM_OFFSET + 29] = 99;
    p[ITEM_OFFSET - 1] = 7;
    p[ITEM_OFFSET + 30] = 7;
    let it = items::items_of(&p).unwrap();
    assert_eq!((it[0], it[1], it[29]), (2, 0, 99));
    assert_eq!(items::items_of(&p[..ITEM_OFFSET + 29]), None);
    let mut want = [0i16; ITEM_COUNT];
    want[3] = 150;
    want[4] = -2;
    items::set_items(&mut p, &want);
    assert_eq!((p[ITEM_OFFSET + 3], p[ITEM_OFFSET + 4], p[ITEM_OFFSET]), (99, 0, 0), "clamped 0..=99");
    assert_eq!((p[ITEM_OFFSET - 1], p[ITEM_OFFSET + 30]), (7, 7), "neighbours untouched");
    let allowed = [1i16; ITEM_COUNT];
    let mut rep = [0i16; ITEM_COUNT];
    rep[2] = 3;
    rep[9] = 1;
    assert_eq!(items::over(&rep, &allowed), vec![(2, 3, 1)]);
}

// ---- Database ----------------------------------------------------------------

fn future() -> DateTime<Utc> {
    Utc::now() + Duration::days(2)
}

/// A lobby key of this test (random, never the shared test key).
fn key() -> [u8; 16] {
    let mut k = [0u8; 16];
    crate::campaign_core::public::random_bytes(&mut k).unwrap();
    k
}

async fn claim(pool: &PgPool, player: Uuid, key: &[u8; 16], at: DateTime<Utc>) {
    sqlx::query("INSERT INTO lobby_key_claim (player_id, lobby_key, at) VALUES ($1, $2, $3)")
        .bind(player)
        .bind(key.to_vec())
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
}

/// The pilot claims a key again (`record_lobby_key` refreshes the time).
async fn reclaim(pool: &PgPool, player: Uuid, key: &[u8; 16], at: DateTime<Utc>) {
    sqlx::query(
        "INSERT INTO lobby_key_claim (player_id, lobby_key, at) VALUES ($1, $2, $3)
         ON CONFLICT (player_id, lobby_key) DO UPDATE SET at = excluded.at",
    )
    .bind(player)
    .bind(key.to_vec())
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
}

/// Roll with a fixed random sequence.
async fn roll(pool: &PgPool, c: &ItemDrops, player: Uuid, key: &[u8; 16], now: DateTime<Utc>, rt: (i16, i16), seq: &[u32]) -> RollOutcome {
    let mut seq = seq.to_vec().into_iter();
    let mut r = move || Ok(seq.next().unwrap_or(0));
    let mut tx = pool.begin().await.unwrap();
    let o = items::roll_at(&mut tx, c, player, key, now, rt, &mut r).await.unwrap();
    tx.commit().await.unwrap();
    o
}

/// A user report under `key`, assigned to its battle like the gateway.
async fn report(pool: &PgPool, rtm: (i16, i16, i16), player: Uuid, faction: &str, won: bool, at: DateTime<Utc>, key: &[u8; 16]) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at, applied_at, lobby_key)
         VALUES ($1, $1, 'user_points', $2, $3, $4, $5::faction, $6, $7, $7, $8) RETURNING result_id",
    )
    .bind(player)
    .bind(rtm.0)
    .bind(rtm.1)
    .bind(rtm.2)
    .bind(faction)
    .bind(stats(won, 1, 0))
    .bind(at)
    .bind(key.to_vec())
    .fetch_one(pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    battle::assign(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    id
}

fn checks(mode: Mode) -> ServerChecks {
    ServerChecks { paired_results: true, modes: Modes::all(Mode::Off), items: table(mode, 256), ..Default::default() }
}

fn pilot(items: &[(usize, u8)]) -> Vec<u8> {
    let mut p = vec![0u8; 1816];
    for &(i, n) in items {
        p[ITEM_OFFSET + i] = n;
    }
    p
}

async fn account(pool: &PgPool, player: Uuid, faction: &str, p: &[u8]) {
    sqlx::query("INSERT INTO accounts (xuid, faction, pilot) VALUES ($1, $2::faction, $3) ON CONFLICT (xuid) DO UPDATE SET pilot = excluded.pilot")
        .bind(player)
        .bind(faction)
        .bind(p.to_vec())
        .execute(pool)
        .await
        .unwrap();
}

/// Save like SetUserInfo: store, then check.
async fn save(pool: &PgPool, c: &ItemDrops, player: Uuid, p: &[u8], now: DateTime<Utc>) -> SaveCheck {
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(player).bind(p.to_vec()).execute(pool).await.unwrap();
    items::check_save(pool, c, player, p, now).await.unwrap()
}

async fn stored(pool: &PgPool, player: Uuid) -> [i16; ITEM_COUNT] {
    let p: Vec<u8> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1").bind(player).fetch_one(pool).await.unwrap();
    items::items_of(&p).unwrap()
}

async fn acct(pool: &PgPool, player: Uuid) -> [i16; ITEM_COUNT] {
    items::account_items(pool, player).await.unwrap().unwrap_or([0; ITEM_COUNT])
}

async fn drop_state(pool: &PgPool, player: Uuid, key: &[u8; 16]) -> (String, Option<String>, i16) {
    sqlx::query_as("SELECT state, reason, item FROM item_drop WHERE player_id = $1 AND lobby_key = $2")
        .bind(player)
        .bind(key.to_vec())
        .fetch_one(pool)
        .await
        .unwrap()
}

/// W932 M1: one roll per pilot and key at the mission end. Refused: no or
/// not the newest claim, a claim younger than the minimum, another open roll
/// of the pilot, the pilot's own roll in another turn. The hit belongs to
/// the pilot: a second pilot of the key rolls for himself.
#[tokio::test]
async fn db_w924_roll_per_pilot() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (a, b, x) = (pl(round, 1), pl(round, 2), pl(round, 3));
    let c = table(Mode::Enforce, 256);
    let miss = table(Mode::Enforce, 0);
    let (k1, k2) = (key(), key());
    use items::RollRefusal::*;

    // Without a claim, with an older key, with a claim older than the sortie window: refused.
    assert_eq!(roll(&pool, &c, a, &k1, t0, (round, 3), &[0, 0]).await, RollOutcome::Refused(NotClaimed));
    claim(&pool, a, &k1, s(-300)).await;
    claim(&pool, a, &k2, s(-200)).await;
    assert_eq!(roll(&pool, &c, a, &k1, t0, (round, 3), &[0, 0]).await, RollOutcome::Refused(NotClaimed), "only the newest key");
    claim(&pool, x, &k2, t0 - Duration::minutes(i64::from(crate::core_api::gateway::SORTIE_WINDOW_MINUTES) + 1)).await;
    assert_eq!(roll(&pool, &c, x, &k2, t0, (round, 3), &[0, 0]).await, RollOutcome::Refused(NotClaimed));
    // Right after the claim (before the mission could have ended): refused, nothing stored.
    claim(&pool, b, &k2, s(-30)).await;
    assert_eq!(roll(&pool, &c, b, &k2, t0, (round, 3), &[0, 0]).await, RollOutcome::Refused(TooEarly));
    assert_eq!(roll(&pool, &c, b, &k2, s(-30 + items::ROLL_MIN_CLAIM_AGE_SECS - 1), (round, 3), &[0, 0]).await, RollOutcome::Refused(TooEarly));

    // A hit (chance 256): random 3 picks item 1 in tier 3 (weights 3, 1).
    let first = roll(&pool, &c, a, &k2, t0, (round, 3), &[0, 3]).await;
    assert_eq!(first, RollOutcome::Rolled { item: Some(1), tier: 3 });
    // Asking again while it is open: the stored answer, whatever the random source says.
    assert_eq!(roll(&pool, &miss, a, &k2, s(5), (round, 3), &[255, 0]).await, first);
    // ... but not in another turn (a stored roll of turn 3 never counts in turn 4).
    assert_eq!(roll(&pool, &c, a, &k2, s(6), (round, 4), &[0, 0]).await, RollOutcome::Refused(Stale));
    // The hit belongs to the pilot: the second pilot of the key rolls his own (a miss).
    assert_eq!(roll(&pool, &miss, b, &k2, s(40), (round, 3), &[0, 0]).await, RollOutcome::Rolled { item: None, tier: 3 });
    assert_eq!(roll(&pool, &c, b, &k2, s(41), (round, 3), &[0, 0]).await, RollOutcome::Rolled { item: None, tier: 3 }, "his miss stands");

    // One open roll per pilot: a new key does not give A a new roll ...
    let k3 = key();
    claim(&pool, a, &k3, s(60)).await;
    assert_eq!(roll(&pool, &c, a, &k3, s(200), (round, 3), &[0, 0]).await, RollOutcome::Refused(OpenRoll));
    // ... until his roll expired (its battle never formed): then the old key is closed for good.
    let late = s(items::ROLL_OPEN_SECS + 1);
    assert_eq!(roll(&pool, &miss, a, &k3, late, (round, 8), &[0]).await, RollOutcome::Rolled { item: None, tier: 9 });
    reclaim(&pool, a, &k2, late).await;
    assert_eq!(roll(&pool, &c, a, &k2, late + Duration::seconds(120), (round, 8), &[0, 0]).await, RollOutcome::Refused(Settled));

    // Turn 0 (no turn yet) and without [item_drops]: nothing.
    let k4 = key();
    claim(&pool, x, &k4, s(-100)).await;
    assert_eq!(roll(&pool, &c, x, &k4, t0, (round, 0), &[0, 0]).await, RollOutcome::Unavailable);
    assert_eq!(roll(&pool, &ItemDrops::default(), x, &k4, t0, (round, 1), &[0, 0]).await, RollOutcome::Unavailable);
    let drops: i64 = sqlx::query_scalar("SELECT count(*) FROM item_drop WHERE player_id IN ($1, $2, $3)")
        .bind(a)
        .bind(b)
        .bind(x)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(drops, 1, "only A's hit");
}

/// The full path: roll, win, save before the result (waits), settlement
/// confirms the winner's drop and refuses the loser's; the loser's save with
/// the item (a changed client) is corrected.
#[tokio::test]
async fn db_w924_settlement_and_save() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (w, l) = (pl(round, 11), pl(round, 12));
    let c = checks(Mode::Enforce);
    let k = key();
    account(&pool, w, "hsd", &pilot(&[])).await;
    account(&pool, l, "prf", &pilot(&[])).await;
    let mut sorties = Vec::new();
    for p in [w, l] {
        claim(&pool, p, &k, s(-100)).await;
        sorties.push(sortie(&pool, p, if p == w { "hsd" } else { "prf" }, &[0], s(1)).await);
    }
    assert_eq!(roll(&pool, &c.items, w, &k, s(2), (round, 2), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });
    assert_eq!(roll(&pool, &c.items, l, &k, s(2), (round, 2), &[0, 3]).await, RollOutcome::Rolled { item: Some(1), tier: 2 });

    // Both save before their result (like the game): the check waits.
    assert_eq!(save(&pool, &c.items, w, &pilot(&[(0, 1)]), s(60)).await, SaveCheck::Pending);
    assert_eq!(save(&pool, &c.items, l, &pilot(&[(1, 1)]), s(60)).await, SaveCheck::Pending);
    // The gateway links each sortie to the pilot's result.
    for (sortie, result) in sorties.into_iter().zip([
        report(&pool, (round, 2, 1), w, "hsd", true, s(61), &k).await,
        report(&pool, (round, 2, 1), l, "prf", false, s(62), &k).await,
    ]) {
        sqlx::query("UPDATE battle_vt SET result_id = $2 WHERE battle_vt_id = $1").bind(sortie).bind(result).execute(&pool).await.unwrap();
    }
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();

    assert_eq!(drop_state(&pool, w, &k).await, ("confirmed".into(), None, 0));
    assert_eq!(drop_state(&pool, l, &k).await, ("refused".into(), Some("not_won".into()), 1));
    assert_eq!(acct(&pool, w).await[0], 1);
    assert_eq!(stored(&pool, w).await[0], 1, "the winner keeps his item");
    assert_eq!(stored(&pool, l).await[1], 0, "the loser's item is taken back (enforce)");
    assert_eq!(audits(&pool, l, "item_over_account").await, 1);
    assert_eq!(audits(&pool, w, "item_over_account").await, 0);

    // A second settlement does nothing more (the drop is no longer 'rolled').
    battle::settle_due_in(&pool, &c, s(500), Some(round)).await.unwrap();
    assert_eq!(acct(&pool, w).await[0], 1);

    // Later saves: one more than the account is corrected, less lowers it.
    assert_eq!(save(&pool, &c.items, w, &pilot(&[(0, 2)]), s(600)).await, SaveCheck::Over(vec![(0, 2, 1)]));
    assert_eq!(stored(&pool, w).await[0], 1);
    assert_eq!(save(&pool, &c.items, w, &pilot(&[]), s(700)).await, SaveCheck::Ok);
    assert_eq!(acct(&pool, w).await[0], 0, "used or lost: the account follows the save down");
    assert_eq!(save(&pool, &c.items, w, &pilot(&[(0, 1)]), s(800)).await, SaveCheck::Over(vec![(0, 1, 0)]));
}

/// Unpaired (only one side reported), no report, draw: refused; observe only
/// audits; new and deleted pilots start at 0.
#[tokio::test]
async fn db_w924_refusals_observe_new_pilot() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (a, b, q) = (pl(round, 21), pl(round, 22), pl(round, 23));
    let c = checks(Mode::Observe);
    account(&pool, a, "hsd", &pilot(&[])).await;
    account(&pool, b, "hsd", &pilot(&[])).await;
    // Unpaired: a wins alone (the opponent left); b asked but never reported.
    let k = key();
    claim(&pool, a, &k, s(-100)).await;
    claim(&pool, b, &k, s(-100)).await;
    roll(&pool, &c.items, a, &k, s(1), (round, 1), &[0, 0]).await;
    roll(&pool, &c.items, b, &k, s(1), (round, 1), &[0, 0]).await;
    report(&pool, (round, 1, 1), a, "hsd", true, s(10), &k).await;
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();
    assert_eq!(drop_state(&pool, a, &k).await.1.as_deref(), Some("not_scored"));
    assert_eq!(drop_state(&pool, b, &k).await.1.as_deref(), Some("no_report"));
    // Observe: the save above the account is audited, not corrected.
    assert_eq!(save(&pool, &c.items, a, &pilot(&[(0, 1)]), s(500)).await, SaveCheck::Over(vec![(0, 1, 0)]));
    assert_eq!(stored(&pool, a).await[0], 1);
    assert_eq!(audits(&pool, a, "item_over_account").await, 1);
    // Draw: nobody won.
    let k2 = key();
    account(&pool, q, "prf", &pilot(&[])).await;
    for p in [a, q] {
        claim(&pool, p, &k2, s(500)).await;
        roll(&pool, &c.items, p, &k2, s(601), (round, 1), &[0, 0]).await;
    }
    report(&pool, (round, 1, 2), a, "hsd", false, s(610), &k2).await;
    report(&pool, (round, 1, 2), q, "prf", false, s(611), &k2).await;
    battle::settle_due_in(&pool, &c, s(1000), Some(round)).await.unwrap();
    assert_eq!(drop_state(&pool, a, &k2).await.1.as_deref(), Some("not_won"));
    assert_eq!(drop_state(&pool, q, &k2).await.1.as_deref(), Some("not_won"));

    // New pilot: items in the record are audited; enforce sets them to 0.
    let mut data = [0u8; crate::command::PILOT_DATA_LENGTH as usize];
    data[ITEM_OFFSET + 4] = 99;
    let kept = items::check_new_pilot(&pool, &c.items, b, Faction::Hsd, data).await.unwrap();
    assert_eq!(kept[ITEM_OFFSET + 4], 99, "observe keeps the record");
    assert_eq!(audits(&pool, b, "item_new_pilot").await, 1);
    let fixed = items::check_new_pilot(&pool, &checks(Mode::Enforce).items, b, Faction::Hsd, data).await.unwrap();
    assert_eq!(fixed[ITEM_OFFSET + 4], 0, "enforce: no items for a new pilot");
    // Deleted pilot (death): account 0, open drops refused.
    let k3 = key();
    claim(&pool, q, &k3, s(1900)).await;
    roll(&pool, &c.items, q, &k3, s(2001), (round, 1), &[0, 0]).await;
    items::pilot_deleted(&pool, &c.items, q, s(2002)).await.unwrap();
    assert_eq!(acct(&pool, q).await, [0; ITEM_COUNT]);
    assert_eq!(drop_state(&pool, q, &k3).await.1.as_deref(), Some("pilot_deleted"));
}

// ---- I6: trade --------------------------------------------------------------

#[test]
fn w924_handed_over() {
    let z = [0i16; ITEM_COUNT];
    let mut b0 = z;
    b0[2] = 3;
    b0[7] = 1;
    let mut a0 = b0;
    a0[2] = 1; // gives 2 of item 2
    a0[9] = 1; // gains item 9 that nobody gave
    let mut a1 = z;
    a1[2] = 2;
    a1[7] = 1; // gains item 7, the giver kept it: no hand-over
    let m = items::handed_over([&b0, &z], [&a0, &a1]);
    assert_eq!(m, vec![(0, 2, 2)]);
    // Gave 2, the other side shows only 1 more: only 1 counts as handed over.
    let mut a1 = z;
    a1[2] = 1;
    assert_eq!(items::handed_over([&b0, &z], [&a0, &a1]), vec![(0, 2, 1)]);
    // The other direction.
    assert_eq!(items::handed_over([&z, &b0], [&a1, &a0]), vec![(1, 2, 1)]);
}

async fn set_acct(pool: &PgPool, player: Uuid, it: &[(usize, i16)]) {
    let mut v = vec![0i16; ITEM_COUNT];
    for &(i, n) in it {
        v[i] = n;
    }
    sqlx::query("INSERT INTO item_account (player_id, items) VALUES ($1, $2) ON CONFLICT (player_id) DO UPDATE SET items = excluded.items")
        .bind(player)
        .bind(v)
        .execute(pool)
        .await
        .unwrap();
}

/// TradeUserInfo like `command::trade_user_info`: both locks, store both
/// records, move the items; a refusal stores nothing.
async fn trade(pool: &PgPool, c: &ItemDrops, same_side: bool, a: (Uuid, &[u8]), b: (Uuid, &[u8]), now: DateTime<Utc>) -> Result<(), &'static str> {
    let mut tx = pool.begin().await.unwrap();
    let mut both = [a.0, b.0];
    both.sort();
    for p in both {
        crate::campaign_core::hangar::lock_pilot(&mut tx, p).await.unwrap();
    }
    let mut befores = Vec::new();
    for (p, rec) in [a, b] {
        let before: Vec<u8> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1 FOR UPDATE").bind(p).fetch_one(&mut *tx).await.unwrap();
        befores.push(before);
        sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(p).bind(rec.to_vec()).execute(&mut *tx).await.unwrap();
    }
    let r = items::credit_trade(
        &mut tx,
        c,
        same_side,
        [
            items::TradeParty { player: a.0, before: Some(&befores[0]), after: a.1 },
            items::TradeParty { player: b.0, before: Some(&befores[1]), after: b.1 },
        ],
        now,
    )
    .await
    .unwrap();
    match r {
        Ok(()) => {
            tx.commit().await.unwrap();
            Ok(())
        }
        Err(refused) => {
            drop(tx);
            refused.audit(pool, c).await.unwrap();
            Err(refused.wire())
        }
    }
}

async fn trades(pool: &PgPool, giver: Uuid) -> Vec<(String, Option<String>, i16, i16)> {
    sqlx::query_as("SELECT state, reason, item, amount FROM item_trade WHERE giver_id = $1 ORDER BY trade_id")
        .bind(giver)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Same side: the hand-over moves on the accounts, once; another side or
/// items the giver does not hold: refused in enforce (nothing stored),
/// audited in observe; a gain nobody gave is corrected.
#[tokio::test]
async fn db_w924_trade_items() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (a, b, x) = (pl(round, 31), pl(round, 32), pl(round, 33));
    let c = checks(Mode::Enforce).items;
    account(&pool, a, "hsd", &pilot(&[(0, 2)])).await;
    account(&pool, b, "hsd", &pilot(&[])).await;
    account(&pool, x, "prf", &pilot(&[])).await;
    set_acct(&pool, a, &[(0, 2)]).await;

    // A gives B one item 0: moved on both accounts and stored.
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[(0, 1)])), (b, &pilot(&[(0, 1)])), s(0)).await, Ok(()));
    assert_eq!((acct(&pool, a).await[0], acct(&pool, b).await[0]), (1, 1));
    assert_eq!(stored(&pool, b).await[0], 1);
    assert_eq!(trades(&pool, a).await, vec![("applied".into(), None, 0, 1)]);
    assert_eq!(audits(&pool, b, "item_trade").await, 1);
    // The same records again (a repeated command): nothing changes hands twice.
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[(0, 1)])), (b, &pilot(&[(0, 1)])), s(5)).await, Ok(()));
    assert_eq!((acct(&pool, a).await[0], acct(&pool, b).await[0]), (1, 1));
    assert_eq!(trades(&pool, a).await.len(), 1);
    // B gives it back.
    assert_eq!(trade(&pool, &c, true, (b, &pilot(&[])), (a, &pilot(&[(0, 2)])), s(10)).await, Ok(()));
    assert_eq!((acct(&pool, a).await[0], acct(&pool, b).await[0]), (2, 0));

    // Another side: refused, nothing stored.
    assert_eq!(trade(&pool, &c, false, (a, &pilot(&[(0, 1)])), (x, &pilot(&[(0, 1)])), s(20)).await, Err("item_other_side"));
    assert_eq!((stored(&pool, a).await[0], stored(&pool, x).await[0]), (2, 0));
    assert_eq!(acct(&pool, a).await[0], 2);
    assert_eq!(audits(&pool, a, "item_trade_refused").await, 1);
    // Item 1 is in A's record but not in his account (an old record): refused.
    account(&pool, a, "hsd", &pilot(&[(0, 2), (1, 2)])).await;
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[(0, 2), (1, 1)])), (b, &pilot(&[(1, 1)])), s(30)).await, Err("item_not_owned"));
    assert_eq!(stored(&pool, b).await[1], 0);
    // A gain nobody gave (B shows item 4 out of nothing): B is corrected.
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[(0, 1), (1, 2)])), (b, &pilot(&[(0, 1), (4, 1)])), s(40)).await, Ok(()));
    assert_eq!(stored(&pool, b).await[4], 0, "enforce: no item out of nothing");
    assert_eq!(stored(&pool, b).await[0], 1);
    assert_eq!(audits(&pool, b, "item_over_account").await, 1);

    // Observe: another side is audited, the trade goes through, nothing moves
    // on the accounts and the receiver's record above his account is kept.
    let o = checks(Mode::Observe).items;
    assert_eq!(trade(&pool, &o, false, (a, &pilot(&[(1, 2)])), (x, &pilot(&[(0, 1)])), s(50)).await, Ok(()));
    assert_eq!(stored(&pool, x).await[0], 1);
    assert_eq!((acct(&pool, a).await[0], acct(&pool, x).await[0]), (0, 0));
    assert_eq!(audits(&pool, x, "item_over_account").await, 1);
}

/// An item from a drop of a battle not settled yet (the debriefing trade
/// right after the battle) waits and moves with the confirmed drop; a
/// refused drop refuses the hand-over and the receiver's item is corrected.
#[tokio::test]
async fn db_w924_trade_waits_for_drop() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (w, mate, l) = (pl(round, 41), pl(round, 42), pl(round, 43));
    let c = checks(Mode::Enforce);
    account(&pool, w, "hsd", &pilot(&[])).await;
    account(&pool, mate, "hsd", &pilot(&[])).await;
    account(&pool, l, "prf", &pilot(&[])).await;

    // Battle 1: W wins and gets item 0, hands it to his mate in the debriefing.
    let k = key();
    let mut sorties = Vec::new();
    for (p, f) in [(w, "hsd"), (l, "prf")] {
        claim(&pool, p, &k, s(-100)).await;
        sorties.push(sortie(&pool, p, f, &[0], s(1)).await);
    }
    assert_eq!(roll(&pool, &c.items, w, &k, s(2), (round, 2), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });
    assert_eq!(save(&pool, &c.items, w, &pilot(&[(0, 1)]), s(60)).await, SaveCheck::Pending);
    assert_eq!(trade(&pool, &c.items, true, (w, &pilot(&[])), (mate, &pilot(&[(0, 1)])), s(70)).await, Ok(()));
    assert_eq!(trades(&pool, w).await, vec![("pending".into(), None, 0, 1)]);
    assert_eq!(save(&pool, &c.items, mate, &pilot(&[(0, 1)]), s(80)).await, SaveCheck::Ok, "the waiting item is allowed");
    // Only that amount of that item: anything else in the mate's save is corrected at once.
    assert_eq!(save(&pool, &c.items, mate, &pilot(&[(0, 2), (3, 1)]), s(81)).await, SaveCheck::Over(vec![(0, 2, 1), (3, 1, 0)]));
    assert_eq!((stored(&pool, mate).await[0], stored(&pool, mate).await[3]), (1, 0));
    // A second hand-over of the same drop: not covered, refused.
    assert_eq!(trade(&pool, &c.items, true, (w, &pilot(&[])), (l, &pilot(&[(0, 1)])), s(85)).await, Ok(()), "W gives nothing new");
    for (sortie, result) in sorties.into_iter().zip([
        report(&pool, (round, 2, 1), w, "hsd", true, s(90), &k).await,
        report(&pool, (round, 2, 1), l, "prf", false, s(91), &k).await,
    ]) {
        sqlx::query("UPDATE battle_vt SET result_id = $2 WHERE battle_vt_id = $1").bind(sortie).bind(result).execute(&pool).await.unwrap();
    }
    battle::settle_due_in(&pool, &c, s(400), Some(round)).await.unwrap();
    assert_eq!(drop_state(&pool, w, &k).await.0, "confirmed");
    assert_eq!(trades(&pool, w).await, vec![("applied".into(), None, 0, 1)]);
    assert_eq!((acct(&pool, w).await[0], acct(&pool, mate).await[0]), (0, 1));
    assert_eq!(save(&pool, &c.items, mate, &pilot(&[(0, 1)]), s(500)).await, SaveCheck::Ok, "the mate keeps the item");
    assert_eq!(stored(&pool, mate).await[0], 1);

    // Battle 2: W's drop is refused (no win reported): the hand-over is
    // refused, the mate's item taken back at his next save.
    let k2 = key();
    let mut sorties = Vec::new();
    for (p, f) in [(w, "hsd"), (l, "prf")] {
        claim(&pool, p, &k2, s(900)).await;
        sorties.push(sortie(&pool, p, f, &[0], s(1001)).await);
    }
    assert_eq!(roll(&pool, &c.items, w, &k2, s(1002), (round, 2), &[0, 3]).await, RollOutcome::Rolled { item: Some(1), tier: 2 });
    assert_eq!(save(&pool, &c.items, w, &pilot(&[(1, 1)]), s(1060)).await, SaveCheck::Pending);
    assert_eq!(trade(&pool, &c.items, true, (w, &pilot(&[])), (mate, &pilot(&[(0, 1), (1, 1)])), s(1070)).await, Ok(()));
    assert_eq!(trades(&pool, w).await[1], ("pending".into(), None, 1, 1));
    for (sortie, result) in sorties.into_iter().zip([
        report(&pool, (round, 2, 2), w, "hsd", false, s(1090), &k2).await,
        report(&pool, (round, 2, 2), l, "prf", true, s(1091), &k2).await,
    ]) {
        sqlx::query("UPDATE battle_vt SET result_id = $2 WHERE battle_vt_id = $1").bind(sortie).bind(result).execute(&pool).await.unwrap();
    }
    battle::settle_due_in(&pool, &c, s(1400), Some(round)).await.unwrap();
    assert_eq!(drop_state(&pool, w, &k2).await.1.as_deref(), Some("not_won"));
    assert_eq!(trades(&pool, w).await[1], ("refused".into(), Some("drop_refused".into()), 1, 1));
    assert_eq!(save(&pool, &c.items, mate, &pilot(&[(0, 1), (1, 1)]), s(1500)).await, SaveCheck::Over(vec![(1, 1, 0)]));
    assert_eq!(stored(&pool, mate).await[1], 0);

    // A trade that waits on a drop whose battle never settles is resolved
    // once the drop can no longer be confirmed (at the next save).
    let k3 = key();
    claim(&pool, w, &k3, s(1900)).await;
    sortie(&pool, w, "hsd", &[0], s(2001)).await;
    roll(&pool, &c.items, w, &k3, s(2001), (round, 2), &[0, 0]).await;
    assert_eq!(save(&pool, &c.items, w, &pilot(&[(0, 1)]), s(2005)).await, SaveCheck::Pending);
    assert_eq!(trade(&pool, &c.items, true, (w, &pilot(&[])), (mate, &pilot(&[(0, 2)])), s(2010)).await, Ok(()));
    assert_eq!(save(&pool, &c.items, mate, &pilot(&[(0, 2)]), s(2020)).await, SaveCheck::Ok);
    let late = s(2001) + Duration::minutes(i64::from(crate::core_api::gateway::SORTIE_WINDOW_MINUTES) + 10);
    assert_eq!(save(&pool, &c.items, mate, &pilot(&[(0, 2)]), late).await, SaveCheck::Over(vec![(0, 2, 1)]));
    assert_eq!(trades(&pool, w).await[2].0, "refused");
}

// ---- W932: review fixes -------------------------------------------------------

/// Settle a battle of two pilots on `k` (w wins, l loses), reports at `at`.
async fn fight(pool: &PgPool, c: &ServerChecks, rtm: (i16, i16, i16), (w, l): (Uuid, Uuid), k: &[u8; 16], at: DateTime<Utc>) {
    let mut sorties = Vec::new();
    for (p, f) in [(w, "hsd"), (l, "prf")] {
        sorties.push(sortie(pool, p, f, &[0], at - Duration::seconds(30)).await);
    }
    for (sortie, result) in sorties.into_iter().zip([
        report(pool, rtm, w, "hsd", true, at, k).await,
        report(pool, rtm, l, "prf", false, at + Duration::seconds(1), k).await,
    ]) {
        sqlx::query("UPDATE battle_vt SET result_id = $2 WHERE battle_vt_id = $1").bind(sortie).bind(result).execute(pool).await.unwrap();
    }
    battle::settle_due_in(pool, c, at + Duration::seconds(300), Some(rtm.0)).await.unwrap();
}

/// M1: a settled key never rolls again (also not for a second account that
/// claims it afterwards, nor for the pilot himself); a key with a battle of
/// another turn does not roll; a drop rolled in another turn than its battle
/// or too long before the settlement is refused.
#[tokio::test]
async fn db_w932_key_settled_stale() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (w, l, alt) = (pl(round, 51), pl(round, 52), pl(round, 53));
    let c = checks(Mode::Enforce);
    use items::RollRefusal::*;
    for (p, f) in [(w, "hsd"), (l, "prf"), (alt, "hsd")] {
        account(&pool, p, f, &pilot(&[])).await;
    }
    // Battle 1 in turn 2: W wins with a hit.
    let k = key();
    for p in [w, l] {
        claim(&pool, p, &k, s(-100)).await;
    }
    assert_eq!(roll(&pool, &c.items, w, &k, s(0), (round, 2), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });
    fight(&pool, &c, (round, 2, 1), (w, l), &k, s(5)).await;
    assert_eq!(drop_state(&pool, w, &k).await.0, "confirmed");
    // The key is settled: the second account, and W again, get nothing.
    claim(&pool, alt, &k, s(400)).await;
    assert_eq!(roll(&pool, &c.items, alt, &k, s(500), (round, 2), &[0, 0]).await, RollOutcome::Refused(Settled));
    reclaim(&pool, w, &k, s(400)).await;
    assert_eq!(roll(&pool, &c.items, w, &k, s(500), (round, 2), &[0, 0]).await, RollOutcome::Refused(Settled));
    // A new battle on the old key (a modified host) brings no drop either.
    assert_eq!(roll(&pool, &c.items, l, &k, s(500), (round, 2), &[0, 0]).await, RollOutcome::Refused(Settled));

    // A key whose battle is of turn 2, asked in turn 3: refused.
    let k2 = key();
    claim(&pool, l, &k2, s(600)).await;
    report(&pool, (round, 2, 2), l, "prf", false, s(610), &k2).await;
    claim(&pool, alt, &k2, s(600)).await;
    assert_eq!(roll(&pool, &c.items, alt, &k2, s(700), (round, 3), &[0, 0]).await, RollOutcome::Refused(Stale));

    // A drop of turn 2 whose battle is of turn 3: refused at the settlement.
    let k3 = key();
    for p in [w, l] {
        claim(&pool, p, &k3, s(900)).await;
    }
    assert_eq!(roll(&pool, &c.items, w, &k3, s(1000), (round, 2), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });
    fight(&pool, &c, (round, 3, 1), (w, l), &k3, s(1010)).await;
    assert_eq!(drop_state(&pool, w, &k3).await.1.as_deref(), Some("stale_roll"));
    // A drop rolled long before its battle (rolled, then played): expired.
    let k4 = key();
    for p in [w, l] {
        claim(&pool, p, &k4, s(1500)).await;
    }
    assert_eq!(roll(&pool, &c.items, w, &k4, s(1600), (round, 3), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 3 });
    fight(&pool, &c, (round, 3, 2), (w, l), &k4, s(1600 + items::ROLL_OPEN_SECS)).await;
    assert_eq!(drop_state(&pool, w, &k4).await.1.as_deref(), Some("expired"));
    assert_eq!(acct(&pool, w).await[0], 1, "only the first drop counted");
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM item_roll WHERE player_id = $1 AND closed_at IS NULL")
        .bind(w)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(open, 0, "every roll of a settled key is closed");
}

/// S1: after a side change (also back after a round start), no items to or
/// from the pilot until the end of the next turn; a trade without items is
/// not touched; observe only audits.
#[tokio::test]
async fn db_w932_side_change_locks_item_trade() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (a, b) = (pl(round, 61), pl(round, 62));
    let c = checks(Mode::Enforce).items;
    account(&pool, a, "hsd", &pilot(&[(0, 2)])).await;
    account(&pool, b, "hsd", &pilot(&[])).await;
    set_acct(&pool, a, &[(0, 2)]).await;
    let side = |p: Uuid, f: Faction| {
        let pool = pool.clone();
        let c = c.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            items::side_changed_in(&mut tx, &c, p, f, t0).await.unwrap();
            tx.commit().await.unwrap();
        }
    };
    let changed = |p: Uuid| {
        let pool = pool.clone();
        async move {
            let r: Option<(i16, Option<DateTime<Utc>>)> =
                sqlx::query_as("SELECT faction, changed_at FROM item_side WHERE player_id = $1").bind(p).fetch_optional(&pool).await.unwrap();
            r
        }
    };
    // The first side is no change; choosing no side (round start) changes nothing.
    side(a, Faction::Hsd).await;
    side(a, Faction::None).await;
    side(a, Faction::Hsd).await;
    assert_eq!(changed(a).await, Some((1, None)));
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[(0, 1)])), (b, &pilot(&[(0, 1)])), s(0)).await, Ok(()));
    // A goes to PRF and back (to carry items over): locked for the giver ...
    side(a, Faction::Prf).await;
    side(a, Faction::Hsd).await;
    assert_eq!(changed(a).await.map(|r| (r.0, r.1.is_some())), Some((1, true)));
    // (the lock window, independent of the shared test clock: far in the future)
    sqlx::query("UPDATE item_side SET changed_round = 32000, changed_turn = 1 WHERE player_id = $1").bind(a).execute(&pool).await.unwrap();
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[])), (b, &pilot(&[(0, 2)])), s(10)).await, Err("item_side_change"));
    assert_eq!((stored(&pool, a).await[0], stored(&pool, b).await[0]), (1, 1), "nothing stored");
    assert_eq!(audits(&pool, a, "item_trade_refused").await, 1);
    // ... and for the receiver.
    assert_eq!(trade(&pool, &c, true, (b, &pilot(&[])), (a, &pilot(&[(0, 2)])), s(20)).await, Err("item_side_change"));
    // A trade that moves no item (supply points, an unchanged record) goes through.
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[(0, 1)])), (b, &pilot(&[(0, 1)])), s(30)).await, Ok(()));
    // Observe: audited, the trade goes through (nothing moves on the accounts).
    let o = checks(Mode::Observe).items;
    assert_eq!(trade(&pool, &o, true, (a, &pilot(&[])), (b, &pilot(&[(0, 2)])), s(40)).await, Ok(()));
    assert_eq!(acct(&pool, b).await[0], 1);
    // Two turns later (far in the past): free again.
    sqlx::query("UPDATE item_side SET changed_round = -1000, changed_turn = 1 WHERE player_id = $1").bind(a).execute(&pool).await.unwrap();
    account(&pool, a, "hsd", &pilot(&[(0, 1)])).await;
    account(&pool, b, "hsd", &pilot(&[(0, 1)])).await;
    set_acct(&pool, a, &[(0, 1)]).await;
    set_acct(&pool, b, &[(0, 1)]).await;
    assert_eq!(trade(&pool, &c, true, (a, &pilot(&[])), (b, &pilot(&[(0, 2)])), s(50)).await, Ok(()));
    assert_eq!((acct(&pool, a).await[0], acct(&pool, b).await[0]), (0, 2));
    // A new pilot starts without a lock (and without items).
    side(a, Faction::Prf).await;
    let data = [0u8; crate::command::PILOT_DATA_LENGTH as usize];
    items::check_new_pilot(&pool, &c, a, Faction::Rb, data).await.unwrap();
    assert_eq!(changed(a).await, Some((3, None)));
}

/// Battle of `w` on a new key with a hit of item 0 and a hand-over of it to
/// `mate` that waits for the drop; the battle is due at `at + 300`.
async fn waiting_hand_over(pool: &PgPool, c: &ServerChecks, round: i16, (w, mate, l): (Uuid, Uuid, Uuid), map: i16, at: DateTime<Utc>) -> [u8; 16] {
    let k = key();
    for p in [w, l] {
        claim(pool, p, &k, at - Duration::seconds(100)).await;
    }
    let mut sorties = Vec::new();
    for (p, f) in [(w, "hsd"), (l, "prf")] {
        sorties.push(sortie(pool, p, f, &[0], at - Duration::seconds(60)).await);
    }
    assert_eq!(roll(pool, &c.items, w, &k, at, (round, 2), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });
    // The game credited the item and saved (the check waits for the battle).
    assert_eq!(save(pool, &c.items, w, &pilot(&[(0, 1)]), at + Duration::seconds(2)).await, SaveCheck::Pending);
    let m = stored(pool, mate).await[0] as u8;
    assert_eq!(trade(pool, &c.items, true, (w, &pilot(&[])), (mate, &pilot(&[(0, m + 1)])), at + Duration::seconds(5)).await, Ok(()));
    for (sortie, result) in sorties.into_iter().zip([
        report(pool, (round, 2, map), w, "hsd", true, at + Duration::seconds(10), &k).await,
        report(pool, (round, 2, map), l, "prf", false, at + Duration::seconds(11), &k).await,
    ]) {
        sqlx::query("UPDATE battle_vt SET result_id = $2 WHERE battle_vt_id = $1").bind(sortie).bind(result).execute(pool).await.unwrap();
    }
    k
}

/// S2: the settlement never waits for a receiver's lock (the hand-over stays
/// open and the sweep moves it later); a deletion of the receiver during the
/// settlement does not deadlock and cleans up in its own transaction; one
/// battle's error does not stop the settlement of the next.
#[tokio::test]
async fn db_w932_lock_order() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (w, mate, l) = (pl(round, 71), pl(round, 72), pl(round, 73));
    let c = checks(Mode::Enforce);
    for (p, f) in [(w, "hsd"), (mate, "hsd"), (l, "prf")] {
        account(&pool, p, f, &pilot(&[])).await;
    }
    let limit = std::time::Duration::from_secs(20);

    // 1. The mate's lock is held elsewhere (his own trade, a deletion): the
    //    settlement finishes and leaves the hand-over open.
    let k = waiting_hand_over(&pool, &c, round, (w, mate, l), 1, s(0)).await;
    // (own connections first: the shared test pool must not be what waits)
    let mut conn = pool.acquire().await.unwrap();
    let mut hold = pool.begin().await.unwrap();
    crate::campaign_core::hangar::lock_pilot(&mut hold, mate).await.unwrap();
    tokio::time::timeout(limit, battle::settle_due_on(&mut conn, &c, s(400), Some(round))).await.expect("no wait for the receiver").unwrap();
    drop(conn);
    assert_eq!(drop_state(&pool, w, &k).await, ("confirmed".into(), None, 0));
    assert_eq!(trades(&pool, w).await[0].0, "pending", "receiver busy: left open");
    drop(hold);
    let sw = items::sweep_of(&mut pool.acquire().await.unwrap(), &c.items, s(420), Some(&[w, mate, l])).await.unwrap();
    assert_eq!(sw.trades, 1);
    assert_eq!(trades(&pool, w).await[0].0, "applied");
    assert_eq!((acct(&pool, w).await[0], acct(&pool, mate).await[0]), (0, 1));

    // 2. The mate is deleted while the settlement runs: no deadlock, the
    //    hand-over is refused with the deletion.
    let k2 = waiting_hand_over(&pool, &c, round, (w, mate, l), 2, s(1000)).await;
    let mut conn = pool.acquire().await.unwrap();
    let mut del = pool.begin().await.unwrap();
    items::pilot_deleted_in(&mut del, &c.items, mate, s(1350)).await.unwrap();
    let settle = {
        let c = c.clone();
        let at = s(1400);
        tokio::spawn(async move { battle::settle_due_on(&mut conn, &c, at, Some(round)).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    del.commit().await.unwrap();
    tokio::time::timeout(limit, settle).await.expect("no deadlock").unwrap().unwrap();
    assert_eq!(drop_state(&pool, w, &k2).await.0, "confirmed");
    assert_eq!(trades(&pool, w).await[1], ("refused".into(), Some("pilot_deleted".into()), 0, 1));
    // The item went with the dead pilot: the giver's record no longer shows
    // it, so his account follows it down at the settlement's check.
    assert_eq!((acct(&pool, w).await[0], acct(&pool, mate).await[0]), (0, 0));

    // 3. One battle fails (here: its rows are locked past the lock timeout),
    //    the next one is still settled in the same run.
    let (k3, k4) = (key(), key());
    for (kk, map, at) in [(&k3, 1i16, s(2000)), (&k4, 2, s(2010))] {
        for p in [w, l] {
            claim(&pool, p, kk, at - Duration::seconds(100)).await;
        }
        report(&pool, (round, 3, map), w, "hsd", true, at, kk).await;
        report(&pool, (round, 3, map), l, "prf", false, at, kk).await;
    }
    let mut block = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM gateway_result WHERE lobby_key = $1 FOR UPDATE").bind(k3.to_vec()).execute(&mut *block).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SET lock_timeout = '300ms'").execute(&mut *conn).await.unwrap();
    let n = battle::settle_due_on(&mut conn, &c, s(2400), Some(round)).await.unwrap();
    sqlx::query("RESET lock_timeout").execute(&mut *conn).await.unwrap();
    drop(conn);
    drop(block);
    let settled = |kk: [u8; 16]| {
        let pool = pool.clone();
        async move {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM battle WHERE lobby_key = $1 AND settled_at IS NOT NULL")
                .bind(kk.to_vec())
                .fetch_one(&pool)
                .await
                .unwrap();
            n
        }
    };
    assert_eq!(settled(k4).await, 1, "the battle after the failing one is settled");
    assert!(n >= 1);
    battle::settle_due_in(&pool, &c, s(2500), Some(round)).await.unwrap();
    assert_eq!(settled(k3).await, 1, "and the failing one at the next run");
}

/// K1 + K4: a new pilot refuses the old pilot's open roll, drop and
/// hand-over; the sweep closes expired rolls (the pilot may roll again) and
/// checks a stored record that waited, without a further save.
#[tokio::test]
async fn db_w932_new_pilot_and_sweep() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (a, b) = (pl(round, 81), pl(round, 82));
    let c = checks(Mode::Enforce);
    account(&pool, a, "hsd", &pilot(&[])).await;
    account(&pool, b, "hsd", &pilot(&[])).await;
    use items::RollRefusal::*;

    // K1: A rolls a hit and hands it over, then starts a new pilot.
    let k = key();
    claim(&pool, a, &k, s(-100)).await;
    assert_eq!(roll(&pool, &c.items, a, &k, s(0), (round, 2), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(a).bind(pilot(&[(0, 1)])).execute(&pool).await.unwrap();
    assert_eq!(trade(&pool, &c.items, true, (a, &pilot(&[])), (b, &pilot(&[(0, 1)])), s(5)).await, Ok(()));
    let data = [0u8; crate::command::PILOT_DATA_LENGTH as usize];
    items::check_new_pilot(&pool, &c.items, a, Faction::Hsd, data).await.unwrap();
    assert_eq!(drop_state(&pool, a, &k).await.1.as_deref(), Some("new_pilot"));
    assert_eq!(trades(&pool, a).await, vec![("refused".into(), Some("new_pilot".into()), 0, 1)]);
    assert_eq!(roll(&pool, &c.items, a, &k, s(10), (round, 2), &[0, 0]).await, RollOutcome::Refused(Settled), "the old roll is closed");

    // Expiry: B's roll never gets a battle; the sweep closes it and refuses the drop.
    let k2 = key();
    claim(&pool, b, &k2, s(-100)).await;
    assert_eq!(roll(&pool, &c.items, b, &k2, s(0), (round, 2), &[0, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });
    let k3 = key();
    claim(&pool, b, &k3, s(200)).await;
    assert_eq!(roll(&pool, &c.items, b, &k3, s(300), (round, 2), &[0, 0]).await, RollOutcome::Refused(OpenRoll));
    let late = s(items::ROLL_OPEN_SECS + 1);
    let sw = items::sweep_of(&mut pool.acquire().await.unwrap(), &c.items, late, Some(&[a, b])).await.unwrap();
    assert!(sw.rolls_closed >= 1 && sw.drops_refused >= 1);
    assert_eq!(drop_state(&pool, b, &k2).await.1.as_deref(), Some("expired"));
    assert_eq!(roll(&pool, &c.items, b, &k3, late, (round, 2), &[255, 0]).await, RollOutcome::Rolled { item: Some(0), tier: 2 });

    // K4: a save that waited is checked by the sweep (no further save).
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(b).bind(pilot(&[(0, 1), (3, 2)])).execute(&pool).await.unwrap();
    sqlx::query("UPDATE item_account SET pending = true WHERE player_id = $1").bind(b).execute(&pool).await.unwrap();
    // B's drop of k3 is open: as long as he has no battle pending the check runs.
    let sw = items::sweep_of(&mut pool.acquire().await.unwrap(), &c.items, late + Duration::seconds(10), Some(&[a, b])).await.unwrap();
    assert!(sw.rechecked >= 1);
    assert_eq!(stored(&pool, b).await[3], 0, "corrected without a further save");
    let pending: bool = sqlx::query_scalar("SELECT pending FROM item_account WHERE player_id = $1").bind(b).fetch_one(&pool).await.unwrap();
    assert!(!pending);
}

// ---- W933: follow-up review -----------------------------------------------------

/// N1: a drop counts only if the pilot's own report comes at most
/// ROLL_REPORT_SECS after the roll. N2: a roll the pilot has reported on is
/// not open (the next mission rolls). N3: a drop of a key whose earlier
/// battle is settled already is refused at a second settlement.
#[tokio::test]
async fn db_w933_report_window_open_roll_key() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let t0 = future();
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let (w, l) = (pl(round, 91), pl(round, 92));
    let c = checks(Mode::Enforce);
    use items::RollRefusal::*;
    for (p, f) in [(w, "hsd"), (l, "prf")] {
        account(&pool, p, f, &pilot(&[])).await;
    }
    let hit = RollOutcome::Rolled { item: Some(0), tier: 2 };

    // N1: report exactly at the limit counts, one second later does not.
    let k1 = key();
    for p in [w, l] {
        claim(&pool, p, &k1, s(-100)).await;
    }
    assert_eq!(roll(&pool, &c.items, w, &k1, s(0), (round, 2), &[0, 0]).await, hit);
    fight(&pool, &c, (round, 2, 1), (w, l), &k1, s(items::ROLL_REPORT_SECS)).await;
    assert_eq!(drop_state(&pool, w, &k1).await.0, "confirmed");
    let k2 = key();
    for p in [w, l] {
        claim(&pool, p, &k2, s(1000)).await;
    }
    assert_eq!(roll(&pool, &c.items, w, &k2, s(1100), (round, 2), &[0, 0]).await, hit);
    fight(&pool, &c, (round, 2, 2), (w, l), &k2, s(1100 + items::ROLL_REPORT_SECS + 1)).await;
    assert_eq!(drop_state(&pool, w, &k2).await.1.as_deref(), Some("late_report"));
    assert_eq!(acct(&pool, w).await[0], 1, "only the drop reported in time");

    // N2: W's roll of k3 is open until he reports on it, then k4 rolls.
    let (k3, k4) = (key(), key());
    claim(&pool, w, &k3, s(2000)).await;
    assert_eq!(roll(&pool, &c.items, w, &k3, s(2100), (round, 2), &[0, 0]).await, hit);
    claim(&pool, w, &k4, s(2110)).await;
    assert_eq!(roll(&pool, &c.items, w, &k4, s(2180), (round, 2), &[0, 0]).await, RollOutcome::Refused(OpenRoll));
    report(&pool, (round, 2, 3), w, "hsd", true, s(2103), &k3).await;
    assert_eq!(roll(&pool, &c.items, w, &k4, s(2185), (round, 2), &[0, 0]).await, hit);

    // N3: a drop of k1 (settled above) that slipped in (a roll racing that
    // settlement) is refused at the settlement of a second battle of k1.
    sqlx::query("INSERT INTO item_roll (player_id, lobby_key, round, turn, tier, hit, rolled_at) VALUES ($1, $2, $3, 2, 2, true, $4)")
        .bind(l)
        .bind(k1.to_vec())
        .bind(round)
        .bind(s(3000))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO item_drop (round, turn, tier, lobby_key, player_id, item, rolled_at) VALUES ($1, 2, 2, $2, $3, 0, $4)")
        .bind(round)
        .bind(k1.to_vec())
        .bind(l)
        .bind(s(3000))
        .execute(&pool)
        .await
        .unwrap();
    let b2: i64 = sqlx::query_scalar("INSERT INTO battle (round, turn, \"map\", opened_at, lobby_key) VALUES ($1, 2, 4, $2, $3) RETURNING battle_id")
        .bind(round)
        .bind(s(3001))
        .bind(k1.to_vec())
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let rep = [items::SettledReport { player_id: l, reported_at: s(3002), won: true }];
    items::settle_battle(&mut tx, &c.items, b2, true, &rep, s(3010)).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(drop_state(&pool, l, &k1).await.1.as_deref(), Some("key_settled"));
    assert_eq!(acct(&pool, l).await[0], 0);
}
