// SPDX-License-Identifier: AGPL-3.0-only
//! W820 K02: mission pay table cases, configuration, supply point account
//! (honest and manipulated), purchases outside the catalog, captures from a
//! foreign battle.

use super::{
    battle::{self, Enemy, SettledPilot},
    battle_tests::{checks_on, future, own_round, pl, report, stats},
    checks::{self, Mode, Modes, PurchaseCheck, SaveCheck, ServerChecks},
    tests::test_pool,
};
use crate::client::Faction;
use crate::command::VTEntry;
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

fn pilot(won: bool, kills: i64, base_caps: i64, own: Option<i16>, enemies: &[(&[i16], i64)]) -> SettledPilot {
    SettledPilot {
        player_id: Uuid::nil(),
        won: Some(won),
        points: stats(won, kills, base_caps),
        own_vt: own,
        enemies: enemies.iter().map(|(vts, lives)| Enemy { vts: vts.to_vec(), lives: *lives }).collect(),
        unseen_opponents: 0,
        fought_secs: None,
    }
}

/// Bound of the mission pay (W849, RE W848 §2/§4.2) with synthetic VT values
/// (Gen 1 = 10, a Gen 1 = 20, a Gen 3 = 80): base, result, captures, kills
/// with the best enemy VT, damage share ⌈V²k/V_own⌉·g per opponent life plus
/// one per opponent, item bonus 150 %.
#[test]
fn mission_pay_table() {
    let c = checks_on(Mode::Enforce);
    let cases: Vec<(&str, SettledPilot, Option<i64>)> = vec![
        // (8000 + 2 x 500 + 500 x (2 lives + 1 opponent)) x 1.5
        ("Gen 1 gegen Gen 1, Sieg, 2 Abschüsse", pilot(true, 2, 0, Some(0), &[(&[0, 0], 2)]), Some(15_750)),
        // (6000 + 100 + 100 x (1 + 1)) x 1.5
        ("Gen 1 gegen Gen 1, Niederlage, 1 Abschuss", pilot(false, 1, 0, Some(0), &[(&[0], 1)]), Some(9_450)),
        ("Unentschieden ohne Abschuss", pilot(false, 0, 0, Some(0), &[(&[0], 1)]), Some(9_300)),
        // Jackpot: floor(80^2 x 50 / 10) x (1 + 2) = 96 000 per kill and per life.
        ("Gen 1 schießt Gen 3 ab, Sieg", pilot(true, 1, 0, Some(0), &[(&[15], 1)]), Some((8_000 + 96_000 + 96_000 * 2) * 3 / 2)),
        // Every kill and life counts with the most valuable enemy VT (20: 2 000).
        ("gemischte Gegner", pilot(true, 1, 0, Some(0), &[(&[0], 1), (&[5], 1)]), Some((8_000 + 2_000 + 2_000 * 4) * 3 / 2)),
        ("Basiseroberungen Sieg", pilot(true, 0, 3, Some(0), &[(&[0], 1)]), Some((8_000 + 1_500 + 500 * 2) * 3 / 2)),
        ("Basiseroberungen Niederlage", pilot(false, 0, 3, Some(0), &[(&[0], 1)]), Some((6_000 + 300 + 100 * 2) * 3 / 2)),
        // 10^2 x 50 / 80 = 62.5: a kill floor 62, a life ceil 63.
        ("Gen 3 gegen Gen 1, gerundet", pilot(true, 1, 0, Some(15), &[(&[0], 1)]), Some((8_000 + 62 + 63 * 2) * 3 / 2)),
        ("kein Gegner bekannt", pilot(false, 0, 0, Some(0), &[]), None),
        ("eigener VT unbekannt", pilot(true, 1, 0, None, &[(&[0], 1)]), None),
        ("Gegner-VT unbekannt", pilot(true, 1, 0, Some(0), &[(&[], 1)]), None),
        ("VT-Wert fehlt", pilot(true, 1, 0, Some(0), &[(&[7], 1)]), None),
    ];
    for (name, p, want) in cases {
        assert_eq!(checks::mission_pay_max(&c, &p), want, "{name}");
    }
    let mut m = c.clone();
    m.pay_margin_pct = 10;
    m.pay_margin_abs = 500;
    assert_eq!(checks::mission_pay_max(&m, &pilot(true, 2, 0, Some(0), &[(&[0, 0], 2)])), Some(15_750 + 1_575 + 500));
}

