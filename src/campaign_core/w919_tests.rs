// SPDX-License-Identifier: AGPL-3.0-only
//! W919 (#207): the mode per server check (`[server_checks] mode` is the
//! default, `modes = { start_sp, save, purchase, capture }` the checks of
//! their own): configuration and its errors, every check on its own, the
//! mixed configuration of the campaign restart (start value and purchase
//! `enforce`, the rest `observe`) with an honest and a manipulated pilot,
//! and a purchase over the account refused and audited through VtAdd.

use super::{
    battle_tests::own_round,
    battle_tests::pl,
    checks::{self, Check, Mode, Modes, PurchaseCheck, SaveCheck, ServerChecks},
    checks_tests::{account, audits, pilot_with, save, sortie, stored_sp},
    economy::{self, SteelboundRules},
    integration_tests::{client, vt_add},
    takt_tests::{W821_DB, isolate, set_turn, utc},
    tests::test_pool,
};
use crate::client::Faction;
use crate::command::VTEntry;
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection, PgPool};
use uuid::Uuid;

/// The modes of the campaign restart with 0.10.0 (deploy example; Nachtrag 3:
/// `save` enforced as well).
const RESTART: Modes = Modes { start_sp: Mode::Enforce, save: Mode::Enforce, purchase: Mode::Enforce, capture: Mode::Observe };

fn parse(s: &str) -> Result<ServerChecks, String> {
    ServerChecks::from_toml(&s.parse::<toml::Table>().unwrap())
}

#[test]
fn w919_modes_per_check_config() {
    // Without the section, and with `mode` alone: every check the same.
    assert_eq!(parse("").unwrap().modes, Modes::all(Mode::Off));
    assert_eq!(parse("[server_checks]\nmode = \"enforce\"").unwrap().modes, Modes::all(Mode::Enforce));
    // The restart: default observe, start value, save and purchase enforce;
    // the inline table and the sub-table are the same.
    let inline = "[server_checks]\nmode = \"observe\"\nmodes = { start_sp = \"enforce\", save = \"enforce\", purchase = \"enforce\" }";
    assert_eq!(parse(inline).unwrap().modes, RESTART);
    let table = "[server_checks]\nmode = \"observe\"\n[server_checks.modes]\nstart_sp = \"enforce\"\nsave = \"enforce\"\npurchase = \"enforce\"";
    assert_eq!(parse(table).unwrap().modes, RESTART);
    // `modes` without `mode`: the checks not named stay off.
    let c = parse("[server_checks]\nmodes = { capture = \"observe\" }").unwrap();
    assert_eq!(c.modes, Modes { capture: Mode::Observe, ..Modes::all(Mode::Off) });
    // Each check on its own, the others keep the default.
    for ch in Check::ALL {
        let c = parse(&format!("[server_checks]\nmode = \"observe\"\nmodes = {{ {} = \"enforce\" }}", ch.key())).unwrap();
        for other in Check::ALL {
            let want = if other == ch { Mode::Enforce } else { Mode::Observe };
            assert_eq!(c.modes.of(other), want, "{} set, {} read", ch.key(), other.key());
        }
        // An override to "off" under an "enforce" default.
        let c = parse(&format!("[server_checks]\nmode = \"enforce\"\nmodes = {{ {} = \"off\" }}", ch.key())).unwrap();
        assert_eq!(c.modes.of(ch), Mode::Off, "{}", ch.key());
    }
    // A broken configuration stops the start: unknown check, unknown value,
    // a value of the wrong type, `modes` not a table, a check directly in
    // [server_checks], a misspelt key, a mode in the wrong case.
    for (bad, why) in [
        ("[server_checks]\nmodes = { wage = \"enforce\" }", "wage"),
        ("[server_checks]\nmodes = { save = \"strict\" }", "modes.save"),
        ("[server_checks]\nmodes = { save = true }", "modes.save"),
        ("[server_checks]\nmodes = \"enforce\"", "modes"),
        ("[server_checks]\nstart_sp = \"enforce\"", "start_sp"),
        ("[server_checks]\nmod = \"observe\"", "mod"),
        ("[server_checks]\nmode = \"Enforce\"", "server_checks.mode"),
        ("[server_checks]\nmode = \"observe\"\npay_margin = 5", "pay_margin"),
    ] {
        let e = parse(bad).expect_err(bad);
        assert!(e.contains(why), "{bad}: {e}");
    }
    // The account is kept while a check that reads it is on.
    assert!(!Modes::all(Mode::Off).account());
    assert!(!Modes { capture: Mode::Enforce, ..Modes::all(Mode::Off) }.account());
    for m in [
        Modes { start_sp: Mode::Observe, ..Modes::all(Mode::Off) },
        Modes { save: Mode::Observe, ..Modes::all(Mode::Off) },
        Modes { purchase: Mode::Enforce, ..Modes::all(Mode::Off) },
        RESTART,
    ] {
        assert!(m.account(), "{m:?}");
    }
}

// ---- Database ----------------------------------------------------------------

