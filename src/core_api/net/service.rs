// SPDX-License-Identifier: AGPL-3.0-only
//! The steelcore.v1 methods, independent of the binding. Both bindings (gRPC
//! and Connect-JSON) call exactly these functions, so they behave alike:
//! authentication, scopes, rate limit, idempotency and audit happen here.

use super::{
    access::{Access, Scope},
    pb,
    ratelimit::RateLimiter,
};
use crate::core_api::{
    Provider,
    names::{NamePolicy, NameStatus, Verdict},
    pilot::{CoreStore, MAX_PICKS, PilotCampaign, PilotState, TradeBoardView, TradeOutcome},
    profile::{AuditEntry, IdempotencyClaim, PlayerView, StoreError},
};
use prost::Message;
use sha2::{Digest, Sha256};
use std::{future::Future, sync::Arc};
use uuid::Uuid;

/// Error classes of the API; the same set as gRPC status codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    InvalidArgument,
    Unauthenticated,
    PermissionDenied,
    NotFound,
    AlreadyExists,
    ResourceExhausted,
    FailedPrecondition,
    Aborted,
    Internal,
    Unavailable,
}

impl Code {
    /// Connect protocol name (also the gRPC name in snake case).
    pub fn as_str(self) -> &'static str {
        match self {
            Code::InvalidArgument => "invalid_argument",
            Code::Unauthenticated => "unauthenticated",
            Code::PermissionDenied => "permission_denied",
            Code::NotFound => "not_found",
            Code::AlreadyExists => "already_exists",
            Code::ResourceExhausted => "resource_exhausted",
            Code::FailedPrecondition => "failed_precondition",
            Code::Aborted => "aborted",
            Code::Internal => "internal",
            Code::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub code: Code,
    pub message: String,
}

impl ApiError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::InvalidExternalId => ApiError::new(Code::InvalidArgument, "invalid external_id"),
            StoreError::ProviderDisabled(p) => ApiError::new(Code::FailedPrecondition, format!("provider {p} is not enabled")),
            StoreError::Storage(e) => {
                let _ = e; // never leak storage details to callers
                ApiError::new(Code::Unavailable, "storage unavailable")
            }
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// Who is calling: the access matched by the client certificate, or None
/// for a certificate of the steelcore CA that is not configured.
#[derive(Debug, Clone)]
pub struct Caller(pub Option<Arc<Access>>);

/// Fully qualified method names (also the HTTP paths without the leading /).
pub mod method {
    pub const RESOLVE_IDENTITY: &str = "steelcore.v1.IdentityService/ResolveIdentity";
    pub const GET_PLAYER: &str = "steelcore.v1.PlayerService/GetPlayer";
    pub const CHECK_DISPLAY_NAME: &str = "steelcore.v1.PlayerService/CheckDisplayName";
    pub const SET_DISPLAY_NAME: &str = "steelcore.v1.PlayerService/SetDisplayName";
    pub const SET_IDENTITY_SUSPENDED: &str = "steelcore.v1.AdminService/SetIdentitySuspended";
    pub const GET_PILOT_CAMPAIGN: &str = "steelcore.v1.CampaignService/GetPilotCampaign";
    pub const CHOOSE_CARRYOVER: &str = "steelcore.v1.CampaignService/ChooseCarryover";
    pub const GET_TRADE_BOARD: &str = "steelcore.v1.CampaignService/GetTradeBoard";
    pub const CREATE_TRADE_OFFER: &str = "steelcore.v1.CampaignService/CreateTradeOffer";
    pub const WITHDRAW_TRADE_OFFER: &str = "steelcore.v1.CampaignService/WithdrawTradeOffer";
    pub const ACCEPT_TRADE_OFFER: &str = "steelcore.v1.CampaignService/AcceptTradeOffer";
}

/// Clock in unix seconds (replaceable in tests).
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| chrono::Utc::now().timestamp())
}

pub struct CoreApi<S: CoreStore> {
    store: Arc<S>,
    policy: NamePolicy,
    limiter: RateLimiter,
    clock: Clock,
}