/// The game's pay (RE W848 §2, `FUN_000F3AC0`): kills per enemy VT, the
/// damage share as one float item (V_j²·k/V_own·D_j/LP_j, cut per opponent,
/// × g_j), item bonus, at least 5 000. `hits`: (VT, damage / life points,
/// kills of it).
fn game_pay(c: &ServerChecks, won: bool, base_caps: i64, own: i16, hits: &[(i16, f64, i64)], item_pct: i64) -> i64 {
    let (own_v, own_g) = c.vt[&own];
    let k = if won { 50 } else { 10 };
    let mut t = 5_000 + if won { 3_000 } else { 1_000 } + base_caps * if won { 500 } else { 100 };
    let mut share = 0;
    for &(vt, dmg, kills) in hits {
        let (v, g) = c.vt[&vt];
        let gap = if g > own_g { 1 + g - own_g } else { 1 };
        t += kills * (v * v * k / own_v) * gap;
        share += ((v * v * k) as f64 / own_v as f64 * dmg) as i64 * gap;
    }
    ((t + share) * item_pct / 100).max(5_000)
}

/// Lohn-Obergrenze mit Schadensanteil (W849): the W848 example (Gen 1 against
/// Gen 1, win, both enemy VTs destroyed: 10 000, with the 150 % item 15 000)
/// and other game pays stay within the bound; the old bound without the
/// damage share and the item (W820) was below them.
#[test]
fn mission_pay_bound_covers_damage_share_and_item() {
    let c = checks_on(Mode::Enforce);
    // W848 §2: 5 000 + 3 000 + 2 x 500 + damage 2 x 500 = 10 000.
    assert_eq!(game_pay(&c, true, 0, 0, &[(0, 1.0, 1), (0, 1.0, 1)], 100), 10_000);
    assert_eq!(game_pay(&c, true, 0, 0, &[(0, 1.0, 1), (0, 1.0, 1)], 150), 15_000);
    let old_bound = 9_000; // W820: 5 000 + 3 000 + 2 kills x 500
    // (case, settled pilot, game pay with the largest item)
    let cases: Vec<(&str, SettledPilot, i64)> = vec![
        (
            "W848: 2 Gegner zerstört, Item 150 %",
            pilot(true, 2, 0, Some(0), &[(&[0], 1), (&[0], 1)]),
            game_pay(&c, true, 0, 0, &[(0, 1.0, 1), (0, 1.0, 1)], 150),
        ),
        (
            "1 Gegner, 3 Leben, alle zerstört, Sonderwaffe +500",
            pilot(true, 3, 0, Some(0), &[(&[0, 0, 0], 3)]),
            game_pay(&c, true, 0, 0, &[(0, 3.0 + 500.0 / 1_000.0, 3)], 150),
        ),
        (
            "Schaden ohne Abschuss, Niederlage",
            pilot(false, 0, 0, Some(0), &[(&[15], 1)]),
            game_pay(&c, false, 0, 0, &[(15, 0.99, 0)], 150),
        ),
        (
            "Gen 3 gegen Gen 1, Bruchteile",
            pilot(true, 1, 0, Some(15), &[(&[0], 2)]),
            game_pay(&c, true, 0, 15, &[(0, 1.999, 1)], 150),
        ),
    ];
    for (name, p, pay) in cases {
        let bound = checks::mission_pay_max(&c, &p).unwrap();
        assert!(pay <= bound, "{name}: game {pay} > bound {bound}");
    }
    assert!(game_pay(&c, true, 0, 0, &[(0, 1.0, 1), (0, 1.0, 1)], 100) > old_bound, "the damage share alone was missing");
}

