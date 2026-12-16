// SPDX-License-Identifier: AGPL-3.0-only
//! W829: integration of the first wave (W820 pairing and server checks, W821
//! clock and economy, W823 Elo and bot plan). Synthetic data only.
//!
//! - a paired battle gives war points and an Elo update (campaign rules on),
//!   and no Elo with the rules off;
//! - a purchase outside the release or over a limit is refused with status 2
//!   and audited; a purchase the account cannot cover is refused as a whole;
//! - the bot plan's catalog uses the release by turn of the campaign rules;
//! - with the rules and the server checks off VtAdd is upstream;
//! - one round in time lapse with purchases, battles, Elo and the turn change.
//!
//! Database tests that change the clock run in one transaction that is rolled
//! back (like the W821 tests); the core rows (players, Elo) they need are
//! committed, with player ids of their own.

use super::{
    battle::{self, ScoredPilot, rated_battle},
    bot_plan::{self, PlanSide},
    bot_strength,
    checks::{self, Mode, Modes, ServerChecks},
    economy::{self, SteelboundRules, VtClass},
    identity::resolve_identity,
    rating,
    takt::{self, ChangeOutcome},
    takt_tests::{CountingHooks, W821_DB, isolate, set_turn, utc},
    tests::{core_pool, global_pool, globals_runtime, session, test_pool},
};
use crate::{
    client::{Client, Faction},
    command::tx::TxCommand,
    core_api::{Provider, VerifiedBy},
};
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection, PgPool};
use uuid::Uuid;

const RULES: SteelboundRules = SteelboundRules { enabled: true };

/// Server checks of these tests: pairing on, `observe`, campaign rules as given.
fn cfg_of(rules: bool, mode: Mode) -> ServerChecks {
    ServerChecks { paired_results: true, modes: Modes::all(mode), rules: SteelboundRules { enabled: rules }, ..Default::default() }
}

// ---- Rated battle from a scored battle (pure) ---------------------------------

fn sp(n: u128, side: Option<&str>) -> ScoredPilot {
    ScoredPilot { player_id: Uuid::from_u128(n), side: side.map(str::to_owned), vt_type: Some(0) }
}

#[test]
fn rated_battle_from_two_sides() {
    let at = utc(2027, 1, 18, 7, 0);
    let pilots = [sp(1, Some("prf")), sp(2, Some("hsd")), sp(3, Some("hsd")), sp(4, Some("prf"))];
    let b = rated_battle(7, at, Some("prf"), false, &pilots, None).unwrap();
    // Side 0 = HSD, side 1 = PRF (order HSD, PRF, RB), whoever reported first.
    assert_eq!(b.sides[0].humans, [Uuid::from_u128(2), Uuid::from_u128(3)]);
    assert_eq!(b.sides[1].humans, [Uuid::from_u128(1), Uuid::from_u128(4)]);
    assert_eq!(b.outcome, rating::Outcome::Won(1));
    assert_eq!((b.battle_id, b.fought_at, b.plan_id), (7, at, None));
    assert_eq!((b.sides[0].bots, b.sides[0].bot_strength), (0, None));
    // VT sum from the VT values (Vitzh 10 each).
    assert_eq!((b.sides[0].vt_sum, b.sides[1].vt_sum), (20, 20));
    // A draw.
    assert_eq!(rated_battle(7, at, None, true, &pilots, None).unwrap().outcome, rating::Outcome::Draw);
}

