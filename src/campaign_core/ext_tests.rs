// SPDX-License-Identifier: AGPL-3.0-only
//! W824 (K04): the extension channel end to end through the gateway, with
//! the real campaign core. Synthetic data and TEST keys only.

use super::{
    ext::{STUB_POWER, gen1_vt, stub_plan},
    gateway_tests::*,
    tests::{global_pool, globals_runtime, synthetic_account, test_core},
};
use crate::{
    core_api::{
        Provider, ResolvedIdentity,
        ext::{BotOutcome, BotPlanRequest, BotResultReport, PlanHuman, PlanSideRequest, SideFaction, Winner},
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

async fn ask(c: &mut DuplexStream, kind: FrameType, id: u32, payload: &[u8]) -> Option<Frame> {
    c.write_all(&ext::encode(kind, id, payload)).await.unwrap();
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

/// An older server (or `ext_channel = false`) answers the extension prelude
/// with "unsupported": the host falls back. Unknown flag bits likewise.
#[tokio::test]
async fn ext_prelude_old_server_and_unknown_flags() {
    let ticket = TicketSpec::valid(4801).sign();
    let off = new_gateway(core_without_database(), Limits { ext_channel: false, ..generous_limits() });
    let (mut c, task) = connect(&off);
    c.write_all(&ext::prelude(&ticket)).await.unwrap();
    assert_eq!(prelude_status(&mut c).await, Some(3), "channel off: unsupported");
    drop(c);
    task.await.unwrap();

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

#[test]
fn stub_plan_is_the_hosts_fallback_and_matches() {
    let host = ResolvedIdentity {
        identity_id: Uuid::from_u128(1),
        player_id: Uuid::from_u128(2),
        provider: Provider::Steelbound,
        external_id: "1".into(),
        created: false,
    };
    let req = lobby(13_500_001, 3);
    let plan = stub_plan(&host, &req, 7);
    assert!(ext::plan_matches(&plan, &req));
    assert_eq!(plan.sides[0].bot_vts, vec![gen1_vt(SideFaction::Hsd); 2]);
    assert_eq!(plan.sides[1].bot_vts, vec![gen1_vt(SideFaction::Prf); 3]);
    assert!(plan.sides.iter().all(|s| s.power == STUB_POWER));
    assert_eq!(plan.table_version, 0, "stub: no strength table");
    assert_eq!(stub_plan(&host, &req, 7), plan, "deterministic for the same input");
    assert_ne!(stub_plan(&host, &req, 8).plan_id, plan.plan_id);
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

        // Bot plan (stub until W823): what was asked, never more.
        let req = lobby(host, turn);
        let f = ask(&mut c, FrameType::BotPlanReq, 2, &ext::encode_bot_plan_req(&req)).await.unwrap();
        assert_eq!((f.kind, f.request_id), (FrameType::BotPlanResp, 2));
        let plan = ext::parse_bot_plan_resp(&f.payload).unwrap();
        assert!(ext::plan_matches(&plan, &req));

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

        // Bot result: taken, not counted until K17.
        let report = BotResultReport {
            plan_id: plan.plan_id,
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
        assert_eq!(
            ext_rows,
            pairs(&[
                ("ExtBotPlan", "ok"),
                ("ExtBotPlan", "implausible"),
                ("ExtBotPlan", "implausible"),
                ("ExtBotPlan", "implausible"),
                ("ExtBotResult", "ok"),
                ("ExtBotPlan", "implausible"),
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
