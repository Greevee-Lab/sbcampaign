// SPDX-License-Identifier: AGPL-3.0-only
//! W838: PostgreSQL implementation of [`PilotCampaignCore`] – a pilot's own
//! campaign data for the launcher (claims with place, vouchers with expiry,
//! hangar per side, carry-over with deadline, open and locked purchases) and
//! the carry-over choice (K12).
//!
//! The pilot is looked up read only (core pool): an unknown user gets
//! `NoPlayer`, nothing is created. The data is read in one read-only
//! transaction (repeatable read), so a turn change in between cannot mix two
//! states. Everything selected is the pilot's own rows; the only number about
//! other pilots is the length of a claim list.

use super::{SbCampaignCore, carryover, economy, hangar, supply};
use crate::client::Faction;
use crate::core_api::{
    Provider,
    pilot::{
        CandidateView, CarryoverView, ChooseOutcome, ClaimView, HangarView, MAX_HANGAR_VTS, PilotCampaign,
        PilotCampaignCore, PilotState, PurchaseView, VoucherView, VtView,
    },
    profile::StoreError,
};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

/// The identity behind (provider, external id), read only.
pub(super) struct Found {
    pub(super) identity_id: Uuid,
    pub(super) player_id: Uuid,
    pub(super) suspended: bool,
}

pub(super) async fn lookup(core: &SbCampaignCore, provider: Provider, external_id: &str) -> Result<Option<Found>, StoreError> {
    let canonical = provider.canonical_external_id(external_id)?;
    let row: Option<(bool, Option<Uuid>, Option<Uuid>, Option<bool>)> = sqlx::query_as(
        "SELECT p.enabled, i.identity_id, i.player_id, i.suspended
         FROM provider p
         LEFT JOIN identity i ON i.provider_id = p.provider_id AND i.external_id = $2
         WHERE p.provider_id = $1",
    )
    .bind(provider.id())
    .bind(&canonical)
    .fetch_optional(core.core_pool())
    .await?;
    match row {
        None | Some((false, ..)) => Err(StoreError::ProviderDisabled(provider)),
        Some((true, Some(identity_id), Some(player_id), suspended)) => {
            Ok(Some(Found { identity_id, player_id, suspended: suspended.unwrap_or(false) }))
        }
        Some((true, ..)) => Ok(None),
    }
}

fn side_name(f: Faction) -> &'static str {
    match f {
        Faction::Hsd => "hsd",
        Faction::Prf => "prf",
        Faction::Rb => "rb",
        Faction::Jar => "jar",
        Faction::None => "none",
    }
}

fn faction_of(s: &str) -> Option<Faction> {
    match s {
        "hsd" => Some(Faction::Hsd),
        "prf" => Some(Faction::Prf),
        "rb" => Some(Faction::Rb),
        "jar" => Some(Faction::Jar),
        _ => None,
    }
}

fn unix(t: Option<DateTime<Utc>>) -> i64 {
    t.map(|t| t.timestamp()).unwrap_or(0)
}

/// Is the pilot banned from the campaign (`accounts.banned`)?
pub(super) async fn banned(c: &mut PgConnection, player: Uuid) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar("SELECT banned FROM accounts WHERE xuid = $1")
        .bind(player)
        .fetch_optional(c)
        .await?
        .unwrap_or(false))
}

/// State of one purchase class on one side for the pilot (pure part).
///
/// `held`: open vouchers of the class's tier(s); `left`: what the purchase
/// limits leave (weak Gen 2, Jaralaccs N), `None` = no limit of the rules.
pub fn purchase_state(class: economy::VtClass, from_turn: i16, turn: i16, left: Option<u32>, held: u32) -> (&'static str, i32) {
    if turn < from_turn {
        return ("locked", 0);
    }
    if class.by_claim() {
        return if held > 0 { ("voucher", held.min(i32::MAX as u32) as i32) } else { ("no_voucher", 0) };
    }
    match left {
        None => ("open", -1),
        Some(0) => ("limit", 0),
        Some(n) => ("open", n.min(i32::MAX as u32) as i32),
    }
}

async fn read(c: &mut PgConnection, player: Uuid) -> Result<PilotCampaign, sqlx::Error> {
    let now: Option<(i16, i16, DateTime<Utc>)> =
        sqlx::query_as("SELECT round, turn, \"period\" FROM settings ORDER BY round DESC, turn DESC LIMIT 1")
            .fetch_optional(&mut *c)
            .await?;
    match now {
        Some((round, turn, period)) => read_at(c, player, round, turn, period).await,
        None => Ok(PilotCampaign::empty(PilotState::Ok)),
    }
}

