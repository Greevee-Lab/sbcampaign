// SPDX-License-Identifier: AGPL-3.0-only
//! Turn and round awards from the leaderboard to the claim in the game.
//!
//! `give_turn_award` places the top pilots per category of a turn in the table
//! `awards` (rank1 accuracy, rank2 kill points, rank3 win rate, rank4 base
//! captures; a category without a place stays NULL). The game asks for its
//! awards with AwardAvailable (0x7041), shows the places with AwardRanks
//! (0x3062) and claims one with AwardClaim (0x1048). With an empty
//! AwardAvailable list it says "No top-rank player awards can be received."
//!
//! Wire formats as the game decodes them (see `command/tx.rs`):
//! AwardAvailable `u8 status, u16 count`, then 15 bytes per entry
//! (`u16 round, u16 turn, u32 pad, u16 vt, u32 pad, u8 faction`);
//! AwardRanks `u8 status, u32 pad, u16 count`, then 13 bytes per entry
//! (`u8 category, u32 rank, u32 pad, u32 pad`).

use super::tests::{global_pool, globals_runtime, session, synthetic_account, synthetic_pilot, test_core};
use crate::{
    client::{Client, Faction},
    command::{self, best_award_rank, tx::TxCommand},
    core_api::{CampaignCore, Provider, VerifiedBy},
};
use bytes::BytesMut;
use sqlx::PgPool;
use tokio_util::codec::Encoder;

#[test]
fn best_rank_ignores_categories_without_a_place() {
    // The case of the bug report: 1st base captures, 3rd accuracy, 5th kill
    // points, no win rate (fewer than 5 missions).
    assert_eq!(best_award_rank([Some(3), Some(5), None, Some(1)]), Some(1));
    assert_eq!(best_award_rank([None, Some(7), None, None]), Some(7));
    assert_eq!(best_award_rank([Some(2), Some(4), Some(1), Some(9)]), Some(1));
    assert_eq!(best_award_rank([None, None, None, None]), None);
    // A place below 1 is not valid (rank - 1 indexes the VT table).
    assert_eq!(best_award_rank([Some(0), Some(-1), None, None]), None);
    assert_eq!(best_award_rank([Some(0), None, Some(4), None]), Some(4));
}

fn wire(answer: TxCommand) -> BytesMut {
    let mut wire = BytesMut::new();
    command::CampaignCodec.encode(answer, &mut wire).unwrap();
    let len = u16::from_le_bytes([wire[0], wire[1]]) as usize;
    assert_eq!(wire.len(), len + 4, "frame length");
    wire
}

/// (round, turn, vt, faction) of every AwardAvailable entry.
fn available(answer: TxCommand) -> Vec<(u16, u16, u16, u8)> {
    let w = wire(answer);
    assert_eq!(u16::from_le_bytes([w[2], w[3]]), 0x8041);
    assert_eq!(w[4], 0, "status");
    let count = u16::from_le_bytes([w[5], w[6]]) as usize;
    assert_eq!(w.len(), 7 + 15 * count, "15 bytes per entry");
    (0..count)
        .map(|i| {
            let e = &w[7 + 15 * i..7 + 15 * (i + 1)];
            (
                u16::from_le_bytes([e[0], e[1]]),
                u16::from_le_bytes([e[2], e[3]]),
                u16::from_le_bytes([e[8], e[9]]),
                e[14],
            )
        })
        .collect()
}

/// (category, rank) of every AwardRanks entry.
fn ranks(answer: TxCommand) -> Vec<(u8, u32)> {
    let w = wire(answer);
    assert_eq!(u16::from_le_bytes([w[2], w[3]]), 0x4062);
    assert_eq!(w[4], 0, "status");
    let count = u16::from_le_bytes([w[9], w[10]]) as usize;
    assert_eq!(w.len(), 11 + 13 * count, "13 bytes per entry");
    (0..count)
        .map(|i| {
            let e = &w[11 + 13 * i..11 + 13 * (i + 1)];
            (e[0], u32::from_le_bytes([e[1], e[2], e[3], e[4]]))
        })
        .collect()
}

