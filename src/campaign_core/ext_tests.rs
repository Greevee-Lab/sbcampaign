// SPDX-License-Identifier: AGPL-3.0-only
//! W824 (K04): the extension channel end to end through the gateway, with
//! the real campaign core. Synthetic data and TEST keys only.

use super::{
    ext::{FALLBACK_POWER, placeholder_player, plan_request, request_key, wire_plan, wire_table_version},
    gateway_tests::*,
    tests::{global_pool, globals_runtime, synthetic_account, test_core},
};
use crate::{
    core_api::{
        Provider, ResolvedIdentity,
        ext::{BotOutcome, BotPlan, BotPlanRequest, BotResultReport, ExtCore, PlanHuman, PlanSideRequest, SideFaction, Winner},
    },
    gateway_steelbound::{
        Gateway,
        ext::{self, ErrorCode, Frame, FrameType},
        limits::Limits,
        prelude,
        test_support::*,
    },
};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use uuid::Uuid;

const HSD: u8 = 1;

/// Open an extension connection; returns the stream after status 0.
async fn ext_connect(gw: &Arc<Gateway<super::SbCampaignCore>>, ticket: &[u8]) -> (DuplexStream, tokio::task::JoinHandle<()>) {
    let (mut c, task) = connect(gw);
    c.write_all(&ext::prelude(ticket)).await.unwrap();
    assert_eq!(prelude_status(&mut c).await, Some(0), "extension prelude accepted");
    (c, task)
}

/// A request as the client sends it: the bot plan in frame version 2, every
/// other frame in version 1.
async fn ask(c: &mut DuplexStream, kind: FrameType, id: u32, payload: &[u8]) -> Option<Frame> {
    let version = if kind == FrameType::BotPlanReq { ext::VERSION_2 } else { ext::VERSION };
    ask_version(c, version, kind, id, payload).await
}

/// W852: a request in frame version `version` (1 or 2).
async fn ask_version(c: &mut DuplexStream, version: u8, kind: FrameType, id: u32, payload: &[u8]) -> Option<Frame> {
    c.write_all(&ext::encode_version(version, kind, id, payload)).await.unwrap();
    ext::read_frame(c).await.ok()
}

fn error_of(f: &Frame) -> Option<u8> {
    (f.kind == FrameType::Error).then(|| f.payload[0])
}

fn lobby(host: u32, turn: u16) -> BotPlanRequest {
    BotPlanRequest {
        turn,
        map: 1,
        sides: [
            PlanSideRequest {
                faction: SideFaction::Hsd,
                bot_slots: 2,
                humans: vec![PlanHuman { account: host, vt_type: 0 }],
            },
            PlanSideRequest { faction: SideFaction::Prf, bot_slots: 3, humans: vec![] },
        ],
    }
}

// ---- Without a database ----------------------------------------------------

/// Unknown flag bits of the prelude are answered with "unsupported".
#[tokio::test]
async fn ext_prelude_unknown_flags() {
    let ticket = TicketSpec::valid(4801).sign();
    let gw = new_gateway(core_without_database(), generous_limits());
    let mut p = prelude::encode(&ticket);
    p[5] = 0x02;
    let (mut c, task) = connect(&gw);
    c.write_all(&p).await.unwrap();
    assert_eq!(prelude_status(&mut c).await, Some(3), "unknown flag: unsupported");
    drop(c);
    task.await.unwrap();

    // A refused ticket is refused like on the original protocol.
    let mut bad = ticket.clone();
    let last = bad.len() - 1;
    bad[last] ^= 1;
    let (mut c, task) = connect(&gw);
    c.write_all(&ext::prelude(&bad)).await.unwrap();
    assert_eq!(prelude_status(&mut c).await, Some(1));
    drop(c);
    task.await.unwrap();
}

/// Campaign storage unreachable: the channel answers "unavailable" and
/// closes; it never hangs or crashes.
#[tokio::test]
async fn ext_without_storage_is_unavailable() {
    let gw = new_gateway(core_without_database(), generous_limits());
    let (mut c, task) = ext_connect(&gw, &TicketSpec::valid(4802).sign()).await;
    let f = ext::read_frame(&mut c).await.unwrap();
    assert_eq!(error_of(&f), Some(ErrorCode::Unavailable as u8));
    let mut rest = Vec::new();
    let _ = c.read_to_end(&mut rest).await;
    assert!(rest.is_empty(), "closed after the error");
    task.await.unwrap();
}

/// W835 (review H1): only the host of the ticket enters the plan with his
/// player id; every other account (also one that exists) is a placeholder,
/// so the plan can tell nothing about it. The host must be on side 0.
#[test]
fn plan_request_only_the_host_is_real() {
    let host = ResolvedIdentity {
        identity_id: Uuid::from_u128(1),
        player_id: Uuid::from_u128(2),
        provider: Provider::Steelbound,
        external_id: "13500001".into(),
        created: false,
    };
    let mut req = lobby(13_500_001, 3);
    req.sides[0].humans.push(PlanHuman { account: 13_500_002, vt_type: 7 });
    req.sides[0].bot_slots = 1;
    req.sides[1].humans.push(PlanHuman { account: 0, vt_type: 7 });
    req.sides[1].bot_slots = 2;
    let p = plan_request(&host, &req).unwrap();
    assert_eq!((p.sides[0].humans[0].player_id, p.sides[0].humans[0].vt_type), (host.player_id, 0));
    assert_eq!(p.sides[0].humans[1].player_id, placeholder_player(0, 1), "a foreign account is never looked up");
    assert_eq!(p.sides[1].humans[0].player_id, placeholder_player(1, 0));
    // Follow-up review 2: the claimed VTs of the others are normalized to Gen 1 of their side.
    assert_eq!((p.sides[0].humans[1].vt_type, p.sides[1].humans[0].vt_type), (0, 7));
    assert_eq!((p.sides[0].bot_slots, p.sides[1].bot_slots, p.turn), (1, 2, 3));
    // Placeholders are never a derived player id (0, xuid) and differ per place.
    assert_ne!(placeholder_player(0, 1).as_u64_pair().0, 0);
    assert_ne!(placeholder_player(0, 1), placeholder_player(1, 1));
    // The host is not in side 0: no plan.
    let mut other = req.clone();
    other.sides[0].humans[0].account = 13_500_003;
    assert!(plan_request(&host, &other).is_none());
    // Follow-up review 2: the key is the lobby's shape (host, sides, humans
    // and slots per side; W977b: no VT); free fields of the host do not change it.
    let key = |r: &BotPlanRequest| request_key(host.player_id, r.map, &plan_request(&host, r).unwrap());
    let k = key(&req);
    assert_eq!(k.len(), 32);
    assert_ne!(k, request_key(Uuid::from_u128(3), req.map, &p), "per host");
    let mut free = req.clone();
    free.sides[0].humans[1].account = 13_500_999;
    free.sides[0].humans[1].vt_type = 15;
    free.sides[1].humans[0].vt_type = 12;
    assert_eq!(key(&free), k, "other accounts and their VTs do not re-roll the plan");
    // W837: the map is part of the shape (the result must name the plan's map).
    let mut map = req.clone();
    map.map = 2;
    assert_ne!(key(&map), k, "the map is part of the shape");
    map.map = req.map;
    assert_eq!(key(&map), k);
    // W977b (user decision): the host's VT is no part of the shape - a VT
    // change keeps the lobby's plan.
    let mut vt = req.clone();
    vt.sides[0].humans[0].vt_type = 1;
    assert_eq!(key(&vt), k, "the host's VT does not change the shape");
    let mut slots = req.clone();
    slots.sides[1].bot_slots = 3;
    assert_ne!(key(&slots), k, "the slots are part of the shape");
}

