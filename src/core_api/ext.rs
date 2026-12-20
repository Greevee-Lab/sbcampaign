// SPDX-License-Identifier: AGPL-3.0-only
//! W824 (K04): the core boundary of the extension channel.
//!
//! The extension channel of the Steelbound gateway
//! (`crate::gateway_steelbound::ext`) carries what the original protocol has
//! no command for: the bot plan of a campaign battle (`bot_plan_req/resp`,
//! concept §12.2/§12.3), the result of the bots (`bot_result`) and the active
//! pilots per side (`side_counts`, #209). The gateway checks the frames and
//! calls this trait; the logic and every database access live behind it in
//! [`crate::campaign_core`] (ADR-0001). Values here are already checked for
//! their wire bounds; the core applies the campaign rules.

use super::{ResolvedIdentity, profile::StoreError};
use crate::client::Faction;
use std::future::Future;

/// Bots and humans per side of a battle (LoC: at most 5 VTs per side).
pub const SIDE_CAP: usize = 5;
/// Bots in one battle (10 places, at least one human).
pub const MAX_BOTS: usize = 9;
/// Highest bot strength (Godlike), concept §12.2.
pub const MAX_POWER: u16 = 300;
/// VT types of the game: 0..31; type 4 ("Dammy") is never playable.
pub const VT_TYPES: u16 = 32;

/// A VT type a human or bot can fly (0..31 except 4).
pub fn vt_playable(v: u16) -> bool {
    v < VT_TYPES && v != 4
}

/// A side of a battle: one of the three factions (a JAR mercenary fights for
/// one of them). Own type because [`Faction`] (upstream) has no equality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideFaction {
    Hsd = 1,
    Prf = 2,
    Rb = 3,
}

impl SideFaction {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(SideFaction::Hsd),
            2 => Some(SideFaction::Prf),
            3 => Some(SideFaction::Rb),
            _ => None,
        }
    }

    /// The side of a pilot's faction (None for no faction and JAR).
    pub fn of(f: Faction) -> Option<Self> {
        match f {
            Faction::Hsd => Some(SideFaction::Hsd),
            Faction::Prf => Some(SideFaction::Prf),
            Faction::Rb => Some(SideFaction::Rb),
            Faction::None | Faction::Jar => None,
        }
    }
}

/// One human in the lobby: steelnet account id (the identity
/// `(steelbound, <account>)`) and the VT type they chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanHuman {
    pub account: u32,
    pub vt_type: u16,
}

/// One side of the lobby as the host sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSideRequest {
    pub faction: SideFaction,
    /// Places the bots fill on this side.
    pub bot_slots: u8,
    pub humans: Vec<PlanHuman>,
}

/// `bot_plan_req`: the lobby at mission start, after every human picked a VT.
/// Side 0 is the host's side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotPlanRequest {
    pub turn: u16,
    pub map: u8,
    pub sides: [PlanSideRequest; 2],
}

/// The plan for one side: one strength for every bot of the side and a VT
/// per bot (as many as requested `bot_slots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSide {
    /// W852: the faction of this side as the server paired them (side 0 the
    /// host's side, side 1 its opponent).
    pub faction: SideFaction,
    /// 0..=300 (Recruit 0, Veteran 100, Ace 200, Godlike 300).
    pub power: u16,
    pub bot_vts: Vec<u16>,
}

/// W923: the answer of the core to a plan request.
#[derive(Debug, Clone, PartialEq)]
pub enum PlanAnswer {
    /// The plan (`bot_plan_resp`), newly made.
    Plan(BotPlan),
    /// W977b: the host's open plan of the same lobby shape, handed out again
    /// (no new row; the gateway writes no audit row for it).
    Again(BotPlan),
    /// No plan for this lobby: the host uses its fallback (error 4).
    Fallback,
    /// The campaign does not fill free places with bots (admin page): the
    /// host starts the battle without bots (error 6).
    NoBots,
}

/// `bot_plan_resp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotPlan {
    /// Never 0 (0 marks "no plan" in `bot_result`).
    pub plan_id: u64,
    /// Version of the strength table the plan was computed with (K18).
    pub table_version: u16,
    pub sides: [PlanSide; 2],
}

/// The result of one bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotOutcome {
    /// 0 = side 0 (the host's side), 1 = side 1.
    pub side: u8,
    pub vt_type: u16,
    pub kills: u16,
    pub losses: u16,
    pub bases: u8,
}

/// Winner of a battle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winner {
    Draw,
    Side0,
    Side1,
}

/// `bot_result`: sent once by the host when the battle ended normally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotResultReport {
    /// The plan the bots flew; 0 with `fallback` (no plan arrived in time).
    pub plan_id: u64,
    /// The host used the fallback "Veteran, Gen 1 of the side".
    pub fallback: bool,
    pub winner: Winner,
    pub turn: u16,
    pub map: u8,
    pub factions: [SideFaction; 2],
    pub bots: Vec<BotOutcome>,
}

/// What the core did with a `bot_result`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotResultOutcome {
    /// Stored for the evaluation.
    Recorded,
    /// Not counted (unknown plan, does not match the plan, implausible).
    NotCounted,
}

