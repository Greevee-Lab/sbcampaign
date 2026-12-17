// SPDX-License-Identifier: AGPL-3.0-only
//! W923: data of the admin page ([`crate::core_api::admin::AdminStore`]).
//! Read only, except the campaign's bot fill switch (`campaign_option`,
//! `sql/fork/w923_admin.sql`), which writes one audit row per change.
//!
//! Campaign tables are read with the campaign pool, core tables (display
//! names, Elo, identity suspension) with the core pool, as everywhere else.
//! Nothing here returns tickets, keys or addresses; the raw pilot record is
//! read only for the pilot name and the saved supply points.

use super::SbCampaignCore;
use crate::core_api::{
    admin::{
        AdminOverview, AdminStore, AuditRow, BattleRow, BotFillChange, DETAIL_ROWS, GarageVt, HeldVoucher, PILOT_LIST_MAX,
        PilotDetail, PilotList, PilotQuery, PilotRow, SidePilots, SpAccount,
    },
    profile::StoreError,
};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::collections::HashMap;
use uuid::Uuid;

/// Most accounts the pilot list reads before it filters (a campaign has a
/// few hundred pilots; the list shows at most [`PILOT_LIST_MAX`]).
const SCAN_MAX: i64 = 20_000;

/// Offset of the pilot name in the pilot record (16 bytes, NUL-terminated;
/// `command::PILOT_DATA_NAME_OFFSET`).
const PILOT_NAME_OFFSET: usize = 40;
const PILOT_NAME_LEN: usize = 16;

/// The pilot name in a pilot record, if there is one (lossy: the page shows
/// what is there, escaped).
pub fn pilot_name_of(pilot: &[u8]) -> Option<String> {
    name_of_field(pilot.get(PILOT_NAME_OFFSET..PILOT_NAME_OFFSET + PILOT_NAME_LEN)?)
}

/// The pilot name from its 16-byte field (the list reads only this field,
/// never the whole record).
fn name_of_field(raw: &[u8]) -> Option<String> {
    let raw = raw.get(..PILOT_NAME_LEN)?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let name = String::from_utf8_lossy(&raw[..end]).into_owned();
    (!name.is_empty()).then_some(name)
}

/// Sides a filter may name.
pub const SIDES: [&str; 5] = ["hsd", "prf", "rb", "jar", "none"];

/// The campaign's bot fill (`campaign_option`; no row = on).
pub async fn bot_fill(campaign: &PgPool) -> Result<(bool, Option<DateTime<Utc>>), sqlx::Error> {
    let row: Option<(bool, DateTime<Utc>)> =
        sqlx::query_as("SELECT bot_fill, updated_at FROM campaign_option WHERE one").fetch_optional(campaign).await?;
    Ok(row.map_or((true, None), |(on, at)| (on, Some(at))))
}

/// Set the campaign's bot fill and write the audit row in one transaction.
/// An unchanged value still writes its row (the operator pressed the button).
pub async fn set_bot_fill(campaign: &PgPool, on: bool, who: &str) -> Result<BotFillChange, sqlx::Error> {
    let mut tx = campaign.begin().await?;
    sqlx::query("INSERT INTO campaign_option (one) VALUES (true) ON CONFLICT (one) DO NOTHING").execute(&mut *tx).await?;
    let old: bool = sqlx::query_scalar("SELECT bot_fill FROM campaign_option WHERE one FOR UPDATE").fetch_one(&mut *tx).await?;
    sqlx::query("UPDATE campaign_option SET bot_fill = $1, updated_at = now() WHERE one").bind(on).execute(&mut *tx).await?;
    let word = |b: bool| if b { "on" } else { "off" };
    sqlx::query(
        "INSERT INTO audit_log (source, action, outcome, detail) VALUES ('admin-page', 'admin_bot_fill', $1, $2)",
    )
    .bind(if old == on { "unchanged" } else { "ok" })
    .bind(format!("{who}: bot fill {} -> {}", word(old), word(on)))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(BotFillChange { old, new: on })
}

/// Account row: id, gamertag, the 16-byte name field of the pilot record,
/// side, ban, supply point bound, VTs.
type AccountRow = (Uuid, Option<String>, Option<Vec<u8>>, String, bool, Option<i64>, i64);

