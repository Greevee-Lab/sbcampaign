// SPDX-License-Identifier: AGPL-3.0-only
//! The campaign core: the upstream campaign logic behind [`CampaignCore`].
//!
//! [`SbCampaignCore`] puts the upstream commands ([`crate::command`]) behind
//! the core boundary and adds the fork's campaign logic: identities
//! ([`identity`]), the Steelbound campaign rules, server checks, battles,
//! bot plans and results, the war on fields and the public export. This is the
//! one fork module that may access the database.


pub mod admin_view;
mod audit;
pub mod battle;
pub mod bot_plan;
pub mod bot_result;
pub mod bot_strength;
pub mod calibration;
pub mod checks;
pub mod economy;
pub mod ext;
pub mod faction_swap;
pub mod gateway;
pub mod locks;
pub mod hangar;
pub mod identity;
pub mod items;
pub mod leaderboard;
pub mod meta_export;
pub mod meta_map;
pub mod meta_store;
pub mod operation;
pub mod profile;
pub mod public;
pub mod rating;
pub mod scoring;
pub mod awards;
pub mod carryover;
pub mod pilot_view;
pub mod trade_market;
mod trade_view;
pub mod supply;
pub mod takt;
pub mod theatre;
pub mod turn;
pub mod vt_combat;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod theatre_tests;
#[cfg(test)]
mod leaderboard_tests;
#[cfg(test)]
mod profile_tests;
#[cfg(test)]
mod gateway_tests;
#[cfg(test)]
mod ext_tests;
#[cfg(test)]
mod shop_tests;
#[cfg(test)]
mod trade_tests;
#[cfg(test)]
mod reset_tests;
#[cfg(test)]
mod faction_swap_tests;
#[cfg(test)]
mod public_tests;
#[cfg(test)]
mod award_tests;
#[cfg(test)]
mod battle_tests;
#[cfg(test)]
mod checks_tests;
#[cfg(test)]
mod takt_tests;
#[cfg(test)]
mod economy_tests;
#[cfg(test)]
mod rating_tests;
#[cfg(test)]
mod bot_plan_tests;
#[cfg(test)]
mod w923_tests;
#[cfg(test)]
mod integration_tests;
#[cfg(test)]
mod supply_tests;
#[cfg(test)]
mod hangar_tests;
#[cfg(test)]
mod vt_slots_tests;
#[cfg(test)]
mod w832_tests;
#[cfg(test)]
mod w845_swap_tests;
#[cfg(test)]
mod bot_result_tests;
#[cfg(test)]
mod w849_points_tests;
#[cfg(test)]
mod w862_fix_tests;
#[cfg(test)]
mod w852_tests;
#[cfg(test)]
mod w865_tests;
#[cfg(test)]
mod w910_tests;
#[cfg(test)]
mod w911_tests;
#[cfg(test)]
mod w919_tests;
#[cfg(test)]
mod w959_tests;
#[cfg(test)]
mod meta_map_tests;
#[cfg(test)]
mod meta_export_tests;
#[cfg(test)]
mod pilot_view_tests;
#[cfg(test)]
mod trade_market_tests;
#[cfg(test)]
mod secrev_1213_tests;
#[cfg(test)]
mod w977b_tests;

use crate::{
    client::{Client, ClientError, Faction, Language},
    command::{self, RankCategory, VTEntryList, VTIDList},
    core_api::{
        CampaignCore, CommandResult, IdentityError, PilotData, Provider, ResolvedIdentity, VerifiedBy,
    },
};
use sqlx::PgPool;

/// Schema of the core tables (players, identities, display names, provider
/// accesses, Core API audit), see `sql/fork/base_0100.sql`. The campaign
/// tables stay in `public`.
pub const CORE_SCHEMA: &str = "core";

/// Most connections the core pool opens (the core sees a few calls a minute).
const CORE_POOL_MAX: u32 = 4;

