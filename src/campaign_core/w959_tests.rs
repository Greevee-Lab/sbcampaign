// SPDX-License-Identifier: AGPL-3.0-only
//! W959: a VT can only be captured when it is in the garage of another pilot
//! of another side and out on a sortie, in every capture mode but `off`
//! (`checks::capture_hard`). Bots have no garage and are never captured
//! (KONZEPT §1/§3.4); a VT in a human's hangar never changes hands through
//! a capture. The battle window (W820) still follows `modes.capture`.
//!
//! The cases run the way the service does (`SbCampaignCore::capture_vts`):
//! check and capture in one transaction, with the campaign rules
//! (`hangar::capture`) and with the upstream command (`command::vt_capture_in`,
//! global configuration, rules off). Synthetic data only.

use super::{
    battle_tests::{checks_on, own_round, pl},
    checks::{self, CaptureRefusal, Mode},
    checks_tests::{audits, sortie},
    tests::{global_pool, globals_runtime, session, test_pool},
};
use crate::client::{Client, Faction};
use crate::command::{self, VTEntry, tx::TxCommand};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// VT type of the cases (synthetic hangar value 15, `hangar_tests::test_values`).
const T: i16 = 5;

async fn put(pool: &PgPool, owner: Uuid, faction: &str, serial: i64, sortied: bool) {
    sqlx::query(
        "INSERT INTO garage (\"type\", \"serial\", xuid, faction, sortied) VALUES ($1, $2, $3, $4::faction, $5)
         ON CONFLICT (\"type\", \"serial\") DO UPDATE SET xuid = excluded.xuid, faction = excluded.faction, sortied = excluded.sortied",
    )
    .bind(T)
    .bind(serial)
    .bind(owner)
    .bind(faction)
    .bind(sortied)
    .execute(pool)
    .await
    .unwrap();
}

async fn row(pool: &PgPool, serial: i64) -> Option<(Uuid, String, bool)> {
    sqlx::query_as("SELECT xuid, faction::text, sortied FROM garage WHERE \"type\" = $1 AND \"serial\" = $2")
        .bind(T)
        .bind(serial)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// Reasons and outcomes of the pilot's `capture_refused_hard` rows.
async fn hard_rows(pool: &PgPool, player: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT split_part(detail, ' ', 1), outcome FROM audit_log
         WHERE player_id = $1 AND action = 'capture_refused_hard' ORDER BY 1",
    )
    .bind(player)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[test]
fn w959_capture_hard_table() {
    let (me, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let cases: [(&str, Option<(Uuid, &str, bool)>, Result<(), CaptureRefusal>); 7] = [
        ("enemy VT on a sortie", Some((other, "prf", true)), Ok(())),
        ("bot VT: no garage row", None, Err(CaptureRefusal::NoGarage)),
        ("own VT on the own side", Some((me, "hsd", true)), Err(CaptureRefusal::OwnVt)),
        ("own VT on another side", Some((me, "prf", true)), Err(CaptureRefusal::OwnVt)),
        ("team mate's VT", Some((other, "hsd", true)), Err(CaptureRefusal::OwnSide)),
        ("enemy VT in his hangar", Some((other, "prf", false)), Err(CaptureRefusal::NotSortied)),
        ("team mate's VT in his hangar", Some((other, "hsd", false)), Err(CaptureRefusal::OwnSide)),
    ];
    for (name, r, want) in cases {
        assert_eq!(checks::capture_hard(r, me, "hsd"), want, "{name}");
    }
    let reasons: Vec<&str> =
        [CaptureRefusal::NoGarage, CaptureRefusal::OwnVt, CaptureRefusal::OwnSide, CaptureRefusal::NotSortied].iter().map(|r| r.as_str()).collect();
    assert_eq!(reasons, ["no_garage", "own_vt", "own_side", "not_sortied"]);
}

/// The VTs of one case set; `base` keeps the serials apart per mode and path.
struct Case {
    me: Uuid,
    victim: Uuid,
    honest: i64,
    bot: i64,
    hangar: i64,
    mate_vt: i64,
    own_vt: i64,
    stranger_vt: i64,
}

impl Case {
    fn list(&self) -> Vec<VTEntry> {
        [self.honest, self.bot, self.hangar, self.mate_vt, self.own_vt, self.stranger_vt].iter().map(|&s| VTEntry::new(T as u16, s as u32)).collect()
    }
}

/// One battle (me and the enemy sortie together, a team mate too; a stranger
/// fought 100 min earlier) and one VT of every kind:
/// - `honest`: the enemy's VT, out on the sortie of this battle;
/// - `bot`: a bot's VT, no garage row (what 0.10.0 let through);
/// - `hangar`: the same (type, serial) as a VT in another human's hangar
///   (enemy side, not sortied): a bot VT colliding with it would have moved it;
/// - `mate_vt`: the team mate's VT on the sortie;
/// - `own_vt`: a VT of mine on the enemy side (a garage of my other side);
/// - `stranger_vt`: an enemy VT out on a sortie of another battle.
async fn case(pool: &PgPool, n: u128, base: i64, now: DateTime<Utc>) -> Case {
    let round = own_round();
    let (me, foe, mate, victim, stranger) = (pl(round, n), pl(round, n + 1), pl(round, n + 2), pl(round, n + 3), pl(round, n + 4));
    let serial = |k: i64| 3_959_000_000 + i64::from(round) * 1_000 + base + k;
    sortie(pool, me, "hsd", &[T], now - Duration::minutes(10)).await;
    sortie(pool, foe, "prf", &[T], now - Duration::minutes(10) + Duration::seconds(30)).await;
    sortie(pool, mate, "hsd", &[T], now - Duration::minutes(10)).await;
    sortie(pool, stranger, "prf", &[T], now - Duration::minutes(100)).await;
    let c = Case {
        me,
        victim,
        honest: serial(1),
        bot: serial(2),
        hangar: serial(3),
        mate_vt: serial(4),
        own_vt: serial(5),
        stranger_vt: serial(6),
    };
    put(pool, foe, "prf", c.honest, true).await;
    sqlx::query("DELETE FROM garage WHERE \"type\" = $1 AND \"serial\" = $2").bind(T).bind(c.bot).execute(pool).await.unwrap();
    put(pool, victim, "prf", c.hangar, false).await;
    put(pool, mate, "hsd", c.mate_vt, true).await;
    put(pool, me, "prf", c.own_vt, true).await;
    put(pool, stranger, "prf", c.stranger_vt, true).await;
    c
}

/// What every mode but `off` must give after the capture.
async fn assert_after(pool: &PgPool, c: &Case, mode: Mode, got: &[(u16, u32)]) {
    // The honest capture goes through in both modes; the stranger's VT only
    // in observe (the window follows `modes.capture`); nothing else.
    let mut want = vec![(T as u16, c.honest as u32)];
    if mode == Mode::Observe {
        want.push((T as u16, c.stranger_vt as u32));
    }
    assert_eq!(got, want.as_slice(), "{mode:?}: captured");
    assert_eq!(row(pool, c.honest).await, Some((c.me, "hsd".into(), false)), "{mode:?}: the honest capture moved");
    assert_eq!(row(pool, c.bot).await, None, "{mode:?}: no garage row for the bot VT");
    assert_eq!(row(pool, c.hangar).await, Some((c.victim, "prf".into(), false)), "{mode:?}: the hangar VT stays with its owner");
    let hard = hard_rows(pool, c.me).await;
    let want_hard: Vec<(String, String)> =
        ["no_garage", "not_sortied", "own_side", "own_vt"].iter().map(|r| (r.to_string(), "enforce".to_string())).collect();
    assert_eq!(hard, want_hard, "{mode:?}: one hard refusal per reason, outcome enforce");
    // The window check is unchanged: the stranger's VT is its only refusal.
    assert_eq!(audits(pool, c.me, "capture_refused").await, 1, "{mode:?}: window refusal audited once");
}

/// Campaign rules (`hangar::capture`), as `SbCampaignCore::capture_vts`:
/// check and capture in one transaction, observe and enforce.
#[tokio::test]
async fn db_w959_capture_hard_rule_with_the_rules() {
    let Some(pool) = test_pool().await else { return };
    super::hangar::init_with(super::hangar_tests::test_values());
    let now = Utc::now();
    for (i, mode) in [Mode::Observe, Mode::Enforce].into_iter().enumerate() {
        let c = case(&pool, 10 + 10 * i as u128, 100 * i as i64, now).await;
        let checks = checks_on(mode);
        let mut tx = pool.begin().await.unwrap();
        let allowed = checks::check_capture_in(&mut tx, &checks, c.me, Faction::Hsd, c.list(), now).await.unwrap();
        let vts: Vec<(u16, u32)> = allowed.iter().map(|v| (v.id(), v.serial())).collect();
        let got = super::hangar::capture(&mut tx, c.me, Faction::Hsd, &vts, now, None).await.unwrap();
        tx.commit().await.unwrap();
        assert_after(&pool, &c, mode, &got).await;

        // K2: the same refused list again writes no new hard row.
        let again = checks::check_capture(&pool, &checks, c.me, Faction::Hsd, vec![VTEntry::new(T as u16, c.bot as u32)], now).await.unwrap();
        assert!(again.is_empty(), "{mode:?}: the bot VT is refused again");
        assert_eq!(hard_rows(&pool, c.me).await.len(), 4, "{mode:?}: at most one row per reason and turn");
    }
}

/// `off` is the upstream behaviour: no check, no audit.
#[tokio::test]
async fn db_w959_capture_off_checks_nothing() {
    let Some(pool) = test_pool().await else { return };
    let now = Utc::now();
    let c = case(&pool, 40, 300, now).await;
    let checks = checks_on(Mode::Off);
    let allowed = checks::check_capture(&pool, &checks, c.me, Faction::Hsd, c.list(), now).await.unwrap();
    assert_eq!(allowed.len(), 6);
    assert!(hard_rows(&pool, c.me).await.is_empty());
}

/// The rows checked stay locked until the capture's transaction ends: the
/// owner's VtReturn (or a trade) cannot put the VT back into his hangar
/// between check and capture.
#[tokio::test]
async fn db_w959_checked_rows_stay_locked_until_the_capture() {
    let Some(pool) = test_pool().await else { return };
    let now = Utc::now();
    let c = case(&pool, 50, 400, now).await;
    let checks = checks_on(Mode::Enforce);
    let mut tx = pool.begin().await.unwrap();
    let allowed = checks::check_capture_in(&mut tx, &checks, c.me, Faction::Hsd, vec![VTEntry::new(T as u16, c.honest as u32)], now).await.unwrap();
    assert_eq!(allowed.len(), 1);
    let mut other = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '300ms'").execute(&mut *other).await.unwrap();
    let err = sqlx::query("UPDATE garage SET sortied = false WHERE \"type\" = $1 AND \"serial\" = $2")
        .bind(T)
        .bind(c.honest)
        .execute(&mut *other)
        .await
        .expect_err("the checked row is locked");
    assert_eq!(err.as_database_error().and_then(|e| e.code()).as_deref(), Some("55P03"), "lock_not_available");
    other.rollback().await.unwrap();
    tx.rollback().await.unwrap();
}

/// Upstream VtCapture (global configuration, rules off) after the check in
/// the same transaction: a bot VT is not created, a hangar VT not moved.
#[test]
fn db_w959_capture_hard_rule_upstream() {
    globals_runtime().block_on(capture_hard_rule_upstream());
}

async fn capture_hard_rule_upstream() {
    let Some(pool) = global_pool().await else { return };
    assert!(!crate::get_config().steelbound_rules.enabled, "loc.toml keeps the rules off");
    let now = Utc::now();
    for (i, mode) in [Mode::Observe, Mode::Enforce].into_iter().enumerate() {
        let c = case(&pool, 60 + 10 * i as u128, 500 + 100 * i as i64, now).await;
        let checks = checks_on(mode);
        let (ours, _theirs) = tokio::io::duplex(64);
        let mut client: Client = session(Box::new(ours));
        client.xuid = c.me;
        client.faction = Faction::Hsd;
        let mut tx = pool.begin().await.unwrap();
        let allowed = checks::check_capture_in(&mut tx, &checks, c.me, Faction::Hsd, c.list(), now).await.unwrap();
        let answer = command::vt_capture_in(&mut tx, &mut client, "Synth".into(), allowed).await.unwrap();
        tx.commit().await.unwrap();
        let got: Vec<(u16, u32)> = match answer {
            TxCommand::VtCapture { status: 0, vt_list, .. } => vt_list.iter().map(|v| (v.id(), v.serial())).collect(),
            other => panic!("unexpected {other}"),
        };
        assert_after(&pool, &c, mode, &got).await;
    }
}