/// W835 (review N2): wire id = low 64 bits of the random plan uuid, table
/// version = 16-bit tag (never 0), power of a side without bots = veteran.
#[test]
fn wire_plan_maps_ids_and_versions() {
    use super::bot_plan::{BotPlan as Plan, PlanSideResult};
    let id = Uuid::from_u64_pair(0x1111_2222_3333_4444, 0x8000_0000_0000_0005);
    let side = |vts: Vec<u16>, s: Option<u16>| PlanSideResult { side: super::bot_plan::PlanSide::Hsd, bot_vts: vts, bot_strength: s, vt_sum: 0, team_elo: 1379.0 };
    let p = Plan {
        plan_id: id,
        table_version: "w738-pw8-2026-12-09".into(),
        turn: 3,
        sides: [side(vec![], None), side(vec![7, 8, 9], Some(120))],
        win_chance: 0.5,
        at_limit: false,
    };
    let w = wire_plan(&p).unwrap();
    assert_eq!(w.plan_id, 0x8000_0000_0000_0005);
    assert_eq!(w.table_version, wire_table_version("w738-pw8-2026-12-09"));
    assert_ne!(w.table_version, 0);
    assert_ne!(wire_table_version("w738-pw8-2026-12-09"), wire_table_version("w738-pw9"));
    assert_eq!((w.sides[0].power, w.sides[1].power), (FALLBACK_POWER, 120));
    assert_eq!(w.sides[1].bot_vts, vec![7, 8, 9]);
    assert!(wire_plan(&Plan { plan_id: Uuid::from_u64_pair(5, 0), ..p }).is_none(), "wire id 0 is no plan");
}

// ---- With the database -----------------------------------------------------

async fn current_turn(pool: &sqlx::PgPool) -> u16 {
    let t: i16 = sqlx::query_scalar("SELECT turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    t as u16
}

/// A registered HSD host asks for a plan, reports a result and reads the
/// side counts; refusals for a foreign host, a wrong side and a wrong turn;
/// malformed frames close the connection; audit rows per write.
#[test]
fn db_ext_channel_end_to_end() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let gw = new_gateway(test_core(&pool).await, generous_limits());
        let host = synthetic_account(40);
        let ticket = TicketSpec::valid(host).sign();
        let (cmd, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("ExtHost", "x", HSD)).await;
        assert_eq!((cmd, p[0]), (0x6022, 0), "HSD pilot registered");
        let player = player_of(&pool, host).await.unwrap();
        let turn = current_turn(&pool).await;

        let (mut c, task) = ext_connect(&gw, &ticket).await;
        // Side counts: the host's write just now counts for HSD.
        let f = ask(&mut c, FrameType::SideCountsReq, 1, &[]).await.unwrap();
        assert_eq!((f.kind, f.request_id), (FrameType::SideCountsResp, 1));
        let counts = ext::parse_side_counts(&f.payload).unwrap();
        assert_eq!(counts.turn, turn);
        assert!(counts.sides[0].recent >= 1 && counts.sides[0].today >= 1 && counts.sides[0].turn >= 1);

        // W835: without [campaign] steelbound_rules (the global test
        // configuration) there is no plan, like upstream: "unavailable", the
        // host uses its fallback. With the rules: bot_result_tests.rs.
        let req = lobby(host, turn);
        let f = ask(&mut c, FrameType::BotPlanReq, 2, &ext::encode_bot_plan_req(&req)).await.unwrap();
        assert_eq!((f.kind, f.request_id, error_of(&f)), (FrameType::Error, 2, Some(ErrorCode::Unavailable as u8)));

        // Refused: host not in side 0, side 0 not the host's faction, old turn.
        let mut other = lobby(host + 1, turn);
        other.sides[0].humans[0].account = host + 1;
        let f = ask(&mut c, FrameType::BotPlanReq, 3, &ext::encode_bot_plan_req(&other)).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::Refused as u8));
        let mut swapped = lobby(host, turn);
        swapped.sides.swap(0, 1);
        swapped.sides[0].humans = vec![PlanHuman { account: host, vt_type: 7 }];
        swapped.sides[1].humans.clear();
        let f = ask(&mut c, FrameType::BotPlanReq, 4, &ext::encode_bot_plan_req(&swapped)).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::Refused as u8), "PRF side for an HSD pilot");
        let f = ask(&mut c, FrameType::BotPlanReq, 5, &ext::encode_bot_plan_req(&lobby(host, turn + 1))).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::Refused as u8), "future turn");

        // Bot result without the rules: not counted, nothing stored.
        let report = BotResultReport {
            plan_id: 0x1234,
            fallback: false,
            winner: Winner::Side0,
            turn,
            map: 1,
            factions: [SideFaction::Hsd, SideFaction::Prf],
            bots: vec![BotOutcome { side: 0, vt_type: 0, kills: 1, losses: 0, bases: 1 }],
        };
        let f = ask(&mut c, FrameType::BotResult, 6, &ext::encode_bot_result(&report)).await.unwrap();
        assert_eq!((f.kind, f.payload.as_slice()), (FrameType::BotResultAck, &[1u8][..]));

        // A server-only type and then a malformed payload: error, closed.
        let f = ask(&mut c, FrameType::BotPlanResp, 7, &[]).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::UnknownType as u8));
        assert!(ext::read_frame(&mut c).await.is_err(), "closed");
        task.await.unwrap();

        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotPlanReq, 8, &[0, 1, 2]).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::Malformed as u8));
        assert!(ext::read_frame(&mut c).await.is_err(), "closed");
        task.await.unwrap();

        let audit = audit_outcomes(&pool, player).await;
        let ext_rows: Vec<_> = audit.into_iter().filter(|(m, _)| m.starts_with("Ext")).collect();
        // W977b (security review S3): no plan now (fallback without the
        // campaign rules) writes no row; refused plan requests write theirs
        // only as often as refused frames are logged (burst 3, the fourth
        // one, the malformed frame, is not audited).
        assert_eq!(
            ext_rows,
            pairs(&[
                ("ExtBotPlan", "implausible"),
                ("ExtBotPlan", "implausible"),
                ("ExtBotPlan", "implausible"),
                ("ExtBotResult", "ok"),
            ])
        );
    });
}

