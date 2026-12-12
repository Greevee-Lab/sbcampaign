// SPDX-License-Identifier: AGPL-3.0-only
//! W850: PostgreSQL implementation of [`TradeCore`] – the trade market of the
//! pilot's side for the launcher (`trade_market`).
//!
//! The pilot is looked up read only like the pilot view (W838): an unknown
//! user gets `no_player`, nothing is created; a suspended identity or a
//! campaign ban `suspended`; without the Steelbound rules `rules_off`. The
//! board is read in one read-only transaction (repeatable read). Pilots of
//! offers appear by display name (core) or the placeholder "Pilot".

use super::{SbCampaignCore, hangar, pilot_view, trade_market};
use crate::core_api::{
    Provider,
    pilot::{PilotState, TradeBoardView, TradeCore, TradeOfferView, TradeOutcome, TradeVtView},
    profile::StoreError,
};
use chrono::Utc;
use std::collections::HashMap;
use uuid::Uuid;

/// Placeholder for a pilot without a display name.
pub const PLACEHOLDER: &str = "Pilot";

/// Display names of the given players (core); missing ones are left out.
async fn names(core: &SbCampaignCore, players: &[Uuid]) -> Result<HashMap<Uuid, String>, sqlx::Error> {
    if players.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String)> = sqlx::query_as("SELECT player_id, name FROM display_name WHERE player_id = ANY($1)")
        .bind(players)
        .fetch_all(core.core_pool())
        .await?;
    Ok(rows.into_iter().collect())
}

fn handle_hex(h: Uuid) -> String {
    h.simple().to_string()
}

enum Who {
    Pilot(pilot_view::Found),
    Refused(TradeOutcome),
}

/// Look the pilot up for a write; the refusals of every trade call.
async fn who(core: &SbCampaignCore, provider: Provider, external_id: &str) -> Result<Who, StoreError> {
    let Some(found) = pilot_view::lookup(core, provider, external_id).await? else {
        return Ok(Who::Refused(TradeOutcome { status: "no_player", handle: String::new(), identity_id: None, player_id: None }));
    };
    let refuse = |status| {
        Who::Refused(TradeOutcome {
            status,
            handle: String::new(),
            identity_id: Some(found.identity_id),
            player_id: Some(found.player_id),
        })
    };
    if found.suspended {
        return Ok(refuse("suspended"));
    }
    if !core.checks().rules.enabled {
        return Ok(refuse("rules_off"));
    }
    if pilot_view::banned(&mut *core.pool().acquire().await?, found.player_id).await? {
        return Ok(refuse("suspended"));
    }
    Ok(Who::Pilot(found))
}

fn outcome(found: &pilot_view::Found, r: Result<String, trade_market::MarketRefusal>) -> TradeOutcome {
    let (status, handle) = match r {
        Ok(h) => ("ok", h),
        Err(e) => (e.as_str(), String::new()),
    };
    TradeOutcome { status, handle, identity_id: Some(found.identity_id), player_id: Some(found.player_id) }
}

impl TradeCore for SbCampaignCore {
    async fn trade_board(&self, provider: Provider, external_id: &str) -> Result<TradeBoardView, StoreError> {
        let Some(found) = pilot_view::lookup(self, provider, external_id).await? else {
            return Ok(TradeBoardView::empty(PilotState::NoPlayer));
        };
        if found.suspended {
            return Ok(TradeBoardView::empty(PilotState::Suspended));
        }
        if !self.checks().rules.enabled {
            return Ok(TradeBoardView::empty(PilotState::RulesOff));
        }
        let mut tx = self.pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await?;
        if pilot_view::banned(&mut tx, found.player_id).await? {
            return Ok(TradeBoardView::empty(PilotState::Suspended));
        }
        let b = trade_market::board(&mut tx, found.player_id, Utc::now()).await?;
        tx.commit().await?;

        let mut others: Vec<Uuid> = b.offers.iter().map(|o| o.from_player).filter(|p| *p != found.player_id).collect();
        others.sort_unstable();
        others.dedup();
        let names = names(self, &others).await?;
        let space = |t: i16| hangar::space(t).unwrap_or(0);
        Ok(TradeBoardView {
            state: PilotState::Ok,
            round: b.round.into(),
            turn: b.turn.into(),
            turn_ends_at: b.turn_ends_at.map(|t| t.timestamp()).unwrap_or(0),
            open: b.open,
            side: b.side,
            used: b.used,
            capacity: hangar::CAPACITY,
            max_open: trade_market::MAX_OPEN as u32,
            vts: b
                .vts
                .into_iter()
                .map(|v| TradeVtView {
                    vt_type: v.vt_type as u32,
                    serial: v.serial,
                    space: space(v.vt_type),
                    sortied: v.sortied,
                    offered: v.offered,
                })
                .collect(),
            offers: b
                .offers
                .into_iter()
                .map(|o| {
                    let own = o.from_player == found.player_id;
                    TradeOfferView {
                        handle: handle_hex(o.handle),
                        side: o.side,
                        give_type: o.give_type as u32,
                        give_space: space(o.give_type),
                        want_type: o.want_type as u32,
                        want_space: space(o.want_type),
                        from_name: if own {
                            String::new()
                        } else {
                            names.get(&o.from_player).cloned().unwrap_or_else(|| PLACEHOLDER.to_owned())
                        },
                        own,
                        created_at: o.created_at.timestamp(),
                        expires_at: o.expires_at.timestamp(),
                        state: o.state,
                        reason: o.reason.unwrap_or_default(),
                    }
                })
                .collect(),
            values: (0..32i16).filter_map(|t| hangar::space(t).map(|v| (t as u32, v))).collect(),
        })
    }

    async fn trade_create(&self, provider: Provider, external_id: &str, give: (i16, i64), want_type: i16) -> Result<TradeOutcome, StoreError> {
        let found = match who(self, provider, external_id).await? {
            Who::Pilot(f) => f,
            Who::Refused(o) => return Ok(o),
        };
        let mut c = self.pool().acquire().await?;
        let r = trade_market::create(&mut c, found.player_id, give, want_type, Utc::now()).await?;
        Ok(outcome(&found, r.map(handle_hex)))
    }

    async fn trade_withdraw(&self, provider: Provider, external_id: &str, handle: Uuid) -> Result<TradeOutcome, StoreError> {
        let found = match who(self, provider, external_id).await? {
            Who::Pilot(f) => f,
            Who::Refused(o) => return Ok(o),
        };
        let mut c = self.pool().acquire().await?;
        let r = trade_market::withdraw(&mut c, found.player_id, handle, Utc::now()).await?;
        Ok(outcome(&found, r.map(|()| String::new())))
    }

    async fn trade_accept(&self, provider: Provider, external_id: &str, handle: Uuid, serial: i64) -> Result<TradeOutcome, StoreError> {
        let found = match who(self, provider, external_id).await? {
            Who::Pilot(f) => f,
            Who::Refused(o) => return Ok(o),
        };
        let mut c = self.pool().acquire().await?;
        let r = trade_market::accept(&mut c, found.player_id, handle, serial, Utc::now()).await?;
        Ok(outcome(&found, r.map(|()| String::new())))
    }
}