/// Audit rows of the server checks of a pilot: (action, outcome).
async fn rows(pool: &PgPool, player: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("SELECT action, outcome FROM audit_log WHERE source = 'server-checks' AND player_id = $1 ORDER BY audit_id")
        .bind(player)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// A VT type of the HSD shop released now, at most the start value, and its
/// price in supply points.
async fn cheap_vt(pool: &PgPool) -> (u16, i64) {
    let turn: i16 = sqlx::query_scalar("SELECT turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(pool).await.unwrap();
    let (ty, cost): (i16, i32) = sqlx::query_as("SELECT \"type\", cost FROM shop WHERE faction = 'hsd' AND turn <= $1 AND cost > 0 AND cost * 100 <= 5000 ORDER BY cost DESC LIMIT 1")
        .bind(turn)
        .fetch_one(pool)
        .await
        .unwrap();
    (ty as u16, i64::from(cost) * checks::SHOP_COST_UNIT)
}

/// What the four checks did to one pilot.
#[derive(Debug, PartialEq)]
struct Outcome {
    new_pilot_sp: i64,
    save: SaveCheck,
    stored_after_save: i64,
    purchase: PurchaseCheck,
    captured: usize,
}

/// One pilot through all four checks: a new pilot with 99 999 supply points,
/// a save 50 000 above his account, a purchase above the account, a capture
/// of a VT from a foreign battle.
async fn all_four(pool: &PgPool, c: &ServerChecks, round: i16, now: DateTime<Utc>) -> (Uuid, Outcome) {
    let (me, stranger) = (pl(round, 71), pl(round, 72));
    account(pool, me, "hsd", 0).await;
    let created = checks::check_new_pilot(pool, c, me, pilot_with(99_999)).await.unwrap();
    let new_pilot_sp = checks::sp_of(&created).unwrap();
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(me).bind(created.to_vec()).execute(pool).await.unwrap();
    let save = save(pool, c, me, new_pilot_sp + 50_000, now).await;
    let stored_after_save = stored_sp(pool, me).await;
    // Above anything the account can hold here (the highest is 149 999).
    let (ty, price) = cheap_vt(pool).await;
    let n = (149_999 / price + 1) as usize;
    let purchase = checks::check_purchase(pool, c, me, Faction::Hsd, &vec![ty; n], now).await.unwrap();
    // Capture: my sortie now, the owner's 100 min earlier (another battle).
    sortie(pool, me, "hsd", &[5], now - Duration::minutes(10)).await;
    sortie(pool, stranger, "prf", &[5], now - Duration::minutes(100)).await;
    let serial = 4_100_000_000 + i64::from(round) * 100 + 1;
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction, sortied) VALUES (5, $1, $2, 'prf', true)
                 ON CONFLICT (\"type\", \"serial\") DO UPDATE SET xuid = excluded.xuid, faction = excluded.faction, sortied = true")
        .bind(serial)
        .bind(stranger)
        .execute(pool)
        .await
        .unwrap();
    let captured = checks::check_capture(pool, c, me, Faction::Hsd, vec![VTEntry::new(5, serial as u32)], now).await.unwrap().len();
    (me, Outcome { new_pilot_sp, save, stored_after_save, purchase, captured })
}

/// What [`all_four`] must give for `modes`: every check acts by its own
/// mode only, and audits with its own mode as the outcome (none in `off`).
fn expected(m: Modes) -> (Outcome, Vec<(String, String)>) {
    let enforce = |ch: Check| m.of(ch) == Mode::Enforce;
    let new_pilot_sp = if m.account() && enforce(Check::StartSp) { checks::START_SP } else { 99_999 };
    let reported = new_pilot_sp + 50_000;
    let save = if m.account() { SaveCheck::OverBound { reported, allowed: new_pilot_sp } } else { SaveCheck::Off };
    let o = Outcome {
        new_pilot_sp,
        save,
        stored_after_save: if m.account() && enforce(Check::Save) { new_pilot_sp } else { reported },
        purchase: match m.purchase {
            Mode::Off => PurchaseCheck::Off,
            p => PurchaseCheck::Refused { reason: "price_not_covered", refuse: p == Mode::Enforce },
        },
        captured: if enforce(Check::Capture) { 0 } else { 1 },
    };
    let mut audit = Vec::new();
    for (ch, action) in [(Check::StartSp, "sp_new_pilot"), (Check::Save, "sp_over_bound"), (Check::Purchase, "purchase_refused"), (Check::Capture, "capture_refused")] {
        let mode = m.of(ch);
        let reached = ch == Check::Capture || m.account();
        if reached && mode != Mode::Off {
            audit.push((action.to_string(), if mode == Mode::Enforce { "enforce" } else { "observe" }.to_string()));
        }
    }
    (o, audit)
}

/// Every check on its own: `enforce` for one, the default `observe` (and
/// `off`) for the others; only that check refuses or corrects, and each
/// audit row carries the mode of its own check.
#[tokio::test]
async fn db_w919_each_check_acts_on_its_own() {
    let Some(pool) = test_pool().await else { return };
    let now = Utc::now();
    let mut configs = vec![Modes::all(Mode::Off), Modes::all(Mode::Observe), Modes::all(Mode::Enforce), RESTART];
    for ch in Check::ALL {
        for default in [Mode::Observe, Mode::Off] {
            let mut m = Modes::all(default);
            match ch {
                Check::StartSp => m.start_sp = Mode::Enforce,
                Check::Save => m.save = Mode::Enforce,
                Check::Purchase => m.purchase = Mode::Enforce,
                Check::Capture => m.capture = Mode::Enforce,
            }
            configs.push(m);
        }
    }
    for m in configs {
        let c = ServerChecks { modes: m, ..super::battle_tests::checks_on(Mode::Off) };
        let (me, got) = all_four(&pool, &c, own_round(), now).await;
        let (want, want_audit) = expected(m);
        assert_eq!(got, want, "{m:?}");
        assert_eq!(rows(&pool, me).await, want_audit, "{m:?}");
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM sp_account WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
        assert_eq!(kept, i64::from(m.account()), "{m:?}: account kept only for a check that reads it");
    }
}

/// The restart configuration with an honest pilot: nothing refused, nothing
/// audited, his purchase taken off the account and his next save fits.
#[tokio::test]
async fn db_w919_restart_honest_pilot() {
    let Some(pool) = test_pool().await else { return };
    let c = ServerChecks { modes: RESTART, ..super::battle_tests::checks_on(Mode::Off) };
    let round = own_round();
    let me = pl(round, 81);
    let now = Utc::now();
    account(&pool, me, "hsd", 0).await;
    let created = checks::check_new_pilot(&pool, &c, me, pilot_with(checks::START_SP)).await.unwrap();
    assert_eq!(checks::sp_of(&created), Some(checks::START_SP));
    assert_eq!(save(&pool, &c, me, checks::START_SP, now).await, SaveCheck::Ok);
    let (ty, price) = cheap_vt(&pool).await;
    let n = (checks::START_SP / price) as usize;
    let total = price * n as i64;
    assert_eq!(checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; n], now).await.unwrap(), PurchaseCheck::Ok { price: total });
    checks::purchase_done(&pool, &c, me, total).await.unwrap();
    // The game takes the price off and saves: that fits the account.
    assert_eq!(save(&pool, &c, me, checks::START_SP - total, now).await, SaveCheck::Ok);
    assert_eq!(rows(&pool, me).await, Vec::<(String, String)>::new(), "an honest pilot leaves no audit row");
}