/// Extension requests per identity are rate limited (answer `rate_limited`,
/// connection stays usable), frames per connection are bounded.
#[test]
fn db_ext_rate_limits() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let limits = Limits {
            identity_ext_rate: 0.001,
            identity_ext_burst: 2.0,
            max_ext_frames_per_connection: 4,
            ..generous_limits()
        };
        let gw = new_gateway(test_core(&pool).await, limits);
        let host = synthetic_account(41);
        let ticket = TicketSpec::valid(host).sign();
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        for id in 1..=2 {
            assert_eq!(ask(&mut c, FrameType::SideCountsReq, id, &[]).await.unwrap().kind, FrameType::SideCountsResp);
        }
        let f = ask(&mut c, FrameType::SideCountsReq, 3, &[]).await.unwrap();
        assert_eq!((error_of(&f), f.request_id), (Some(ErrorCode::RateLimited as u8), 3));
        let f = ask(&mut c, FrameType::SideCountsReq, 4, &[]).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::RateLimited as u8));
        let f = ask(&mut c, FrameType::SideCountsReq, 5, &[]).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::RateLimited as u8), "fifth frame: over the per-connection limit");
        assert!(ext::read_frame(&mut c).await.is_err(), "closed");
        task.await.unwrap();
    });
}

// ---- W835: K16/K17 through the channel, review points --------------------------

fn rules_on() -> &'static super::checks::ServerChecks {
    Box::leak(Box::new(super::checks::ServerChecks {
        paired_results: true,
        rules: super::economy::SteelboundRules { enabled: true },
        ..Default::default()
    }))
}

