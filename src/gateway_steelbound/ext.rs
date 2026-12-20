// SPDX-License-Identifier: AGPL-3.0-only
//! W824 (K04): the extension channel of the Steelbound gateway.
//!
//! A Steelbound host needs a few things the original protocol has no command
//! for: the bot plan of a campaign battle, the result of the bots and the
//! active pilots per side. They travel on **their own connection**, never
//! mixed into the original protocol:
//!
//! 1. TLS with the pinned key and the gateway prelude as usual, but with
//!    flag bit 0 ([`PRELUDE_FLAG_EXT`]) set. A server without the extension
//!    channel answers `3` (unsupported) and closes: the client knows it talks
//!    to an older server and uses its fallback.
//! 2. After status `0` both sides exchange **extension frames** only.
//!
//! # Frame (both directions), big-endian
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0 | 4 | magic `SBXF` |
//! | 4 | 1 | version 1 or 2 (W852) |
//! | 5 | 1 | [`FrameType`] |
//! | 6 | 4 | request id (chosen by the client, echoed by the server) |
//! | 10 | 2 | payload length `n`, at most [`MAX_PAYLOAD`] |
//! | 12 | n | payload |
//!
//! Version 2 (W852) differs only in `bot_plan_resp`: each side starts with
//! `u8 faction` (1 HSD, 2 PRF, 3 RB). The server answers every frame in the
//! version of the request, so a version 1 client keeps its layout.
//!
//! The header is checked before any payload byte is read: wrong magic,
//! version or type, or a length above the limit end the connection (after an
//! [`ErrorCode`] frame). Payloads have a fixed layout per type and are parsed
//! completely: every count and value is bounded, trailing bytes are an error.
//!
//! **Not mistakable for the original protocol:** an original frame starts
//! with `u16 len, u16 cmd` (little-endian, `len <= 0x1400`). Read that way,
//! `SBXF` is a length of `0x4253` (above `0x1400`) and the command `0x4658`
//! does not exist, so an extension frame on an original connection is
//! rejected by both the server's and the game's frame check; an original
//! frame on an extension connection fails the magic.

use crate::core_api::ext::{
    BotOutcome, BotPlan, BotPlanRequest, BotResultOutcome, BotResultReport, ItemRollOutcome, LOBBY_KEY_LEN, LobbyKeyClaim, LobbyKeyOutcome,
    MAX_BOTS, MAX_POWER, PlanHuman, PlanSideRequest, SIDE_CAP, SideCounts, SideFaction, Winner, vt_playable,
};
#[cfg(test)]
use crate::core_api::ext::{PlanSide, SideActivity};
use tokio::io::{AsyncRead, AsyncReadExt};

/// Prelude flag: this connection speaks the extension channel.
pub const PRELUDE_FLAG_EXT: u8 = 0x01;
pub const MAGIC: &[u8; 4] = b"SBXF";
/// Frame version 1 (W824).
pub const VERSION: u8 = 1;
/// Frame version 2 (W852): `bot_plan_resp` with the faction per side. Since
/// W937 the bot plan is asked and answered in version 2 only (every client
/// from 0.10.0 asks so); the other frames stay in either version.
pub const VERSION_2: u8 = 2;
/// Highest frame version the server reads.
pub const VERSION_MAX: u8 = VERSION_2;
pub const HEADER_LEN: usize = 12;
/// Largest payload of any frame type (the biggest real one is 86 bytes).
pub const MAX_PAYLOAD: usize = 256;
/// Upper bounds for one bot in a `bot_result` (a mission lasts at most 60
/// minutes; LoC maps have at most 8 bases).
pub const MAX_BOT_KILLS: u16 = 200;
pub const MAX_BOT_LOSSES: u16 = 200;
pub const MAX_BOT_BASES: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    /// Client -> server: [`BotPlanRequest`].
    BotPlanReq = 0x01,
    /// Client -> server: [`BotResultReport`].
    BotResult = 0x02,
    /// Client -> server: no payload.
    SideCountsReq = 0x03,
    /// Client -> server (W911): [`LobbyKeyClaim`].
    LobbyKey = 0x04,
    /// Client -> server (W924): the 16-byte lobby key of the mission, like
    /// [`FrameType::LobbyKey`].
    ItemRoll = 0x05,
    /// Server -> client: [`BotPlan`].
    BotPlanResp = 0x81,
    /// Server -> client: `u8` 0 recorded, 1 not counted.
    BotResultAck = 0x82,
    /// Server -> client: [`SideCounts`].
    SideCountsResp = 0x83,
    /// Server -> client (W911): `u8` 0 recorded, 1 not used.
    LobbyKeyAck = 0x84,
    /// Server -> client (W924): `u8` hit (0/1), `u16` item (`0xFFFF` none),
    /// `u8` item tier ([`encode_item_roll_resp`]).
    ItemRollResp = 0x85,
    /// Server -> client: `u8` [`ErrorCode`].
    Error = 0xFF,
}

