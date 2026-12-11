// SPDX-License-Identifier: AGPL-3.0-only
//! W820 K02: mission pay table cases, configuration, supply point account
//! (honest and manipulated), purchases outside the catalog, captures from a
//! foreign battle.

use super::{
    battle::{self, SettledPilot},
    battle_tests::{checks_on, future, own_round, pl, report, stats},
    checks::{self, Mode, PurchaseCheck, SaveCheck, ServerChecks},
    tests::test_pool,
};
use crate::client::Faction;
use crate::command::VTEntry;
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

fn pilot(won: bool, kills: i64, base_caps: i64, own: Option<i16>, enemy: &[i16]) -> SettledPilot {
    SettledPilot {
        player_id: Uuid::nil(),
        won: Some(won),
        points: stats(won, kills, base_caps),
        own_vt: own,
        enemy_vts: enemy.to_vec(),
    }
}

/// Rechenbeispiele aus KONZEPT_KAMPAGNE §3.1 / KONZEPT_KAMPAGNE_VERLAUF §4.6a
/// with synthetic VT values (Gen 1 = 10, a Gen 3 = 80).
#[test]
fn mission_pay_table() {
    let c = checks_on(Mode::Enforce);
    let cases: Vec<(&str, SettledPilot, Option<i64>)> = vec![
        // 5000 + 3000 + 2 x floor(10^2 x 50 / 10) = 9000
        ("Gen 1 gegen Gen 1, Sieg, 2 Abschüsse", pilot(true, 2, 0, Some(0), &[0]), Some(9_000)),
        // 5000 + 1000 + floor(10^2 x 10 / 10) = 6100
        ("Gen 1 gegen Gen 1, Niederlage, 1 Abschuss", pilot(false, 1, 0, Some(0), &[0]), Some(6_100)),
        ("Unentschieden ohne Abschuss", pilot(false, 0, 0, None, &[]), Some(6_000)),
        // Jackpot: floor(80^2 x 50 / 10) x (1 + 2) = 96 000 on top of 8 000.
        ("Gen 1 schießt Gen 3 ab, Sieg", pilot(true, 1, 0, Some(0), &[15]), Some(104_000)),
        // Every kill counts with the most valuable enemy VT of the battle.
        ("gemischte Gegner", pilot(true, 1, 0, Some(0), &[0, 5]), Some(8_000 + 2_000)),
        ("Basiseroberungen Sieg", pilot(true, 0, 3, None, &[]), Some(8_000 + 1_500)),
        ("Basiseroberungen Niederlage", pilot(false, 0, 3, None, &[]), Some(6_000 + 300)),
        ("eigener VT unbekannt", pilot(true, 1, 0, None, &[0]), None),
        ("Gegner-VT unbekannt", pilot(true, 1, 0, Some(0), &[]), None),
        ("VT-Wert fehlt", pilot(true, 1, 0, Some(0), &[7]), None),
    ];
    for (name, p, want) in cases {
        assert_eq!(checks::mission_pay_max(&c, &p), want, "{name}");
    }
    let mut m = c.clone();
    m.pay_margin_pct = 10;
    m.pay_margin_abs = 500;
    assert_eq!(checks::mission_pay_max(&m, &pilot(true, 2, 0, Some(0), &[0])), Some(9_000 + 900 + 500));
}

#[test]
fn config_table() {
    let parse = |s: &str| ServerChecks::from_toml(&s.parse::<toml::Table>().unwrap());
    let c = parse("").unwrap();
    assert_eq!((c.paired_results, c.jar_war_points, c.mode), (false, false, Mode::Off));
    let c = parse("[server_checks]\npaired_results = true\njar_war_points = true\nmode = \"observe\"\nvt = { \"0\" = [10, 1] }").unwrap();
    assert!(c.accept_jar_war_points());
    assert_eq!(c.mode, Mode::Observe);
    assert_eq!(c.vt.get(&0), Some(&(10, 1)));
    assert!(parse("[server_checks]\njar_war_points = true").is_err(), "JAR needs the pairing");
    assert!(parse("[server_checks]\nmode = \"strict\"").is_err());
    assert!(parse("[server_checks]\nvt = { \"0\" = [10, 4] }").is_err());
    assert!(parse("[server_checks]\nvt = { \"x\" = [10, 1] }").is_err());
}