/// The restart configuration with a manipulated pilot: the start value is
/// corrected, a purchase the account does not cover is refused and a save
/// above the account is corrected (all audited `enforce`), so the purchase
/// stays refused. With `save = "observe"` (the earlier example) the account
/// follows the save and the same purchase goes through: the reason for the
/// PO decision of Nachtrag 3.
#[tokio::test]
async fn db_w919_restart_manipulated_pilot() {
    let Some(pool) = test_pool().await else { return };
    let (ty, price) = cheap_vt(&pool).await;
    let n = (checks::START_SP / price + 1) as usize;
    let round = own_round();
    let now = Utc::now();
    for (k, save_mode) in [(91u128, Mode::Enforce), (92, Mode::Observe)] {
        let c = ServerChecks { modes: Modes { save: save_mode, ..RESTART }, ..super::battle_tests::checks_on(Mode::Off) };
        let me = pl(round, k);
        account(&pool, me, "hsd", 0).await;
        // A new pilot with 1 000 000 supply points starts with 5 000.
        let created = checks::check_new_pilot(&pool, &c, me, pilot_with(1_000_000)).await.unwrap();
        assert_eq!(checks::sp_of(&created), Some(checks::START_SP));
        sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(me).bind(created.to_vec()).execute(&pool).await.unwrap();
        // A purchase above the 5 000 (the game would not send it; a changed
        // client does): refused.
        assert_eq!(
            checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; n], now).await.unwrap(),
            PurchaseCheck::Refused { reason: "price_not_covered", refuse: true }
        );
        // A save with 1 000 000.
        assert_eq!(save(&pool, &c, me, 1_000_000, now).await, SaveCheck::OverBound { reported: 1_000_000, allowed: checks::START_SP });
        assert_eq!(audits(&pool, me, "sp_over_bound").await, 1);
        let again = checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; n], now).await.unwrap();
        if save_mode == Mode::Enforce {
            assert_eq!(stored_sp(&pool, me).await, checks::START_SP, "corrected");
            assert_eq!(again, PurchaseCheck::Refused { reason: "price_not_covered", refuse: true });
            assert_eq!(rows(&pool, me).await, pairs(&[("sp_new_pilot", "enforce"), ("purchase_refused", "enforce"), ("sp_over_bound", "enforce")]));
        } else {
            assert_eq!(stored_sp(&pool, me).await, 1_000_000, "kept");
            assert_eq!(again, PurchaseCheck::Ok { price: price * n as i64 }, "save observed: the account follows the save");
        }
    }
}

// ---- Purchase over the account through VtAdd (campaign rules) ----------------------

fn rules_with(modes: Modes) -> ServerChecks {
    ServerChecks { paired_results: true, modes, rules: SteelboundRules { enabled: true }, ..Default::default() }
}

async fn outcomes(c: &mut PgConnection, player: Uuid, detail: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT outcome FROM audit_log WHERE source = 'server-checks' AND action = 'purchase_refused'
         AND player_id = $1 AND detail = $2 ORDER BY audit_id",
    )
    .bind(player)
    .bind(detail)
    .fetch_all(&mut *c)
    .await
    .unwrap()
}

async fn handed_out(c: &mut PgConnection, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM garage WHERE xuid = $1").bind(player).fetch_one(&mut *c).await.unwrap()
}

async fn bound(c: &mut PgConnection, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT bound FROM sp_account WHERE player_id = $1").bind(player).fetch_one(&mut *c).await.unwrap()
}

/// VtAdd under the campaign rules with the restart modes: two Blades (2 x
/// 4 600 Capcom) over an account of 5 000 are refused (status 2, empty list,
/// no sign-out, nothing handed out) and audited `enforce`; one Blade goes
/// through and is taken off the account. With `purchase = "observe"` the
/// same purchase is handed out and audited `observe`; with `purchase =
/// "off"` (account kept for `save`) it is handed out, not audited, and still
/// taken off the account.
#[tokio::test]
async fn db_w919_purchase_over_the_account_refused_and_audited() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    set_turn(c, 9919, 4, utc(2099, 1, 5, 6, 0)).await;
    let now = Utc::now();
    let run = u64::from(super::integration_tests::account());
    let player = |n: u64| Uuid::from_u64_pair(0x5739_3139_0000_0000 | n, run);

    // enforce (restart modes)
    let (a, (mut cl, _peer)) = (player(1), client(player(1), Faction::Prf));
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 5000)").bind(a).execute(&mut *c).await.unwrap();
    let r = checks::add_vts(c, &rules_with(RESTART), &mut cl, vec![6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![]));
    assert_eq!(outcomes(c, a, "price_not_covered price 9200").await, ["enforce"]);
    assert_eq!(handed_out(c, a).await, 0);
    assert_eq!(bound(c, a).await, 5_000);
    let r = checks::add_vts(c, &rules_with(RESTART), &mut cl, vec![6], now).await.unwrap();
    assert_eq!(vt_add(&r), (0, vec![6]));
    assert_eq!(bound(c, a).await, 400);

    // observe: the same two Blades (the weak Gen 2 limit is per pilot) are
    // handed out, audited as observe and taken off the account.
    let (b, (mut cl, _peer)) = (player(2), client(player(2), Faction::Prf));
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 5000)").bind(b).execute(&mut *c).await.unwrap();
    let observe = Modes { purchase: Mode::Observe, ..RESTART };
    let r = checks::add_vts(c, &rules_with(observe), &mut cl, vec![6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (0, vec![6, 6]));
    assert_eq!(outcomes(c, b, "price_not_covered price 9200").await, ["observe"]);
    assert_eq!(bound(c, b).await, -4_200, "taken off; Nachtrag 3 S1: a debt, not raised to 0");

    // off, account kept for the save check: no audit, still booked.
    let (d, (mut cl, _peer)) = (player(3), client(player(3), Faction::Prf));
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 5000)").bind(d).execute(&mut *c).await.unwrap();
    let off = Modes { purchase: Mode::Off, ..RESTART };
    let r = checks::add_vts(c, &rules_with(off), &mut cl, vec![6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (0, vec![6, 6]));
    assert!(outcomes(c, d, "price_not_covered price 9200").await.is_empty());
    assert_eq!(bound(c, d).await, -4_200, "taken off; Nachtrag 3 S1: a debt, not raised to 0");

    tx.rollback().await.unwrap();
}

// ---- Nachtrag 1 (review 16.12.): M1, S1, K1, NewUserInfo again, S2 -------------------

async fn actions(c: &mut PgConnection, player: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("SELECT action, outcome FROM audit_log WHERE source = 'server-checks' AND player_id = $1 ORDER BY audit_id")
        .bind(player)
        .fetch_all(&mut *c)
        .await
        .unwrap()
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter().map(|(a, o)| (a.to_string(), o.to_string())).collect()
}