/// With the campaign rules: plan request over the channel -> stored plan
/// (host-bound wire id, reused for the same request) -> bot result (once) ->
/// the host's report -> scored battle with the bots -> Elo with the plan's
/// bot anchors. Review H1: a real foreign account with a high Elo and an
/// unknown account give the same plan, and the stored input holds only the
/// host's player id.
#[test]
fn db_ext_k17_plan_result_battle_elo() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let _p = super::bot_plan_tests::PLAN_DB.lock().await;
        let core = test_core(&pool).await.with_checks(rules_on());
        let core_pool = core.core_pool().clone();
        let gw = new_gateway(core, generous_limits());
        let host = synthetic_account(44);
        let ticket = TicketSpec::valid(host).sign();
        let (cmd, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("K17Host", "x", HSD)).await;
        assert_eq!((cmd, p[0]), (0x6022, 0));
        let player = player_of(&pool, host).await.unwrap();
        let rival = synthetic_account(45);
        let (_, p) = transact(&gw, &TicketSpec::valid(rival).sign(), 0, 0x5022, &new_user_info("K17Rival", "x", 2)).await;
        assert_eq!(p[0], 0);
        let rival_player = player_of(&pool, rival).await.unwrap();
        sqlx::query(
            "INSERT INTO rating (player_id, rating, games, provisional_left, updated_at) VALUES ($1, 1700, 30, 0, now())
             ON CONFLICT (player_id) DO UPDATE SET rating = 1700, provisional_left = 0",
        )
        .bind(rival_player)
        .execute(&core_pool)
        .await
        .unwrap();
        let turn = current_turn(&pool).await;

        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let req = lobby(host, turn);
        // W852: a version 2 request gets the faction of each side in the plan.
        let f = ask_version(&mut c, ext::VERSION_2, FrameType::BotPlanReq, 1, &ext::encode_bot_plan_req(&req)).await.unwrap();
        assert_eq!((f.kind, f.version), (FrameType::BotPlanResp, ext::VERSION_2), "{f:?}");
        let plan2 = ext::parse_bot_plan_resp(&f.payload).unwrap();
        assert!(ext::plan_matches(&plan2, &req));
        assert_eq!([0, 1].map(|i| plan2.sides[i].faction), [SideFaction::Hsd, SideFaction::Prf]);
        // Review M2: the same request again within minutes -> the same plan, no new row.
        let f = ask(&mut c, FrameType::BotPlanReq, 2, &ext::encode_bot_plan_req(&req)).await.unwrap();
        assert_eq!(f.version, ext::VERSION_2);
        let plan = ext::parse_bot_plan_resp(&f.payload).unwrap();
        assert_eq!(plan, plan2);
        // W937: a version 1 request (clients before W863) is refused, the session stays.
        let f = ask_version(&mut c, ext::VERSION, FrameType::BotPlanReq, 9, &ext::encode_bot_plan_req(&req)).await.unwrap();
        assert_eq!((f.version, error_of(&f)), (ext::VERSION, Some(ErrorCode::Refused as u8)));
        let (plan_uuid, stored_host, rows): (Uuid, Option<Uuid>, i64) = sqlx::query_as(
            "SELECT plan_id, host_player_id, (SELECT count(*) FROM battle_plan WHERE host_player_id = $2)
             FROM battle_plan WHERE wire_id = $1",
        )
        .bind(plan.plan_id as i64)
        .bind(player)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((stored_host, rows), (Some(player), 1));
        assert_eq!(super::bot_plan::wire_id_of(plan_uuid), plan.plan_id);
        assert_eq!(plan.table_version, super::ext::wire_table_version(&super::bot_strength::table().version));

        // Review H1: no Elo oracle. The rival (1700) or an unknown account on
        // PRF: the same lobby shape, so the very same plan (follow-up 2).
        let with = |account: u32| {
            let mut r = lobby(host, turn);
            r.sides[1].humans = vec![PlanHuman { account, vt_type: 7 }];
            r.sides[1].bot_slots = 2;
            r
        };
        let f = ask(&mut c, FrameType::BotPlanReq, 3, &ext::encode_bot_plan_req(&with(rival))).await.unwrap();
        let a = ext::parse_bot_plan_resp(&f.payload).unwrap();
        let f = ask(&mut c, FrameType::BotPlanReq, 4, &ext::encode_bot_plan_req(&with(synthetic_account(46)))).await.unwrap();
        let b = ext::parse_bot_plan_resp(&f.payload).unwrap();
        assert_eq!(a, b);
        assert_ne!(a.plan_id, plan.plan_id);
        let input: String = sqlx::query_scalar("SELECT input::text FROM battle_plan WHERE wire_id = $1")
            .bind(a.plan_id as i64)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(input.contains(&player.to_string()) && !input.contains(&rival_player.to_string()), "{input}");
        // At most one open plan per host and turn: the first one is superseded
        // now; asking for its shape again opens it again (the same plan).
        let superseded: bool = sqlx::query_scalar("SELECT superseded_at IS NOT NULL FROM battle_plan WHERE wire_id = $1")
            .bind(plan.plan_id as i64)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(superseded);
        drop(c);
        task.await.unwrap();
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotPlanReq, 5, &ext::encode_bot_plan_req(&req)).await.unwrap();
        assert_eq!(ext::parse_bot_plan_resp(&f.payload).unwrap(), plan);
        let open: Vec<i64> = sqlx::query_scalar("SELECT wire_id FROM battle_plan WHERE host_player_id = $1 AND superseded_at IS NULL")
            .bind(player)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(open, vec![plan.plan_id as i64], "one open plan");
        drop(c);
        task.await.unwrap();

        // The bots won (PRF): winners kill one each, the host's bots lose two each.
        let mut bots = Vec::new();
        for (i, s) in plan.sides.iter().enumerate() {
            for &vt in &s.bot_vts {
                bots.push(BotOutcome { side: i as u8, vt_type: vt, kills: (i == 1) as u16, losses: if i == 0 { 2 } else { 0 }, bases: 0 });
            }
        }
        let report = BotResultReport {
            plan_id: plan.plan_id,
            fallback: false,
            winner: Winner::Side1,
            turn,
            map: 1,
            factions: [SideFaction::Hsd, SideFaction::Prf],
            bots,
        };
        // Another host cannot report for this plan (review H2).
        let (mut c, task) = ext_connect(&gw, &TicketSpec::valid(rival).sign()).await;
        let mut theirs = report.clone();
        theirs.factions = [SideFaction::Prf, SideFaction::Hsd];
        for b in &mut theirs.bots {
            b.side ^= 1;
        }
        let f = ask(&mut c, FrameType::BotResult, 1, &ext::encode_bot_result(&theirs)).await.unwrap();
        assert_eq!(f.payload, vec![1u8], "not counted: not the rival's plan");
        drop(c);
        task.await.unwrap();
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotResult, 1, &ext::encode_bot_result(&report)).await.unwrap();
        assert_eq!(f.payload, vec![1u8], "follow-up 1b: right after the plan is too soon");
        drop(c);
        task.await.unwrap();
        // The mission took 10 minutes.
        sqlx::query("UPDATE battle_plan SET created_at = created_at - interval '10 minutes' WHERE wire_id = $1")
            .bind(plan.plan_id as i64)
            .execute(&pool)
            .await
            .unwrap();
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotResult, 1, &ext::encode_bot_result(&report)).await.unwrap();
        assert_eq!((f.kind, f.payload.clone()), (FrameType::BotResultAck, vec![0u8]), "recorded");
        let f = ask(&mut c, FrameType::BotResult, 2, &ext::encode_bot_result(&report)).await.unwrap();
        assert_eq!(f.payload, vec![1u8], "once per plan");
        drop(c);
        task.await.unwrap();

        // The host's own report; settlement and Elo in a transaction.
        let mut conn = pool.acquire().await.unwrap();
        let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
        let (round, _): (i16, i16) =
            sqlx::query_as("SELECT round, turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(&mut *tx).await.unwrap();
        let now = chrono::Utc::now();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at, lobby_key)
             VALUES ($1, $2, 'user_points', $3, $4, 1, 'hsd', $5, $6, decode(repeat('5a', 16), 'hex')) RETURNING result_id",
        )
        .bind(player)
        .bind(player)
        .bind(round)
        .bind(turn as i16)
        .bind(vec![10i64, 20, 0, 0, 1, 0, 1, 0, 0, 2])
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        // Its own battle (other tests report in the same global round, turn and map at the same time),
        // W862: the battle of the plan, as `battle::assign` makes it for the host's report.
        let battle_id: i64 = sqlx::query_scalar(
            "INSERT INTO battle (round, turn, \"map\", opened_at, plan_id, lobby_key)
             VALUES ($1, $2, 1, $3, (SELECT plan_id FROM battle_plan WHERE wire_id = $4), decode(repeat('5a', 16), 'hex')) RETURNING battle_id",
        )
            .bind(round)
            .bind(turn as i16)
            .bind(now)
            .bind(plan.plan_id as i64)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE gateway_result SET battle_id = $2 WHERE result_id = $1").bind(id).bind(battle_id).execute(&mut *tx).await.unwrap();
        let later = now + chrono::Duration::seconds(super::takt::CHANGE_DELAY_SECS);
        super::battle::settle_due_on(&mut tx, rules_on(), later, Some(round)).await.unwrap();
        let (outcome, winner): (String, Option<String>) =
            sqlx::query_as("SELECT outcome, winner::text FROM battle WHERE battle_id = $1").bind(battle_id).fetch_one(&mut *tx).await.unwrap();
        assert_eq!((outcome.as_str(), winner.as_deref()), ("scored", Some("prf")));
        super::battle::rate_due_on(&mut tx, &core_pool, super::bot_strength::table()).await.unwrap();
        let (event_plan, result, expected): (Option<Uuid>, f64, f64) =
            sqlx::query_as("SELECT plan_id, result, expected FROM rating_event WHERE player_id = $1 AND battle_id = $2")
                .bind(player)
                .bind(battle_id)
                .fetch_one(&core_pool)
                .await
                .unwrap();
        assert_eq!((event_plan, result), (Some(plan_uuid), 0.0), "Elo with the plan's bot anchors");
        assert!((0.3..=0.7).contains(&expected), "the plan balanced the battle: {expected}");
        tx.rollback().await.unwrap();
    });
}