async fn pilot(core: &super::SbCampaignCore, test: u32, name: &str, faction: Faction) -> Client {
    let (ours, _theirs) = tokio::io::duplex(64);
    let mut client = session(Box::new(ours));
    let resolved = core
        .resolve_identity(Provider::Steelbound, &synthetic_account(test).to_string(), VerifiedBy::Ticket, "test")
        .await
        .unwrap();
    assert!(core.open_session(&mut client, &resolved).await.unwrap());
    core.create_pilot(&mut client, name.into(), name.into(), faction, synthetic_pilot(name)).await.unwrap();
    client
}

async fn award_row(pool: &PgPool, client: &Client, round: i16, turn: i16) -> Option<(Option<i32>, Option<i32>, Option<i32>, Option<i32>)> {
    sqlx::query_as("SELECT rank1, rank2, rank3, rank4 FROM awards WHERE xuid = $1 AND round = $2 AND turn = $3")
        .bind(client.xuid)
        .bind(round)
        .bind(turn)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// A round without leaderboard or award rows (the test database is shared by
/// runs and tests; on Windows the clock ticks in 100 ns, so the nanoseconds
/// alone repeat quickly). Each test uses its own range from `base`.
async fn unused_round(pool: &PgPool, base: i16) -> i16 {
    let micros = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
    for i in 0..1000u128 {
        let round = base + ((micros + i * 7919) % 10000) as i16;
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM leaderboard WHERE round = $1) OR EXISTS (SELECT 1 FROM awards WHERE round = $1)",
        )
        .bind(round)
        .fetch_one(pool)
        .await
        .unwrap();
        if !used {
            return round;
        }
    }
    panic!("no unused round");
}

