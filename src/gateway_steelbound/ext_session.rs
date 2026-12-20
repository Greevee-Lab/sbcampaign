// SPDX-License-Identifier: AGPL-3.0-only
//! W824 (K04): one extension-channel session, bound to the identity from the
//! ticket. Frame format and payloads: [`super::ext`].
//!
//! The session uses the same session handle as the original protocol
//! ([`Client`]) so identity, ban/suspension check, faction and campaign clock
//! come from the same core calls. The handle's original-protocol codec is
//! never polled here: extension frames are read and written on the raw
//! transport underneath it.

use super::{
    Gateway, SOURCE,
    ext::{self, ErrorCode, Frame, FrameError, FrameType, ReadError},
    session::{audit, current_period, new_client},
};
use crate::{
    client::{Client, Faction},
    core_api::{
        CampaignCore, ResolvedIdentity, VerifiedBy,
        ext::{BotPlanRequest, BotResultReport, ExtCore, LobbyKeyOutcome, PlanAnswer, PlanAsk, SideFaction},
        gateway::GatewayCore,
        transport::BoxedTransport,
    },
    ticket::Ticket,
};
use tokio::io::AsyncWriteExt;

/// W920: audit outcome of a request that writes no audit row (a repeat of
/// the same lobby key).
const NO_AUDIT: &str = "repeated";

/// What a request ended with (audit outcome and the answer frame).
enum Answer {
    Frame(FrameType, Vec<u8>),
    Error(ErrorCode),
}

pub(super) async fn run<C: CampaignCore + GatewayCore + ExtCore>(
    gw: &Gateway<C>,
    stream: BoxedTransport,
    session_id: u32,
    ticket: &Ticket,
) {
    let mut client = new_client(stream, session_id);
    let core = &*gw.core;
    let (provider, external_id) = ticket.identity();
    let identity = match core.resolve_identity(provider, &external_id, VerifiedBy::Ticket, SOURCE).await {
        Ok(i) => i,
        Err(e) => {
            let _ = systemd_log!(5, "gateway {:08x} account {}: ext: identity: {}", session_id, ticket.account, e);
            let _ = send(&mut client, ext::VERSION, 0, Answer::Error(ErrorCode::Unavailable)).await;
            return close(&mut client).await;
        }
    };
    match core.open_session(&mut client, &identity).await {
        Ok(true) => {}
        Ok(false) => {
            let _ = systemd_log!(5, "gateway {:08x} account {}: ext: banned or suspended", session_id, ticket.account);
            let _ = send(&mut client, ext::VERSION, 0, Answer::Error(ErrorCode::Refused)).await;
            return close(&mut client).await;
        }
        Err(_) => {
            let _ = send(&mut client, ext::VERSION, 0, Answer::Error(ErrorCode::Unavailable)).await;
            return close(&mut client).await;
        }
    }

    let mut frames = 0u32;
    loop {
        let frame = match ext::read_frame(client.codec.get_mut()).await {
            Ok(f) => f,
            Err(ReadError::Io) => break,
            Err(ReadError::Frame(e)) => {
                let code = if e == FrameError::UnknownType { ErrorCode::UnknownType } else { ErrorCode::Malformed };
                let _ = systemd_log!(5, "gateway {:08x} account {}: ext: bad frame ({:?})", session_id, ticket.account, e);
                let _ = send(&mut client, ext::VERSION, 0, Answer::Error(code)).await;
                break;
            }
        };
        frames += 1;
        if !frame.kind.is_request() {
            let _ = send(&mut client, frame.version, frame.request_id, Answer::Error(ErrorCode::UnknownType)).await;
            break;
        }
        if frames > gw.limits.max_ext_frames_per_connection {
            let _ = send(&mut client, frame.version, frame.request_id, Answer::Error(ErrorCode::RateLimited)).await;
            break;
        }
        let write = write_name(frame.kind);
        let Admit { allowed, limit, start } = admit_frame(gw, &frame, ticket.account);
        if !allowed {
            // W977: name the frame and the limit that refused it. W977b: at
            // most one line per minute per identity (burst 3), so a flood of
            // refused frames cannot fill the journal.
            if gw.ext_refusal_log.allow(&ticket.account) {
                let _ = systemd_log!(
                    5,
                    "gateway {:08x} account {}: ext rate limit ({:?}, {} limit; further refusals of this account within a minute are not logged)",
                    session_id,
                    ticket.account,
                    frame.kind,
                    limit
                );
            }
            if send(&mut client, frame.version, frame.request_id, Answer::Error(ErrorCode::RateLimited)).await.is_err() {
                break;
            }
            continue;
        }
        let (answer, outcome) = request(gw, &mut client, ticket, &identity, &frame, start).await;
        // W920 (review SOLL 3): a repeat of the same lobby key writes no row.
        if outcome != NO_AUDIT {
            audit(gw, &identity, write, outcome).await;
        }
        let fatal = matches!(answer, Answer::Error(ErrorCode::Malformed));
        if send(&mut client, frame.version, frame.request_id, answer).await.is_err() || fatal {
            break;
        }
    }
    close(&mut client).await;
}

