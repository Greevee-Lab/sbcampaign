// SPDX-License-Identifier: AGPL-3.0-only
//! W824 (K04): campaign side of the extension channel ([`ExtCore`]).
//!
//! - `side_counts` (K14, #209): pilots per side with an accepted game write
//!   (audit rows of the gateways) in the last 15 minutes, today (UTC) and in
//!   the current turn, counted by the pilot's current faction. Counts only,
//!   no names. Season number: 0 until the season table (K05) exists.
//! - `bot_plan`: **STUB until W823 (K16)** wires `bot_plan` of the Elo/plan
//!   module in here. The stub answers the plan the host would use as its own
//!   fallback ("Veteran, Gen 1 of the side", strength 100, table version 0)
//!   and stores nothing.
//! - `bot_result`: **STUB until K17** (bot results: link to the plan and the
//!   humans' reports, plausibility, storage). The stub logs and answers "not
//!   counted"; the gateway already wrote the audit row.

use super::SbCampaignCore;
use crate::{
    client::Faction,
    core_api::{
        ResolvedIdentity,
        ext::{
            BotPlan, BotPlanRequest, BotResultOutcome, BotResultReport, ExtCore, PlanSide, SideActivity, SideCounts,
            SideFaction,
        },
        profile::StoreError,
    },
};
use sha2::{Digest, Sha256};

/// Veteran on the bot strength scale (concept §12.1).
pub const STUB_POWER: u16 = 100;

/// Gen-1 VT of a side for the fallback plan: HSD Vitzh (0), PRF Decider (7),
/// RB Colt (27); the same table the Steelbound host uses
/// (`loc_campext.c`, `lce_gen1_vt`).
pub fn gen1_vt(side: SideFaction) -> u16 {
    match side {
        SideFaction::Hsd => 0,
        SideFaction::Prf => 7,
        SideFaction::Rb => 27,
    }
}

/// STUB(W823/K16): the fallback plan for a request. Plan id from a hash of
/// the host and the request (never 0).
pub fn stub_plan(host: &ResolvedIdentity, req: &BotPlanRequest, nonce: u64) -> BotPlan {
    let mut h = Sha256::new();
    h.update(host.identity_id.as_bytes());
    h.update(nonce.to_be_bytes());
    h.update(crate::gateway_steelbound::ext::encode_bot_plan_req(req));
    let d = h.finalize();
    let plan_id = u64::from_be_bytes(d[..8].try_into().expect("8 bytes")).max(1);
    let side = |i: usize| PlanSide {
        power: STUB_POWER,
        bot_vts: vec![gen1_vt(req.sides[i].faction); req.sides[i].bot_slots as usize],
    };
    BotPlan { plan_id, table_version: 0, sides: [side(0), side(1)] }
}

impl ExtCore for SbCampaignCore {
    async fn bot_plan(&self, host: &ResolvedIdentity, req: &BotPlanRequest) -> Result<Option<BotPlan>, StoreError> {
        // STUB(W823/K16): replace with the plan module (Elo, strength table,
        // campaign VTs, `battle_plan` row).
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Ok(Some(stub_plan(host, req, nonce)))
    }

    async fn bot_result(&self, _host: &ResolvedIdentity, report: &BotResultReport) -> Result<BotResultOutcome, StoreError> {
        // STUB(K17): store and evaluate the bots' result.
        let _ = systemd_log!(
            6,
            "ext: bot result (plan {:016x}, fallback {}, {} bots) not stored yet (K17)",
            report.plan_id,
            report.fallback,
            report.bots.len()
        );
        Ok(BotResultOutcome::NotCounted)
    }

    async fn side_counts(&self) -> Result<Option<SideCounts>, StoreError> {
        let turn_minutes = crate::CONFIG.get().and_then(|c| c.turn_minutes);
        let turn_secs = super::turn::turn_length(turn_minutes).as_secs() as f64;
        let Some((round, turn)) = sqlx::query_as::<_, (i16, i16)>(
            "SELECT round, turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1",
        )
        .fetch_optional(self.pool())
        .await?
        else {
            return Ok(None);
        };
        let rows: Vec<(Faction, i64, i64, i64)> = sqlx::query_as(
            "WITH cur AS (
                 SELECT period - make_interval(secs => $1) AS turn_start
                 FROM settings ORDER BY round DESC, turn DESC LIMIT 1
             ), bounds AS (
                 SELECT turn_start, date_trunc('day', now(), 'UTC') AS day_start FROM cur
             )
             SELECT acc.faction,
                    count(DISTINCT l.player_id) FILTER (WHERE l.at > now() - interval '15 minutes'),
                    count(DISTINCT l.player_id) FILTER (WHERE l.at >= b.day_start),
                    count(DISTINCT l.player_id) FILTER (WHERE l.at >= b.turn_start)
             FROM audit_log l
             JOIN accounts acc ON acc.xuid = l.player_id
             CROSS JOIN bounds b
             WHERE l.action = 'game_write' AND l.outcome = 'ok'
               AND l.at >= LEAST(b.day_start, b.turn_start, now() - interval '15 minutes')
             GROUP BY acc.faction",
        )
        .bind(turn_secs)
        .fetch_all(self.pool())
        .await?;
        let clamp = |v: i64| v.clamp(0, i64::from(u16::MAX)) as u16;
        let mut sides = [SideActivity::default(); 3];
        for (faction, recent, today, turn) in rows {
            let Some(side) = SideFaction::of(faction) else { continue };
            sides[side as usize - 1] = SideActivity { recent: clamp(recent), today: clamp(today), turn: clamp(turn) };
        }
        Ok(Some(SideCounts {
            season: 0,
            round: round.max(0) as u16,
            turn: turn.max(0) as u16,
            sides,
        }))
    }
}