#[test]
fn rated_battle_jar_and_refusals() {
    let at = utc(2027, 1, 18, 7, 0);
    // A JAR mercenary counts for the side he fought for; without a known side he is left out.
    let pilots = [sp(1, Some("rb")), sp(2, Some("hsd")), sp(3, Some("rb")), sp(4, None), sp(2, Some("hsd"))];
    let b = rated_battle(8, at, Some("hsd"), false, &pilots, None).unwrap();
    assert_eq!(b.sides[0].humans, [Uuid::from_u128(2)], "a pilot counts once");
    assert_eq!(b.sides[1].humans, [Uuid::from_u128(1), Uuid::from_u128(3)]);
    assert_eq!(b.outcome, rating::Outcome::Won(0));
    rating::check_battle(&b).unwrap();
    // Three sides, one side, a winner that is not a side, no winner.
    let three = [sp(1, Some("hsd")), sp(2, Some("prf")), sp(3, Some("rb"))];
    assert_eq!(rated_battle(9, at, Some("hsd"), false, &three, None), Err("not_two_sides"));
    assert_eq!(rated_battle(9, at, Some("hsd"), false, &[sp(1, Some("hsd")), sp(4, None)], None), Err("not_two_sides"));
    assert_eq!(rated_battle(9, at, Some("jar"), false, &pilots, None), Err("winner_not_a_side"));
    assert_eq!(rated_battle(9, at, None, false, &pilots, None), Err("no_winner"));
}

#[test]
fn rules_switch_reaches_the_server_checks() {
    let root: toml::Table = "[campaign]\nsteelbound_rules = true\n[server_checks]\npaired_results = true\nmode = \"observe\"\n".parse().unwrap();
    let c = ServerChecks::from_toml(&root).unwrap();
    assert_eq!((c.rules, c.modes), (RULES, Modes::all(Mode::Observe)));
    let none: toml::Table = "[campaign]\n".parse().unwrap();
    assert_eq!(ServerChecks::from_toml(&none).unwrap().rules, SteelboundRules::default());
}

#[test]
fn deploy_examples_parse_with_the_new_sections() {
    for (name, text) in [
        ("steelcore.toml.example", include_str!("../../deploy/config/steelcore.toml.example")),
        ("steelcore-test.toml.example", include_str!("../../deploy/config/steelcore-test.toml.example")),
    ] {
        let root: toml::Table = text.parse().unwrap_or_else(|e| panic!("{name}: {e}"));
        let c = ServerChecks::from_toml(&root).unwrap_or_else(|e| panic!("{name}: {e}"));
        // The examples leave every switch off (a running season is not changed).
        assert_eq!((c.rules, c.modes, c.paired_results), (SteelboundRules::default(), Modes::all(Mode::Off), false), "{name}");
        assert!(c.vt.is_empty(), "{name}: VT values are game data, never in the repository");
    }
    // The complete example of the campaign rules: everything on; W919: start
    // value, save (Nachtrag 3) and purchase enforced from the restart,
    // capture observed first.
    let root: toml::Table = include_str!("../../deploy/config/steelbound-rules.toml.example").parse().unwrap();
    let c = ServerChecks::from_toml(&root).unwrap();
    let restart = Modes { start_sp: Mode::Enforce, save: Mode::Enforce, purchase: Mode::Enforce, capture: Mode::Observe };
    assert_eq!((c.rules, c.modes, c.paired_results, c.jar_war_points), (RULES, restart, true, true));
    assert!(c.vt.is_empty(), "VT values are game data, never in the repository");
    assert!(root.get("bots").is_some_and(|b| b.as_table().is_some_and(|t| t.get("strength_table").is_none())));
}

// ---- Database helpers --------------------------------------------------------

/// A Steelbound account id of this test module, unique per run.
pub(super) fn account() -> u32 {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
    0x4000_0000 | ((secs & 0x003F_FFFF) << 8) | (N.fetch_add(1, std::sync::atomic::Ordering::SeqCst) & 0xFF)
}

/// A new core player (committed): the Elo needs the player in the core.
async fn core_player(core: &PgPool) -> Uuid {
    resolve_identity(core, Provider::Steelbound, &account().to_string(), VerifiedBy::Ticket, "w829-test")
        .await
        .unwrap()
        .player_id
}

/// A round of this run only.
fn own_round() -> i16 {
    super::battle_tests::own_round()
}

/// User points: won (stat6), one mission (stat7).
fn stats(won: bool) -> Vec<i64> {
    super::battle_tests::stats(won, 0, 0)
}