/// The limits of one request frame.
struct Admit {
    allowed: bool,
    /// The limit that refused it.
    limit: &'static str,
    /// W977b: a plan request with the start flag that got a token of the
    /// start quota - only such a request is served as a start request.
    start: bool,
}

/// The limits of one request frame.
///
/// - W835 (review M2/M3): plan requests have their own limit; a throttled
///   frame writes no audit row (a flood would fill audit_log). W977b: only
///   that limit (1/s, burst 10); the general extension limit (0.2/s) would
///   cap it at one request in 5 s. A request with the start flag takes a
///   token of the start quota if one is left and is then a start request;
///   without one it is a lobby request (plan limit, new-plan limit, no
///   priority), whatever its flag says (delta review W977b, MUSS 1).
/// - W920 (review SOLL 3): lobby keys as well (the client retries on
///   RateLimited with a backoff); W924 item rolls share that limit. These and
///   every other frame also count against the general extension limit. W920
///   addendum 1: a token of the own limit goes back if the general limit
///   refuses the frame (no token lost on a refusal).
fn admit_frame<C>(gw: &Gateway<C>, frame: &Frame, account: u32) -> Admit {
    let admit = |allowed: bool, limit: &'static str| Admit { allowed, limit, start: false };
    match frame.kind {
        FrameType::BotPlanReq => {
            if ext::plan_req_is_start(&frame.payload) && gw.identity_plan_start.allow(&account) {
                Admit { allowed: true, limit: "", start: true }
            } else {
                admit(gw.identity_plan.allow(&account), "own")
            }
        }
        FrameType::LobbyKey | FrameType::ItemRoll => {
            if !gw.identity_key.allow(&account) {
                return admit(false, "own");
            }
            if gw.identity_ext.allow(&account) {
                admit(true, "")
            } else {
                gw.identity_key.refund(&account);
                admit(false, "ext")
            }
        }
        _ => admit(gw.identity_ext.allow(&account), "ext"),
    }
}

/// W977b (review): how a plan request may be served. A start request (one
/// that got a start token, [`admit_frame`]) may always get a new plan; any
/// other request only with a token of the identity's new-plan limit (taken
/// here, given back when no new plan was made).
fn plan_ask<C>(gw: &Gateway<C>, account: u32, start: bool, asked_at: std::time::Instant) -> PlanAsk {
    PlanAsk { new_ok: start || gw.identity_new_plan.allow(&account), start, asked_at }
}

/// W977b (security review S3): a plan request that gets no new plan writes
/// its journal line and audit row only as often as refused frames are logged
/// (`ext_refusal_log`, once a minute per identity, burst 3): at one request
/// per second audit_log and the journal must not grow with the request rate.
/// Returns the audit outcome, or [`NO_AUDIT`] when throttled.
fn plan_note<C>(gw: &Gateway<C>, account: u32, outcome: &'static str, line: impl FnOnce()) -> &'static str {
    if gw.ext_refusal_log.allow(&account) {
        line();
        outcome
    } else {
        NO_AUDIT
    }
}

/// Audit name of a request that changes campaign data (None = read only).
fn write_name(kind: FrameType) -> Option<&'static str> {
    match kind {
        FrameType::BotPlanReq => Some("ExtBotPlan"),
        FrameType::BotResult => Some("ExtBotResult"),
        FrameType::LobbyKey => Some("ExtLobbyKey"),
        FrameType::ItemRoll => Some("ExtItemRoll"),
        _ => None,
    }
}