/// The campaign core of this server.
///
/// Two pools on the instance database:
/// - `pool`: the campaign (schema `public`). The upstream commands use the
///   server's global pool (`crate::get_pool()`), which is the same pool in the
///   running server.
/// - `core`: the core (schema [`CORE_SCHEMA`] only, see [`connect_core`]). An
///   unqualified table name on this pool can only mean a core table, and the
///   campaign pool cannot see core tables by accident.
///
/// The two parts share no foreign key and no transaction: the campaign refers
/// to the core by value (player_id = account UUID, identity_id).
#[derive(Clone)]
pub struct SbCampaignCore {
    pool: PgPool,
    core: PgPool,
    /// W835: the server checks and campaign rules this core works with
    /// (`None`: the global [`checks::config`]; tests set their own).
    checks: Option<&'static checks::ServerChecks>,
    /// W835 (review M1): the last side counts answer of this core.
    side_counts: ext::SideCountsCache,
}

impl SbCampaignCore {
    pub fn new(pool: PgPool, core: PgPool) -> Self {
        Self { pool, core, checks: None, side_counts: Default::default() }
    }

    /// W835: the same core with its own server checks / campaign rules.
    #[cfg(test)]
    pub fn with_checks(mut self, c: &'static checks::ServerChecks) -> Self {
        self.checks = Some(c);
        self
    }

    /// The side counts cache (extension channel).
    pub fn side_counts_cache(&self) -> &ext::SideCountsCache {
        &self.side_counts
    }

    /// Server checks and campaign rules (`[campaign] steelbound_rules` in
    /// `rules`).
    pub fn checks(&self) -> &'static checks::ServerChecks {
        self.checks.unwrap_or_else(checks::config)
    }

    /// The campaign pool (schema `public`).
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The core pool (schema [`CORE_SCHEMA`]).
    pub fn core_pool(&self) -> &PgPool {
        &self.core
    }
}

/// W919 S2: why the server must not start on this database, if it is the
/// target of a campaign reset (`deploy/server/reset_campaign.sh`) that did
/// not finish: the script writes a `reset_state` row before the schema and
/// sets its `completed_at` only after the copy and every check passed. An
/// aborted reset leaves a complete schema without the accounts; a server on
/// it would treat every player as new.
pub async fn unfinished_reset(conn: &mut sqlx::PgConnection) -> Result<Option<String>, sqlx::Error> {
    let marked: bool = sqlx::query_scalar("SELECT to_regclass('public.reset_state') IS NOT NULL").fetch_one(&mut *conn).await?;
    if !marked {
        return Ok(None);
    }
    let open: Option<(String, String)> = sqlx::query_as(
        "SELECT current_database()::text, started_at::text FROM public.reset_state
         WHERE completed_at IS NULL ORDER BY started_at LIMIT 1",
    )
    .fetch_optional(&mut *conn)
    .await?;
    Ok(open.map(|(db, at)| {
        format!("database {db} is the target of a campaign reset started {at} that did not finish: drop it and run reset_campaign.sh again")
    }))
}

/// Opens the core pool: the same server, database and login as `campaign`,
/// with `search_path` set to the core schema only.
pub async fn connect_core(campaign: &PgPool) -> Result<PgPool, sqlx::Error> {
    let options = (*campaign.connect_options())
        .clone()
        .options([("search_path", CORE_SCHEMA)]);
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(CORE_POOL_MAX)
        .connect_with(options)
        .await
}

impl CampaignCore for SbCampaignCore {
    async fn resolve_identity(
        &self,
        provider: Provider,
        external_id: &str,
        verified_by: VerifiedBy,
        source: &str,
    ) -> Result<ResolvedIdentity, IdentityError> {
        identity::resolve_identity(&self.core, provider, external_id, verified_by, source).await
    }

    async fn open_session(&self, client: &mut Client, resolved: &ResolvedIdentity) -> Result<bool, ClientError> {
        identity::open_session(&self.pool, &self.core, client, resolved).await
    }

    // War
    async fn turn_days(&self, client: &mut Client) -> CommandResult {
        command::turn_days(client).await
    }
    async fn campaign_period(&self, client: &mut Client) -> CommandResult {
        command::campaign_period(client).await
    }
    async fn war_tide(&self, client: &mut Client, round: u16, turn: u16, map: u8) -> CommandResult {
        command::war_tide(client, round, turn, map).await
    }
    async fn war_influence(&self, client: &mut Client, round: u16, turn: u16) -> CommandResult {
        command::war_influence(client, round, turn).await
    }
    async fn round_points(&self, client: &mut Client, round: u16) -> CommandResult {
        let mut tx = command::round_points(client, round).await?;
        // W820 K02: the game adds the bonus once per round (Pilot+0x14).
        // Nachtrag 3 M3: only the round just closed, once per pilot; any other
        // round is answered with 0 points (status 0: the game stores the
        // round as claimed and adds nothing).
        if let crate::command::tx::TxCommand::RoundPoints { status: 0, points, .. } = &mut tx
            && !checks::credit_round_bonus(&self.pool, checks::config(), client.xuid, round as i16, i64::from(*points)).await?
        {
            *points = 0;
        }
        Ok(tx)
    }