/// W837: the map is part of the plan's key. A plan for map 1, then the host
/// changes the mission in the lobby (map 2): a new plan that supersedes the
/// first; the result with map 2 is counted, the old plan with map 1 is
/// refused (superseded).
#[test]
fn db_ext_plan_map_change_supersedes() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let _p = super::bot_plan_tests::PLAN_DB.lock().await;
        let gw = new_gateway(test_core(&pool).await.with_checks(rules_on()), generous_limits());
        let host = synthetic_account(50);
        let ticket = TicketSpec::valid(host).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("K17Map", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let player = player_of(&pool, host).await.unwrap();
        let turn = current_turn(&pool).await;

        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let on_map = |map: u8| BotPlanRequest { map, ..lobby(host, turn) };
        let f = ask(&mut c, FrameType::BotPlanReq, 1, &ext::encode_bot_plan_req(&on_map(1))).await.unwrap();
        let first = ext::parse_bot_plan_resp(&f.payload).unwrap();
        let f = ask(&mut c, FrameType::BotPlanReq, 2, &ext::encode_bot_plan_req(&on_map(2))).await.unwrap();
        let second = ext::parse_bot_plan_resp(&f.payload).unwrap();
        drop(c);
        task.await.unwrap();
        assert_ne!(first.plan_id, second.plan_id, "another map is a new plan");
        let rows: Vec<(i64, Option<i16>, bool)> = sqlx::query_as(
            "SELECT wire_id, \"map\", superseded_at IS NOT NULL FROM battle_plan WHERE host_player_id = $1 ORDER BY created_at",
        )
        .bind(player)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows, vec![(first.plan_id as i64, Some(1), true), (second.plan_id as i64, Some(2), false)]);

        // Both missions took 10 minutes (the minimum mission time is not the reason).
        sqlx::query("UPDATE battle_plan SET created_at = created_at - interval '10 minutes' WHERE host_player_id = $1")
            .bind(player)
            .execute(&pool)
            .await
            .unwrap();
        let report = |plan: &BotPlan, map: u8| {
            let mut bots = Vec::new();
            for (i, s) in plan.sides.iter().enumerate() {
                for &vt in &s.bot_vts {
                    bots.push(BotOutcome { side: i as u8, vt_type: vt, kills: (i == 1) as u16, losses: 0, bases: 0 });
                }
            }
            BotResultReport {
                plan_id: plan.plan_id,
                fallback: false,
                winner: Winner::Side1,
                turn,
                map,
                factions: [SideFaction::Hsd, SideFaction::Prf],
                bots,
            }
        };
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotResult, 1, &ext::encode_bot_result(&report(&first, 1))).await.unwrap();
        assert_eq!((f.kind, f.payload.clone()), (FrameType::BotResultAck, vec![1u8]), "the old plan of map 1 is not counted");
        let f = ask(&mut c, FrameType::BotResult, 2, &ext::encode_bot_result(&report(&second, 2))).await.unwrap();
        assert_eq!((f.kind, f.payload.clone()), (FrameType::BotResultAck, vec![0u8]), "the plan of map 2 is recorded");
        drop(c);
        task.await.unwrap();
        let refused: Vec<String> =
            sqlx::query_scalar("SELECT detail FROM audit_log WHERE player_id = $1 AND action = 'bot_result_refused'")
                .bind(player)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(refused, vec![format!("plan {:016x} superseded", first.plan_id)]);
        let stored: (i64, Option<i16>) = sqlx::query_as(
            "SELECT p.wire_id, r.\"map\" FROM bot_result r JOIN battle_plan p ON p.plan_id = r.plan_id WHERE r.host_player_id = $1",
        )
        .bind(player)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, (second.plan_id as i64, Some(2)));
    });
}

/// Review M2/M3: plan requests have their own limit (burst 3), the other
/// requests keep theirs; throttled frames write no audit row.
#[test]
fn db_ext_plan_limit_and_no_audit_for_throttled_frames() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        // W977b: with the campaign rules, so the requests get real plans (reuse, start quota).
        let _p = super::bot_plan_tests::PLAN_DB.lock().await;
        let limits = Limits { identity_plan_rate: 0.001, identity_plan_burst: 3.0, ..generous_limits() };
        let gw = new_gateway(test_core(&pool).await.with_checks(rules_on()), limits);
        let host = synthetic_account(47);
        let ticket = TicketSpec::valid(host).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("K17Lim", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let player = player_of(&pool, host).await.unwrap();
        let turn = current_turn(&pool).await;
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let req = ext::encode_bot_plan_req(&lobby(host, turn));
        let mut first = None;
        for id in 1..=3 {
            let f = ask(&mut c, FrameType::BotPlanReq, id, &req).await.unwrap();
            assert_ne!(error_of(&f), Some(ErrorCode::RateLimited as u8), "request {id}");
            assert_eq!(f.kind, FrameType::BotPlanResp, "request {id}: error {:?}", error_of(&f));
            let plan = ext::parse_bot_plan_resp(&f.payload).unwrap().plan_id;
            assert_eq!(*first.get_or_insert(plan), plan, "the same lobby shape gets the same open plan");
        }
        let f = ask(&mut c, FrameType::BotPlanReq, 4, &req).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::RateLimited as u8));
        let f = ask(&mut c, FrameType::SideCountsReq, 5, &[]).await.unwrap();
        assert_eq!(f.kind, FrameType::SideCountsResp, "side counts are not plan requests");
        drop(c);
        task.await.unwrap();
        // W977b: the plan tokens are used up, the start request (flag) still
        // gets its plan from the start quota (burst 3); a fourth start in a
        // row falls back to the empty plan limit and is refused.
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let mut start = req.clone();
        start[3] = ext::PLAN_FLAG_START;
        for id in 11..=13 {
            let f = ask(&mut c, FrameType::BotPlanReq, id, &start).await.unwrap();
            assert_eq!(f.kind, FrameType::BotPlanResp, "start request {id} despite the empty plan limit: error {:?}", error_of(&f));
            // The start request of the unchanged lobby: the open plan again (a
            // retry after a lost answer cannot supersede the mission's plan).
            assert_eq!(Some(ext::parse_bot_plan_resp(&f.payload).unwrap().plan_id), first, "start request {id}");
        }
        let f = ask(&mut c, FrameType::BotPlanReq, 14, &start).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::RateLimited as u8), "start quota and plan limit empty");
        drop(c);
        task.await.unwrap();
        let rows = audit_outcomes(&pool, player).await;
        assert!(!rows.iter().any(|(_, o)| o == "rate_limited"), "{rows:?}");
        // W977b: one row for the new plan; the same lobby shape again (repeats
        // and the start requests of the unchanged lobby) writes none.
        assert_eq!(rows.iter().filter(|(m, _)| m == "ExtBotPlan").count(), 1, "{rows:?}");
        // The default limits (W977b): 4 frames per connection, plans 1/s with
        // burst 10, start quota 1/min with burst 3.
        let d = Limits::default();
        assert_eq!((d.max_ext_frames_per_connection, d.identity_plan_burst, d.identity_plan_start_burst), (4, 10.0, 3.0));
        assert!((d.identity_plan_rate - 1.0).abs() < 1e-12);
        assert!((d.identity_plan_start_rate - 1.0 / 60.0).abs() < 1e-12);
    });
}