/// M1: VtAdd without an account (login, side chosen, NewUserInfo skipped).
/// Before, nothing was compared, audited or booked, so VtAdd in a loop
/// handed out anything. Now the account is opened with the start value
/// (audited `sp_account_missing`): in `enforce` two Blades (9 200) are
/// refused, one (4 600) goes through and is booked, and the next one is
/// refused because the pilot has a VT now (no floor, K1). In `observe` the
/// same is handed out and audited.
#[tokio::test]
async fn db_w919_purchase_without_account() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    set_turn(c, 9919, 4, utc(2099, 1, 5, 6, 0)).await;
    let now = Utc::now();
    let run = u64::from(super::integration_tests::account());
    let player = |n: u64| Uuid::from_u64_pair(0x5739_3139_4D31_0000 | n, run);

    // enforce (restart modes)
    let (a, (mut cl, _peer)) = (player(1), client(player(1), Faction::Prf));
    let r = checks::add_vts(c, &rules_with(RESTART), &mut cl, vec![6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![]));
    assert_eq!(bound(c, a).await, 5_000, "opened with the start value");
    let r = checks::add_vts(c, &rules_with(RESTART), &mut cl, vec![6], now).await.unwrap();
    assert_eq!(vt_add(&r), (0, vec![6]));
    assert_eq!(bound(c, a).await, 400);
    let r = checks::add_vts(c, &rules_with(RESTART), &mut cl, vec![6], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![]), "a VT in the garage: no floor of 5 000 any more");
    assert_eq!(handed_out(c, a).await, 1);
    assert_eq!(
        actions(c, a).await,
        pairs(&[("sp_account_missing", "enforce"), ("purchase_refused", "enforce")]),
        "Nachtrag 4: the second price_not_covered in the turn writes no row"
    );
    assert_eq!(outcomes(c, a, "price_not_covered price 9200").await, ["enforce"]);

    // observe: handed out, audited, booked.
    let (b, (mut cl, _peer)) = (player(2), client(player(2), Faction::Prf));
    let observe = Modes { purchase: Mode::Observe, ..RESTART };
    let r = checks::add_vts(c, &rules_with(observe), &mut cl, vec![6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (0, vec![6, 6]));
    assert_eq!(actions(c, b).await, pairs(&[("sp_account_missing", "observe"), ("purchase_refused", "observe")]));
    assert_eq!(bound(c, b).await, -4_200);

    tx.rollback().await.unwrap();
}

/// K1: the floor of 5 000 applies only while the pilot has no VT (game
/// `0x117EA0`): an account of 0 buys up to 5 000 with an empty garage; with
/// a VT the next purchase is checked against the account alone. Nachtrag 3
/// M1: a VT on **another** side counts too (one pilot, one account).
#[tokio::test]
async fn db_w919_floor_only_without_vt() {
    let Some(pool) = test_pool().await else { return };
    let c = ServerChecks { modes: RESTART, ..super::battle_tests::checks_on(Mode::Off) };
    let round = own_round();
    let now = Utc::now();
    let (ty, price) = cheap_vt(&pool).await;
    let k = (checks::FLOOR_SP / price) as usize;
    let mut conn = pool.acquire().await.unwrap();

    let me = pl(round, 61);
    account(&pool, me, "hsd", 0).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 0)").bind(me).execute(&pool).await.unwrap();
    assert_eq!(checks::check_purchase(&pool, &c, me, Faction::Hsd, &[ty], now).await.unwrap(), PurchaseCheck::Ok { price });
    checks::purchase_done(&pool, &c, me, price).await.unwrap();
    give_vt(&pool, me, ty, 4_200_000_000 + i64::from(round) * 100 + 1, "hsd").await;
    assert_eq!(bound(&mut conn, me).await, checks::FLOOR_SP - price);
    // Within the old floor of 5 000, above the account.
    assert_eq!(
        checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; k], now).await.unwrap(),
        PurchaseCheck::Refused { reason: "price_not_covered", refuse: true }
    );

    // A VT on the other side only: no floor on the empty side either.
    let you = pl(round, 69);
    account(&pool, you, "hsd", 0).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 0)").bind(you).execute(&pool).await.unwrap();
    give_vt(&pool, you, ty, 4_200_000_000 + i64::from(round) * 100 + 2, "prf").await;
    assert_eq!(
        checks::check_purchase(&pool, &c, you, Faction::Hsd, &[ty], now).await.unwrap(),
        PurchaseCheck::Refused { reason: "price_not_covered", refuse: true }
    );
    assert_eq!(bound(&mut conn, you).await, 0);
}

/// S1: SetUserInfo without NewUserInfo. The account starts with the start
/// value, not with the reported one: in the restart modes 99 999 are
/// corrected to 5 000 (audited by the start value check) and a purchase
/// above 5 000 is refused. With `start_sp` and `save` in `observe` both
/// audit and the value stays. A first save at most the start value fits.
#[tokio::test]
async fn db_w919_save_without_new_pilot() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let now = Utc::now();
    let c = ServerChecks { modes: RESTART, ..super::battle_tests::checks_on(Mode::Off) };
    let me = pl(round, 62);
    account(&pool, me, "hsd", 0).await;
    assert_eq!(save(&pool, &c, me, 99_999, now).await, SaveCheck::OverBound { reported: 99_999, allowed: checks::START_SP });
    assert_eq!(stored_sp(&pool, me).await, checks::START_SP);
    let (ty, price) = cheap_vt(&pool).await;
    let n = (checks::START_SP / price + 1) as usize;
    assert_eq!(
        checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; n], now).await.unwrap(),
        PurchaseCheck::Refused { reason: "price_not_covered", refuse: true }
    );
    assert_eq!(rows(&pool, me).await, pairs(&[("sp_new_pilot", "enforce"), ("purchase_refused", "enforce")]));

    let o = ServerChecks { modes: Modes::all(Mode::Observe), ..c.clone() };
    let you = pl(round, 63);
    account(&pool, you, "hsd", 0).await;
    assert_eq!(save(&pool, &o, you, 99_999, now).await, SaveCheck::OverBound { reported: 99_999, allowed: checks::START_SP });
    assert_eq!(stored_sp(&pool, you).await, 99_999);
    assert_eq!(rows(&pool, you).await, pairs(&[("sp_new_pilot", "observe"), ("sp_over_bound", "observe")]));

    let honest = pl(round, 64);
    account(&pool, honest, "hsd", 0).await;
    assert_eq!(save(&pool, &c, honest, 4_000, now).await, SaveCheck::Ok);
    assert!(rows(&pool, honest).await.is_empty());
}

/// NewUserInfo again over a living pilot (his garage stays) does not raise
/// his account to the start value (audited `sp_new_pilot_living`); after
/// DelUserInfo a new pilot starts with the start value again.
#[tokio::test]
async fn db_w919_new_pilot_over_living_pilot() {
    let Some(pool) = test_pool().await else { return };
    let c = ServerChecks { modes: RESTART, ..super::battle_tests::checks_on(Mode::Off) };
    let me = pl(own_round(), 65);
    account(&pool, me, "hsd", 0).await;
    let created = checks::check_new_pilot(&pool, &c, me, pilot_with(checks::START_SP)).await.unwrap();
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(me).bind(created.to_vec()).execute(&pool).await.unwrap();
    checks::purchase_done(&pool, &c, me, 4_600).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(bound(&mut conn, me).await, 400);
    checks::check_new_pilot(&pool, &c, me, pilot_with(checks::START_SP)).await.unwrap();
    assert_eq!(bound(&mut conn, me).await, 400, "not raised by a repeated NewUserInfo");
    assert_eq!(rows(&pool, me).await, pairs(&[("sp_new_pilot_living", "enforce")]));
    sqlx::query("UPDATE accounts SET pilot = NULL WHERE xuid = $1").bind(me).execute(&pool).await.unwrap();
    checks::check_new_pilot(&pool, &c, me, pilot_with(checks::START_SP)).await.unwrap();
    assert_eq!(bound(&mut conn, me).await, checks::START_SP, "a new pilot after DelUserInfo");
}