impl FrameType {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0x01 => FrameType::BotPlanReq,
            0x02 => FrameType::BotResult,
            0x03 => FrameType::SideCountsReq,
            0x04 => FrameType::LobbyKey,
            0x05 => FrameType::ItemRoll,
            0x81 => FrameType::BotPlanResp,
            0x82 => FrameType::BotResultAck,
            0x83 => FrameType::SideCountsResp,
            0x84 => FrameType::LobbyKeyAck,
            0x85 => FrameType::ItemRollResp,
            0xFF => FrameType::Error,
            _ => return None,
        })
    }

    /// Types a client may send.
    pub fn is_request(self) -> bool {
        matches!(
            self,
            FrameType::BotPlanReq | FrameType::BotResult | FrameType::SideCountsReq | FrameType::LobbyKey | FrameType::ItemRoll
        )
    }
}

/// Payload of an [`FrameType::Error`] frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorCode {
    /// Header or payload malformed; the server closes the connection.
    Malformed = 1,
    /// Unknown or server-only frame type; the server closes the connection.
    UnknownType = 2,
    /// Too many requests; try again later.
    RateLimited = 3,
    /// The campaign cannot answer this now (no plan, no clock, storage).
    Unavailable = 4,
    /// Well-formed but refused (implausible for this campaign and host).
    Refused = 5,
    /// W923: answer to `bot_plan_req` when the campaign does not fill free
    /// places with bots (admin page): the host starts without bots.
    NoBots = 6,
}

/// One frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// 1 or 2 (W852); answers use the version of the request.
    pub version: u8,
    pub kind: FrameType,
    pub request_id: u32,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    BadMagic,
    BadVersion,
    UnknownType,
    TooLong,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    Frame(FrameError),
    /// Connection closed or failed.
    Io,
}

/// Check a header. Returns version, type, request id and payload length.
pub fn parse_header(h: &[u8; HEADER_LEN]) -> Result<(u8, FrameType, u32, usize), FrameError> {
    if &h[..4] != MAGIC {
        return Err(FrameError::BadMagic);
    }
    let version = h[4];
    if !(VERSION..=VERSION_MAX).contains(&version) {
        return Err(FrameError::BadVersion);
    }
    let kind = FrameType::from_u8(h[5]).ok_or(FrameError::UnknownType)?;
    let id = u32::from_be_bytes([h[6], h[7], h[8], h[9]]);
    let len = u16::from_be_bytes([h[10], h[11]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(FrameError::TooLong);
    }
    Ok((version, kind, id, len))
}

/// Read one frame. The payload buffer is allocated only after the header
/// passed, and never above [`MAX_PAYLOAD`]. The caller bounds the time.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Frame, ReadError> {
    let mut h = [0u8; HEADER_LEN];
    r.read_exact(&mut h).await.map_err(|_| ReadError::Io)?;
    let (version, kind, request_id, len) = parse_header(&h).map_err(ReadError::Frame)?;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await.map_err(|_| ReadError::Io)?;
    Ok(Frame { version, kind, request_id, payload })
}