/// W977b (review): new plans per identity have their own limit (default 1
/// per 6 s, burst 5): the same shape again and the start request do not need
/// a token, a new shape without one is answered "unavailable" (the host asks
/// again later); a request that made no new plan gives its token back.
#[test]
fn db_w977b_new_plan_limit() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let _p = super::bot_plan_tests::PLAN_DB.lock().await;
        let d = Limits::default();
        assert_eq!(d.identity_new_plan_burst, 5.0);
        assert!((d.identity_new_plan_rate - 1.0 / 6.0).abs() < 1e-12);
        let limits = Limits { identity_new_plan_rate: 0.001, identity_new_plan_burst: 1.0, ..generous_limits() };
        let gw = new_gateway(test_core(&pool).await.with_checks(rules_on()), limits);
        let host = synthetic_account(51);
        let ticket = TicketSpec::valid(host).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("K17New", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let turn = current_turn(&pool).await;
        let on_map = |map: u8| ext::encode_bot_plan_req(&BotPlanRequest { map, ..lobby(host, turn) });
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotPlanReq, 1, &on_map(1)).await.unwrap();
        assert_eq!(f.kind, FrameType::BotPlanResp, "the first new plan");
        let f = ask(&mut c, FrameType::BotPlanReq, 2, &on_map(2)).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::Unavailable as u8), "a second new plan without a token");
        let f = ask(&mut c, FrameType::BotPlanReq, 3, &on_map(1)).await.unwrap();
        assert_eq!(f.kind, FrameType::BotPlanResp, "the same shape again needs no token");
        let mut start = on_map(2);
        start[3] = ext::PLAN_FLAG_START;
        let f = ask(&mut c, FrameType::BotPlanReq, 4, &start).await.unwrap();
        assert_eq!(f.kind, FrameType::BotPlanResp, "the start request may make a new plan");
        drop(c);
        task.await.unwrap();
    });
}

/// Delta review W977b: a request with the start flag is a start request only
/// with a token of the start quota; without one it is a lobby request and
/// needs a token of the new-plan limit for a new plan (MUSS 1). A request
/// that made no new plan (again, fallback) gives its new-plan token back.
#[test]
fn db_w977b_start_flag_needs_a_start_token() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let _p = super::bot_plan_tests::PLAN_DB.lock().await;
        let limits = Limits {
            identity_plan_start_rate: 0.001,
            identity_plan_start_burst: 1.0,
            identity_new_plan_rate: 0.001,
            identity_new_plan_burst: 1.0,
            ..generous_limits()
        };
        let gw = new_gateway(test_core(&pool).await.with_checks(rules_on()), limits);
        let host = synthetic_account(52);
        let ticket = TicketSpec::valid(host).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("K17Sta", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let turn = current_turn(&pool).await;
        let req = |map: u8, turn: u16, start: bool| {
            let mut b = ext::encode_bot_plan_req(&BotPlanRequest { map, turn, ..lobby(host, turn) });
            if start {
                b[3] = ext::PLAN_FLAG_START;
            }
            b
        };
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        // Fallback (the previous turn: the gateway takes it, the plan module does not) and the same shape again give the token back.
        if turn > 1 {
            for id in 1..=2 {
                let f = ask(&mut c, FrameType::BotPlanReq, id, &req(1, turn - 1, false)).await.unwrap();
                assert_eq!(error_of(&f), Some(ErrorCode::Unavailable as u8), "fallback {id}");
            }
        }
        // Start token: a new plan without a new-plan token.
        let f = ask(&mut c, FrameType::BotPlanReq, 3, &req(1, turn, true)).await.unwrap();
        assert_eq!(f.kind, FrameType::BotPlanResp, "start request with a start token");
        for id in 4..=5 {
            let f = ask(&mut c, FrameType::BotPlanReq, id, &req(1, turn, false)).await.unwrap();
            assert_eq!(f.kind, FrameType::BotPlanResp, "the same shape again");
        }
        // The new-plan token is still there: fallback and again gave it back.
        let f = ask(&mut c, FrameType::BotPlanReq, 6, &req(2, turn, false)).await.unwrap();
        assert_eq!(f.kind, FrameType::BotPlanResp, "a new plan with the one new-plan token");
        // Start quota used up: the flag alone gets no new plan.
        let f = ask(&mut c, FrameType::BotPlanReq, 7, &req(3, turn, true)).await.unwrap();
        assert_eq!(error_of(&f), Some(ErrorCode::Unavailable as u8), "flag without start token = lobby request");
        drop(c);
        task.await.unwrap();
    });
}

/// W920 (review SOLL 3): lobby keys have their own slow limit (burst 4,
/// 1/min). Honest use passes: a mission's key with two client retries and
/// the next mission's key. A repeat of the same key writes neither a claim
/// row nor an audit row; a throttled frame writes nothing; other requests
/// keep their own limit.
#[test]
fn db_w920_lobby_key_limit_and_repeats() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let d = Limits::default();
        assert_eq!(d.identity_key_burst, 4.0);
        assert!((d.identity_key_rate - 1.0 / 60.0).abs() < 1e-12);
        let limits = Limits { identity_key_rate: d.identity_key_rate, identity_key_burst: d.identity_key_burst, ..generous_limits() };
        let gw = new_gateway(test_core(&pool).await, limits);
        let acc = synthetic_account(49);
        let ticket = TicketSpec::valid(acc).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("W920Key", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let player = player_of(&pool, acc).await.unwrap();
        let (a, b, c) = ([0x21u8; 16], [0x42u8; 16], [0x63u8; 16]);
        let (mut conn, task) = ext_connect(&gw, &ticket).await;
        // Mission 1: the key and two retries of the client (answer lost).
        for id in 1..=3 {
            let f = ask(&mut conn, FrameType::LobbyKey, id, &a).await.unwrap();
            assert_eq!((f.kind, &f.payload[..]), (FrameType::LobbyKeyAck, &[0u8][..]), "honest retry {id}");
        }
        // Mission 2: a new key.
        let f = ask(&mut conn, FrameType::LobbyKey, 4, &b).await.unwrap();
        assert_eq!((f.kind, &f.payload[..]), (FrameType::LobbyKeyAck, &[0u8][..]));
        // Burst used up: throttled, the connection stays usable.
        let f = ask(&mut conn, FrameType::LobbyKey, 5, &c).await.unwrap();
        assert_eq!((error_of(&f), f.request_id), (Some(ErrorCode::RateLimited as u8), 5));
        let f = ask(&mut conn, FrameType::SideCountsReq, 6, &[]).await.unwrap();
        assert_eq!(f.kind, FrameType::SideCountsResp, "side counts are not lobby keys");
        drop(conn);
        task.await.unwrap();
        let claims: Vec<Vec<u8>> =
            sqlx::query_scalar("SELECT lobby_key FROM lobby_key_claim WHERE player_id = $1 ORDER BY at, claim_id")
                .bind(player)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(claims, vec![a.to_vec(), b.to_vec()], "one row per key, the throttled key not stored");
        let rows = audit_outcomes(&pool, player).await;
        assert_eq!(rows.iter().filter(|(m, _)| m == "ExtLobbyKey").count(), 2, "{rows:?}");
        assert!(rows.iter().all(|(_, o)| o != "rate_limited" && o != "repeated"), "{rows:?}");
    });
}