/// S2: the server refuses a database with an open `reset_state` row (an
/// aborted reset_campaign.sh), not one without the table or with the reset
/// completed. In a transaction that is rolled back.
#[tokio::test]
async fn db_w919_unfinished_reset_refuses_start() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    assert_eq!(super::unfinished_reset(c).await.unwrap(), None, "a database that was never a reset target");
    sqlx::query(
        "CREATE TABLE reset_state (started_at timestamptz NOT NULL DEFAULT now(), completed_at timestamptz,
                                   source text, accounts boolean NOT NULL)",
    )
    .execute(&mut *c)
    .await
    .unwrap();
    sqlx::query("INSERT INTO reset_state (source, accounts) VALUES ('old', true)").execute(&mut *c).await.unwrap();
    let why = super::unfinished_reset(c).await.unwrap().expect("refused");
    assert!(why.contains("did not finish"), "{why}");
    sqlx::query("UPDATE reset_state SET completed_at = now()").execute(&mut *c).await.unwrap();
    assert_eq!(super::unfinished_reset(c).await.unwrap(), None, "completed");
    tx.rollback().await.unwrap();
}

// ---- Nachtrag 2: the delete/create loop --------------------------------------------

/// A VT of `player` in the garage of `side` (handed out by a purchase).
async fn give_vt(pool: &PgPool, player: Uuid, ty: u16, serial: i64, side: &str) {
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction) VALUES ($1, $2, $3, $4::faction)")
        .bind(ty as i16)
        .bind(serial)
        .bind(player)
        .bind(side)
        .execute(pool)
        .await
        .unwrap();
}

/// DelUserInfo keeps the garage; a new pilot next to those VTs starts at 0
/// (the game's 5 000 is the floor of an empty garage, `0x126E30`/`0x117EA0`).
/// Restart modes: delete, create (the game sends 5 000), buy within 5 000 ->
/// the record is corrected to 0, audited `sp_new_pilot_garage`, the purchase
/// refused. `observe`: audited only. A purchase without an account next to
/// VTs opens the account with 0 (M1).
#[tokio::test]
async fn db_w919_delete_create_loop() {
    let Some(pool) = test_pool().await else { return };
    let round = own_round();
    let now = Utc::now();
    let (ty, price) = cheap_vt(&pool).await;
    let k = (checks::START_SP / price) as usize;
    let serial = |n: i64| 4_300_000_000 + i64::from(round) * 100 + n;
    let mut conn = pool.acquire().await.unwrap();

    for (n, modes) in [(66u128, RESTART), (67, Modes::all(Mode::Observe))] {
        let c = ServerChecks { modes, ..super::battle_tests::checks_on(Mode::Off) };
        let enforce = modes.start_sp == Mode::Enforce;
        let me = pl(round, n);
        account(&pool, me, "hsd", 0).await;
        let created = checks::check_new_pilot(&pool, &c, me, pilot_with(checks::START_SP)).await.unwrap();
        assert_eq!(checks::sp_of(&created), Some(checks::START_SP), "first pilot, empty garage");
        sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(me).bind(created.to_vec()).execute(&pool).await.unwrap();
        assert_eq!(checks::check_purchase(&pool, &c, me, Faction::Hsd, &[ty], now).await.unwrap(), PurchaseCheck::Ok { price });
        checks::purchase_done(&pool, &c, me, price).await.unwrap();
        give_vt(&pool, me, ty, serial(n as i64), "hsd").await;
        // DelUserInfo (command::del_user_info), then NewUserInfo on the same side.
        sqlx::query("UPDATE accounts SET pilot = NULL, faction = 'none' WHERE xuid = $1").bind(me).execute(&pool).await.unwrap();
        let again = checks::check_new_pilot(&pool, &c, me, pilot_with(checks::START_SP)).await.unwrap();
        sqlx::query("UPDATE accounts SET pilot = $2, faction = 'hsd' WHERE xuid = $1").bind(me).bind(again.to_vec()).execute(&pool).await.unwrap();
        let got = checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; k], now).await.unwrap();
        if enforce {
            assert_eq!(checks::sp_of(&again), Some(0), "next to the old VT the new pilot starts at 0");
            assert_eq!(bound(&mut conn, me).await, 0);
            assert_eq!(got, PurchaseCheck::Refused { reason: "price_not_covered", refuse: true });
            assert_eq!(rows(&pool, me).await, pairs(&[("sp_new_pilot_garage", "enforce"), ("purchase_refused", "enforce")]));
        } else {
            assert_eq!(checks::sp_of(&again), Some(checks::START_SP), "observe changes nothing");
            assert_eq!(got, PurchaseCheck::Ok { price: price * k as i64 });
            assert_eq!(rows(&pool, me).await, pairs(&[("sp_new_pilot_garage", "observe")]));
        }
    }

    // M1 next to VTs: the missing account is opened with 0.
    let c = ServerChecks { modes: RESTART, ..super::battle_tests::checks_on(Mode::Off) };
    let he = pl(round, 68);
    account(&pool, he, "hsd", 0).await;
    give_vt(&pool, he, ty, serial(68), "hsd").await;
    assert_eq!(
        checks::check_purchase(&pool, &c, he, Faction::Hsd, &[ty], now).await.unwrap(),
        PurchaseCheck::Refused { reason: "price_not_covered", refuse: true }
    );
    assert_eq!(bound(&mut conn, he).await, 0);
    assert_eq!(rows(&pool, he).await, pairs(&[("sp_account_missing", "enforce"), ("purchase_refused", "enforce")]));
}

// ---- Nachtrag 3 (security review of 27130f8..ea2620d) -------------------------------

/// start value, save and purchase enforced (capture observed).
const SAVE_ENFORCE: Modes = Modes { start_sp: Mode::Enforce, save: Mode::Enforce, purchase: Mode::Enforce, capture: Mode::Observe };

fn enforcing(modes: Modes) -> ServerChecks {
    ServerChecks { modes, ..super::battle_tests::checks_on(Mode::Off) }
}