/// The pilot's data in (round, turn); `period` = end of the turn.
pub(super) async fn read_at(
    c: &mut PgConnection,
    player: Uuid,
    round: i16,
    turn: i16,
    period: DateTime<Utc>,
) -> Result<PilotCampaign, sqlx::Error> {
    let mut out = PilotCampaign::empty(PilotState::Ok);
    out.round = round.into();
    out.turn = turn.into();
    out.turn_ends_at = period.timestamp();
    out.side = sqlx::query_scalar::<_, String>("SELECT faction::text FROM accounts WHERE xuid = $1")
        .bind(player)
        .fetch_optional(&mut *c)
        .await?
        .unwrap_or_else(|| "none".to_owned());

    // Claims of this round with the place on the side's list.
    let claims: Vec<(String, String, f64)> = sqlx::query_as(
        "SELECT faction::text, tier, value FROM claim WHERE round = $1 AND player_id = $2 AND value > 0
         ORDER BY faction, tier",
    )
    .bind(round)
    .bind(player)
    .fetch_all(&mut *c)
    .await?;
    for (side, tier, value) in claims {
        let (Some(f), Some(t)) = (faction_of(&side), supply::Tier::from_db(&tier)) else { continue };
        let (place, of) = supply::claim_place(c, round, player, f, t).await?.unwrap_or((0, 0));
        out.claims.push(ClaimView { side, tier, value, place, of });
    }

    // Open vouchers the pilot holds.
    let vouchers: Vec<(String, String, String, DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT faction::text, tier, source, holder_since, expires_at FROM voucher
         WHERE round = $1 AND holder = $2 AND state = 'open' ORDER BY faction, tier, voucher_id",
    )
    .bind(round)
    .bind(player)
    .fetch_all(&mut *c)
    .await?;
    for (side, tier, source, since, until) in vouchers {
        out.vouchers.push(VoucherView { side, tier, source, held_since: since.timestamp(), expires_at: until.timestamp() });
    }

    // Hangar per side (only sides with VTs).
    let garage: Vec<(String, i16, i64)> = sqlx::query_as(
        "SELECT faction::text, \"type\", \"serial\" FROM garage WHERE xuid = $1 ORDER BY faction, \"type\", \"serial\"",
    )
    .bind(player)
    .fetch_all(&mut *c)
    .await?;
    for f in supply::SIDES {
        let name = side_name(f);
        let rows: Vec<&(String, i16, i64)> = garage.iter().filter(|r| r.0 == name).collect();
        if rows.is_empty() {
            continue;
        }
        out.hangars.push(HangarView {
            side: name.to_owned(),
            used: rows.iter().map(|r| hangar::space(r.1).unwrap_or(0)).sum(),
            capacity: hangar::CAPACITY,
            vts: rows
                .iter()
                .take(MAX_HANGAR_VTS)
                .map(|r| VtView { vt_type: r.1.max(0) as u32, serial: r.2, space: hangar::space(r.1).unwrap_or(0) })
                .collect(),
            count: rows.len() as u32,
        });
    }

    // Carry-over into the running round.
    if let Some(o) = carryover::offer(c, player, round).await? {
        out.carryover = Some(CarryoverView {
            round: o.round.into(),
            ranked: o.ranked,
            winner_side: o.winner_side,
            deadline: unix(o.deadline),
            decided: o.decided.unwrap_or_default(),
            max_gen1: o.max_gen1 as u32,
            max_gen2: o.max_gen2 as u32,
            candidates: o
                .candidates
                .iter()
                .map(|k| CandidateView {
                    vt_type: k.vt_type.max(0) as u32,
                    serial: k.serial,
                    side: k.faction.clone(),
                    generation: k.generation.max(0) as u32,
                    space: k.value.max(0) as u32,
                    chosen: k.chosen,
                })
                .collect(),
            prize: o.prize.map(|(t, s, f)| (t.max(0) as u32, s, f)),
            supply: o.supply_points,
        });
    }

    // Purchases per side and class: released or locked, limits, vouchers.
    let catalog: Vec<(String, String, i16)> = sqlx::query_as(
        "SELECT faction::text, class, min(turn) FROM shop
         WHERE class IS NOT NULL AND capcom_cost IS NOT NULL AND class <> 'prize'
         GROUP BY faction, class ORDER BY faction, class",
    )
    .fetch_all(&mut *c)
    .await?;
    for f in supply::SIDES {
        let name = side_name(f);
        for (_, class_name, first) in catalog.iter().filter(|r| r.0 == name) {
            let Some(class) = economy::VtClass::from_db(class_name) else { continue };
            let Some(from_turn) = economy::release_turn(class, f, *first) else { continue };
            let left = match class {
                economy::VtClass::Gen2Weak | economy::VtClass::JarN if turn >= from_turn => {
                    let s = economy::limit_state(c, player, f, round, turn, class, false).await?;
                    economy::remaining(class, s)
                }
                _ => None,
            };
            let tiers: &[&str] = match class {
                economy::VtClass::Gen2Strong => &["gen2_strong"],
                economy::VtClass::Gen3 => &["gen3"],
                economy::VtClass::JarClaim => &["gen2_strong", "gen3"],
                _ => &[],
            };
            let held = out.vouchers.iter().filter(|v| v.side == name && tiers.contains(&v.tier.as_str())).count() as u32;
            let (state, left) = purchase_state(class, from_turn, turn, left, held);
            out.purchases.push(PurchaseView {
                side: name.to_owned(),
                class: class_name.clone(),
                state: state.to_owned(),
                from_turn: from_turn.into(),
                left,
            });
        }
    }
    // W924 (K22): the items of the stored pilot record (what the game holds;
    // in `enforce` never above the item account).
    let record: Option<Vec<u8>> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1")
        .bind(player)
        .fetch_optional(&mut *c)
        .await?
        .flatten();
    if let Some(items) = record.as_deref().and_then(super::items::items_of) {
        out.items = items.iter().enumerate().filter(|(_, n)| **n > 0).map(|(i, n)| (i as u32, *n as u32)).collect();
    }
    Ok(out)
}