#[test]
fn sp_field() {
    let mut data = [0u8; 1816];
    assert_eq!(checks::sp_of(&data), Some(0));
    checks::set_sp(&mut data, 123_456);
    assert_eq!(checks::sp_of(&data), Some(123_456));
    assert_eq!(&data[0x464..0x468], &123_456u32.to_le_bytes());
    checks::set_sp(&mut data, -5);
    assert_eq!(checks::sp_of(&data), Some(0));
}

// ---- Database ----------------------------------------------------------------

fn pilot_with(sp: i64) -> [u8; 1816] {
    let mut d = [0u8; 1816];
    checks::set_sp(&mut d, sp);
    d
}

async fn account(pool: &PgPool, player: Uuid, faction: &str, sp: i64) {
    sqlx::query("INSERT INTO accounts (xuid, faction, pilot) VALUES ($1, $2::faction, $3) ON CONFLICT (xuid) DO UPDATE SET pilot = excluded.pilot")
        .bind(player)
        .bind(faction)
        .bind(pilot_with(sp).to_vec())
        .execute(pool)
        .await
        .unwrap();
}

async fn stored_sp(pool: &PgPool, player: Uuid) -> i64 {
    let pilot: Vec<u8> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1").bind(player).fetch_one(pool).await.unwrap();
    checks::sp_of(&pilot).unwrap()
}

/// Save the pilot like SetUserInfo (store, then check).
async fn save(pool: &PgPool, c: &ServerChecks, player: Uuid, sp: i64, now: DateTime<Utc>) -> SaveCheck {
    let data = pilot_with(sp);
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(player).bind(data.to_vec()).execute(pool).await.unwrap();
    checks::check_save(pool, c, player, &data, now).await.unwrap()
}

async fn sortie(pool: &PgPool, player: Uuid, faction: &str, types: &[i16], at: DateTime<Utc>) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO battle_vt (identity_id, player_id, faction, vt_type, vt_types, sortied_at)
         VALUES ($1, $1, $2::faction, $3, $4, $5) RETURNING battle_vt_id",
    )
    .bind(player)
    .bind(faction)
    .bind(types[0])
    .bind(types.to_vec())
    .bind(at)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn link(pool: &PgPool, sortie: i64, result: i64) {
    sqlx::query("UPDATE battle_vt SET result_id = $2 WHERE battle_vt_id = $1").bind(sortie).bind(result).execute(pool).await.unwrap();
}