fn valid_idempotency_key(k: &str) -> bool {
    (8..=64).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_player_id(s: &str) -> ApiResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| ApiError::new(Code::InvalidArgument, "player_id must be a UUID"))
}

fn status_pb(s: NameStatus) -> pb::DisplayNameStatus {
    use pb::DisplayNameStatus as D;
    match s {
        NameStatus::Ok => D::Ok,
        NameStatus::InvalidLength => D::InvalidLength,
        NameStatus::InvalidCharacters => D::InvalidCharacters,
        NameStatus::Taken => D::Taken,
        NameStatus::Similar => D::Similar,
        NameStatus::Reserved => D::Reserved,
        NameStatus::Blocked => D::Blocked,
        NameStatus::ChangeLimit => D::ChangeLimit,
        NameStatus::Unchanged => D::Unchanged,
    }
}

fn player_pb(p: &PlayerView, policy: &NamePolicy) -> pb::Player {
    let next = match (p.display_name.as_ref(), p.display_name_changed_at) {
        (Some(_), Some(t)) => t + policy.change_interval,
        _ => 0,
    };
    pb::Player {
        player_id: p.player_id.to_string(),
        display_name: p.display_name.clone().unwrap_or_default(),
        display_name_changed_at: p.display_name_changed_at.unwrap_or(0),
        next_display_name_change_at: next,
        external_ids: p.external_ids.clone(),
    }
}

/// What a write call reports for its audit row.
#[derive(Default)]
struct AuditInfo {
    identity_id: Option<Uuid>,
    player_id: Option<Uuid>,
    outcome: &'static str,
}

impl<S: CoreStore> CoreApi<S> {
    pub fn new(store: Arc<S>, policy: NamePolicy, clock: Clock) -> Self {
        Self { store, policy, limiter: RateLimiter::default(), clock }
    }