/// Decode one frame from a byte slice (for clients and tests): `Ok(None)` =
/// incomplete, otherwise the frame and the bytes it used.
#[cfg(test)]
pub fn decode(buf: &[u8]) -> Result<Option<(Frame, usize)>, FrameError> {
    let Some(h) = buf.get(..HEADER_LEN) else { return Ok(None) };
    let (version, kind, request_id, len) = parse_header(h.try_into().expect("12 bytes"))?;
    let Some(payload) = buf.get(HEADER_LEN..HEADER_LEN + len) else { return Ok(None) };
    Ok(Some((Frame { version, kind, request_id, payload: payload.to_vec() }, HEADER_LEN + len)))
}

/// A version 1 frame.
#[cfg(test)]
pub fn encode(kind: FrameType, request_id: u32, payload: &[u8]) -> Vec<u8> {
    encode_version(VERSION, kind, request_id, payload)
}

/// A frame of the given version (1 or 2).
pub fn encode_version(version: u8, kind: FrameType, request_id: u32, payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() <= MAX_PAYLOAD, "extension payload above MAX_PAYLOAD");
    assert!((VERSION..=VERSION_MAX).contains(&version), "unknown extension frame version");
    let mut f = Vec::with_capacity(HEADER_LEN + payload.len());
    f.extend_from_slice(MAGIC);
    f.push(version);
    f.push(kind as u8);
    f.extend_from_slice(&request_id.to_be_bytes());
    f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    f.extend_from_slice(payload);
    f
}

/// Build the gateway prelude for an extension connection.
#[cfg(test)]
pub fn prelude(ticket: &[u8]) -> Vec<u8> {
    let mut p = super::prelude::encode(ticket);
    p[5] = PRELUDE_FLAG_EXT;
    p
}

// ---- Payloads ---------------------------------------------------------------

/// A bounded reader over one payload: every read is checked, and
/// [`Cursor::end`] refuses trailing bytes.
struct Cursor<'a> {
    b: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn u8(&mut self) -> Option<u8> {
        let (&v, rest) = self.b.split_first()?;
        self.b = rest;
        Some(v)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes([self.u8()?, self.u8()?]))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes([self.u8()?, self.u8()?, self.u8()?, self.u8()?]))
    }
    fn u64(&mut self) -> Option<u64> {
        Some((u64::from(self.u32()?) << 32) | u64::from(self.u32()?))
    }
    fn end(&self) -> Option<()> {
        self.b.is_empty().then_some(())
    }
}

/// HSD, PRF or RB (sides of a battle; JAR fights for one of them).
fn side_faction(v: u8) -> Option<SideFaction> {
    SideFaction::from_u8(v)
}

#[cfg(test)]
fn faction_byte(f: SideFaction) -> u8 {
    f as u8
}

/// W977b: flag of `bot_plan_req` (the byte after the map, before W977b
/// "reserved = 0"): the host's start request, sent when the game is on its
/// start path (after BEGIN) and the lobby has no plan yet. With a token of
/// the start quota (`identity_plan_start_*`) it is a start request, so it is
/// not refused for the lobby's earlier requests; without one the gateway
/// treats it as a lobby request. Other bits stay 0; a server before W977b
/// refuses the flag as malformed (deploy the server first).
pub const PLAN_FLAG_START: u8 = 0x01;

/// W977b: the start flag of a `bot_plan_req` payload, read before the limit
/// check (the full parse follows and refuses unknown bits).
pub fn plan_req_is_start(p: &[u8]) -> bool {
    p.get(3).is_some_and(|f| f & PLAN_FLAG_START != 0)
}