/// A ledger row at `at`, assigned to its battle like the gateway does.
async fn report(
    c: &mut PgConnection,
    (round, turn, map): (i16, i16, i16),
    player: Uuid,
    faction: &str,
    kind: &str,
    points: Vec<i64>,
    at: DateTime<Utc>,
    applied: bool,
) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at, applied_at, lobby_key)
         VALUES ($1, $1, $2, $3, $4, $5, $6::faction, $7, $8, CASE WHEN $9 THEN $8 END, decode(repeat('5a', 16), 'hex')) RETURNING result_id",
    )
    .bind(player)
    .bind(kind)
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(faction)
    .bind(points)
    .bind(at)
    .bind(applied)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    let mut tx = c.begin().await.unwrap();
    battle::assign(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    id
}

/// One battle: every pilot of `winners` reports a win (and war points for his
/// side when `paired` is false they count at once), every pilot of `losers` a
/// loss. `war_points`: of the winning side; each of the n winners reports
/// ⌊war_points / n⌋ like the game (W849). Returns the battle id.
async fn fight(
    c: &mut PgConnection,
    key: (i16, i16, i16),
    winners: (&str, &[Uuid]),
    losers: (&str, &[Uuid]),
    war_points: i64,
    at: DateTime<Utc>,
    paired: bool,
) -> i64 {
    let mut first = 0;
    let war_points = war_points / winners.1.len().max(1) as i64;
    for (i, &p) in winners.1.iter().enumerate() {
        let id = report(c, key, p, winners.0, "user_points", stats(true), at + Duration::seconds(i as i64), true).await;
        if first == 0 {
            first = id;
        }
        report(c, key, p, winners.0, "mission_points", vec![war_points], at + Duration::seconds(i as i64), !paired).await;
    }
    for (i, &p) in losers.1.iter().enumerate() {
        report(c, key, p, losers.0, "user_points", stats(false), at + Duration::seconds(5 + i as i64), true).await;
    }
    sqlx::query_scalar("SELECT battle_id FROM gateway_result WHERE result_id = $1")
        .bind(first)
        .fetch_one(&mut *c)
        .await
        .unwrap()
}

async fn tide(c: &mut PgConnection, round: i16, turn: i16, map: i16) -> (i32, i32, i32) {
    sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1 AND \"map\" = $2")
        .bind(round)
        .bind(map + (turn - 1) * 3)
        .fetch_optional(&mut *c)
        .await
        .unwrap()
        .unwrap_or((0, 0, 0))
}

async fn elo_state(c: &mut PgConnection, battle_id: i64) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT outcome, elo FROM battle WHERE battle_id = $1").bind(battle_id).fetch_one(&mut *c).await.unwrap()
}

async fn ratings(core: &PgPool, players: &[Uuid]) -> Vec<Option<(f64, i32)>> {
    let mut out = Vec::new();
    for p in players {
        out.push(
            sqlx::query_as("SELECT rating, games FROM rating WHERE player_id = $1")
                .bind(p)
                .fetch_optional(core)
                .await
                .unwrap(),
        );
    }
    out
}

async fn audits(c: &mut PgConnection, player: Uuid, detail_like: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE source = 'server-checks' AND action = 'purchase_refused'
         AND player_id = $1 AND detail LIKE $2",
    )
    .bind(player)
    .bind(detail_like)
    .fetch_one(&mut *c)
    .await
    .unwrap()
}

/// A session of a pilot (no network peer; the commands under test do not send).
pub(super) fn client(player: Uuid, faction: Faction) -> (Client, tokio::io::DuplexStream) {
    let (ours, theirs) = tokio::io::duplex(64);
    let mut client = session(Box::new(ours));
    client.xuid = player;
    client.faction = faction;
    (client, theirs)
}

pub(super) fn vt_add(tx: &TxCommand) -> (u8, Vec<u16>) {
    match tx {
        TxCommand::VtAdd { status, vt_list } => (*status, vt_list.iter().map(|v| v.id()).collect()),
        _ => panic!("not a VtAdd answer"),
    }
}

// ---- Paired battle -> war points + Elo ------------------------------------------