    #[cfg(test)]
    pub fn store(&self) -> &Arc<S> {
        &self.store
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    /// Authentication, scope and rate limit for one call.
    fn admit(&self, caller: &Caller, scope: Scope) -> ApiResult<Arc<Access>> {
        let access = caller
            .0
            .clone()
            .ok_or_else(|| ApiError::new(Code::Unauthenticated, "client certificate is not registered"))?;
        if !self.limiter.allow(&access.name, access.rate_per_second, access.burst) {
            return Err(ApiError::new(Code::ResourceExhausted, "rate limit"));
        }
        if !access.has(scope) {
            return Err(ApiError::new(Code::PermissionDenied, format!("scope {scope} required")));
        }
        Ok(access)
    }

    async fn audit(&self, access: &Access, method: &'static str, info: &AuditInfo) {
        let entry = AuditEntry {
            access: access.name.clone(),
            provider: access.provider,
            method,
            identity_id: info.identity_id,
            player_id: info.player_id,
            outcome: info.outcome.to_owned(),
        };
        if let Err(e) = self.store.audit(entry).await {
            let _ = systemd_log!(3, "core api: audit write failed: {}", e);
        }
    }

    /// Runs a write call: admission, idempotency, audit.
    ///
    /// `request` is the request with its idempotency key cleared; its encoding
    /// identifies the request for key reuse checks.
    async fn write<Req, Resp, F, Fut>(
        &self,
        caller: &Caller,
        scope: Scope,
        method: &'static str,
        key: &str,
        key_required: bool,
        request: &Req,
        run: F,
    ) -> ApiResult<Resp>
    where
        Req: Message,
        Resp: Message + Default,
        F: FnOnce(Arc<Access>) -> Fut,
        Fut: Future<Output = Result<(Resp, AuditInfo), (ApiError, AuditInfo)>>,
    {
        let access = match self.admit(caller, scope) {
            Ok(a) => a,
            Err(e) => {
                // Audit refused writes of known accesses (scope, rate).
                if let Some(a) = &caller.0 {
                    let outcome = e.code.as_str();
                    self.audit(a, method, &AuditInfo { outcome, ..Default::default() }).await;
                }
                return Err(e);
            }
        };
        if key.is_empty() && key_required {
            return Err(ApiError::new(Code::InvalidArgument, "idempotency_key required"));
        }
        if !key.is_empty() && !valid_idempotency_key(key) {
            return Err(ApiError::new(Code::InvalidArgument, "idempotency_key: 8..64 of A-Z a-z 0-9 _ -"));
        }

        if !key.is_empty() {
            let mut h = Sha256::new();
            h.update(method.as_bytes());
            h.update([0]);
            h.update(request.encode_to_vec());
            let hash = h.finalize();
            match self.store.idempotency_claim(&access.name, key, method, &hash, self.now()).await? {
                IdempotencyClaim::New => {}
                IdempotencyClaim::Replay(bytes) => {
                    return Resp::decode(bytes.as_slice())
                        .map_err(|_| ApiError::new(Code::Internal, "stored response unreadable"));
                }
                IdempotencyClaim::Mismatch => {
                    return Err(ApiError::new(Code::AlreadyExists, "idempotency_key was used for another request"));
                }
                IdempotencyClaim::InProgress => {
                    return Err(ApiError::new(Code::Aborted, "a call with this idempotency_key is in progress"));
                }
            }
        }

        let result = run(access.clone()).await;
        let info = match &result {
            Ok((_, i)) | Err((_, i)) => i,
        };
        self.audit(&access, method, info).await;
        match result {
            Ok((resp, _)) => {
                if !key.is_empty() {
                    self.store.idempotency_complete(&access.name, key, &resp.encode_to_vec()).await?;
                }
                Ok(resp)
            }
            Err((e, _)) => {
                if !key.is_empty() {
                    let _ = self.store.idempotency_release(&access.name, key).await;
                }
                Err(e)
            }
        }
    }

    // ---- IdentityService --------------------------------------------------

    pub async fn resolve_identity(
        &self,
        caller: &Caller,
        req: pb::ResolveIdentityRequest,
    ) -> ApiResult<pb::ResolveIdentityResponse> {
        let key = req.idempotency_key.clone();
        let mut keyless = req.clone();
        keyless.idempotency_key.clear();
        self.write(caller, Scope::IdentityWrite, method::RESOLVE_IDENTITY, &key, false, &keyless, |access| async move {
            // admit() guarantees a provider for identity:write (config check).
            let provider = access.provider.ok_or_else(|| {
                (ApiError::new(Code::PermissionDenied, "access has no provider"), AuditInfo { outcome: "permission_denied", ..Default::default() })
            })?;
            match self.store.resolve(provider, &req.external_id, &access.name).await {
                Ok(v) => Ok((
                    pb::ResolveIdentityResponse {
                        player_id: v.player_id.to_string(),
                        identity_id: v.identity_id.to_string(),
                        external_id: v.external_id,
                        created: v.created,
                        display_name: v.display_name.unwrap_or_default(),
                        suspended: v.suspended,
                    },
                    AuditInfo {
                        identity_id: Some(v.identity_id),
                        player_id: Some(v.player_id),
                        outcome: if v.created { "created" } else { "ok" },
                    },
                )),
                Err(e) => {
                    let e = ApiError::from(e);
                    let outcome = e.code.as_str();
                    Err((e, AuditInfo { outcome, ..Default::default() }))
                }
            }
        })
        .await
    }

    // ---- PlayerService ------------------------------------------------------

    pub async fn get_player(&self, caller: &Caller, req: pb::GetPlayerRequest) -> ApiResult<pb::GetPlayerResponse> {
        let access = self.admit(caller, Scope::ReadPublic)?;
        let id = parse_player_id(&req.player_id)?;
        let p = self
            .store
            .get_player(id, access.provider)
            .await?
            .ok_or_else(|| ApiError::new(Code::NotFound, "no such player"))?;
        Ok(pb::GetPlayerResponse { player: Some(player_pb(&p, &self.policy)) })
    }

    pub async fn check_display_name(
        &self,
        caller: &Caller,
        req: pb::CheckDisplayNameRequest,
    ) -> ApiResult<pb::CheckDisplayNameResponse> {
        self.admit(caller, Scope::ReadPublic)?;
        let player = match req.player_id.as_str() {
            "" => None,
            s => Some(parse_player_id(s)?),
        };
        let v: Verdict = self.store.check_display_name(&req.name, player, self.now(), &self.policy).await?;
        Ok(pb::CheckDisplayNameResponse {
            valid: v.valid,
            available: v.available,
            status: status_pb(v.status) as i32,
            next_change_at: v.next_change_at,
        })
    }

    pub async fn set_display_name(
        &self,
        caller: &Caller,
        req: pb::SetDisplayNameRequest,
    ) -> ApiResult<pb::SetDisplayNameResponse> {
        let key = req.idempotency_key.clone();
        let mut keyless = req.clone();
        keyless.idempotency_key.clear();
        let fail = |code, msg: &str| {
            (ApiError::new(code, msg), AuditInfo { outcome: Code::as_str(code), ..Default::default() })
        };
        self.write(caller, Scope::ProfileWrite, method::SET_DISPLAY_NAME, &key, true, &keyless, |access| async move {
            let id = Uuid::parse_str(&req.player_id).map_err(|_| fail(Code::InvalidArgument, "player_id must be a UUID"))?;
            let provider: Provider = access.provider.ok_or_else(|| fail(Code::PermissionDenied, "access has no provider"))?;
            // A provider may only rename players it has an identity for.
            let p = self.store.get_player(id, Some(provider)).await.map_err(|e| {
                let e = ApiError::from(e);
                let outcome = e.code.as_str();
                (e, AuditInfo { outcome, ..Default::default() })
            })?;
            match p {
                None => return Err(fail(Code::NotFound, "no such player")),
                Some(p) if p.external_ids.is_empty() => {
                    return Err((
                        ApiError::new(Code::PermissionDenied, "player has no identity at this provider"),
                        AuditInfo { player_id: Some(id), outcome: "permission_denied", ..Default::default() },
                    ));
                }
                Some(_) => {}
            }
            let out = self
                .store
                .set_display_name(id, &req.name, Some(provider), self.now(), &self.policy)
                .await
                .map_err(|e| {
                    let e = ApiError::from(e);
                    let outcome = e.code.as_str();
                    (e, AuditInfo { player_id: Some(id), outcome, ..Default::default() })
                })?
                .ok_or_else(|| fail(Code::NotFound, "no such player"))?;
            Ok((
                pb::SetDisplayNameResponse {
                    status: status_pb(out.verdict.status) as i32,
                    player: Some(player_pb(&out.player, &self.policy)),
                    next_change_at: out.verdict.next_change_at,
                },
                AuditInfo { player_id: Some(id), outcome: out.verdict.status.as_str(), ..Default::default() },
            ))
        })
        .await
    }

    // ---- AdminService -------------------------------------------------------

    pub async fn set_identity_suspended(
        &self,
        caller: &Caller,
        req: pb::SetIdentitySuspendedRequest,
    ) -> ApiResult<pb::SetIdentitySuspendedResponse> {
        let key = req.idempotency_key.clone();
        let mut keyless = req.clone();
        keyless.idempotency_key.clear();
        self.write(caller, Scope::Admin, method::SET_IDENTITY_SUSPENDED, &key, true, &keyless, |_access| async move {
            let bad = |code, msg: &str| (ApiError::new(code, msg), AuditInfo { outcome: Code::as_str(code), ..Default::default() });
            let provider = Provider::from_id(&req.provider).ok_or_else(|| bad(Code::InvalidArgument, "unknown provider"))?;
            match self.store.set_identity_suspended(provider, &req.external_id, req.suspended).await {
                Ok(Some((identity_id, player_id))) => Ok((
                    pb::SetIdentitySuspendedResponse {
                        identity_id: identity_id.to_string(),
                        player_id: player_id.to_string(),
                        suspended: req.suspended,
                    },
                    AuditInfo {
                        identity_id: Some(identity_id),
                        player_id: Some(player_id),
                        outcome: if req.suspended { "suspended" } else { "reinstated" },
                    },
                )),
                Ok(None) => Err(bad(Code::NotFound, "no such identity")),
                Err(e) => {
                    let e = ApiError::from(e);
                    let outcome = e.code.as_str();
                    Err((e, AuditInfo { outcome, ..Default::default() }))
                }
            }
        })
        .await
    }

    // ---- CampaignService (W838) ---------------------------------------------

    /// The pilot's own campaign data. Read only, no audit row (nothing is
    /// written); the provider comes from the access.
    pub async fn get_pilot_campaign(
        &self,
        caller: &Caller,
        req: pb::GetPilotCampaignRequest,
    ) -> ApiResult<pb::GetPilotCampaignResponse> {
        let access = self.admit(caller, Scope::CampaignRead)?;
        let provider = access.provider.ok_or_else(|| ApiError::new(Code::PermissionDenied, "access has no provider"))?;
        let view = self.store.pilot_campaign(provider, &req.external_id).await?;
        Ok(pilot_pb(view))
    }

    /// Carry-over choice (K12). A refusal is an answer (`status`), not an error.
    pub async fn choose_carryover(
        &self,
        caller: &Caller,
        req: pb::ChooseCarryoverRequest,
    ) -> ApiResult<pb::ChooseCarryoverResponse> {
        let key = req.idempotency_key.clone();
        let mut keyless = req.clone();
        keyless.idempotency_key.clear();
        let fail = |code, msg: &str| (ApiError::new(code, msg), AuditInfo { outcome: Code::as_str(code), ..Default::default() });
        self.write(caller, Scope::CampaignWrite, method::CHOOSE_CARRYOVER, &key, true, &keyless, |access| async move {
            let provider: Provider = access.provider.ok_or_else(|| fail(Code::PermissionDenied, "access has no provider"))?;
            let picks = carryover_picks(&req).map_err(|m| fail(Code::InvalidArgument, m))?;
            let round = i16::try_from(req.round)
                .ok()
                .filter(|r| *r >= 1)
                .ok_or_else(|| fail(Code::InvalidArgument, "round out of range"))?;
            let out = self.store.choose_carryover(provider, &req.external_id, round, &picks).await.map_err(|e| {
                let e = ApiError::from(e);
                let outcome = e.code.as_str();
                (e, AuditInfo { outcome, ..Default::default() })
            })?;
            Ok((
                pb::ChooseCarryoverResponse { status: out.status.to_owned() },
                AuditInfo { identity_id: out.identity_id, player_id: out.player_id, outcome: out.status },
            ))
        })
        .await
    }
}

impl<S: CoreStore> CoreApi<S> {
    // ---- CampaignService: trade market (W850) --------------------------------