/// W920 addendum 1 (review): a switch back to an older key (A, B, A) is a
/// normal claim with an audit row; only a repeat of the newest key is silent.
#[test]
fn db_w920_switch_back_is_audited() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let gw = new_gateway(test_core(&pool).await, generous_limits());
        let acc = synthetic_account(51);
        let ticket = TicketSpec::valid(acc).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("W920Back", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let player = player_of(&pool, acc).await.unwrap();
        let (a, b) = ([0x24u8; 16], [0x48u8; 16]);
        let (mut conn, task) = ext_connect(&gw, &ticket).await;
        for (id, k) in [(1, &a), (2, &b), (3, &a), (4, &a)] {
            let f = ask(&mut conn, FrameType::LobbyKey, id, k).await.unwrap();
            assert_eq!((f.kind, &f.payload[..]), (FrameType::LobbyKeyAck, &[0u8][..]), "frame {id}");
        }
        drop(conn);
        task.await.unwrap();
        let rows = audit_outcomes(&pool, player).await;
        assert_eq!(rows.iter().filter(|(m, _)| m == "ExtLobbyKey").count(), 3, "A, B, A audited, the repeat of A not: {rows:?}");
        let newest: Vec<u8> =
            sqlx::query_scalar("SELECT lobby_key FROM lobby_key_claim WHERE player_id = $1 ORDER BY at DESC, claim_id DESC LIMIT 1")
                .bind(player)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(newest, a.to_vec(), "A is the newest claim again");
    });
}

/// W920 addendum 1 (review): a lobby key frame that the general extension
/// limit refuses costs no token of the lobby key limit.
#[test]
fn db_w920_refused_frame_keeps_the_key_token() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let limits = Limits {
            identity_ext_rate: 1e-9,
            identity_ext_burst: 1.0,
            identity_key_rate: 1e-9,
            identity_key_burst: 4.0,
            ..generous_limits()
        };
        let gw = new_gateway(test_core(&pool).await, limits);
        let acc = synthetic_account(52);
        let ticket = TicketSpec::valid(acc).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("W920Tok", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let (mut conn, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut conn, FrameType::LobbyKey, 1, &[0x35u8; 16]).await.unwrap();
        assert_eq!(f.kind, FrameType::LobbyKeyAck);
        // The general limit is used up: refused, the key token goes back.
        for id in 2..=4 {
            let f = ask(&mut conn, FrameType::LobbyKey, id, &[0x36u8; 16]).await.unwrap();
            assert_eq!(error_of(&f), Some(ErrorCode::RateLimited as u8), "frame {id}");
        }
        drop(conn);
        task.await.unwrap();
        // One key token spent (frame 1), the three refused frames cost none.
        for i in 0..3 {
            assert!(gw.identity_key.allow(&acc), "key token {i} left");
        }
        assert!(!gw.identity_key.allow(&acc), "burst 4 minus the one accepted frame");
    });
}

/// Review N1/M1: the channel's own audit rows do not make a pilot active;
/// one side counts answer serves for the cache time.
#[test]
fn db_ext_side_counts_without_ext_rows_and_cached() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let core = test_core(&pool).await;
        let gw = new_gateway(test_core(&pool).await, generous_limits());
        let rb = synthetic_account(48);
        let (_, p) = transact(&gw, &TicketSpec::valid(rb).sign(), 0, 0x5022, &new_user_info("K17Rb", "x", 3)).await;
        assert_eq!(p[0], 0);
        let player = player_of(&pool, rb).await.unwrap();
        // Exact counts in one transaction (other tests' writes wait for the lock).
        let mut conn = pool.acquire().await.unwrap();
        let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
        sqlx::query("LOCK TABLE audit_log IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await.unwrap();
        let before = super::ext::side_counts_on(&mut tx).await.unwrap().unwrap();
        sqlx::query("UPDATE audit_log SET method = 'ExtBotPlan' WHERE player_id = $1 AND action = 'game_write'")
            .bind(player)
            .execute(&mut *tx)
            .await
            .unwrap();
        let after = super::ext::side_counts_on(&mut tx).await.unwrap().unwrap();
        assert_eq!(after.sides[2].recent + 1, before.sides[2].recent, "only extension rows: not active");
        tx.rollback().await.unwrap();
        // Cache: the second answer is the first one, even after a new write.
        let first = ExtCore::side_counts(&core).await.unwrap();
        let other = synthetic_account(49);
        let (_, p) = transact(&gw, &TicketSpec::valid(other).sign(), 0, 0x5022, &new_user_info("K17Rb2", "x", 3)).await;
        assert_eq!(p[0], 0);
        assert_eq!(ExtCore::side_counts(&core).await.unwrap(), first);
        let fresh = core.side_counts_now().await.unwrap().unwrap();
        assert!(fresh.sides[2].recent > first.unwrap().sides[2].recent);
    });
}

