// SPDX-License-Identifier: AGPL-3.0-only
//! W923: the boundary of the admin page (`src/admin_http/`). The page shows
//! the campaign, its pilots and one pilot's inventory, and sets the one
//! campaign option an operator may change there: bot fill. Implemented by
//! the campaign core (`campaign_core::admin_view`); the HTTP side never
//! touches the database (ADR-0001).
//!
//! Every text in these types that a player chose (gamertag, pilot name) or
//! that a client sent (audit details) is foreign data: the page escapes it.
//! Never in these types: tickets, keys, tokens, IP addresses.

use super::profile::StoreError;
use chrono::{DateTime, Utc};
use std::future::Future;
use uuid::Uuid;

/// Pilots per side.
#[derive(Debug, Clone, PartialEq)]
pub struct SidePilots {
    /// `hsd`, `prf`, `rb`, `jar` or `none` (no side picked yet).
    pub side: String,
    pub pilots: i64,
}

/// The campaign at a glance.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AdminOverview {
    /// Database of the instance (production or test campaign).
    pub database: String,
    /// Running season (number, start), if the campaign rules keep one.
    pub season: Option<(i16, DateTime<Utc>)>,
    /// Current round and turn (`settings`), and the end of the turn.
    pub round: Option<i16>,
    pub turn: Option<i16>,
    pub turn_ends: Option<DateTime<Utc>>,
    /// Number of the round inside its season (1..5), if known.
    pub season_round: Option<i16>,
    /// Bot fill of this campaign and the time of its last change.
    pub bot_fill: bool,
    pub bot_fill_changed: Option<DateTime<Utc>>,
    pub sides: Vec<SidePilots>,
}

/// Filter of the pilot list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PilotQuery {
    /// Part of the gamertag or pilot name (case-insensitive); empty = all.
    pub text: String,
    /// One side (`hsd`, `prf`, `rb`, `jar`, `none`); None = all.
    pub side: Option<String>,
}

/// Most pilots the list shows at once.
pub const PILOT_LIST_MAX: usize = 200;

/// One row of the pilot list.
#[derive(Debug, Clone, PartialEq)]
pub struct PilotRow {
    pub player_id: Uuid,
    pub gamertag: Option<String>,
    pub pilot_name: Option<String>,
    pub side: String,
    pub banned: bool,
    /// Internal Elo (K15) and rated battles.
    pub rating: Option<(f64, i32)>,
    /// Server-side supply point bound (`sp_account.bound`).
    pub sp_bound: Option<i64>,
    pub vts: i64,
}

/// The pilot list: the rows (at most [`PILOT_LIST_MAX`]) and how many
/// pilots matched in all.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PilotList {
    pub rows: Vec<PilotRow>,
    pub matched: usize,
}

/// One VT in the pilot's garage.
#[derive(Debug, Clone, PartialEq)]
pub struct GarageVt {
    pub vt_type: i16,
    pub name: Option<String>,
    pub serial: i64,
    pub side: String,
    pub sortied: bool,
}

/// A supply voucher the pilot holds.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldVoucher {
    pub side: String,
    pub tier: String,
    pub expires: Option<DateTime<Utc>>,
}

/// The server-side supply point account (`sp_account`).
#[derive(Debug, Clone, PartialEq)]
pub struct SpAccount {
    pub bound: i64,
    /// A reported save that waits for an unsettled battle.
    pub pending_reported: Option<i64>,
    pub pending_spent: i64,
    pub bonus_round: Option<i16>,
    pub updated: DateTime<Utc>,
}

/// One of the pilot's last sorties with its result.
#[derive(Debug, Clone, PartialEq)]
pub struct BattleRow {
    pub sortied: DateTime<Utc>,
    pub side: String,
    pub vt_type: i16,
    pub round: Option<i16>,
    pub turn: Option<i16>,
    pub map: Option<i16>,
    /// `scored`, `unpaired`, `annulled`, or None while open.
    pub outcome: Option<String>,
    /// Side that won a scored battle (None: draw or not scored).
    pub winner: Option<String>,
    pub annulled: bool,
}

/// One audit row of the pilot.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditRow {
    pub at: DateTime<Utc>,
    pub source: String,
    pub action: String,
    pub method: Option<String>,
    pub outcome: Option<String>,
    pub detail: Option<String>,
}

/// Rows the detail page shows at most per list.
pub const DETAIL_ROWS: i64 = 20;

/// One pilot with inventory.
#[derive(Debug, Clone, PartialEq)]
pub struct PilotDetail {
    pub row: PilotRow,
    /// Supply points in the pilot's last save (the game's value).
    pub sp_saved: Option<i64>,
    pub account: Option<SpAccount>,
    /// Any identity of the player suspended (core).
    pub suspended: bool,
    pub garage: Vec<GarageVt>,
    pub vouchers: Vec<HeldVoucher>,
    pub battles: Vec<BattleRow>,
    pub audit: Vec<AuditRow>,
}

/// Result of a bot fill change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotFillChange {
    pub old: bool,
    pub new: bool,
}

/// Logic behind the admin page.
pub trait AdminStore: Send + Sync + 'static {
    fn overview(&self) -> impl Future<Output = Result<AdminOverview, StoreError>> + Send;

    fn pilots(&self, query: &PilotQuery) -> impl Future<Output = Result<PilotList, StoreError>> + Send;

    /// None: no such pilot in this campaign.
    fn pilot(&self, player_id: Uuid) -> impl Future<Output = Result<Option<PilotDetail>, StoreError>> + Send;

    /// Set the campaign's bot fill and write the audit row (`who` = the
    /// admin session, never its secret). Takes effect with the next plan
    /// request; plans already made are not touched.
    fn set_bot_fill(&self, on: bool, who: &str) -> impl Future<Output = Result<BotFillChange, StoreError>> + Send;
}