    /// The trade board of the pilot's side. Read only, no audit row.
    pub async fn get_trade_board(
        &self,
        caller: &Caller,
        req: pb::GetTradeBoardRequest,
    ) -> ApiResult<pb::GetTradeBoardResponse> {
        let access = self.admit(caller, Scope::CampaignRead)?;
        let provider = access.provider.ok_or_else(|| ApiError::new(Code::PermissionDenied, "access has no provider"))?;
        let view = self.store.trade_board(provider, &req.external_id).await?;
        Ok(trade_board_pb(view))
    }

    /// Runs one trade write: key, scope, provider, the checked arguments,
    /// the store call, audit with the status word.
    async fn trade_write<Req, F, Fut>(&self, caller: &Caller, method: &'static str, key: &str, keyless: &Req, run: F) -> ApiResult<pb::TradeResponse>
    where
        Req: Message,
        F: FnOnce(Provider) -> Result<Fut, &'static str>,
        Fut: Future<Output = Result<TradeOutcome, crate::core_api::profile::StoreError>>,
    {
        let fail = |code, msg: &str| (ApiError::new(code, msg), AuditInfo { outcome: Code::as_str(code), ..Default::default() });
        self.write(caller, Scope::CampaignWrite, method, key, true, keyless, |access| async move {
            let provider: Provider = access.provider.ok_or_else(|| fail(Code::PermissionDenied, "access has no provider"))?;
            let call = run(provider).map_err(|m| fail(Code::InvalidArgument, m))?;
            let out = call.await.map_err(|e| {
                let e = ApiError::from(e);
                let outcome = e.code.as_str();
                (e, AuditInfo { outcome, ..Default::default() })
            })?;
            Ok((
                pb::TradeResponse { status: out.status.to_owned(), handle: out.handle },
                AuditInfo { identity_id: out.identity_id, player_id: out.player_id, outcome: out.status },
            ))
        })
        .await
    }

    /// Offer an own VT for a VT type. A refusal is a status, not an error.
    pub async fn create_trade_offer(&self, caller: &Caller, req: pb::CreateTradeOfferRequest) -> ApiResult<pb::TradeResponse> {
        let key = req.idempotency_key.clone();
        let mut keyless = req.clone();
        keyless.idempotency_key.clear();
        self.trade_write(caller, method::CREATE_TRADE_OFFER, &key, &keyless, |provider| {
            let give = (trade_vt_type(req.give_type)?, trade_serial(req.give_serial)?);
            let want = trade_vt_type(req.want_type)?;
            Ok(self.store.trade_create(provider, &req.external_id, give, want))
        })
        .await
    }

    /// Withdraw an own open offer.
    pub async fn withdraw_trade_offer(&self, caller: &Caller, req: pb::WithdrawTradeOfferRequest) -> ApiResult<pb::TradeResponse> {
        let key = req.idempotency_key.clone();
        let mut keyless = req.clone();
        keyless.idempotency_key.clear();
        self.trade_write(caller, method::WITHDRAW_TRADE_OFFER, &key, &keyless, |provider| {
            let handle = trade_handle(&req.handle)?;
            Ok(self.store.trade_withdraw(provider, &req.external_id, handle))
        })
        .await
    }

    /// Accept another pilot's offer.
    pub async fn accept_trade_offer(&self, caller: &Caller, req: pb::AcceptTradeOfferRequest) -> ApiResult<pb::TradeResponse> {
        let key = req.idempotency_key.clone();
        let mut keyless = req.clone();
        keyless.idempotency_key.clear();
        self.trade_write(caller, method::ACCEPT_TRADE_OFFER, &key, &keyless, |provider| {
            let handle = trade_handle(&req.handle)?;
            let serial = trade_serial(req.give_serial)?;
            Ok(self.store.trade_accept(provider, &req.external_id, handle, serial))
        })
        .await
    }
}

/// A VT type of a trade: playable types 0..31 without 4.
pub fn trade_vt_type(t: u32) -> Result<i16, &'static str> {
    u16::try_from(t).ok().filter(|t| crate::core_api::ext::vt_playable(*t)).map(|t| t as i16).ok_or("vt_type out of range")
}

/// A VT serial of a trade: 1..2^31-1.
pub fn trade_serial(s: i64) -> Result<i64, &'static str> {
    if (1..=i64::from(i32::MAX)).contains(&s) { Ok(s) } else { Err("serial out of range") }
}

