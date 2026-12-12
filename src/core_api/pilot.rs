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

/// What the network Core API needs from its store: the core part and the
/// pilot view of the campaign.
pub trait CoreStore: super::profile::ProfileCore + PilotCampaignCore {}

impl<T: super::profile::ProfileCore + PilotCampaignCore> CoreStore for T {}