/// M1: a side change does not open the floor again. (a) A pilot with VTs on
/// HSD and 400 supply points moves to an empty PRF side and saves 5 000 (the
/// game's floor there): corrected to 400; back on HSD a purchase above 400
/// is refused. (b) DelUserInfo (side `none`) and NewUserInfo on the empty
/// PRF side next to the HSD VT: start value 0.
#[tokio::test]
async fn db_w919_side_change_keeps_no_floor() {
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let round = own_round();
    let now = Utc::now();
    let (ty, price) = cheap_vt(&pool).await;
    let mut conn = pool.acquire().await.unwrap();

    let me = pl(round, 81);
    account(&pool, me, "hsd", 400).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 400)").bind(me).execute(&pool).await.unwrap();
    give_vt(&pool, me, ty, 4_400_000_000 + i64::from(round) * 100 + 1, "hsd").await;
    sqlx::query("UPDATE accounts SET faction = 'prf' WHERE xuid = $1").bind(me).execute(&pool).await.unwrap();
    assert_eq!(save(&pool, &c, me, 5_000, now).await, SaveCheck::OverBound { reported: 5_000, allowed: 400 });
    assert_eq!(stored_sp(&pool, me).await, 400);
    sqlx::query("UPDATE accounts SET faction = 'hsd' WHERE xuid = $1").bind(me).execute(&pool).await.unwrap();
    let n = (400 / price + 1) as usize;
    assert_eq!(
        checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; n], now).await.unwrap(),
        PurchaseCheck::Refused { reason: "price_not_covered", refuse: true }
    );
    assert_eq!(bound(&mut conn, me).await, 400);

    let you = pl(round, 82);
    account(&pool, you, "hsd", 0).await;
    give_vt(&pool, you, ty, 4_400_000_000 + i64::from(round) * 100 + 2, "hsd").await;
    sqlx::query("UPDATE accounts SET pilot = NULL, faction = 'none' WHERE xuid = $1").bind(you).execute(&pool).await.unwrap();
    let created = checks::check_new_pilot(&pool, &c, you, pilot_with(checks::START_SP)).await.unwrap();
    assert_eq!(checks::sp_of(&created), Some(0), "VT on another side: start value 0");
    assert_eq!(bound(&mut conn, you).await, 0);
    assert_eq!(rows(&pool, you).await, pairs(&[("sp_new_pilot_garage", "enforce")]));
}

/// M2: DelUserInfo + NewUserInfo keeps the credited round bonus (and saves
/// waiting for a settlement); only the bound is new.
#[tokio::test]
async fn db_w919_new_pilot_keeps_round_bonus() {
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let me = pl(own_round(), 83);
    account(&pool, me, "hsd", 0).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound, bonus_round, pending_reported, pending_spent) VALUES ($1, 9000, 7, 9100, 100)")
        .bind(me)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE accounts SET pilot = NULL, faction = 'none' WHERE xuid = $1").bind(me).execute(&pool).await.unwrap();
    checks::check_new_pilot(&pool, &c, me, pilot_with(checks::START_SP)).await.unwrap();
    let kept: (i64, Option<i16>, Option<i64>, i64) =
        sqlx::query_as("SELECT bound, bonus_round, pending_reported, pending_spent FROM sp_account WHERE player_id = $1")
            .bind(me)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kept, (checks::START_SP, Some(7), Some(9_100), 100));
}

/// M3: the round bonus only for the round just closed, once per pilot; the
/// running round, a future round and older rounds are not credited (the
/// caller answers 0 points) and audited once each.
#[tokio::test]
async fn db_w919_round_bonus_only_closed_round() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cur: i16 = 32_100;
    set_turn(c, cur, 1, utc(2099, 2, 1, 6, 0)).await;
    let me = Uuid::from_u64_pair(0x5739_3139_4D33_0001, u64::from(super::integration_tests::account()));
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 0)").bind(me).execute(&mut *c).await.unwrap();
    let ch = enforcing(SAVE_ENFORCE);
    for (round, want) in [(cur, false), (cur + 1, false), (cur - 2, false), (1, false), (cur - 1, true), (cur - 1, false)] {
        assert_eq!(checks::credit_round_bonus_in(c, &ch, me, round, 1_000).await.unwrap(), want, "round {round}");
    }
    assert_eq!(bound(c, me).await, 1_000, "credited once");
    let refused: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE player_id = $1 AND action = 'round_bonus_refused'")
        .bind(me)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    // Nachtrag 4: one row per reason (not_the_closed_round, already_credited).
    assert_eq!(refused, 2);
    tx.rollback().await.unwrap();
}

/// S1: two sessions of one player buy at the same time; check and booking
/// run in one transaction under the pilot's lock, so the second sees the
/// first booking: one purchase goes through, the other is refused. A
/// missing account is opened once.
#[tokio::test]
async fn db_w919_parallel_purchases() {
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let round = own_round();
    let (ty, price) = cheap_vt(&pool).await;
    // As many VTs as fit into 5 000 once, not twice.
    let n = (checks::START_SP / price) as usize;
    let total = price * n as i64;
    for (k, open) in [(84u128, true), (85, false)] {
        let me = pl(round, k);
        account(&pool, me, "hsd", 0).await;
        give_vt(&pool, me, ty, 4_400_000_000 + i64::from(round) * 100 + k as i64, "hsd").await;
        if open {
            sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 5000)").bind(me).execute(&pool).await.unwrap();
        } else {
            // No account and a VT: opened with 0, nothing goes through.
        }
        let session = || {
            let (pool, c) = (pool.clone(), c.clone());
            let types = vec![ty; n];
            async move {
                let mut conn = pool.acquire().await.unwrap();
                let mut tx = conn.begin().await.unwrap();
                let r = checks::check_purchase_in(&mut tx, &c, me, Faction::Hsd, &types, Utc::now()).await.unwrap();
                // Give the other session time to run its check meanwhile.
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                if matches!(r, PurchaseCheck::Ok { .. }) {
                    checks::purchase_done_in(&mut tx, &c, me, total).await.unwrap();
                }
                tx.commit().await.unwrap();
                r
            }
        };
        let (a, b) = tokio::join!(session(), session());
        let ok = [&a, &b].iter().filter(|r| matches!(r, PurchaseCheck::Ok { .. })).count();
        let mut conn = pool.acquire().await.unwrap();
        if open {
            assert_eq!(ok, 1, "{a:?} {b:?}");
            assert_eq!(bound(&mut conn, me).await, 5_000 - total);
        } else {
            assert_eq!(ok, 0, "{a:?} {b:?}");
            assert_eq!(bound(&mut conn, me).await, 0);
            assert_eq!(rows(&pool, me).await.iter().filter(|r| r.0 == "sp_account_missing").count(), 1);
        }
    }
}