/// One request: parse, plausibility, the core call. Returns the answer and
/// the audit outcome.
async fn request<C: CampaignCore + GatewayCore + ExtCore>(
    gw: &Gateway<C>,
    client: &mut Client,
    ticket: &Ticket,
    identity: &ResolvedIdentity,
    frame: &Frame,
    start: bool,
) -> (Answer, &'static str) {
    let core = &*gw.core;
    let sid = client.session_id;
    match frame.kind {
        FrameType::BotPlanReq => {
            let acc = ticket.account;
            let asked_at = std::time::Instant::now();
            // W937: the plan only in version 2 (with the factions); version 1
            // was the layout of clients before W863.
            if frame.version != ext::VERSION_2 {
                let note = plan_note(gw, acc, "implausible", || {
                    let _ = systemd_log!(5, "gateway {:08x} account {}: ext: bot plan refused (version {})", sid, acc, frame.version);
                });
                return (Answer::Error(ErrorCode::Refused), note);
            }
            let Some(req) = ext::parse_bot_plan_req(&frame.payload) else {
                return (Answer::Error(ErrorCode::Malformed), plan_note(gw, acc, "implausible", || {}));
            };
            if let Err(reason) = check_plan_request(gw, client, acc, &req).await {
                let note = plan_note(gw, acc, "implausible", || {
                    let _ = systemd_log!(5, "gateway {:08x} account {}: ext: bot plan refused ({})", sid, acc, reason);
                });
                return (Answer::Error(ErrorCode::Refused), note);
            }
            let ask = plan_ask(gw, acc, start, asked_at);
            let answer = core.bot_plan(identity, &req, ask).await;
            if ask.new_ok && !ask.start && !matches!(answer, Ok(PlanAnswer::Plan(_))) {
                gw.identity_new_plan.refund(&acc); // no new plan made: the token goes back
            }
            match answer {
                Ok(PlanAnswer::Plan(plan)) if ext::plan_matches(&plan, &req) => {
                    (Answer::Frame(FrameType::BotPlanResp, ext::encode_bot_plan_resp(&plan)), "ok")
                }
                // W977b: the open plan of the same lobby shape again (a repeat
                // or the start request of an unchanged lobby): no new row, so
                // no audit row either.
                Ok(PlanAnswer::Again(plan)) if ext::plan_matches(&plan, &req) => {
                    (Answer::Frame(FrameType::BotPlanResp, ext::encode_bot_plan_resp(&plan)), NO_AUDIT)
                }
                Ok(PlanAnswer::Plan(_) | PlanAnswer::Again(_)) => {
                    let note = plan_note(gw, acc, "error", || {
                        let _ = systemd_log!(3, "gateway {:08x}: ext: bot plan does not match the request", sid);
                    });
                    (Answer::Error(ErrorCode::Unavailable), note)
                }
                // W977b (review S3): no plan now (busy, a lobby the plan module
                // does not plan): nothing written, the host asks again.
                Ok(PlanAnswer::Fallback) => (Answer::Error(ErrorCode::Unavailable), NO_AUDIT),
                // W923: the campaign does not fill with bots; the host starts without them.
                Ok(PlanAnswer::NoBots) => (Answer::Error(ErrorCode::NoBots), plan_note(gw, acc, "no_bots", || {})),
                Err(e) => {
                    let note = plan_note(gw, acc, "error", || {
                        let _ = systemd_log!(3, "gateway {:08x}: ext: bot plan: {}", sid, e);
                    });
                    (Answer::Error(ErrorCode::Unavailable), note)
                }
            }
        }
        FrameType::BotResult => {
            let Some(report) = ext::parse_bot_result(&frame.payload) else {
                return (Answer::Error(ErrorCode::Malformed), "implausible");
            };
            if let Err(reason) = check_result(gw, client, &report).await {
                let _ = systemd_log!(5, "gateway {:08x} account {}: ext: bot result refused ({})", sid, ticket.account, reason);
                return (Answer::Error(ErrorCode::Refused), "implausible");
            }
            match core.bot_result(identity, &report).await {
                Ok(outcome) => (Answer::Frame(FrameType::BotResultAck, ext::encode_bot_result_ack(outcome)), "ok"),
                Err(e) => {
                    let _ = systemd_log!(3, "gateway {:08x}: ext: bot result: {}", sid, e);
                    (Answer::Error(ErrorCode::Unavailable), "error")
                }
            }
        }
        FrameType::SideCountsReq => {
            if !frame.payload.is_empty() {
                return (Answer::Error(ErrorCode::Malformed), "implausible");
            }
            match core.side_counts().await {
                Ok(Some(c)) => (Answer::Frame(FrameType::SideCountsResp, ext::encode_side_counts(&c)), "ok"),
                Ok(None) => (Answer::Error(ErrorCode::Unavailable), "ok"),
                Err(e) => {
                    let _ = systemd_log!(3, "gateway {:08x}: ext: side counts: {}", sid, e);
                    (Answer::Error(ErrorCode::Unavailable), "error")
                }
            }
        }
        FrameType::LobbyKey => {
            let Some(claim) = ext::parse_lobby_key(&frame.payload) else {
                return (Answer::Error(ErrorCode::Malformed), "implausible");
            };
            // W911: only a campaign pilot (a result report needs one, too).
            if matches!(client.faction, Faction::None) {
                let _ = systemd_log!(5, "gateway {:08x} account {}: ext: lobby key refused (no pilot)", sid, ticket.account);
                return (Answer::Error(ErrorCode::Refused), "implausible");
            }
            match core.lobby_key(identity, &claim).await {
                Ok(outcome) => {
                    let audit = if outcome == LobbyKeyOutcome::Repeated { NO_AUDIT } else { "ok" };
                    (Answer::Frame(FrameType::LobbyKeyAck, ext::encode_lobby_key_ack(outcome)), audit)
                }
                Err(e) => {
                    let _ = systemd_log!(3, "gateway {:08x}: ext: lobby key: {}", sid, e);
                    (Answer::Error(ErrorCode::Unavailable), "error")
                }
            }
        }
        FrameType::ItemRoll => {
            let Some(claim) = ext::parse_lobby_key(&frame.payload) else {
                return (Answer::Error(ErrorCode::Malformed), "implausible");
            };
            // W924: only a campaign pilot gets a drop.
            if matches!(client.faction, Faction::None) {
                let _ = systemd_log!(5, "gateway {:08x} account {}: ext: item roll refused (no pilot)", sid, ticket.account);
                return (Answer::Error(ErrorCode::Refused), "implausible");
            }
            match core.item_roll(identity, &claim).await {
                Ok(outcome) => match ext::item_roll_answer(outcome) {
                    Ok(p) => (Answer::Frame(FrameType::ItemRollResp, p), "ok"),
                    Err(ErrorCode::Refused) => {
                        let why = match outcome {
                            crate::core_api::ext::ItemRollOutcome::Refused(why) => why,
                            _ => "refused",
                        };
                        let _ = systemd_log!(5, "gateway {:08x} account {}: ext: item roll refused ({})", sid, ticket.account, why);
                        (Answer::Error(ErrorCode::Refused), "implausible")
                    }
                    Err(code) => (Answer::Error(code), "ok"),
                },
                Err(e) => {
                    let _ = systemd_log!(3, "gateway {:08x}: ext: item roll: {}", sid, e);
                    (Answer::Error(ErrorCode::Unavailable), "error")
                }
            }
        }
        _ => (Answer::Error(ErrorCode::UnknownType), "implausible"),
    }
}