/// Names and Elo of these players (core).
async fn core_facts(
    core: &PgPool,
    players: &[Uuid],
) -> Result<(HashMap<Uuid, String>, HashMap<Uuid, (f64, i32)>), sqlx::Error> {
    let names: Vec<(Uuid, String)> = sqlx::query_as("SELECT player_id, name FROM display_name WHERE player_id = ANY($1)")
        .bind(players)
        .fetch_all(core)
        .await?;
    let ratings: Vec<(Uuid, f64, i32)> = sqlx::query_as("SELECT player_id, rating, games FROM rating WHERE player_id = ANY($1)")
        .bind(players)
        .fetch_all(core)
        .await?;
    Ok((names.into_iter().collect(), ratings.into_iter().map(|(p, r, g)| (p, (r, g))).collect()))
}

fn pilot_row(a: AccountRow, names: &HashMap<Uuid, String>, ratings: &HashMap<Uuid, (f64, i32)>) -> PilotRow {
    let (player_id, xname, pilot, side, banned, sp_bound, vts) = a;
    PilotRow {
        player_id,
        gamertag: names.get(&player_id).cloned().or(xname),
        pilot_name: pilot.as_deref().and_then(name_of_field),
        side,
        banned,
        rating: ratings.get(&player_id).copied(),
        sp_bound,
        vts,
    }
}

/// The account query of the list and the detail page with its condition
/// (a literal: no SQL is ever built from input).
macro_rules! account_query {
    ($tail:literal) => {
        concat!(
            "SELECT a.xuid, a.xname::text, substring(a.pilot from 41 for 16), a.faction::text, a.banned, s.bound,
                    (SELECT count(*) FROM garage g WHERE g.xuid = a.xuid)
             FROM accounts a LEFT JOIN sp_account s ON s.player_id = a.xuid ",
            $tail
        )
    };
}

/// Does the row match the search text (case-insensitive, gamertag or pilot name)?
pub fn matches(row: &PilotRow, text: &str) -> bool {
    let t = text.trim().to_lowercase();
    if t.is_empty() {
        return true;
    }
    [&row.gamertag, &row.pilot_name].iter().any(|v| v.as_deref().is_some_and(|v| v.to_lowercase().contains(&t)))
}

impl AdminStore for SbCampaignCore {
    async fn overview(&self) -> Result<AdminOverview, StoreError> {
        let pool = self.pool();
        let database: String = sqlx::query_scalar("SELECT current_database()::text").fetch_one(pool).await?;
        let now: Option<(i16, i16, DateTime<Utc>)> =
            sqlx::query_as("SELECT round, turn, \"period\" FROM settings ORDER BY round DESC, turn DESC LIMIT 1")
                .fetch_optional(pool)
                .await?;
        let season: Option<(i16, DateTime<Utc>)> =
            sqlx::query_as("SELECT number, started_at FROM season WHERE status = 'running'").fetch_optional(pool).await?;
        let season_round: Option<i16> = match now {
            Some((round, _, _)) => sqlx::query_scalar("SELECT season_round FROM \"round\" WHERE round = $1")
                .bind(round)
                .fetch_optional(pool)
                .await?,
            None => None,
        };
        let (bot_fill, bot_fill_changed) = bot_fill(pool).await?;
        let sides: Vec<(String, i64)> =
            sqlx::query_as("SELECT faction::text, count(*) FROM accounts GROUP BY faction ORDER BY faction::text")
                .fetch_all(pool)
                .await?;
        Ok(AdminOverview {
            database,
            season,
            round: now.map(|n| n.0),
            turn: now.map(|n| n.1),
            turn_ends: now.map(|n| n.2),
            season_round,
            bot_fill,
            bot_fill_changed,
            sides: sides.into_iter().map(|(side, pilots)| SidePilots { side, pilots }).collect(),
        })
    }

    async fn pilots(&self, query: &PilotQuery) -> Result<PilotList, StoreError> {
        let side = query.side.as_deref().filter(|s| SIDES.contains(s));
        let rows: Vec<AccountRow> = sqlx::query_as(account_query!(
            "WHERE ($1::text IS NULL OR a.faction::text = $1) ORDER BY a.xuid LIMIT $2"
        ))
        .bind(side)
        .bind(SCAN_MAX)
        .fetch_all(self.pool())
        .await?;
        let players: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
        let (names, ratings) = core_facts(self.core_pool(), &players).await?;
        let mut all: Vec<PilotRow> =
            rows.into_iter().map(|a| pilot_row(a, &names, &ratings)).filter(|r| matches(r, &query.text)).collect();
        all.sort_by(|a, b| {
            let key = |r: &PilotRow| r.gamertag.clone().unwrap_or_default().to_lowercase();
            key(a).cmp(&key(b)).then(a.player_id.cmp(&b.player_id))
        });
        let matched = all.len();
        all.truncate(PILOT_LIST_MAX);
        Ok(PilotList { rows: all, matched })
    }