/// `bot_plan_req` payload:
/// `u16 turn, u8 map, u8 flags` (W977b, [`PLAN_FLAG_START`]; before: reserved = 0), then two sides, each
/// `u8 faction (1..3), u8 bot_slots, u8 n_humans, n_humans x (u32 account, u16 vt_type)`.
/// Rules: different factions, humans + bots <= 5 per side, at least one
/// human in the lobby, playable VT types (0..31 without 4), known accounts unique. Account 0 =
/// a human without a known identity (System Link player without a steelnet
/// account); the plan treats them as a new pilot (Veteran).
pub fn parse_bot_plan_req(p: &[u8]) -> Option<BotPlanRequest> {
    let mut c = Cursor { b: p };
    let turn = c.u16()?;
    let map = c.u8()?;
    if c.u8()? & !PLAN_FLAG_START != 0 {
        return None;
    }
    let mut side = || -> Option<PlanSideRequest> {
        let faction = side_faction(c.u8()?)?;
        let bot_slots = c.u8()?;
        let n = c.u8()? as usize;
        if n > SIDE_CAP || n + bot_slots as usize > SIDE_CAP {
            return None;
        }
        let mut humans = Vec::with_capacity(n);
        for _ in 0..n {
            let account = c.u32()?;
            let vt_type = c.u16()?;
            if !vt_playable(vt_type) {
                return None;
            }
            humans.push(PlanHuman { account, vt_type });
        }
        Some(PlanSideRequest { faction, bot_slots, humans })
    };
    let a = side()?;
    let b = side()?;
    c.end()?;
    if a.faction == b.faction || a.humans.len() + b.humans.len() == 0 {
        return None;
    }
    let mut accounts: Vec<u32> =
        a.humans.iter().chain(&b.humans).map(|h| h.account).filter(|&a| a != 0).collect();
    accounts.sort_unstable();
    if accounts.windows(2).any(|w| w[0] == w[1]) {
        return None;
    }
    if a.bot_slots as usize + b.bot_slots as usize > MAX_BOTS {
        return None;
    }
    Some(BotPlanRequest { turn, map, sides: [a, b] })
}

#[cfg(test)]
pub fn encode_bot_plan_req(r: &BotPlanRequest) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&r.turn.to_be_bytes());
    p.push(r.map);
    p.push(0);
    for s in &r.sides {
        p.push(faction_byte(s.faction));
        p.push(s.bot_slots);
        p.push(s.humans.len() as u8);
        for h in &s.humans {
            p.extend_from_slice(&h.account.to_be_bytes());
            p.extend_from_slice(&h.vt_type.to_be_bytes());
        }
    }
    p
}

/// Does a plan fit its request? (the core must answer exactly what was asked;
/// W852: with the faction of each side as requested)
pub fn plan_matches(plan: &BotPlan, req: &BotPlanRequest) -> bool {
    plan.plan_id != 0
        && plan.sides.iter().zip(&req.sides).all(|(s, r)| {
            s.power <= MAX_POWER
                && s.bot_vts.len() == r.bot_slots as usize
                && s.bot_vts.iter().all(|&v| vt_playable(v))
                && s.faction == r.faction
        })
}

/// `bot_plan_resp` payload (frame version 2): `u64 plan_id, u16
/// table_version`, then two sides, each `u8 faction, u16 power (0..300), u8
/// n_bots, n_bots x u16 vt_type`.
pub fn encode_bot_plan_resp(plan: &BotPlan) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&plan.plan_id.to_be_bytes());
    p.extend_from_slice(&plan.table_version.to_be_bytes());
    for s in &plan.sides {
        p.push(s.faction as u8);
        p.extend_from_slice(&s.power.to_be_bytes());
        p.push(s.bot_vts.len() as u8);
        for v in &s.bot_vts {
            p.extend_from_slice(&v.to_be_bytes());
        }
    }
    p
}