#[tokio::test]
async fn db_paired_battle_war_points_and_elo() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let table = bot_strength::table();
    let mut conn = pool.acquire().await.unwrap();
    let c: &mut PgConnection = &mut conn;
    let (h1, h2, p1, p2) = (core_player(&core).await, core_player(&core).await, core_player(&core).await, core_player(&core).await);
    let t0 = Utc::now() + Duration::days(1);

    // Campaign rules on: HSD wins 2:2, 30 war points per winner (60 for the side).
    let on = cfg_of(true, Mode::Observe);
    let round = own_round();
    let id = fight(c, (round, 2, 1), ("hsd", &[h1, h2]), ("prf", &[p1, p2]), 60, t0, true).await;
    battle::settle_due_on(c, &on, t0 + Duration::seconds(200), Some(round)).await.unwrap();
    assert_eq!(elo_state(c, id).await, (Some("scored".into()), Some("due".into())));
    assert_eq!(tide(c, round, 2, 1).await, (60, 0, 0), "war points of the scored battle");
    battle::rate_due_on(c, &core, table).await.unwrap();
    assert_eq!(elo_state(c, id).await.1.as_deref(), Some("done"));
    // All new (veteran 1379), equal teams: E = 0.5, K = 40 -> +-20.
    let r = ratings(&core, &[h1, h2, p1, p2]).await;
    for (got, want) in r.iter().zip([1399.0, 1399.0, 1359.0, 1359.0]) {
        let (rating, games) = got.expect("rated");
        assert!((rating - want).abs() < 1e-9, "{rating} != {want}");
        assert_eq!(games, 1);
    }
    assert!((table.veteran() - 1379.0).abs() < 1e-9);
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM rating_event WHERE battle_id = $1 AND player_id = ANY($2)")
        .bind(id)
        .bind(vec![h1, h2, p1, p2])
        .fetch_one(&core)
        .await
        .unwrap();
    assert_eq!(events, 4);
    // Once: a second run changes nothing.
    battle::rate_due_on(c, &core, table).await.unwrap();
    assert_eq!(ratings(&core, &[h1]).await[0].unwrap().1, 1);

    // Campaign rules off (W820 alone): war points as before, no Elo.
    let (h3, p3) = (core_player(&core).await, core_player(&core).await);
    let off = cfg_of(false, Mode::Observe);
    let round = own_round();
    let id = fight(c, (round, 2, 1), ("hsd", &[h3]), ("prf", &[p3]), 60, t0, true).await;
    battle::settle_due_on(c, &off, t0 + Duration::seconds(200), Some(round)).await.unwrap();
    assert_eq!(elo_state(c, id).await, (Some("scored".into()), None));
    assert_eq!(tide(c, round, 2, 1).await, (60, 0, 0));
    battle::rate_due_on(c, &core, table).await.unwrap();
    assert_eq!(ratings(&core, &[h3, p3]).await, [None, None]);

    // Server checks and rules off (before W820): war points were applied by
    // the upstream handler when they arrived (applied_at set), so the
    // settlement adds nothing; no Elo.
    let (h4, p4) = (core_player(&core).await, core_player(&core).await);
    let round = own_round();
    let id = fight(c, (round, 2, 1), ("hsd", &[h4]), ("prf", &[p4]), 60, t0, false).await;
    battle::settle_due_on(c, &ServerChecks::default(), t0 + Duration::seconds(200), Some(round)).await.unwrap();
    assert_eq!(elo_state(c, id).await, (Some("scored".into()), None));
    assert_eq!(tide(c, round, 2, 1).await, (0, 0, 0), "nothing added at the settlement");
    assert_eq!(ratings(&core, &[h4, p4]).await, [None, None]);
}

// ---- Purchases: release and limits refused with status 2, audited --------------------