/// W911: length of a lobby key (`lobby_key`).
pub const LOBBY_KEY_LEN: usize = 16;

/// W911 `lobby_key`: the key of the lobby a pilot fights this mission in.
/// The host draws it at random for every mission and hands it to the
/// members over the lobby's own encrypted channel; each pilot sends it over
/// his own extension connection. The server puts a pilot's result reports
/// into a battle only with reports of the same key (`battle::assign`), so
/// two lobbies on the same map stay two battles. The key is no proof of
/// anything: a pilot can only file his **own** reports under it.
///
/// W920 (review KANN 3): `Debug` never prints the key (logs, panics), only
/// a short tag that tells two claims apart.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LobbyKeyClaim {
    /// Never all zero.
    pub key: [u8; LOBBY_KEY_LEN],
}

impl LobbyKeyClaim {
    /// A short tag of the key for logs: FNV-1a over the key, 32 bits. Tells
    /// two claims apart; the key cannot be read back from it.
    pub fn tag(&self) -> u32 {
        self.key.iter().fold(0x811c_9dc5u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
    }
}

impl std::fmt::Debug for LobbyKeyClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LobbyKeyClaim {{ tag: {:08x} }}", self.tag())
    }
}

/// What the core did with a `lobby_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LobbyKeyOutcome {
    /// Stored; the pilot's next result reports carry it.
    Recorded,
    /// W920: the pilot sent this key before (a retry of the client): only its
    /// time is renewed. Answered like `Recorded`, but no new audit row.
    Repeated,
}

/// W924 (K22): the answer to `item_roll` (the item drop of the battle with
/// the pilot's newest lobby key, rolled by the server).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemRollOutcome {
    /// The campaign has no item drops (or no clock).
    Unavailable,
    /// Refused for this mission (W932 M1): `not_claimed` (not the newest
    /// key), `too_early`, `settled`, `stale`, `open_roll`.
    Refused(&'static str),
    /// Rolled: the pilot's item on a hit (`None`: no hit), the item tier.
    Rolled { item: Option<u16>, tier: u8 },
}

/// Active pilots of one side (#209, K14).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SideActivity {
    /// Pilots active in the last 15 minutes.
    pub recent: u16,
    /// Pilots active today (UTC).
    pub today: u16,
    /// Pilots active in the current turn.
    pub turn: u16,
}

/// `side_counts`: campaign clock and active pilots per side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SideCounts {
    /// Season number, 0 = not known yet (season table of K05).
    pub season: u16,
    pub round: u16,
    pub turn: u16,
    /// HSD, PRF, RB.
    pub sides: [SideActivity; 3],
}

/// W977b: how the gateway lets a plan request be served.
#[derive(Debug, Clone, Copy)]
pub struct PlanAsk {
    /// A new plan may be computed (the identity's new-plan limit had a token,
    /// or a start request). Without it only the open plan of the same lobby
    /// shape is handed out again.
    pub new_ok: bool,
    /// The host's start request (flag): a lobby request of the host that
    /// arrived before it never replaces the plan it got.
    pub start: bool,
    /// When the gateway took the request.
    pub asked_at: std::time::Instant,
}

impl PlanAsk {
    /// Any plan, asked now (tests, callers without limits).
    pub fn any() -> Self {
        PlanAsk { new_ok: true, start: false, asked_at: std::time::Instant::now() }
    }
}

/// Logic behind the extension channel. `host` is the identity from the
/// ticket of the connection.
pub trait ExtCore: Send + Sync + 'static {
    /// The bot plan for a lobby. [`PlanAnswer::Fallback`]: no plan can be
    /// made (the host then uses its fallback); [`PlanAnswer::NoBots`]: the
    /// campaign does not fill with bots (W923). A plan must match the
    /// request: as many VTs per side as `bot_slots`, strength 0..=300, VT
    /// types below [`VT_TYPES`].
    fn bot_plan(
        &self,
        host: &ResolvedIdentity,
        request: &BotPlanRequest,
        ask: PlanAsk,
    ) -> impl Future<Output = Result<PlanAnswer, StoreError>> + Send;

    /// Take the result of the bots of one battle.
    fn bot_result(
        &self,
        host: &ResolvedIdentity,
        report: &BotResultReport,
    ) -> impl Future<Output = Result<BotResultOutcome, StoreError>> + Send;

    /// Active pilots per side; `None` if the campaign has no clock yet.
    fn side_counts(&self) -> impl Future<Output = Result<Option<SideCounts>, StoreError>> + Send;

    /// W911: the lobby key of the pilot's current mission. `pilot` is the
    /// identity of the ticket: a key only ever applies to the reports of
    /// this identity.
    fn lobby_key(
        &self,
        pilot: &ResolvedIdentity,
        claim: &LobbyKeyClaim,
    ) -> impl Future<Output = Result<LobbyKeyOutcome, StoreError>> + Send;

    /// W924 (K22): the item drop of the battle with `claim` (the pilot's
    /// newest lobby key). The same key always gets the same answer.
    fn item_roll(
        &self,
        pilot: &ResolvedIdentity,
        claim: &LobbyKeyClaim,
    ) -> impl Future<Output = Result<ItemRollOutcome, StoreError>> + Send;
}