async fn audits(pool: &PgPool, player: Uuid, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE player_id = $1 AND action = $2")
        .bind(player)
        .bind(action)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// One Gen 1 battle (own VT type 0 against type 0): the HSD pilot wins with
/// two kills (game pay 9 000), saves `saved` supply points before his
/// result arrives, like the game (0x5027, 0x5024, 0x5026).
async fn battle_with_save(pool: &PgPool, c: &ServerChecks, round: i16, map: i16, me: Uuid, foe: Uuid, t0: DateTime<Utc>, saved: i64) -> SaveCheck {
    let s = |sec: i64| t0 + Duration::seconds(sec);
    let my_sortie = sortie(pool, me, "hsd", &[0], s(-600)).await;
    let foe_sortie = sortie(pool, foe, "prf", &[0], s(-600)).await;
    report(pool, (round, 1, map), me, "hsd", "mission_points", vec![100], s(0), false).await;
    let check = save(pool, c, me, saved, s(2)).await;
    let mine = report(pool, (round, 1, map), me, "hsd", "user_points", stats(true, 2, 0), s(3), true).await;
    let theirs = report(pool, (round, 1, map), foe, "prf", "user_points", stats(false, 0, 0), s(4), true).await;
    link(pool, my_sortie, mine).await;
    link(pool, foe_sortie, theirs).await;
    battle::settle_due_in(pool, c, s(400), Some(round)).await.unwrap();
    check
}

#[tokio::test]
async fn db_sp_account_honest_and_manipulated() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Enforce);
    let round = own_round();
    let (me, foe) = (pl(round, 31), pl(round, 32));
    account(&pool, me, "hsd", 0).await;
    account(&pool, foe, "prf", 5_000).await;
    let t0 = future();

    // New pilot with too many supply points: corrected to the start value.
    let created = checks::check_new_pilot(&pool, &c, me, pilot_with(99_999)).await.unwrap();
    assert_eq!(checks::sp_of(&created), Some(checks::START_SP));
    assert_eq!(audits(&pool, me, "sp_new_pilot").await, 1);
    assert_eq!(save(&pool, &c, foe, 5_000, t0).await, SaveCheck::Baseline);

    // Honest: 5 000 + 9 000 pay; the save waits for the battle, then fits.
    let check = battle_with_save(&pool, &c, round, 0, me, foe, t0, 14_000).await;
    assert_eq!(check, SaveCheck::Pending);
    assert_eq!(stored_sp(&pool, me).await, 14_000);
    assert_eq!(audits(&pool, me, "sp_over_bound").await, 0);

    // Manipulated: +50 000 on top of the next battle's pay -> corrected to
    // 14 000 + 9 000 in the stored record, audit row.
    let t1 = t0 + Duration::minutes(10);
    battle_with_save(&pool, &c, round, 1, me, foe, t1, 14_000 + 9_000 + 50_000).await;
    assert_eq!(stored_sp(&pool, me).await, 23_000);
    assert_eq!(audits(&pool, me, "sp_over_bound").await, 1);

    // A save without any battle: checked at once.
    let t2 = t1 + Duration::hours(3);
    assert_eq!(save(&pool, &c, me, 23_000, t2).await, SaveCheck::Ok);
    assert_eq!(
        save(&pool, &c, me, 40_000, t2).await,
        SaveCheck::OverBound { reported: 40_000, allowed: 23_000 }
    );
    assert_eq!(stored_sp(&pool, me).await, 23_000);

    // Observe: audited, the stored record stays as the game sent it.
    let o = ServerChecks { mode: Mode::Observe, ..c.clone() };
    assert!(matches!(save(&pool, &o, me, 40_000, t2).await, SaveCheck::OverBound { .. }));
    assert_eq!(stored_sp(&pool, me).await, 40_000);
}