#[tokio::test]
async fn db_purchase_outside_release_or_over_limit_is_status_2_and_audited() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    set_turn(c, 9291, 4, utc(2099, 1, 5, 6, 0)).await;
    let now = Utc::now();
    let pilot = Uuid::from_u64_pair(0x5738_3239_0000_0001, u64::from(account()));
    let (mut cl, _peer) = client(pilot, Faction::Prf);

    // Observe: Quasar (Gen 3, turn 7) is not released, the third Blade (weak
    // Gen 2) is over the limit; both refused with status 2, the rest handed out.
    let obs = cfg_of(true, Mode::Observe);
    let r = checks::add_vts(c, &obs, &mut cl, vec![15, 6, 6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![6, 6]));
    assert_eq!(audits(c, pilot, "not_released type 15").await, 1);
    assert_eq!(audits(c, pilot, "limit type 6").await, 1);
    let bought: i32 = sqlx::query_scalar("SELECT bought FROM purchase_count WHERE player_id = $1 AND class = 'gen2_weak'")
        .bind(pilot)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(bought, 2, "only what was handed out is counted");
    // A round prize is never sold (Earth Shaker, RB).
    let (mut rb, _peer2) = client(pilot, Faction::Rb);
    let r = checks::add_vts(c, &obs, &mut rb, vec![29], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![]));
    assert_eq!(audits(c, pilot, "round_prize type 29").await, 1);

    // Enforce: two Blades (2 x 4 600 Capcom) are not covered by 5 000 -> the
    // whole purchase is refused with status 2 (no sign-out), nothing counted.
    let other = Uuid::from_u64_pair(0x5738_3239_0000_0002, u64::from(account()));
    let (mut cl2, _peer3) = client(other, Faction::Prf);
    sqlx::query("INSERT INTO sp_account (player_id, bound) VALUES ($1, 5000)").bind(other).execute(&mut *c).await.unwrap();
    let enf = cfg_of(true, Mode::Enforce);
    let r = checks::add_vts(c, &enf, &mut cl2, vec![6, 6], now).await.unwrap();
    assert_eq!(vt_add(&r), (economy::VT_ADD_REFUSED, vec![]));
    assert_eq!(audits(c, other, "price_not_covered price 9200").await, 1);
    let counted: i64 = sqlx::query_scalar("SELECT count(*) FROM purchase_count WHERE player_id = $1 AND bought > 0")
        .bind(other)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(counted, 0);
    // One Blade is covered: bought at the Capcom price, taken off the account.
    let r = checks::add_vts(c, &enf, &mut cl2, vec![6], now).await.unwrap();
    assert_eq!(vt_add(&r), (0, vec![6]));
    let bound: i64 = sqlx::query_scalar("SELECT bound FROM sp_account WHERE player_id = $1").bind(other).fetch_one(&mut *c).await.unwrap();
    assert_eq!(bound, 5_000 - 4_600);

    tx.rollback().await.unwrap();
}

/// Without the campaign rules and the server checks VtAdd is the upstream
/// purchase (regression against the state before W820).
#[test]
fn db_purchase_without_rules_and_checks_is_upstream() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        assert!(!crate::get_config().steelbound_rules.enabled, "loc.toml keeps the rules off");
        let player = Uuid::from_u64_pair(0x5738_3239_0000_0003, u64::from(account()));
        let (mut cl, _peer) = client(player, Faction::Hsd);
        let mut conn = pool.acquire().await.unwrap();
        // Vitzh (HSD, no stock limit) through the server checks with everything off.
        let r = checks::add_vts(&mut conn, &ServerChecks::default(), &mut cl, vec![0, 0], Utc::now()).await.unwrap();
        assert_eq!(vt_add(&r), (0, vec![0, 0]));
        let (accounts, audits): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM sp_account WHERE player_id = $1), (SELECT count(*) FROM audit_log WHERE player_id = $1)",
        )
        .bind(player)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!((accounts, audits), (0, 0), "no account, no audit");
        assert_eq!(checks::price_of(&mut conn, SteelboundRules::default(), Faction::Hsd, &[0]).await.unwrap(), 1_200);
        sqlx::query("DELETE FROM garage WHERE xuid = $1").bind(player).execute(&mut *conn).await.unwrap();
    });
}

// ---- Bot plan uses the release of the turn ----------------------------------------