/// An offer handle: exactly 32 lowercase hex digits.
pub fn trade_handle(h: &str) -> Result<Uuid, &'static str> {
    if h.len() != 32 || !h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err("handle: 32 lowercase hex digits");
    }
    Uuid::parse_str(h).map_err(|_| "handle: 32 lowercase hex digits")
}

/// The answer of GetTradeBoard.
pub fn trade_board_pb(v: TradeBoardView) -> pb::GetTradeBoardResponse {
    pb::GetTradeBoardResponse {
        state: pilot_state_pb(v.state) as i32,
        round: v.round,
        turn: v.turn,
        turn_ends_at: v.turn_ends_at,
        open: v.open,
        side: v.side,
        used: v.used,
        capacity: v.capacity,
        max_open: v.max_open,
        vts: v
            .vts
            .into_iter()
            .map(|x| pb::TradeVt { vt_type: x.vt_type, serial: x.serial, space: x.space, sortied: x.sortied, offered: x.offered })
            .collect(),
        offers: v
            .offers
            .into_iter()
            .map(|o| pb::TradeOffer {
                handle: o.handle,
                side: o.side,
                give_type: o.give_type,
                give_space: o.give_space,
                want_type: o.want_type,
                want_space: o.want_space,
                from_name: o.from_name,
                own: o.own,
                created_at: o.created_at,
                expires_at: o.expires_at,
                state: o.state,
                reason: o.reason,
            })
            .collect(),
        values: v.values.into_iter().map(|(vt_type, space)| pb::TradeValue { vt_type, space }).collect(),
    }
}