/// The host's own side: the faction of its pilot (a JAR mercenary may fight
/// for either side). No pilot: no campaign battle.
fn host_side_ok(host: Faction, side0: SideFaction) -> Result<(), &'static str> {
    match (host, SideFaction::of(host)) {
        (Faction::Jar, _) => Ok(()),
        (_, None) => Err("host has no pilot"),
        (_, Some(f)) if f == side0 => Ok(()),
        _ => Err("side 0 is not the host's faction"),
    }
}

/// Turn and map as for reported results (same bounds as `AddUserPoint`).
async fn check_turn_map<C: CampaignCore>(
    gw: &Gateway<C>,
    client: &mut Client,
    turn: u16,
    map: u8,
) -> Result<(), &'static str> {
    let p = &gw.limits.plausibility;
    if !p.map_ok(map) {
        return Err("map");
    }
    let Ok(Some((_round, current))) = current_period(&*gw.core, client).await else {
        return Err("no campaign period");
    };
    if turn > current || current - turn > p.turn_grace {
        return Err("turn");
    }
    Ok(())
}

async fn check_plan_request<C: CampaignCore>(
    gw: &Gateway<C>,
    client: &mut Client,
    account: u32,
    req: &BotPlanRequest,
) -> Result<(), &'static str> {
    if !req.sides[0].humans.iter().any(|h| h.account == account) {
        return Err("host is not a human of side 0");
    }
    host_side_ok(client.faction, req.sides[0].faction)?;
    check_turn_map(gw, client, req.turn, req.map).await
}

async fn check_result<C: CampaignCore>(
    gw: &Gateway<C>,
    client: &mut Client,
    report: &BotResultReport,
) -> Result<(), &'static str> {
    host_side_ok(client.faction, report.factions[0])?;
    check_turn_map(gw, client, report.turn, report.map).await
}

/// Send an answer in frame version `version` (W852: the version of the
/// request; 1 where there is no request).
async fn send(client: &mut Client, version: u8, request_id: u32, answer: Answer) -> std::io::Result<()> {
    let bytes = match answer {
        Answer::Frame(kind, payload) => ext::encode_version(version, kind, request_id, &payload),
        Answer::Error(code) => ext::encode_version(version, FrameType::Error, request_id, &[code as u8]),
    };
    let t = client.codec.get_mut();
    t.write_all(&bytes).await?;
    t.flush().await
}

async fn close(client: &mut Client) {
    let _ = client.codec.get_mut().shutdown().await;
}