#[tokio::test]
async fn db_bot_plan_catalog_uses_the_release_of_the_turn() {
    let Some(pool) = test_pool().await else { return };
    let rules = bot_plan::load_catalog(&pool, RULES).await.unwrap();
    let upstream = bot_plan::load_catalog(&pool, SteelboundRules::default()).await.unwrap();
    let shop: Vec<(i16, Faction, String, i16)> =
        sqlx::query_as("SELECT \"type\", faction, class, turn FROM shop WHERE faction IN ('hsd', 'prf', 'rb') ORDER BY \"type\"")
            .fetch_all(&pool)
            .await
            .unwrap();
    for (t, f, class, catalog_turn) in &shop {
        let want = economy::release_turn(VtClass::from_db(class).unwrap(), *f, *catalog_turn);
        let got = rules.iter().find(|e| i32::from(e.vt_type) == i32::from(*t)).map(|e| e.release_turn as i16);
        assert_eq!(got, want, "type {t}");
        let up = upstream.iter().find(|e| i32::from(e.vt_type) == i32::from(*t)).map(|e| e.release_turn as i16);
        assert_eq!(up, Some(*catalog_turn), "type {t} upstream");
    }
    // Round prizes are not in the rules' catalog; RB is not released before turn 3.
    assert!(rules.iter().all(|e| e.vt_type != 3 && e.vt_type != 29));
    assert!(rules.iter().filter(|e| e.side == PlanSide::Rb).all(|e| e.release_turn >= 3));
    // The bot VTs of a turn are only what the shop sells in that turn.
    for turn in 1..=8u16 {
        for side in [PlanSide::Hsd, PlanSide::Prf, PlanSide::Rb] {
            let f = match side {
                PlanSide::Hsd => Faction::Hsd,
                PlanSide::Prf => Faction::Prf,
                PlanSide::Rb => Faction::Rb,
            };
            for v in bot_plan::candidates(&rules, side, turn) {
                let (_, _, class, ct) = shop.iter().find(|s| i32::from(s.0) == i32::from(v.vt_type)).unwrap();
                assert!(economy::released(VtClass::from_db(class).unwrap(), f, *ct, turn as i16), "turn {turn}: {}", v.vt_type);
            }
        }
    }
    // RB has nothing before turn 3 under the rules (upstream: Yellow Jacket,
    // catalog turn 4, and the Colts from 3, so also nothing in turn 2), and
    // HSD's Rapier-class weak Gen 2 from turn 4, never in turn 3.
    assert!(bot_plan::candidates(&rules, PlanSide::Rb, 2).is_empty());
    assert!(bot_plan::candidates(&rules, PlanSide::Hsd, 3).iter().all(|v| v.generation == 1));
}

// ---- One round in time lapse: purchases, pairing, Elo, turn change ---------------------