/// S2: during an open battle (a sortie the pilot can start himself) a
/// purchase counts on at most the account plus the pay of one battle
/// without an opponent, never on the saved value.
#[tokio::test]
async fn db_w919_open_battle_purchase() {
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let round = own_round();
    let now = Utc::now();
    let (ty, price) = cheap_vt(&pool).await;
    let me = pl(round, 86);
    account(&pool, me, "hsd", 1_000).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 1000)").bind(me).execute(&pool).await.unwrap();
    give_vt(&pool, me, ty, 4_400_000_000 + i64::from(round) * 100 + 6, "hsd").await;
    sortie(&pool, me, "hsd", &[ty as i16], now - Duration::minutes(1)).await;
    assert_eq!(save(&pool, &c, me, 900_000, now).await, SaveCheck::Pending);
    let max = 1_000 + checks::open_battle_pay_max(&c);
    let over = (max / price + 1) as usize;
    assert_eq!(
        checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; over], now).await.unwrap(),
        PurchaseCheck::Refused { reason: "price_not_covered", refuse: true }
    );
    let within = (max / price) as usize;
    assert_eq!(
        checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; within], now).await.unwrap(),
        PurchaseCheck::Ok { price: price * within as i64 }
    );
}

/// S3: the settlement raises the account to the floor only for a pilot
/// without any VT.
#[tokio::test]
async fn db_w919_settlement_floor_only_without_vt() {
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let round = own_round();
    let (ty, _) = cheap_vt(&pool).await;
    let settled = |player: Uuid| super::battle::SettledPilot {
        player_id: player,
        won: Some(true),
        points: Vec::new(),
        own_vt: None,
        enemies: Vec::new(),
        unseen_opponents: 0,
        fought_secs: None,
    };
    let pay = checks::open_battle_pay_max(&c);
    for (k, with_vt, want) in [(87u128, true, pay), (88, false, checks::FLOOR_SP + pay)] {
        let me = pl(round, k);
        account(&pool, me, "hsd", 0).await;
        sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 0)").bind(me).execute(&pool).await.unwrap();
        if with_vt {
            give_vt(&pool, me, ty, 4_400_000_000 + i64::from(round) * 100 + k as i64, "hsd").await;
        }
        let mut tx = pool.begin().await.unwrap();
        checks::credit_battle(&mut tx, &c, 0, &[settled(me)], Utc::now()).await.unwrap();
        tx.commit().await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(bound(&mut conn, me).await, want, "with a VT: {with_vt}");
    }
}

/// Nachtrag 3 (time lapse): a sortie with a VT the server does not have in
/// the pilot's garage (taken by a capture the server let through) is not
/// recorded in battle_vt, but the gateway marks it; the game's save with the
/// pay, sent before the report, waits for the settlement instead of being
/// corrected. Once a result is in, the marker no longer holds the save.
#[tokio::test]
async fn db_w919_unknown_vt_sortie_waits() {
    use crate::core_api::gateway::{GatewayCore, SortieRecord};
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let core = super::tests::test_core(&pool).await;
    let me = pl(own_round(), 89);
    let now = Utc::now();
    account(&pool, me, "hsd", 1_000).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 1000)").bind(me).execute(&pool).await.unwrap();
    core.record_sortie(SortieRecord { identity_id: me, player_id: me, faction: Faction::Hsd, vts: vec![(2, 4_123_456)] })
        .await
        .unwrap();
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM battle_vt WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
    assert_eq!(recorded, 0, "a VT not in the garage is not a recorded sortie");
    assert_eq!(save(&pool, &c, me, 9_000, Utc::now()).await, SaveCheck::Pending);
    assert_eq!(stored_sp(&pool, me).await, 9_000, "not corrected while the battle is open");
    // Without the marker (sortie two hours ago) the same save is compared.
    sqlx::query("UPDATE sp_account SET sortie_at = now() - interval '3 hours' WHERE player_id = $1").bind(me).execute(&pool).await.unwrap();
    assert!(matches!(save(&pool, &c, me, 9_000, now).await, SaveCheck::OverBound { .. }));
}

// ---- Nachtrag 4 (re-review) ----------------------------------------------------------

/// MUSS 1: a debt does not go away with a new pilot. Through VtAdd: during an
/// open battle the pilot buys up to the account plus one battle's pay (a
/// debt), deletes and creates his pilot; the next purchase is refused.
#[tokio::test]
async fn db_w919_new_pilot_keeps_debt() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    set_turn(c, 9919, 4, utc(2099, 1, 5, 6, 0)).await;
    let cfg = rules_with(RESTART);
    let now = Utc::now();
    let a = Uuid::from_u64_pair(0x5739_3139_4D34_0001, u64::from(super::integration_tests::account()));
    let (mut cl, _peer) = client(a, Faction::Prf);
    sqlx::query("INSERT INTO accounts (xuid, faction, pilot) VALUES ($1, 'prf', $2)").bind(a).bind(pilot_with(1_000).to_vec()).execute(&mut *c).await.unwrap();
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction) VALUES (5, 4499000001, $1, 'prf')").bind(a).execute(&mut *c).await.unwrap();
    // An open battle (a sortie without a result) and a save of 900 000 waiting for it.
    sqlx::query("INSERT INTO sp_account (player_id, bound, pending_reported, sortie_at) VALUES ($1, 1000, 900000, now())")
        .bind(a)
        .execute(&mut *c)
        .await
        .unwrap();
    let price = checks::price_of(c, cfg.rules, Faction::Prf, &[5]).await.unwrap();
    let max = 1_000 + checks::open_battle_pay_max(&cfg);
    let k = (max / price) as usize;
    assert!(price * k as i64 > 1_000, "the purchase leaves a debt");
    let r = checks::add_vts(c, &cfg, &mut cl, vec![5; k], now).await.unwrap();
    assert_eq!(vt_add(&r).1.len(), k);
    let debt = 1_000 - price * k as i64;
    assert_eq!(bound(c, a).await, debt);
    // DelUserInfo + NewUserInfo.
    sqlx::query("UPDATE accounts SET pilot = NULL, faction = 'none' WHERE xuid = $1").bind(a).execute(&mut *c).await.unwrap();
    let created = checks::check_new_pilot_in(c, &cfg, a, pilot_with(checks::START_SP)).await.unwrap();
    assert_eq!(checks::sp_of(&created), Some(0));
    assert_eq!(bound(c, a).await, debt, "the debt stays");
    sqlx::query("UPDATE accounts SET pilot = $2, faction = 'prf' WHERE xuid = $1").bind(a).bind(created.to_vec()).execute(&mut *c).await.unwrap();
    let r = checks::add_vts(c, &cfg, &mut cl, vec![5], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![]));
    tx.rollback().await.unwrap();
}