#[tokio::test]
async fn db_purchase_checks() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Enforce);
    let round = own_round();
    let me = pl(round, 41);
    account(&pool, me, "hsd", 5_000).await;
    let now = Utc::now();
    assert_eq!(save(&pool, &c, me, 5_000, now).await, SaveCheck::Baseline);
    let turn: i16 = sqlx::query_scalar("SELECT turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(&pool).await.unwrap();
    // W829: shop.cost is in hundreds of supply points (the game charges cost x 100).
    let (ty, cost): (i16, i32) = sqlx::query_as("SELECT \"type\", cost FROM shop WHERE faction = 'hsd' AND turn <= $1 AND cost * 100 <= 5000 ORDER BY cost DESC LIMIT 1")
        .bind(turn)
        .fetch_one(&pool)
        .await
        .unwrap();
    let buy = |types: Vec<u16>| {
        let pool = pool.clone();
        let c = c.clone();
        async move { checks::check_purchase(&pool, &c, me, Faction::Hsd, &types, now).await.unwrap() }
    };

    // In the catalog and covered (W829: shop.cost is in hundreds of supply points).
    let cost = cost * 100;
    assert_eq!(buy(vec![ty as u16]).await, PurchaseCheck::Ok { price: i64::from(cost) });
    // Not covered by the account.
    let n = (5_000 / cost + 1) as usize;
    assert_eq!(buy(vec![ty as u16; n]).await, PurchaseCheck::Refused { reason: "price_not_covered", refuse: true });
    // Kauf außerhalb der Freigabe: a VT of another side, and one released later.
    let foreign: i16 = sqlx::query_scalar("SELECT \"type\" FROM shop WHERE faction <> 'hsd' AND \"type\" NOT IN (SELECT \"type\" FROM shop WHERE faction = 'hsd') LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(buy(vec![foreign as u16]).await, PurchaseCheck::Refused { reason: "not_in_catalog", refuse: true });
    let later: Option<i16> = sqlx::query_scalar("SELECT \"type\" FROM shop WHERE faction = 'hsd' AND turn > $1 LIMIT 1")
        .bind(turn)
        .fetch_optional(&pool)
        .await
        .unwrap();
    if let Some(later) = later {
        assert_eq!(buy(vec![later as u16]).await, PurchaseCheck::Refused { reason: "not_in_catalog", refuse: true });
    }
    assert_eq!(audits(&pool, me, "purchase_refused").await, if later.is_some() { 3 } else { 2 });

    // A purchase that went through is taken off the account.
    checks::purchase_done(&pool, &c, me, i64::from(cost)).await.unwrap();
    let bound: i64 = sqlx::query_scalar("SELECT bound FROM sp_account WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
    assert_eq!(bound, 5_000 - i64::from(cost));
}

#[tokio::test]
async fn db_capture_checks() {
    let Some(pool) = test_pool().await else { return };
    let c = checks_on(Mode::Enforce);
    let round = own_round();
    let (me, foe, stranger, mate) = (pl(round, 51), pl(round, 52), pl(round, 53), pl(round, 54));
    let now = Utc::now();
    let serial = |n: i64| 8_200_000 + i64::from(round as u16) * 10 + n;
    // My sortie and the enemy's start together; the stranger fought 100 min earlier.
    sortie(&pool, me, "hsd", &[0], now - Duration::minutes(10)).await;
    sortie(&pool, foe, "prf", &[5], now - Duration::minutes(10) + Duration::seconds(30)).await;
    sortie(&pool, stranger, "prf", &[5], now - Duration::minutes(100)).await;
    sortie(&pool, mate, "hsd", &[5], now - Duration::minutes(10)).await;
    for (n, owner, f) in [(1, foe, "prf"), (2, stranger, "prf"), (3, mate, "hsd")] {
        sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction, sortied) VALUES (5, $1, $2, $3::faction, true)
                     ON CONFLICT (\"type\", \"serial\") DO UPDATE SET xuid = excluded.xuid, faction = excluded.faction, sortied = true")
            .bind(serial(n))
            .bind(owner)
            .bind(f)
            .execute(&pool)
            .await
            .unwrap();
    }
    let list = || {
        vec![
            VTEntry::new(5, serial(1) as u32), // enemy, same battle
            VTEntry::new(5, serial(2) as u32), // Beute aus einem fremden Gefecht
            VTEntry::new(5, serial(3) as u32), // own side
            VTEntry::new(5, serial(9) as u32), // does not exist
        ]
    };
    let allowed = checks::check_capture(&pool, &c, me, Faction::Hsd, list(), now).await.unwrap();
    assert_eq!(allowed.iter().map(|v| v.serial()).collect::<Vec<_>>(), vec![serial(1) as u32]);
    assert_eq!(audits(&pool, me, "capture_refused").await, 1);
    // Observe: nothing is taken out, the refusal is audited.
    let o = ServerChecks { mode: Mode::Observe, ..c.clone() };
    assert_eq!(checks::check_capture(&pool, &o, me, Faction::Hsd, list(), now).await.unwrap().len(), 4);
    // Once captured (now mine, not out on a sortie) it cannot be captured again.
    sqlx::query("UPDATE garage SET xuid = $1, faction = 'hsd', sortied = false WHERE \"serial\" = $2 AND \"type\" = 5")
        .bind(me)
        .bind(serial(1))
        .execute(&pool)
        .await
        .unwrap();
    let again = checks::check_capture(&pool, &c, me, Faction::Hsd, vec![VTEntry::new(5, serial(1) as u32)], now).await.unwrap();
    assert!(again.is_empty());
}