/// Read a `bot_plan_resp` (frame version 2).
#[cfg(test)]
pub fn parse_bot_plan_resp(p: &[u8]) -> Option<BotPlan> {
    let mut c = Cursor { b: p };
    let plan_id = c.u64()?;
    let table_version = c.u16()?;
    let mut side = || -> Option<PlanSide> {
        let faction = SideFaction::from_u8(c.u8()?)?;
        let power = c.u16()?;
        let n = c.u8()? as usize;
        if power > MAX_POWER || n > SIDE_CAP {
            return None;
        }
        let mut bot_vts = Vec::with_capacity(n);
        for _ in 0..n {
            let v = c.u16()?;
            if !vt_playable(v) {
                return None;
            }
            bot_vts.push(v);
        }
        Some(PlanSide { faction, power, bot_vts })
    };
    let a = side()?;
    let b = side()?;
    c.end()?;
    (plan_id != 0).then_some(BotPlan { plan_id, table_version, sides: [a, b] })
}

/// `bot_result` payload: `u64 plan_id, u8 flags (bit 0 = fallback, others 0),
/// u8 winner (0 draw, 1 side 0, 2 side 1), u16 turn, u8 map, u8 faction side 0,
/// u8 faction side 1, u8 n_bots (<= 9)`, then per bot
/// `u8 side (0/1), u16 vt_type, u16 kills, u16 losses, u8 bases`.
/// `plan_id` is 0 exactly when the fallback flag is set.
pub fn parse_bot_result(p: &[u8]) -> Option<BotResultReport> {
    let mut c = Cursor { b: p };
    let plan_id = c.u64()?;
    let flags = c.u8()?;
    if flags & !1 != 0 {
        return None;
    }
    let fallback = flags & 1 != 0;
    if fallback != (plan_id == 0) {
        return None;
    }
    let winner = match c.u8()? {
        0 => Winner::Draw,
        1 => Winner::Side0,
        2 => Winner::Side1,
        _ => return None,
    };
    let turn = c.u16()?;
    let map = c.u8()?;
    let factions = [side_faction(c.u8()?)?, side_faction(c.u8()?)?];
    if factions[0] == factions[1] {
        return None;
    }
    let n = c.u8()? as usize;
    if n > MAX_BOTS {
        return None;
    }
    let mut bots = Vec::with_capacity(n);
    for _ in 0..n {
        let side = c.u8()?;
        let vt_type = c.u16()?;
        let kills = c.u16()?;
        let losses = c.u16()?;
        let bases = c.u8()?;
        if side > 1 || !vt_playable(vt_type) || kills > MAX_BOT_KILLS || losses > MAX_BOT_LOSSES || bases > MAX_BOT_BASES {
            return None;
        }
        bots.push(BotOutcome { side, vt_type, kills, losses, bases });
    }
    c.end()?;
    if bots.iter().filter(|b| b.side == 0).count() > SIDE_CAP || bots.iter().filter(|b| b.side == 1).count() > SIDE_CAP {
        return None;
    }
    Some(BotResultReport { plan_id, fallback, winner, turn, map, factions, bots })
}

#[cfg(test)]
pub fn encode_bot_result(r: &BotResultReport) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&r.plan_id.to_be_bytes());
    p.push(u8::from(r.fallback));
    p.push(match r.winner {
        Winner::Draw => 0,
        Winner::Side0 => 1,
        Winner::Side1 => 2,
    });
    p.extend_from_slice(&r.turn.to_be_bytes());
    p.push(r.map);
    p.push(faction_byte(r.factions[0]));
    p.push(faction_byte(r.factions[1]));
    p.push(r.bots.len() as u8);
    for b in &r.bots {
        p.push(b.side);
        p.extend_from_slice(&b.vt_type.to_be_bytes());
        p.extend_from_slice(&b.kills.to_be_bytes());
        p.extend_from_slice(&b.losses.to_be_bytes());
        p.push(b.bases);
    }
    p
}

pub fn encode_bot_result_ack(outcome: BotResultOutcome) -> Vec<u8> {
    vec![match outcome {
        BotResultOutcome::Recorded => 0,
        BotResultOutcome::NotCounted => 1,
    }]
}