async fn garage_types(pool: &PgPool, client: &Client) -> Vec<i16> {
    sqlx::query_scalar("SELECT \"type\" FROM garage WHERE xuid = $1 ORDER BY \"type\"")
        .bind(client.xuid)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[test]
fn db_turn_awards_reach_the_game_and_can_be_claimed() {
    globals_runtime().block_on(turn_awards_reach_the_game_and_can_be_claimed());
}

async fn turn_awards_reach_the_game_and_can_be_claimed() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;

    // A round of its own, so other tests' leaderboard rows do not take places.
    let round = unused_round(&pool, 10000).await;

    let mut a = pilot(&core, 21, "AwardHsd", Faction::Hsd).await;
    let mut b = pilot(&core, 22, "AwardPrf", Faction::Prf).await;

    // stat1 hits, stat2 shots, stat4 kill points, stat6 wins, stat7 missions,
    // stat8 base captures. Nobody reaches 5 missions: no win rate places.
    for turn in [2u16, 6] {
        core.report_user_points(&mut a, round as u16, turn, 0, [60, 100, 2, 500, 0, 1, 2, 3, 0, 0]).await.unwrap();
        core.report_user_points(&mut b, round as u16, turn, 0, [90, 100, 4, 900, 0, 1, 2, 1, 0, 0]).await.unwrap();
    }
    for turn in [2i16, 6] {
        sqlx::query("CALL give_turn_award($1, $2)").bind(round).bind(turn).execute(&pool).await.unwrap();
    }

    // A: 2nd accuracy, 2nd kill points, no win rate, 1st base captures.
    assert_eq!(award_row(&pool, &a, round, 6).await, Some((Some(2), Some(2), None, Some(1))));
    assert_eq!(award_row(&pool, &b, round, 6).await, Some((Some(1), Some(1), None, Some(2))));

    // The game gets both awards: turn 2 without a VT (35 = points only),
    // turn 6 with the VT of the best place (HSD 1st place: 24, PRF: 12).
    let r = round as u16;
    assert_eq!(available(core.award_available(&mut a).await.unwrap()), vec![(r, 2, 35, 1), (r, 6, 24, 1)]);
    assert_eq!(available(core.award_available(&mut b).await.unwrap()), vec![(r, 2, 35, 2), (r, 6, 12, 2)]);

    // Places shown in the award dialog: accuracy 1, kill points 3, base captures 6.
    assert_eq!(ranks(core.award_ranks(&mut a, r, 6, Faction::Hsd).await.unwrap()), vec![(1, 2), (3, 2), (6, 1)]);

    // NEWS shows the award hint (fixed message 10) while an award is open.
    match core.fixed_message(&mut a).await.unwrap() {
        TxCommand::FixedMessage { status: 0, ref messages, .. } => assert!(messages.contains(&10), "{messages:?}"),
        other => panic!("unexpected {other}"),
    }

    // Claims for VTs the award does not offer hand out nothing and keep the award:
    // another VT, the VT twice, a VT for the points-only award of turn 2.
    for (turn, vts) in [(6u16, vec![29]), (6, vec![24, 24]), (2, vec![24])] {
        match core.claim_award(&mut a, r, turn, vts, synthetic_pilot("AwardHsd")).await.unwrap() {
            TxCommand::AwardClaim { status, vt_list } => {
                assert_eq!(status, 1);
                assert!(vt_list.is_empty());
            }
            other => panic!("unexpected {other}"),
        }
    }
    assert!(garage_types(&pool, &a).await.is_empty());
    assert_eq!(available(core.award_available(&mut a).await.unwrap()), vec![(r, 2, 35, 1), (r, 6, 24, 1)]);

    // Claim turn 6: the VT lands in the garage of the pilot's side, the award is gone.
    match core.claim_award(&mut a, r, 6, vec![24], synthetic_pilot("AwardHsd")).await.unwrap() {
        TxCommand::AwardClaim { status, vt_list } => {
            assert_eq!(status, 0);
            assert_eq!(vt_list.len(), 1);
        }
        other => panic!("unexpected {other}"),
    }
    assert_eq!(garage_types(&pool, &a).await, vec![24]);
    assert_eq!(award_row(&pool, &a, round, 6).await, None);
    assert_eq!(available(core.award_available(&mut a).await.unwrap()), vec![(r, 2, 35, 1)]);
    // Places of a claimed award: an empty list, not a database error.
    assert_eq!(ranks(core.award_ranks(&mut a, r, 6, Faction::Hsd).await.unwrap()), vec![]);

    // A second claim of the same award hands out nothing.
    match core.claim_award(&mut a, r, 6, vec![24], synthetic_pilot("AwardHsd")).await.unwrap() {
        TxCommand::AwardClaim { status, vt_list } => {
            assert_eq!(status, 1);
            assert!(vt_list.is_empty());
        }
        other => panic!("unexpected {other}"),
    }
    assert_eq!(garage_types(&pool, &a).await, vec![24]);

    // Turn 2 award without a VT: the game claims it with an empty list.
    match core.claim_award(&mut a, r, 2, vec![], synthetic_pilot("AwardHsd")).await.unwrap() {
        TxCommand::AwardClaim { status: 0, vt_list } => assert!(vt_list.is_empty()),
        other => panic!("unexpected {other}"),
    }
    assert_eq!(available(core.award_available(&mut a).await.unwrap()), vec![]);
    assert_eq!(garage_types(&pool, &a).await, vec![24]);
    match core.fixed_message(&mut a).await.unwrap() {
        TxCommand::FixedMessage { status: 0, ref messages, .. } => assert!(!messages.contains(&10), "{messages:?}"),
        other => panic!("unexpected {other}"),
    }
}

#[test]
fn db_round_award_uses_the_best_set_place() {
    globals_runtime().block_on(round_award_uses_the_best_set_place());
}

async fn round_award_uses_the_best_set_place() {
    let Some(pool) = global_pool().await else { return };
    let core = test_core(&pool).await;
    let round = unused_round(&pool, 20000).await;

    // Only kill points: no accuracy (fewer than 200 shots), no win rate, no captures.
    let mut a = pilot(&core, 23, "RoundRb", Faction::Rb).await;
    core.report_user_points(&mut a, round as u16, 4, 0, [10, 20, 1, 300, 0, 0, 1, 0, 0, 0]).await.unwrap();
    sqlx::query("CALL give_round_award($1)").bind(round).execute(&pool).await.unwrap();
    assert_eq!(award_row(&pool, &a, round, 0).await, Some((None, Some(1), None, None)));

    // RB 1st place of a round: VT 29 (loc.toml rb_round_awards).
    assert_eq!(available(core.award_available(&mut a).await.unwrap()), vec![(round as u16, 0, 29, 3)]);
    assert_eq!(ranks(core.award_ranks(&mut a, round as u16, 0, Faction::Rb).await.unwrap()), vec![(3, 1)]);
}