/// SOLL 1: repeated refusals with changing client values write one row per
/// action, outcome and reason in a turn (the values of the first one).
#[tokio::test]
async fn db_w919_audit_once_ignores_client_values() {
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let round = own_round();
    let now = Utc::now();
    let (ty, price) = cheap_vt(&pool).await;
    let me = pl(round, 93);
    account(&pool, me, "hsd", 0).await;
    give_vt(&pool, me, ty, 4_500_000_000 + i64::from(round) * 100 + 1, "hsd").await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 0)").bind(me).execute(&pool).await.unwrap();
    for n in 1..=5usize {
        assert!(matches!(checks::check_purchase(&pool, &c, me, Faction::Hsd, &vec![ty; n], now).await.unwrap(), PurchaseCheck::Refused { .. }));
    }
    sqlx::query("UPDATE accounts SET pilot = NULL WHERE xuid = $1").bind(me).execute(&pool).await.unwrap();
    for sp in [6_000, 7_000, 8_000] {
        checks::check_new_pilot(&pool, &c, me, pilot_with(sp)).await.unwrap();
    }
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT action, detail FROM audit_log WHERE source = 'server-checks' AND player_id = $1 ORDER BY audit_id")
            .bind(me)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [("purchase_refused", format!("price_not_covered price {price}")), ("sp_new_pilot_garage", "new_pilot reported 6000 start 0".to_string())]
            .map(|(a, d)| (a.to_string(), d))
            .to_vec()
    );
}

/// SOLL 2: a second sortie without a result does not move the marker, so a
/// waiting save is compared once the window of the first sortie has ended:
/// the earlier (inflated) save is audited and the pending values are gone.
#[tokio::test]
async fn db_w919_sortie_marker_window() {
    use crate::core_api::gateway::{GatewayCore, SortieRecord};
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let core = super::tests::test_core(&pool).await;
    let me = pl(own_round(), 94);
    account(&pool, me, "hsd", 1_000).await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 1000)").bind(me).execute(&pool).await.unwrap();
    let sortie = || SortieRecord { identity_id: me, player_id: me, faction: Faction::Hsd, vts: vec![(2, 4_123_457)] };
    core.record_sortie(sortie()).await.unwrap();
    let first: DateTime<Utc> = sqlx::query_scalar("SELECT sortie_at FROM sp_account WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
    assert_eq!(save(&pool, &c, me, 900_000, Utc::now()).await, SaveCheck::Pending);
    assert_eq!(save(&pool, &c, me, 2_000, Utc::now()).await, SaveCheck::Pending);
    core.record_sortie(sortie()).await.unwrap();
    let second: DateTime<Utc> = sqlx::query_scalar("SELECT sortie_at FROM sp_account WHERE player_id = $1").bind(me).fetch_one(&pool).await.unwrap();
    assert_eq!(first, second, "a sortie without a result does not move the marker");
    // The window of the first sortie has ended.
    sqlx::query("UPDATE sp_account SET sortie_at = now() - interval '3 hours' WHERE player_id = $1").bind(me).execute(&pool).await.unwrap();
    assert_eq!(save(&pool, &c, me, 2_000, Utc::now()).await, SaveCheck::Ok);
    let earlier: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE player_id = $1 AND action = 'sp_over_bound' AND detail = 'reported 900000 allowed 5000 earlier_save'",
    )
    .bind(me)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(earlier, 1, "the inflated save is compared after the window");
    let pending: (Option<i64>, Option<i64>) = sqlx::query_as("SELECT pending_reported, pending_peak FROM sp_account WHERE player_id = $1")
        .bind(me)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(pending, (None, None));
}

/// KANN 1: no round bonus for round 0 in round 1.
#[tokio::test]
async fn db_w919_no_round_bonus_for_round_zero() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    sqlx::query("DELETE FROM settings").execute(&mut *c).await.unwrap();
    set_turn(c, 1, 1, utc(2099, 2, 1, 6, 0)).await;
    let me = Uuid::from_u64_pair(0x5739_3139_4D34_0002, u64::from(super::integration_tests::account()));
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 0)").bind(me).execute(&mut *c).await.unwrap();
    assert!(!checks::credit_round_bonus_in(c, &enforcing(SAVE_ENFORCE), me, 0, 1_000).await.unwrap());
    assert_eq!(bound(c, me).await, 0);
    tx.rollback().await.unwrap();
}

// ---- Nachtrag 5: supply points from the floor are not transferable ------------------

/// A pilot without any VT gives his supply points away by TradeUserInfo,
/// saves (the floor raises him again at the HQ) and gives again: only what
/// lies above his floor moves; the rest is refused and audited, and the
/// receiver's save with the whole gift is corrected (`enforce`).
#[tokio::test]
async fn db_w919_floor_money_not_transferable() {
    let Some(pool) = test_pool().await else { return };
    let c = enforcing(SAVE_ENFORCE);
    let round = own_round();
    let now = Utc::now();
    let (ty, _) = cheap_vt(&pool).await;
    let (a, b) = (pl(round, 95), pl(round, 96));
    account(&pool, a, "hsd", 8_000).await;
    account(&pool, b, "hsd", 1_000).await;
    give_vt(&pool, b, ty, 4_600_000_000 + i64::from(round) * 100 + 1, "hsd").await;
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 8000), ($2, 1000)").bind(a).bind(b).execute(&pool).await.unwrap();
    let trade = |sides: [(Uuid, Option<i64>, Option<i64>); 2]| {
        let (pool, c) = (pool.clone(), c.clone());
        async move {
            let mut tx = pool.begin().await.unwrap();
            let moved = checks::credit_trade(&mut tx, &c, sides).await.unwrap();
            tx.commit().await.unwrap();
            moved
        }
    };
    let mut conn = pool.acquire().await.unwrap();
    // A hands B all 8 000: only the 3 000 above A's floor move.
    assert_eq!(trade([(a, Some(8_000), Some(0)), (b, Some(1_000), Some(9_000))]).await, 3_000);
    assert_eq!((bound(&mut conn, a).await, bound(&mut conn, b).await), (5_000, 4_000));
    // A saves 0; his empty garage gives him the floor again at the HQ.
    assert_eq!(save(&pool, &c, a, 0, now).await, SaveCheck::Ok);
    assert_eq!(save(&pool, &c, a, 5_000, now).await, SaveCheck::Ok, "the floor of an empty garage");
    // A hands B those 5 000: nothing moves.
    assert_eq!(trade([(a, Some(5_000), Some(0)), (b, Some(9_000), Some(14_000))]).await, 0);
    assert_eq!(bound(&mut conn, b).await, 4_000);
    // B's save with both gifts is corrected to what he really got.
    assert_eq!(save(&pool, &c, b, 14_000, now).await, SaveCheck::OverBound { reported: 14_000, allowed: 4_000 });
    let refused: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE player_id = $1 AND action = 'sp_trade_refused' ORDER BY audit_id")
            .bind(a)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(refused, ["trade_floor handed 8000 moved 3000 floor 5000"], "audited once per turn (reason trade_floor)");
}