/// `side_counts` answer: `u16 season, u16 round, u16 turn`, then HSD, PRF,
/// RB each `u16 recent (15 min), u16 today, u16 turn` (24 bytes).
pub fn encode_side_counts(s: &SideCounts) -> Vec<u8> {
    let mut p = Vec::with_capacity(24);
    for v in [s.season, s.round, s.turn] {
        p.extend_from_slice(&v.to_be_bytes());
    }
    for a in &s.sides {
        for v in [a.recent, a.today, a.turn] {
            p.extend_from_slice(&v.to_be_bytes());
        }
    }
    p
}

#[cfg(test)]
pub fn parse_side_counts(p: &[u8]) -> Option<SideCounts> {
    let mut c = Cursor { b: p };
    let (season, round, turn) = (c.u16()?, c.u16()?, c.u16()?);
    let mut sides = [SideActivity::default(); 3];
    for s in &mut sides {
        *s = SideActivity { recent: c.u16()?, today: c.u16()?, turn: c.u16()? };
    }
    c.end()?;
    Some(SideCounts { season, round, turn, sides })
}

#[cfg(test)]
#[path = "ext_tests.rs"]
mod tests;

/// W911 `lobby_key` payload: the 16-byte key, nothing else. It must not be
/// all zero (a client without a key sends no frame).
pub fn parse_lobby_key(p: &[u8]) -> Option<LobbyKeyClaim> {
    let mut c = Cursor { b: p };
    let mut key = [0u8; LOBBY_KEY_LEN];
    for b in key.iter_mut() {
        *b = c.u8()?;
    }
    c.end()?;
    if key.iter().all(|&b| b == 0) {
        return None;
    }
    Some(LobbyKeyClaim { key })
}

#[cfg(test)]
pub fn encode_lobby_key(k: &LobbyKeyClaim) -> Vec<u8> {
    k.key.to_vec()
}

pub fn encode_lobby_key_ack(outcome: LobbyKeyOutcome) -> Vec<u8> {
    vec![match outcome {
        // W920: a repeated key is stored as well (time renewed); the client
        // cannot tell the two apart and need not.
        LobbyKeyOutcome::Recorded | LobbyKeyOutcome::Repeated => 0,
    }]
}

/// W924 `item_roll_resp`: `u8` hit (0/1), `u16` item (`0xFFFF` without a
/// hit), `u8` item tier. Only for [`ItemRollOutcome::Rolled`].
pub fn encode_item_roll_resp(item: Option<u16>, tier: u8) -> Vec<u8> {
    let i = item.unwrap_or(crate::campaign_core::items::NO_ITEM);
    vec![u8::from(item.is_some()), (i >> 8) as u8, i as u8, tier]
}

/// Parse an `item_roll_resp` (test clients): `(item, tier)`.
#[cfg(test)]
pub fn parse_item_roll_resp(p: &[u8]) -> Option<(Option<u16>, u8)> {
    let mut c = Cursor { b: p };
    let (hit, item, tier) = (c.u8()?, c.u16()?, c.u8()?);
    c.end()?;
    match (hit, item) {
        (0, 0xFFFF) => Some((None, tier)),
        (1, i) if (i as usize) < crate::campaign_core::items::ITEM_COUNT => Some((Some(i), tier)),
        _ => None,
    }
}

/// The answer frame of an [`ItemRollOutcome`] (errors: no item drops =
/// unavailable, a key that is not the newest claim = refused).
pub fn item_roll_answer(o: ItemRollOutcome) -> Result<Vec<u8>, ErrorCode> {
    match o {
        ItemRollOutcome::Rolled { item, tier } => Ok(encode_item_roll_resp(item, tier)),
        ItemRollOutcome::Unavailable => Err(ErrorCode::Unavailable),
        ItemRollOutcome::Refused(_) => Err(ErrorCode::Refused),
    }
}