#[tokio::test]
async fn db_time_lapse_round_with_pairing_elo_and_purchases() {
    let Some(pool) = test_pool().await else { return };
    let core = core_pool(&pool).await;
    let table = bot_strength::table();
    let _g = W821_DB.lock().await;
    let (h1, h2, p1, p2) = (core_player(&core).await, core_player(&core).await, core_player(&core).await, core_player(&core).await);
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    sqlx::query("UPDATE shop SET vtstock = vtlimit").execute(&mut *c).await.unwrap();

    let cfg = cfg_of(true, Mode::Observe);
    let round: i16 = 9293;
    let minutes = Some(10);
    let t0: DateTime<Utc> = utc(2027, 1, 18, 6, 0);
    set_turn(c, round, 1, t0).await;
    let hooks = CountingHooks::default();
    let (mut buyer, _peer) = client(p2, Faction::Prf);
    let mut granted = Vec::new();

    for turn in 1..=8i16 {
        let period = takt::latest_period(c).await.unwrap().unwrap();
        assert_eq!((period.round, period.turn), (round, turn));
        let start = period.period - Duration::minutes(10);

        // PRF pilot 2 tries three Blades every turn (weak Gen 2: from turn 4,
        // 2 per turn, 2 at the same time).
        let r = checks::add_vts(c, &cfg, &mut buyer, vec![6, 6, 6], start + Duration::seconds(30)).await.unwrap();
        granted.push(vt_add(&r).1.len());

        // Battle A 2:2 and battle B 2:1 (HSD wins turns 1-6, PRF 7-8), an
        // unpaired battle of H1 alone in sector 3.
        let (w, l): ((&str, &[Uuid]), (&str, &[Uuid])) =
            if turn <= 6 { (("hsd", &[h1, h2]), ("prf", &[p1, p2])) } else { (("prf", &[p1, p2]), ("hsd", &[h1, h2])) };
        fight(c, (round, turn, 1), w, l, 60, start + Duration::minutes(1), true).await;
        let (w2, l2): ((&str, &[Uuid]), (&str, &[Uuid])) =
            if turn <= 6 { (("hsd", &[h1, h2]), ("prf", &[p1])) } else { (("prf", &[p1]), ("hsd", &[h1, h2])) };
        fight(c, (round, turn, 2), w2, l2, 60, start + Duration::minutes(2), true).await;
        fight(c, (round, turn, 3), ("hsd", &[h1]), ("prf", &[]), 60, start + Duration::minutes(3), true).await;

        // The service: settle, Elo, then the change (CHANGE_DELAY_SECS after the end).
        let end = period.period;
        let settled = battle::settle_due_on(c, &cfg, end + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
        assert_eq!(settled, 3, "turn {turn}");
        battle::rate_due_on(c, &core, table).await.unwrap();
        let r = takt::run_change(c, &hooks, minutes, end).await.unwrap();
        assert!(matches!(r, ChangeOutcome::Changed { .. }), "turn {turn}: {r:?}");
    }

    // Purchases: nothing before turn 4, two in turn 4, then the garage holds two.
    assert_eq!(granted, [0, 0, 0, 2, 0, 0, 0, 0]);
    // War tide: per turn 60 + 60 for the winning side of A and B (W849: a
    // side gets 60 per battle; HSD 6 turns, PRF 2 turns); the unpaired battle
    // gives nothing.
    let mut sum = (0, 0, 0);
    for turn in 1..=8 {
        for map in 1..=3 {
            let t = tide(c, round, turn, map).await;
            sum = (sum.0 + t.0, sum.1 + t.1, sum.2 + t.2);
        }
    }
    assert_eq!(sum, (6 * 120, 2 * 120, 0));
    // Underdog: HSD 4 pilot battles a turn, PRF 3 -> PRF sqrt(4/3) from turn 2.
    assert_eq!(economy::underdog_factor(c, round, 1, Faction::Prf).await.unwrap(), 1.0);
    for turn in 2..=8 {
        let f = economy::underdog_factor(c, round, turn, Faction::Prf).await.unwrap();
        assert!((f - (4.0f64 / 3.0).sqrt()).abs() < 1e-9, "turn {turn}: {f}");
        assert_eq!(economy::underdog_factor(c, round, turn, Faction::Hsd).await.unwrap(), 1.0);
    }
    // Elo: 16 rated battles; P2 played 8 (battle A only), the others 16.
    let r = ratings(&core, &[h1, h2, p1, p2]).await;
    let games: Vec<i32> = r.iter().map(|x| x.unwrap().1).collect();
    assert_eq!(games, [16, 16, 16, 8]);
    let (rh1, rp1) = (r[0].unwrap().0, r[2].unwrap().0);
    assert!(rh1 > 1379.0 && rp1 < 1379.0, "HSD won 12 of 16: {rh1} / {rp1}");
    assert!((r[0].unwrap().0 - r[1].unwrap().0).abs() < 1e-9, "H1 and H2 played the same battles");
    let unrated: i64 = sqlx::query_scalar("SELECT count(*) FROM battle WHERE round = $1 AND outcome = 'scored' AND elo IS DISTINCT FROM 'done'")
        .bind(round)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(unrated, 0);
    // The clock: 8 turns, round closed, hooks once per turn / round.
    let p = takt::latest_period(c).await.unwrap().unwrap();
    assert_eq!((p.round, p.turn), (round + 1, 1));
    assert_eq!(hooks.turn_awards.load(std::sync::atomic::Ordering::SeqCst), 8);
    assert_eq!(hooks.war_turn.load(std::sync::atomic::Ordering::SeqCst), 8, "the war decides every turn (W835)");

    tx.rollback().await.unwrap();
}
