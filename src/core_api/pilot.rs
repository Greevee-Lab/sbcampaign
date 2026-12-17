// SPDX-License-Identifier: AGPL-3.0-only
//! W838: the core boundary for a pilot's own campaign data (Core API
//! `CampaignService`, launcher page "My pilot", K40; carry-over choice K12).
//!
//! The API layer names a pilot by (provider of the calling access, external
//! id); the provider never comes from the request. The PostgreSQL
//! implementation lives in `campaign_core::pilot_view`; the binding tests use
//! an in-memory one.
//!
//! Privacy: the views hold the pilot's own data only. No player, identity or
//! account ids, no Elo, no audit details and nothing about other pilots (a
//! claim place is a number and the length of the list).

use super::{Provider, profile::StoreError};
use std::future::Future;
use uuid::Uuid;

/// Most VTs listed per hangar side.
pub const MAX_HANGAR_VTS: usize = 64;
/// Most picks of one carry-over choice (3 Gen 1 + 1 Gen 2).
pub const MAX_PICKS: usize = 4;

/// Outcome of looking a pilot up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PilotState {
    Ok,
    /// No identity of this user here (never played): nothing to show.
    NoPlayer,
    /// Identity suspended or campaign ban.
    Suspended,
    /// The campaign runs without `[campaign] steelbound_rules`.
    RulesOff,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaimView {
    pub side: String,
    pub tier: String,
    pub value: f64,
    pub place: u32,
    pub of: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoucherView {
    pub side: String,
    pub tier: String,
    pub source: String,
    /// Unix seconds.
    pub held_since: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtView {
    pub vt_type: u32,
    pub serial: i64,
    pub space: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HangarView {
    pub side: String,
    pub used: u32,
    pub capacity: u32,
    /// At most [`MAX_HANGAR_VTS`].
    pub vts: Vec<VtView>,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateView {
    pub vt_type: u32,
    pub serial: i64,
    pub side: String,
    pub generation: u32,
    pub space: u32,
    pub chosen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarryoverView {
    pub round: i32,
    pub ranked: bool,
    pub winner_side: bool,
    /// Unix seconds; 0 = not known yet.
    pub deadline: i64,
    /// "" = open, "pilot", "auto".
    pub decided: String,
    pub max_gen1: u32,
    pub max_gen2: u32,
    pub candidates: Vec<CandidateView>,
    /// (type, serial, side).
    pub prize: Option<(u32, i64, String)>,
    /// (ledger reason, amount).
    pub supply: Vec<(String, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchaseView {
    pub side: String,
    pub class: String,
    pub state: String,
    pub from_turn: i32,
    /// -1 = no limit of the rules.
    pub left: i32,
}

/// The pilot's own campaign data (all lists empty unless `state` is `Ok`).
#[derive(Debug, Clone, PartialEq)]
pub struct PilotCampaign {
    pub state: PilotState,
    pub round: i32,
    pub turn: i32,
    pub turn_ends_at: i64,
    pub side: String,
    pub claims: Vec<ClaimView>,
    pub vouchers: Vec<VoucherView>,
    pub hangars: Vec<HangarView>,
    pub carryover: Option<CarryoverView>,
    pub purchases: Vec<PurchaseView>,
    /// W924: items of the stored pilot record, `(item, count)`, only held ones.
    pub items: Vec<(u32, u32)>,
    /// For the audit of the write call only (never in an answer).
    pub identity_id: Option<Uuid>,
    pub player_id: Option<Uuid>,
}

impl PilotCampaign {
    /// An answer without data.
    pub fn empty(state: PilotState) -> Self {
        Self {
            state,
            round: 0,
            turn: 0,
            turn_ends_at: 0,
            side: String::new(),
            claims: Vec::new(),
            vouchers: Vec::new(),
            hangars: Vec::new(),
            carryover: None,
            purchases: Vec::new(),
            items: Vec::new(),
            identity_id: None,
            player_id: None,
        }
    }
}

/// Outcome of a carry-over choice: the status word of the answer and, for the
/// audit row, who it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChooseOutcome {
    pub status: &'static str,
    pub identity_id: Option<Uuid>,
    pub player_id: Option<Uuid>,
}

pub trait PilotCampaignCore: Send + Sync + 'static {
    /// The pilot's own data. Never creates a player or an identity.
    fn pilot_campaign(
        &self,
        provider: Provider,
        external_id: &str,
    ) -> impl Future<Output = Result<PilotCampaign, StoreError>> + Send;

    /// Carry-over choice into `round` (`carryover::choose`): only the pilot's
    /// own candidates, only before the deadline, once. A refusal changes
    /// nothing. `picks` are at most [`MAX_PICKS`] (checked by the caller).
    fn choose_carryover(
        &self,
        provider: Provider,
        external_id: &str,
        round: i16,
        picks: &[(i16, i64)],
    ) -> impl Future<Output = Result<ChooseOutcome, StoreError>> + Send;
}

/// W850: one offer of the trade board. `handle` is the offer's random
/// handle (32 hex digits), the only id in the answer; the pilot appears by
/// display name or the placeholder "Pilot".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeOfferView {
    pub handle: String,
    pub side: String,
    pub give_type: u32,
    pub give_space: u32,
    pub want_type: u32,
    pub want_space: u32,
    pub from_name: String,
    pub own: bool,
    /// Unix seconds.
    pub created_at: i64,
    pub expires_at: i64,
    /// "open", "accepted", "cancelled", "expired", "failed".
    pub state: String,
    /// Why an own offer failed ("" otherwise).
    pub reason: String,
}

/// W850: an own VT of the side on the trade page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeVtView {
    pub vt_type: u32,
    pub serial: i64,
    pub space: u32,
    pub sortied: bool,
    pub offered: bool,
}

/// W850: the trade page (all lists empty unless `state` is `Ok`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeBoardView {
    pub state: PilotState,
    pub round: i32,
    pub turn: i32,
    pub turn_ends_at: i64,
    /// Trading possible now (a running turn).
    pub open: bool,
    pub side: String,
    pub used: u32,
    pub capacity: u32,
    pub max_open: u32,
    pub vts: Vec<TradeVtView>,
    pub offers: Vec<TradeOfferView>,
    /// Hangar value per VT type (type, value), the configured table.
    pub values: Vec<(u32, u32)>,
}

impl TradeBoardView {
    pub fn empty(state: PilotState) -> Self {
        Self {
            state,
            round: 0,
            turn: 0,
            turn_ends_at: 0,
            open: false,
            side: String::new(),
            used: 0,
            capacity: 0,
            max_open: 0,
            vts: Vec::new(),
            offers: Vec::new(),
            values: Vec::new(),
        }
    }
}

/// W850: outcome of a trade write: the status word, the new offer's handle
/// (create only) and, for the audit row, who it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeOutcome {
    pub status: &'static str,
    pub handle: String,
    pub identity_id: Option<Uuid>,
    pub player_id: Option<Uuid>,
}

/// W850: the trade market of the pilot's side (KONZEPT 3.3). Every rule is
/// checked by the store; a refusal is a status word and changes nothing.
pub trait TradeCore: Send + Sync + 'static {
    /// The board of the pilot's side. Read only.
    fn trade_board(
        &self,
        provider: Provider,
        external_id: &str,
    ) -> impl Future<Output = Result<TradeBoardView, StoreError>> + Send;

    /// Offer the own VT `give` (type, serial) for a VT of `want_type`.
    fn trade_create(
        &self,
        provider: Provider,
        external_id: &str,
        give: (i16, i64),
        want_type: i16,
    ) -> impl Future<Output = Result<TradeOutcome, StoreError>> + Send;

    /// Withdraw an own open offer.
    fn trade_withdraw(
        &self,
        provider: Provider,
        external_id: &str,
        handle: Uuid,
    ) -> impl Future<Output = Result<TradeOutcome, StoreError>> + Send;

    /// Accept another pilot's offer by giving the own VT of the wanted type
    /// with `serial`.
    fn trade_accept(
        &self,
        provider: Provider,
        external_id: &str,
        handle: Uuid,
        serial: i64,
    ) -> impl Future<Output = Result<TradeOutcome, StoreError>> + Send;
}

/// What the network Core API needs from its store: the core part, the
/// pilot view of the campaign and the trade market (W850).
pub trait CoreStore: super::profile::ProfileCore + PilotCampaignCore + TradeCore {}

impl<T: super::profile::ProfileCore + PilotCampaignCore + TradeCore> CoreStore for T {}