    async fn pilot(&self, player_id: Uuid) -> Result<Option<PilotDetail>, StoreError> {
        let pool = self.pool();
        let row: Option<AccountRow> = sqlx::query_as(account_query!("WHERE a.xuid = $1"))
            .bind(player_id)
            .fetch_optional(pool)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let record: Option<Vec<u8>> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1")
            .bind(player_id)
            .fetch_one(pool)
            .await?;
        let sp_saved = record.as_deref().and_then(super::checks::sp_of);
        let (names, ratings) = core_facts(self.core_pool(), &[player_id]).await?;
        let suspended: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM identity WHERE player_id = $1 AND suspended)")
                .bind(player_id)
                .fetch_one(self.core_pool())
                .await?;
        let account: Option<(i64, Option<i64>, i64, Option<i16>, DateTime<Utc>)> = sqlx::query_as(
            "SELECT bound, pending_reported, pending_spent, bonus_round, updated_at FROM sp_account WHERE player_id = $1",
        )
        .bind(player_id)
        .fetch_optional(pool)
        .await?;
        let garage: Vec<(i16, Option<String>, i64, String, bool)> = sqlx::query_as(
            "SELECT g.\"type\", s.name::text, g.\"serial\", g.faction::text, g.sortied
             FROM garage g LEFT JOIN shop s ON s.\"type\" = g.\"type\"
             WHERE g.xuid = $1 ORDER BY g.faction, g.\"type\", g.\"serial\"",
        )
        .bind(player_id)
        .fetch_all(pool)
        .await?;
        let vouchers: Vec<(String, String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT faction::text, tier, expires_at FROM voucher WHERE holder = $1 AND state = 'open' ORDER BY expires_at",
        )
        .bind(player_id)
        .fetch_all(pool)
        .await?;
        #[allow(clippy::type_complexity)]
        let battles: Vec<(DateTime<Utc>, String, i16, Option<i16>, Option<i16>, Option<i16>, Option<String>, Option<String>, bool)> =
            sqlx::query_as(
                "SELECT v.sortied_at, v.faction::text, v.vt_type, g.round, g.turn, g.\"map\", b.outcome, b.winner::text,
                        g.annulled_at IS NOT NULL
                 FROM battle_vt v
                 LEFT JOIN gateway_result g ON g.result_id = v.result_id
                 LEFT JOIN battle b ON b.battle_id = g.battle_id
                 WHERE v.player_id = $1 ORDER BY v.sortied_at DESC LIMIT $2",
            )
            .bind(player_id)
            .bind(DETAIL_ROWS)
            .fetch_all(pool)
            .await?;
        let audit: Vec<(DateTime<Utc>, String, String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT at, source, action, method, outcome, detail FROM audit_log
             WHERE player_id = $1 ORDER BY at DESC, audit_id DESC LIMIT $2",
        )
        .bind(player_id)
        .bind(DETAIL_ROWS)
        .fetch_all(pool)
        .await?;
        Ok(Some(PilotDetail {
            row: pilot_row(row, &names, &ratings),
            sp_saved,
            account: account.map(|(bound, pending_reported, pending_spent, bonus_round, updated)| SpAccount {
                bound,
                pending_reported,
                pending_spent,
                bonus_round,
                updated,
            }),
            suspended,
            garage: garage
                .into_iter()
                .map(|(vt_type, name, serial, side, sortied)| GarageVt { vt_type, name, serial, side, sortied })
                .collect(),
            vouchers: vouchers.into_iter().map(|(side, tier, expires)| HeldVoucher { side, tier, expires }).collect(),
            battles: battles
                .into_iter()
                .map(|(sortied, side, vt_type, round, turn, map, outcome, winner, annulled)| BattleRow {
                    sortied,
                    side,
                    vt_type,
                    round,
                    turn,
                    map,
                    outcome,
                    winner,
                    annulled,
                })
                .collect(),
            audit: audit
                .into_iter()
                .map(|(at, source, action, method, outcome, detail)| AuditRow { at, source, action, method, outcome, detail })
                .collect(),
        }))
    }

    async fn set_bot_fill(&self, on: bool, who: &str) -> Result<BotFillChange, StoreError> {
        Ok(set_bot_fill(self.pool(), on, who).await?)
    }
}