    // Missions
    async fn analyze(&self, client: &mut Client, data: [u32; 10]) -> CommandResult {
        command::analyze(client, data).await
    }
    async fn report_user_points(
        &self,
        client: &mut Client,
        round: u16,
        turn: u16,
        map: u8,
        points: [u32; 10],
    ) -> CommandResult {
        command::add_user_point(client, round, turn, map, points).await
    }
    async fn report_mission_points(
        &self,
        client: &mut Client,
        round: u16,
        turn: u16,
        map: u8,
        points: u32,
        faction: Faction,
    ) -> CommandResult {
        command::add_mission_point(client, round, turn, map, points, faction).await
    }

    // Messages
    async fn free_message(&self, client: &mut Client, language: Language) -> CommandResult {
        command::free_message(client, language).await
    }
    async fn fixed_message(&self, client: &mut Client) -> CommandResult {
        command::fixed_message(client).await
    }
    async fn message_count(&self, client: &mut Client) -> CommandResult {
        command::message_count(client).await
    }
    async fn message_post(&self, client: &mut Client) -> CommandResult {
        command::message_post(client).await
    }

    // Pilot
    async fn get_pilot(&self, client: &mut Client) -> CommandResult {
        command::get_user_info(client).await
    }
    async fn create_pilot(
        &self,
        client: &mut Client,
        pilot_name: String,
        xlive_name: String,
        faction: Faction,
        pilot_data: PilotData,
    ) -> CommandResult {
        // W820 K02: a new pilot starts with the start value.
        let pilot_data = checks::check_new_pilot(&self.pool, checks::config(), client.xuid, pilot_data).await?;
        // W924 (K22): a new pilot has no items.
        let pilot_data = items::check_new_pilot(&self.pool, &checks::config().items, client.xuid, faction, pilot_data).await?;
        command::new_user_info(client, pilot_name, xlive_name, faction, pilot_data).await
    }
    async fn update_pilot(&self, client: &mut Client, pilot_data: PilotData) -> CommandResult {
        let tx = command::set_user_info(client, pilot_data).await?;
        // W820 K02: supply points against the account (corrects the stored record).
        checks::check_save(&self.pool, checks::config(), client.xuid, &pilot_data, chrono::Utc::now()).await?;
        // W924 (K22): item counters against the item account.
        items::check_save(&self.pool, &checks::config().items, client.xuid, &pilot_data, chrono::Utc::now()).await?;
        Ok(tx)
    }
    async fn delete_pilot(&self, client: &mut Client) -> CommandResult {
        // W924 (K22): a deleted pilot's items are gone (death, decision
        // §7.4), in the deletion's transaction (command::del_user_info).
        command::del_user_info(client).await
    }
    async fn set_faction(&self, client: &mut Client, faction: Faction) -> CommandResult {
        command::set_user_faction(client, faction).await
    }

    // Garage
    async fn list_vts(&self, client: &mut Client) -> CommandResult {
        command::vt_owned(client).await
    }
    async fn add_vts(&self, client: &mut Client, vt_list: VTIDList) -> CommandResult {
        // W820 K02 + W821 K06/K07 (W829): catalog, campaign rules, price;
        // a refusal is status 2, never a sign-out.
        let mut conn = self.pool.acquire().await?;
        checks::add_vts(&mut conn, checks::config(), client, vt_list, chrono::Utc::now()).await
    }
    async fn remove_vts(&self, client: &mut Client, vt_list: VTEntryList) -> CommandResult {
        command::vt_del(client, vt_list).await
    }
    async fn capture_vts(&self, client: &mut Client, pilot_name: String, vt_list: VTEntryList) -> CommandResult {
        // W820 K02: only enemy VTs of the same battle; W959: never a VT
        // without a garage row (bots), of the own side or in a hangar. Check
        // and capture share one transaction: the rows checked stay locked
        // until the capture moved them.
        let mut tx = self.pool.begin().await?;
        let vt_list = checks::check_capture_in(&mut tx, checks::config(), client.xuid, client.faction, vt_list, chrono::Utc::now()).await?;
        let answer = command::vt_capture_in(&mut tx, client, pilot_name, vt_list).await?;
        tx.commit().await?;
        Ok(answer)
    }
    async fn sortie_vts(&self, client: &mut Client, vt_list: VTEntryList) -> CommandResult {
        command::vt_sortie(client, vt_list).await
    }
    async fn return_vts(&self, client: &mut Client, vt_list: VTEntryList) -> CommandResult {
        command::vt_return(client, vt_list).await
    }