impl PilotCampaignCore for SbCampaignCore {
    async fn pilot_campaign(&self, provider: Provider, external_id: &str) -> Result<PilotCampaign, StoreError> {
        let Some(found) = lookup(self, provider, external_id).await? else {
            return Ok(PilotCampaign::empty(PilotState::NoPlayer));
        };
        let with_ids = |mut p: PilotCampaign| {
            p.identity_id = Some(found.identity_id);
            p.player_id = Some(found.player_id);
            p
        };
        if found.suspended {
            return Ok(with_ids(PilotCampaign::empty(PilotState::Suspended)));
        }
        if !self.checks().rules.enabled {
            return Ok(with_ids(PilotCampaign::empty(PilotState::RulesOff)));
        }
        let mut tx = self.pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await?;
        if banned(&mut tx, found.player_id).await? {
            return Ok(with_ids(PilotCampaign::empty(PilotState::Suspended)));
        }
        let out = read(&mut tx, found.player_id).await?;
        tx.commit().await?;
        Ok(with_ids(out))
    }

    async fn choose_carryover(
        &self,
        provider: Provider,
        external_id: &str,
        round: i16,
        picks: &[(i16, i64)],
    ) -> Result<ChooseOutcome, StoreError> {
        let Some(found) = lookup(self, provider, external_id).await? else {
            return Ok(ChooseOutcome { status: "no_player", identity_id: None, player_id: None });
        };
        let done = |status| ChooseOutcome { status, identity_id: Some(found.identity_id), player_id: Some(found.player_id) };
        if found.suspended {
            return Ok(done("suspended"));
        }
        if !self.checks().rules.enabled {
            return Ok(done("rules_off"));
        }
        let mut tx = self.pool().begin().await?;
        if banned(&mut tx, found.player_id).await? {
            return Ok(done("suspended"));
        }
        let status = match carryover::choose(&mut tx, found.player_id, round, picks, Utc::now()).await? {
            Ok(()) => {
                tx.commit().await?;
                return Ok(done("ok"));
            }
            Err(e) => choose_error(e),
        };
        tx.rollback().await?;
        Ok(done(status))
    }
}

/// Status word of a refused choice (the same names as `ChooseError`'s JSON).
pub fn choose_error(e: carryover::ChooseError) -> &'static str {
    use carryover::ChooseError as E;
    match e {
        E::NoCarryover => "no_carryover",
        E::Decided => "decided",
        E::TooLate => "too_late",
        E::NotCandidate => "not_candidate",
        E::TooManyGen1 => "too_many_gen1",
        E::TooManyGen2 => "too_many_gen2",
        E::Hangar => "hangar",
    }
}