#[test]
fn config_table() {
    let parse = |s: &str| ServerChecks::from_toml(&s.parse::<toml::Table>().unwrap());
    let c = parse("").unwrap();
    assert_eq!((c.paired_results, c.jar_war_points, c.modes), (false, false, Modes::all(Mode::Off)));
    let c = parse("[server_checks]\npaired_results = true\njar_war_points = true\nmode = \"observe\"\nvt = { \"0\" = [10, 1] }").unwrap();
    assert!(c.accept_jar_war_points());
    assert_eq!(c.modes, Modes::all(Mode::Observe));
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

pub(super) fn pilot_with(sp: i64) -> [u8; 1816] {
    let mut d = [0u8; 1816];
    checks::set_sp(&mut d, sp);
    d
}

pub(super) async fn account(pool: &PgPool, player: Uuid, faction: &str, sp: i64) {
    sqlx::query("INSERT INTO accounts (xuid, faction, pilot) VALUES ($1, $2::faction, $3) ON CONFLICT (xuid) DO UPDATE SET pilot = excluded.pilot")
        .bind(player)
        .bind(faction)
        .bind(pilot_with(sp).to_vec())
        .execute(pool)
        .await
        .unwrap();
}

pub(super) async fn stored_sp(pool: &PgPool, player: Uuid) -> i64 {
    let pilot: Vec<u8> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1").bind(player).fetch_one(pool).await.unwrap();
    checks::sp_of(&pilot).unwrap()
}

/// Save the pilot like SetUserInfo (store, then check).
pub(super) async fn save(pool: &PgPool, c: &ServerChecks, player: Uuid, sp: i64, now: DateTime<Utc>) -> SaveCheck {
    let data = pilot_with(sp);
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(player).bind(data.to_vec()).execute(pool).await.unwrap();
    checks::check_save(pool, c, player, &data, now).await.unwrap()
}

pub(super) async fn sortie(pool: &PgPool, player: Uuid, faction: &str, types: &[i16], at: DateTime<Utc>) -> i64 {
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

pub(super) async fn audits(pool: &PgPool, player: Uuid, action: &str) -> i64 {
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
    assert_eq!(save(&pool, &c, foe, 5_000, t0).await, SaveCheck::Ok, "W919 S1: the first save is checked against the start value");

    // Honest: 5 000 + 9 000 pay; the save waits for the battle, then fits.
    let check = battle_with_save(&pool, &c, round, 1, me, foe, t0, 14_000).await;
    assert_eq!(check, SaveCheck::Pending);
    assert_eq!(stored_sp(&pool, me).await, 14_000);
    assert_eq!(audits(&pool, me, "sp_over_bound").await, 0);

    // Manipulated: +50 000 on top of the next battle's pay -> corrected to
    // 14 000 + the bound 15 000 in the stored record, audit row (W849: 8 000
    // + 2 kills x 500 + damage share 500 x (1 life + 1 opponent), x 1.5 item).
    let t1 = t0 + Duration::minutes(10);
    battle_with_save(&pool, &c, round, 2, me, foe, t1, 14_000 + 9_000 + 50_000).await;
    assert_eq!(stored_sp(&pool, me).await, 29_000);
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
    let o = ServerChecks { modes: Modes::all(Mode::Observe), ..c.clone() };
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
    assert_eq!(save(&pool, &c, me, 5_000, now).await, SaveCheck::Ok);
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
    // Nachtrag 3 K2: the second not_in_catalog refusal has the same detail in
    // the same turn and is not written again.
    assert_eq!(audits(&pool, me, "purchase_refused").await, 2);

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
    // Observe: the window refusal (foreign battle) is only audited; W959: the
    // own side's VT and the VT without a garage row are refused in every mode.
    let o = ServerChecks { modes: Modes::all(Mode::Observe), ..c.clone() };
    let observed = checks::check_capture(&pool, &o, me, Faction::Hsd, list(), now).await.unwrap();
    assert_eq!(observed.iter().map(|v| v.serial()).collect::<Vec<_>>(), vec![serial(1) as u32, serial(2) as u32]);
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

/// W916 (#207): a capture counts once, through the real capture path of the
/// campaign rules (`hangar::capture`, not a hand-made owner change): after
/// the VT moved to the captor, or was lost for want of hangar place, neither
/// the captor nor a team mate of the same battle can capture it again.
#[tokio::test]
async fn db_capture_once_through_the_hangar() {
    let Some(pool) = test_pool().await else { return };
    super::hangar::init_with(super::hangar_tests::test_values());
    assert_eq!(super::hangar::space(5), Some(15), "the test values are the configured ones");
    let c = checks_on(Mode::Enforce);
    let round = own_round();
    let (me, mate, foe, full) = (pl(round, 61), pl(round, 62), pl(round, 63), pl(round, 64));
    let now = Utc::now();
    // Serials of this round only (u32 for VTEntry, apart from the other tests).
    let serial = |n: i64| 3_916_000_000 + i64::from(round) * 100 + n;
    let put = |owner: Uuid, f: &'static str, n: i64, sortied: bool| {
        let pool = pool.clone();
        async move {
            sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction, sortied) VALUES (5, $1, $2, $3::faction, $4)
                         ON CONFLICT (\"type\", \"serial\") DO UPDATE SET xuid = excluded.xuid, faction = excluded.faction, sortied = excluded.sortied")
                .bind(serial(n))
                .bind(owner)
                .bind(f)
                .bind(sortied)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    // One battle: three HSD pilots and the PRF pilot sortie together.
    for (p, f) in [(me, "hsd"), (mate, "hsd"), (full, "hsd"), (foe, "prf")] {
        sortie(&pool, p, f, &[5], now - Duration::minutes(10)).await;
    }
    // Two enemy VTs out on the sortie; `full` has a full hangar (40 x 15 = 600).
    put(foe, "prf", 1, true).await;
    put(foe, "prf", 2, true).await;
    for n in 10..50 {
        put(full, "hsd", n, false).await;
    }
    let vt = |n: i64| vec![VTEntry::new(5, serial(n) as u32)];
    let mut conn = pool.acquire().await.unwrap();

    // Captured with place: the VT moves to the captor.
    assert_eq!(checks::check_capture(&pool, &c, me, Faction::Hsd, vt(1), now).await.unwrap().len(), 1);
    let got = super::hangar::capture(&mut conn, me, Faction::Hsd, &[(5, serial(1) as u32)], now, None).await.unwrap();
    assert_eq!(got, [(5, serial(1) as u32)]);
    let owner: (Uuid, String, bool) = sqlx::query_as("SELECT xuid, faction::text, sortied FROM garage WHERE \"type\" = 5 AND \"serial\" = $1")
        .bind(serial(1))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(owner, (me, "hsd".to_string(), false));
    // ... and cannot be captured again, by the captor or by a team mate.
    assert!(checks::check_capture(&pool, &c, me, Faction::Hsd, vt(1), now).await.unwrap().is_empty());
    assert!(checks::check_capture(&pool, &c, mate, Faction::Hsd, vt(1), now).await.unwrap().is_empty());

    // Captured without place: the VT is lost (the loser's row goes) ...
    assert_eq!(checks::check_capture(&pool, &c, full, Faction::Hsd, vt(2), now).await.unwrap().len(), 1);
    let got = super::hangar::capture(&mut conn, full, Faction::Hsd, &[(5, serial(2) as u32)], now, None).await.unwrap();
    assert!(got.is_empty());
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM garage WHERE \"type\" = 5 AND \"serial\" = $1")
        .bind(serial(2))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
    // ... and nobody of the battle can capture it afterwards.
    assert!(checks::check_capture(&pool, &c, mate, Faction::Hsd, vt(2), now).await.unwrap().is_empty());
    // W959: both are refused by the hard rule before the battle window (the
    // captor's own VT, a team mate's VT, a VT without a garage row).
    assert_eq!(audits(&pool, me, "capture_refused").await, 0);
    assert_eq!(audits(&pool, mate, "capture_refused").await, 0);
    assert_eq!(audits(&pool, me, "capture_refused_hard").await, 1, "own_vt");
    assert_eq!(audits(&pool, mate, "capture_refused_hard").await, 2, "own_side, no_garage");
}