    // Shop
    async fn list_shop(&self, client: &mut Client) -> CommandResult {
        command::shop_list(client).await
    }
    async fn vt_potential_cost(&self, client: &mut Client) -> CommandResult {
        command::vt_potential_cost(client).await
    }

    // Leaderboard
    async fn rank_values(
        &self,
        client: &mut Client,
        round: u16,
        turn: u16,
        faction: Faction,
        category: RankCategory,
        start: u32,
        count: u16,
    ) -> CommandResult {
        command::rank_values(client, round, turn, faction, category, start, count).await
    }
    async fn rank_count_global(
        &self,
        client: &mut Client,
        round: u16,
        turn: u16,
        category: RankCategory,
    ) -> CommandResult {
        command::rank_count_global(client, round, turn, category).await
    }
    async fn rank_count_faction(
        &self,
        client: &mut Client,
        round: u16,
        turn: u16,
        category: RankCategory,
        faction: Faction,
    ) -> CommandResult {
        command::rank_count_faction(client, round, turn, category, faction).await
    }
    async fn rank_count_categories(&self, client: &mut Client, round: u16, turn: u16) -> CommandResult {
        command::rank_count_categories(client, round, turn).await
    }

    // Awards
    async fn award_available(&self, client: &mut Client) -> CommandResult {
        command::award_available(client).await
    }
    async fn award_points(&self, client: &mut Client, is_turn: bool) -> CommandResult {
        command::award_points(client, is_turn).await
    }
    async fn award_ranks(&self, client: &mut Client, round: u16, turn: u16, faction: Faction) -> CommandResult {
        command::award_ranks(client, round, turn, faction).await
    }
    async fn claim_award(
        &self,
        client: &mut Client,
        round: u16,
        turn: u16,
        vt_list: VTIDList,
        pilot_data: PilotData,
    ) -> CommandResult {
        let categories = checks::award_categories(&self.pool, client.xuid, round as i16, turn as i16).await?;
        // Nachtrag 3: the floor the game gave a pilot without any VT at the
        // HQ, before the award VTs are in his garage.
        checks::raise_to_floor(&self.pool, checks::config(), client.xuid).await?;
        let tx = command::award_claim(client, round, turn, vt_list, pilot_data).await?;
        // W820 K02: credit the award, then check the stored record.
        if let crate::command::tx::TxCommand::AwardClaim { status: 0, .. } = &tx {
            checks::credit_award(&self.pool, checks::config(), client.xuid, categories, turn != 0).await?;
            checks::check_save(&self.pool, checks::config(), client.xuid, &pilot_data, chrono::Utc::now()).await?;
            items::check_save(&self.pool, &checks::config().items, client.xuid, &pilot_data, chrono::Utc::now()).await?;
        }
        Ok(tx)
    }

    // Trading
    async fn create_trade_token(&self, client: &mut Client, pilot_name: String) -> CommandResult {
        command::trade_token(client, pilot_name).await
    }
    async fn trade_pilot(
        &self,
        client: &mut Client,
        pilot_name: String,
        token: u32,
        pilot_data: PilotData,
        vt_part: Option<bool>,
    ) -> CommandResult {
        command::trade_user_info(client, pilot_name, token, pilot_data, vt_part).await
    }
    async fn trade_vts(
        &self,
        client: &mut Client,
        token: u32,
        pilot_name: String,
        rx_vt_list: VTEntryList,
        tx_vt_list: VTEntryList,
    ) -> CommandResult {
        command::trade_vt(client, token, pilot_name, rx_vt_list, tx_vt_list).await
    }
}