/// The picks of a carry-over choice: at most [`MAX_PICKS`], playable VT types
/// (0..31 without 4), serials 1..2^31, no VT twice.
pub fn carryover_picks(req: &pb::ChooseCarryoverRequest) -> Result<Vec<(i16, i64)>, &'static str> {
    if req.picks.len() > MAX_PICKS {
        return Err("too many picks");
    }
    let mut out: Vec<(i16, i64)> = Vec::with_capacity(req.picks.len());
    for p in &req.picks {
        let t = u16::try_from(p.vt_type).ok().filter(|t| crate::core_api::ext::vt_playable(*t)).ok_or("vt_type out of range")?;
        if !(1..=i64::from(i32::MAX)).contains(&p.serial) {
            return Err("serial out of range");
        }
        let pick = (t as i16, p.serial);
        if out.contains(&pick) {
            return Err("a VT twice");
        }
        out.push(pick);
    }
    Ok(out)
}

fn pilot_state_pb(s: PilotState) -> pb::PilotCampaignState {
    match s {
        PilotState::Ok => pb::PilotCampaignState::Ok,
        PilotState::NoPlayer => pb::PilotCampaignState::NoPlayer,
        PilotState::Suspended => pb::PilotCampaignState::Suspended,
        PilotState::RulesOff => pb::PilotCampaignState::RulesOff,
    }
}