/// W923: bot fill switched off on the admin page. A plan request gets error 6
/// (no bots), nothing is stored, the audit row says `no_bots`; switched on
/// again, the same lobby gets a plan. A plan made before the switch keeps
/// counting (a battle already planned is not touched).
#[test]
fn db_w923_bot_fill_off_answers_no_bots() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let _p = super::bot_plan_tests::PLAN_DB.lock().await;
        let gw = new_gateway(test_core(&pool).await.with_checks(rules_on()), generous_limits());
        let host = synthetic_account(923);
        let ticket = TicketSpec::valid(host).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("W923Fill", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let player = player_of(&pool, host).await.unwrap();
        let turn = current_turn(&pool).await;
        let plans = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM battle_plan WHERE host_player_id = $1")
                .bind(player)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let before = plans().await;
        let who = format!("w923 gateway test {host}");
        // Off and on again before any assertion, so a failure never leaves it off.
        let set = |on: bool| {
            let (pool, who) = (pool.clone(), who.clone());
            async move { super::admin_view::set_bot_fill(&pool, on, &who).await.unwrap() }
        };
        let req = lobby(host, turn);
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        set(true).await;
        set(false).await;
        let off = ask(&mut c, FrameType::BotPlanReq, 1, &ext::encode_bot_plan_req(&req)).await.unwrap();
        let after_off = plans().await;
        set(true).await;
        let on = ask(&mut c, FrameType::BotPlanReq, 2, &ext::encode_bot_plan_req(&req)).await.unwrap();
        drop(c);
        task.await.unwrap();
        assert_eq!((off.kind, error_of(&off)), (FrameType::Error, Some(ErrorCode::NoBots as u8)));
        assert_eq!(after_off, before, "no plan stored while bot fill is off");
        let plan = ext::parse_bot_plan_resp(&on.payload).expect("a plan when bot fill is on again");
        assert_eq!(plans().await, before + 1);

        // Switched off after the plan: its result still counts (battles
        // already planned are not touched).
        sqlx::query("UPDATE battle_plan SET created_at = created_at - interval '10 minutes' WHERE host_player_id = $1")
            .bind(player)
            .execute(&pool)
            .await
            .unwrap();
        let mut bots = Vec::new();
        for (i, s) in plan.sides.iter().enumerate() {
            for &vt in &s.bot_vts {
                bots.push(BotOutcome { side: i as u8, vt_type: vt, kills: 0, losses: 0, bases: 0 });
            }
        }
        let report = BotResultReport {
            plan_id: plan.plan_id,
            fallback: false,
            winner: Winner::Side0,
            turn,
            map: 1,
            factions: [SideFaction::Hsd, SideFaction::Prf],
            bots,
        };
        set(false).await;
        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let ack = ask(&mut c, FrameType::BotResult, 1, &ext::encode_bot_result(&report)).await.unwrap();
        set(true).await;
        drop(c);
        task.await.unwrap();
        assert_eq!((ack.kind, ack.payload.clone()), (FrameType::BotResultAck, vec![0u8]), "planned before the switch: recorded");

        let outcomes: Vec<String> = sqlx::query_scalar(
            "SELECT outcome FROM audit_log WHERE player_id = $1 AND method = 'ExtBotPlan' ORDER BY audit_id",
        )
        .bind(player)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(outcomes[outcomes.len() - 2..], ["no_bots".to_owned(), "ok".to_owned()]);
        let changes: Vec<(String, String)> = sqlx::query_as(
            "SELECT outcome, detail FROM audit_log WHERE action = 'admin_bot_fill' AND detail LIKE $1 ORDER BY audit_id",
        )
        .bind(format!("{who}:%"))
        .fetch_all(&pool)
        .await
        .unwrap();
        let d = |s: &str| format!("{who}: bot fill {s}");
        assert_eq!(changes[changes.len() - 4..], [
            ("ok".to_owned(), d("on -> off")),
            ("ok".to_owned(), d("off -> on")),
            ("ok".to_owned(), d("on -> off")),
            ("ok".to_owned(), d("off -> on")),
        ]);
    });
}

/// W961: a plan is spent once its battle is opened. Host died or his result
/// was refused: the battle has the plan but no bot result. The next lobby of
/// the same shape gets a new plan (new wire id), the old one is superseded,
/// and the host's report of the next mission opens a battle of the new plan
/// (`battle::assign`), not one tied to the old battle.
#[test]
fn db_ext_plan_with_battle_is_not_reused() {
    globals_runtime().block_on(async {
        let Some(pool) = global_pool().await else { return };
        let _p = super::bot_plan_tests::PLAN_DB.lock().await;
        let gw = new_gateway(test_core(&pool).await.with_checks(rules_on()), generous_limits());
        let host = synthetic_account(61);
        let ticket = TicketSpec::valid(host).sign();
        let (_, p) = transact(&gw, &ticket, 0, 0x5022, &new_user_info("W961Host", "x", HSD)).await;
        assert_eq!(p[0], 0);
        let player = player_of(&pool, host).await.unwrap();
        let turn = current_turn(&pool).await;
        let req = lobby(host, turn);
        let (round,): (i16,) =
            sqlx::query_as("SELECT round FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(&pool).await.unwrap();
        // The host's own report at the end of a mission, put into its battle as the gateway does.
        let report = |key: u8| {
            let pool = pool.clone();
            async move {
                let mut conn = pool.acquire().await.unwrap();
                let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at, lobby_key)
                     VALUES ($1, $1, 'user_points', $2, $3, 1, 'hsd', $4, now(), $5) RETURNING result_id",
                )
                .bind(player)
                .bind(round)
                .bind(turn as i16)
                .bind(vec![10i64, 20, 0, 0, 1, 0, 1, 0, 0, 2])
                .bind(vec![key; 16])
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                let battle = super::battle::assign(&mut tx, id).await.unwrap();
                tx.commit().await.unwrap();
                battle
            }
        };
        let plan_of = |battle: i64| {
            let pool = pool.clone();
            async move {
                let wire: Option<i64> = sqlx::query_scalar(
                    "SELECT p.wire_id FROM battle b JOIN battle_plan p ON p.plan_id = b.plan_id WHERE b.battle_id = $1",
                )
                .bind(battle)
                .fetch_optional(&pool)
                .await
                .unwrap();
                wire
            }
        };

        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotPlanReq, 1, &ext::encode_bot_plan_req(&req)).await.unwrap();
        let first = ext::parse_bot_plan_resp(&f.payload).unwrap();
        // Before the mission: the same shape again is the same plan (lobby re-forms).
        let f = ask(&mut c, FrameType::BotPlanReq, 2, &ext::encode_bot_plan_req(&req)).await.unwrap();
        assert_eq!(ext::parse_bot_plan_resp(&f.payload).unwrap(), first);
        drop(c);
        task.await.unwrap();

        // Mission 1 ended without a bot result (the host died): its battle has
        // the plan and stays open, which already spends the plan.
        let battle1 = report(0x61).await;
        assert_eq!(plan_of(battle1).await, Some(first.plan_id as i64));

        let (mut c, task) = ext_connect(&gw, &ticket).await;
        let f = ask(&mut c, FrameType::BotPlanReq, 3, &ext::encode_bot_plan_req(&req)).await.unwrap();
        let second = ext::parse_bot_plan_resp(&f.payload).unwrap();
        drop(c);
        task.await.unwrap();
        assert_ne!(second.plan_id, first.plan_id, "a plan with a battle is spent");
        let rows: Vec<(i64, bool)> = sqlx::query_as(
            "SELECT wire_id, superseded_at IS NOT NULL FROM battle_plan WHERE host_player_id = $1 ORDER BY created_at",
        )
        .bind(player)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows, vec![(first.plan_id as i64, true), (second.plan_id as i64, false)]);

        // Mission 2 (another lobby): its own battle with the new plan.
        let battle2 = report(0x62).await;
        assert_ne!(battle2, battle1);
        assert_eq!(plan_of(battle2).await, Some(second.plan_id as i64));

        sqlx::query("UPDATE gateway_result SET battle_id = NULL WHERE battle_id = ANY($1)")
            .bind(vec![battle1, battle2])
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM gateway_result WHERE player_id = $1").bind(player).execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM battle WHERE battle_id = ANY($1)").bind(vec![battle1, battle2]).execute(&pool).await.unwrap();
    });
}