/// The answer of GetPilotCampaign. The audit ids of the view stay behind.
pub fn pilot_pb(v: PilotCampaign) -> pb::GetPilotCampaignResponse {
    pb::GetPilotCampaignResponse {
        state: pilot_state_pb(v.state) as i32,
        round: v.round,
        turn: v.turn,
        turn_ends_at: v.turn_ends_at,
        side: v.side,
        claims: v
            .claims
            .into_iter()
            .map(|c| pb::PilotClaim { side: c.side, tier: c.tier, value: c.value, place: c.place, of: c.of })
            .collect(),
        vouchers: v
            .vouchers
            .into_iter()
            .map(|x| pb::PilotVoucher {
                side: x.side,
                tier: x.tier,
                source: x.source,
                held_since: x.held_since,
                expires_at: x.expires_at,
            })
            .collect(),
        hangars: v
            .hangars
            .into_iter()
            .map(|h| pb::PilotHangar {
                side: h.side,
                used: h.used,
                capacity: h.capacity,
                vts: h.vts.into_iter().map(|t| pb::PilotVt { vt_type: t.vt_type, serial: t.serial, space: t.space }).collect(),
                count: h.count,
            })
            .collect(),
        carryover: v.carryover.map(|c| pb::PilotCarryover {
            round: c.round,
            ranked: c.ranked,
            winner_side: c.winner_side,
            deadline: c.deadline,
            decided: c.decided,
            max_gen1: c.max_gen1,
            max_gen2: c.max_gen2,
            candidates: c
                .candidates
                .into_iter()
                .map(|k| pb::CarryoverCandidate {
                    vt_type: k.vt_type,
                    serial: k.serial,
                    side: k.side,
                    generation: k.generation,
                    space: k.space,
                    chosen: k.chosen,
                })
                .collect(),
            prize: c.prize.map(|(t, s, side)| pb::CarryoverPrize { vt_type: t, serial: s, side }),
            supply: c.supply.into_iter().map(|(reason, amount)| pb::CarryoverSupply { reason, amount }).collect(),
        }),
        purchases: v
            .purchases
            .into_iter()
            .map(|p| pb::PilotPurchase { side: p.side, class: p.class, state: p.state, from_turn: p.from_turn, left: p.left })
            .collect(),
        items: v.items.into_iter().map(|(item, count)| pb::PilotItem { item, count }).collect(),
    }
}
