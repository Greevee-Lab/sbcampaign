// SPDX-License-Identifier: AGPL-3.0-only
//! W820 K02: the server checks what has value in the campaign (#207,
//! Konzept §3.4, §7): supply points, purchases and captured VTs.
//!
//! Configuration `[server_checks]` (all off by default, so a running season
//! is not changed; the campaign release switches them on):
//!
//! ```toml
//! [server_checks]
//! paired_results = true   # K01: war points only for scored battles (battle.rs)
//! jar_war_points = true   # K03: accept JAR war point reports (needs paired_results)
//! mode = "observe"        # K02: "off" | "observe" (audit only) | "enforce"
//! # W919: the mode per check, `mode` is the default of the ones not named.
//! modes = { start_sp = "enforce", save = "enforce", purchase = "enforce" }
//! pay_margin_pct = 0      # K02: headroom on the computed mission pay (calibration)
//! pay_margin_abs = 0
//! # VT value (eng_data +0xA0) and generation (1..3) per VT type. Game data:
//! # kept in the server configuration, not in the repository.
//! vt = { "0" = [10, 1], "3" = [90, 3] }
//! ```
//!
//! **Supply point account** (`sp_account`): the server keeps an upper
//! bound of each pilot's supply points (`Pilot+0x464`, u32 LE): start value,
//! plus the highest mission pay the game can have paid for each battle,
//! plus awards and the round-end bonus, minus purchases, never below the
//! game's minimum of 5 000 while the pilot has no VT on his side ([`floor`],
//! W919 K1). Every account starts with the start value ([`start_value`]:
//! 5 000 with an empty garage on the side, else 0), also one the server
//! first sees at a save or a purchase (W919 S1, M1: a pilot that skipped
//! NewUserInfo). The game computes the pay itself and saves the
//! pilot (0x5024) before it reports the battle (0x5026); a save while a
//! battle of the pilot is not settled yet waits for the settlement. A
//! stored value above the bound is corrected to the bound and audited
//! (`enforce`) or only audited (`observe`, rollout step 1 of #207).
//!
//! **Purchases**: the VT must be in the shop catalog of the pilot's side and
//! released for the current turn; [`purchase_rules`] (release and purchase
//! limits, W821) must allow it; the price must be covered.
//!
//! **Captures**: only enemy VTs that were sortied in the same battle (a
//! sortie of the owner within the window of the capturer's own sortie,
//! `battle_vt`), lost there, and not captured yet. W959: in every mode but
//! `off` nothing for a captor without a side or without a sortie of his own
//! in the window ([`capture_captor`]), never a VT without a garage row
//! (bots), of the own side or in a hangar ([`capture_hard`]); the window
//! follows `modes.capture`.
//!
//! **Modes per check** (W919, [`Check`]): `start_sp` (supply points of a new
//! pilot), `save` (a stored pilot record against the account; the mission
//! pay, awards, round bonus and trades only raise or move the account, they
//! act through this check), `purchase` (catalog, rules, price against the
//! account) and `capture`. The account itself ([`Modes::account`]) is kept
//! while one of `start_sp`, `save`, `purchase` is not `off`; a check in `off`
//! then neither audits nor corrects nor refuses.

use super::audit::{Audit, SERVER_CHECKS};
use super::battle::SettledPilot;
// Nachtrag 3 S1: every change of a pilot's account runs under his lock until
// the end of the transaction, the same lock as his hangar (purchase,
// capture, trade), so check, purchase and booking cannot interleave with a
// second session.
use super::hangar::{lock_pilot, lock_pilots};
use super::economy::{self, SteelboundRules};
use crate::client::{Client, Faction};
use crate::command::{VTEntry, VTEntryList, VTIDList, tx::TxCommand};
use crate::core_api::CommandResult;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use std::sync::OnceLock;
use uuid::Uuid;

/// Supply points of a new pilot (game code, KONZEPT_KAMPAGNE_VERLAUF §4.6a).
pub const START_SP: i64 = 5_000;
/// The game raises supply points below this, only while the pilot has no VT
/// (game code `0x117EA0`/`0x117F36`, see [`floor`]).
pub const FLOOR_SP: i64 = 5_000;
/// Offset of the supply points in the pilot record.
pub const SP_OFFSET: usize = 0x464;
/// The game caps supply points here (`0xEEB20`).
pub const SP_CAP: i64 = 999_999_999;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Off,
    Observe,
    Enforce,
}

impl Mode {
    pub(super) fn parse(v: &toml::Value, name: &str) -> Result<Mode, String> {
        match v.as_str() {
            Some("off") => Ok(Mode::Off),
            Some("observe") => Ok(Mode::Observe),
            Some("enforce") => Ok(Mode::Enforce),
            _ => Err(format!("server_checks.{name} must be \"off\", \"observe\" or \"enforce\"")),
        }
    }

    /// `outcome` of an audit row.
    pub(super) fn outcome(self) -> &'static str {
        match self {
            Mode::Enforce => "enforce",
            _ => "observe",
        }
    }
}

/// W919: the checks with a mode of their own (`[server_checks] modes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// Supply points of a new pilot ([`check_new_pilot`]).
    StartSp,
    /// A stored pilot record against the account ([`check_save`], the
    /// earlier saves of [`credit_battle`]); also the audit rows of the pay
    /// and trade bookings.
    Save,
    /// VtAdd ([`check_purchase_in`]).
    Purchase,
    /// VtCapture ([`check_capture`]).
    Capture,
}

impl Check {
    pub const ALL: [Check; 4] = [Check::StartSp, Check::Save, Check::Purchase, Check::Capture];

    pub fn key(self) -> &'static str {
        match self {
            Check::StartSp => "start_sp",
            Check::Save => "save",
            Check::Purchase => "purchase",
            Check::Capture => "capture",
        }
    }
}

/// W919: the mode of each check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modes {
    pub start_sp: Mode,
    pub save: Mode,
    pub purchase: Mode,
    pub capture: Mode,
}

impl Modes {
    /// Every check in the same mode.
    pub const fn all(m: Mode) -> Self {
        Modes { start_sp: m, save: m, purchase: m, capture: m }
    }

    #[cfg(test)]
    pub fn of(&self, c: Check) -> Mode {
        match c {
            Check::StartSp => self.start_sp,
            Check::Save => self.save,
            Check::Purchase => self.purchase,
            Check::Capture => self.capture,
        }
    }

    fn set(&mut self, c: Check, m: Mode) {
        match c {
            Check::StartSp => self.start_sp = m,
            Check::Save => self.save = m,
            Check::Purchase => self.purchase = m,
            Check::Capture => self.capture = m,
        }
    }

    /// The supply point account is kept (bound, credits, purchases): one of
    /// the checks that read it is on.
    pub fn account(&self) -> bool {
        [self.start_sp, self.save, self.purchase].iter().any(|&m| m != Mode::Off)
    }
}

/// Keys of `[server_checks]` (W919: any other key stops the start).
const KEYS: [&str; 7] = ["paired_results", "jar_war_points", "mode", "modes", "pay_margin_pct", "pay_margin_abs", "vt"];

#[derive(Debug, Clone, Default)]
pub struct ServerChecks {
    pub paired_results: bool,
    pub jar_war_points: bool,
    /// W919: the mode per check (was one `mode` for all).
    pub modes: Modes,
    pub pay_margin_pct: i64,
    pub pay_margin_abs: i64,
    /// VT type -> (value, generation).
    pub vt: HashMap<i16, (i64, i64)>,
    /// W829: copy of `[campaign] steelbound_rules`. With it the purchase check
    /// asks the campaign rules ([`purchase_rules`], Capcom prices), a scored
    /// battle is marked for the Elo update (battle.rs) and VtAdd buys through
    /// `economy::buy`.
    pub rules: SteelboundRules,
    /// W835 (K17): how bot results count (`[campaign] bot_*`).
    pub bots: super::bot_result::BotRules,
    /// W924 (K22): `[item_drops]`, the server's item roll and item check.
    pub items: super::items::ItemDrops,
}

impl ServerChecks {
    pub fn from_toml(root: &toml::Table) -> Result<Self, String> {
        let mut c = ServerChecks::default();
        if let Some(campaign) = root.get("campaign").and_then(|v| v.as_table()) {
            c.rules = super::economy::parse_rules(campaign);
            c.bots = super::bot_result::BotRules::from_campaign(campaign)?;
        }
        c.items = super::items::ItemDrops::from_toml(root)?;
        let Some(t) = root.get("server_checks") else { return c.paired_for_the_rules() };
        let t = t.as_table().ok_or("server_checks: not a table")?;
        if let Some(k) = t.keys().find(|k| !KEYS.contains(&k.as_str())) {
            return Err(format!("server_checks: unknown key {k:?}"));
        }
        let flag = |name: &str| -> Result<bool, String> {
            match t.get(name) {
                None => Ok(false),
                Some(v) => v.as_bool().ok_or_else(|| format!("server_checks.{name} must be true or false")),
            }
        };
        let int = |name: &str| -> Result<i64, String> {
            match t.get(name) {
                None => Ok(0),
                Some(v) => v
                    .as_integer()
                    .filter(|i| (0..=1_000_000).contains(i))
                    .ok_or_else(|| format!("server_checks.{name} must be an integer 0..1000000")),
            }
        };
        c.paired_results = flag("paired_results")?;
        c.jar_war_points = flag("jar_war_points")?;
        if c.jar_war_points && !c.paired_results {
            return Err("server_checks.jar_war_points needs paired_results (the side of a JAR pilot comes from the pairing)".into());
        }
        let default = match t.get("mode") {
            None => Mode::Off,
            Some(v) => Mode::parse(v, "mode")?,
        };
        c.modes = Modes::all(default);
        if let Some(m) = t.get("modes") {
            let m = m.as_table().ok_or("server_checks.modes: not a table")?;
            for (k, v) in m {
                let check = Check::ALL
                    .into_iter()
                    .find(|c| c.key() == k)
                    .ok_or_else(|| format!("server_checks.modes: unknown check {k:?} (start_sp, save, purchase, capture)"))?;
                c.modes.set(check, Mode::parse(v, &format!("modes.{k}"))?);
            }
        }
        c.pay_margin_pct = int("pay_margin_pct")?;
        c.pay_margin_abs = int("pay_margin_abs")?;
        if let Some(vt) = t.get("vt") {
            let vt = vt.as_table().ok_or("server_checks.vt: not a table")?;
            for (k, v) in vt {
                let ty: i16 = k.parse().map_err(|_| format!("server_checks.vt: bad VT type {k:?}"))?;
                let pair = v.as_array().filter(|a| a.len() == 2).and_then(|a| Some((a[0].as_integer()?, a[1].as_integer()?)));
                match pair {
                    Some((value, generation)) if (1..=1000).contains(&value) && (1..=3).contains(&generation) => {
                        c.vt.insert(ty, (value, generation));
                    }
                    _ => return Err(format!("server_checks.vt.{k} must be [value 1..1000, generation 1..3]")),
                }
            }
        }
        c.paired_for_the_rules()
    }

    /// W865 (open point of W862): `[campaign] steelbound_rules` only together
    /// with `[server_checks] paired_results = true`. Without the pairing a war
    /// point report goes straight to `command::add_mission_point` and into the
    /// war tide, past the turn lock of the war step (`battle::lock_turn_for_war`)
    /// and the checks of the settlement (own win, 60 per side and battle, maps
    /// of the turn); the open war of the campaign rules then counts reports
    /// nobody checked. A configuration with the rules but without the pairing
    /// stops the start.
    fn paired_for_the_rules(self) -> Result<Self, String> {
        if self.rules.enabled && !self.paired_results {
            return Err("campaign.steelbound_rules needs server_checks.paired_results = true (war points only through the settlement of a paired battle, W865)".into());
        }
        Ok(self)
    }

    /// The gateway accepts JAR war point reports (K03).
    pub fn accept_jar_war_points(&self) -> bool {
        self.paired_results && self.jar_war_points
    }
}

static CHECKS: OnceLock<ServerChecks> = OnceLock::new();

/// Read `[server_checks]` once at start.
pub fn init(root: &toml::Table) -> Result<(), String> {
    let c = ServerChecks::from_toml(root)?;
    let _ = CHECKS.set(c);
    Ok(())
}

/// The configuration (all off when [`init`] was not called).
pub fn config() -> &'static ServerChecks {
    CHECKS.get_or_init(ServerChecks::default)
}

// ---- Mission pay (pure) ------------------------------------------------------

/// Largest supply point bonus of an item in percent (item table `0x2860A8`,
/// type 6, index 15/16/17 = 110/130/150 %, RE W848 §2 item 7).
pub const ITEM_SP_PCT_MAX: i64 = 150;

/// W865: opponents of one side at most (LoC: player places 0..9, at most 5
/// against 5; Steelbound KONZEPT_LOC_BOTS).
pub const OPPONENTS_MAX: i64 = 5;

/// W865: shortest life of an opponent the server cannot see (no report):
/// one VT from its start to its destruction. The game names no shortest
/// time; 30 s is below any start sequence plus the way to an enemy (an
/// assumption on the safe side, RE_LOHN_PUNKTE.md §4.3).
pub const LIFE_SECS_MIN: i64 = 30;

/// W865: longest battle the server takes for a pilot without a known
/// sortie time: the window in which a sortie belongs to a report
/// (`SORTIE_WINDOW_MINUTES`, 120 min).
pub const FOUGHT_SECS_MAX: i64 = crate::core_api::gateway::SORTIE_WINDOW_MINUTES as i64 * 60;

/// W865 (open point of W862): the most kills a pilot can have made in a
/// battle. A kill destroys one VT of an opponent (RE W848 §2 item 4), so the
/// kills are at most the lives the opponents lost while the pilot fought:
/// - an opponent loses at most the VTs it took into the battle (its lives: a
///   human's sortied VTs, at least his reported losses; a bot of the counted
///   result its losses + 1; RE W848 §4.2);
/// - and at most one VT per [`LIFE_SECS_MIN`] of the pilot's time from his
///   sortie to his report, plus the one it started with (the reported losses
///   of a human or a bot cannot lift the bound beyond the time);
/// - every opponent place without a report ([`SettledPilot::unseen_opponents`]:
///   none in a planned battle whose humans all reported; without a plan the
///   free places of the other side, the server knows no lobby) counts with
///   the lives by time.
///
/// Time unknown (no sortie): [`FOUGHT_SECS_MAX`]. Before, the pilot's own
/// report counted up to `max_user_stat` (100 000).
pub fn kills_max(p: &SettledPilot) -> i64 {
    let by_time = lives_by_time(p);
    let known: i64 = p.enemies.iter().map(|e| e.lives.max(1).min(by_time)).sum();
    known + p.unseen_opponents.max(0) * by_time
}

/// W865: the most VTs one opponent can have lost while the pilot fought:
/// the one it started with plus one per [`LIFE_SECS_MIN`] of the pilot's
/// time from his sortie to his report ([`FOUGHT_SECS_MAX`] when unknown).
pub fn lives_by_time(p: &SettledPilot) -> i64 {
    1 + p.fought_secs.unwrap_or(FOUGHT_SECS_MAX).clamp(0, FOUGHT_SECS_MAX) / LIFE_SECS_MIN
}

/// Highest mission pay the game can have credited for one battle, or None
/// when it cannot be bounded: no opponent known (an unpaired battle, bots
/// without a counted result), an opponent's VTs unknown, the own VT
/// unknown, a VT value missing.
///
/// Game formula (RE W848 §2, `FUN_000F3AC0`, `FUN_000FED60`), per pilot:
/// 5 000 base + 3 000 for a win (1 000 otherwise) + base captures × 500
/// (win) or × 100 + per kill ⌊V_enemy² × k / V_own⌋ × g + the **damage
/// share** Σ_j ⌊V_j² × k / V_own × D_j / LP_j⌋ × g_j, then the **item
/// bonus** ⌊T × p / 100⌋ (p ≤ [`ITEM_SP_PCT_MAX`]), at least 5 000; k = 50
/// (win) or 10, g = 1 + generation gap when the enemy is of a higher
/// generation. Bound (W849, W848 §4.2): every kill counts with the most
/// valuable enemy VT B of the battle; the damage share is at most
/// ⌈V_j² × k / V_own⌉ × g_j per life of opponent j (damage per life is at
/// most its life points), plus one more per opponent for the 500 of the
/// special weapon case: B' × (lives of the opponents + opponents); the item
/// bonus with the largest item. The deduction for damage to own objects
/// only lowers the pay. W865: the kills count at most [`kills_max`], the lives
/// of an opponent at most [`lives_by_time`].
pub fn mission_pay_max(c: &ServerChecks, p: &SettledPilot) -> Option<i64> {
    let st = |i: usize| p.points.get(i).copied().unwrap_or(0).max(0);
    let won = p.won.unwrap_or(false);
    let kills = st(2).min(kills_max(p));
    let base_caps = st(7);
    let mut t = 5_000 + if won { 3_000 } else { 1_000 } + base_caps * if won { 500 } else { 100 };
    if p.enemies.is_empty() {
        return None;
    }
    let (own_v, own_g) = *c.vt.get(&p.own_vt?)?;
    if own_v <= 0 {
        return None;
    }
    let k = if won { 50 } else { 10 };
    let (mut per_kill, mut per_life, mut lives) = (0i64, 0i64, 0i64);
    for e in &p.enemies {
        if e.vts.is_empty() {
            return None;
        }
        for t in &e.vts {
            let (v, g) = *c.vt.get(t)?;
            let gap = if g > own_g { 1 + g - own_g } else { 1 };
            per_kill = per_kill.max(v * v * k / own_v * gap);
            per_life = per_life.max((v * v * k + own_v - 1) / own_v * gap);
        }
        lives += e.lives.max(1).min(lives_by_time(p));
    }
    t += kills * per_kill + per_life * (lives + p.enemies.len() as i64);
    let pay = (t * ITEM_SP_PCT_MAX / 100).max(FLOOR_SP);
    Some(pay + pay * c.pay_margin_pct / 100 + c.pay_margin_abs)
}

/// W862: bound of the mission pay when [`mission_pay_max`] cannot bound it
/// (no opponent known, an opponent's VTs unknown, the own VT unknown, a VT
/// value missing). Only the posts that need no opponent: base pay 5 000 +
/// 3 000 for a win (1 000 otherwise), with the largest item (150 %), at
/// least 5 000, plus the configured margins: 12 000 for a reported win,
/// 9 000 otherwise (RE W848 §2 items 1, 2, 7, 10). Kills, damage share and
/// base captures are left out: their size is the pilot's own report (up to
/// `max_user_stat`) and the opponent values, which the server does not know
/// here, so any bound with them would be set by the pilot (the reason for
/// the former `SP_CAP`). An honest pilot loses at most that part of one
/// unpaired battle; in `enforce` his next save above the bound is
/// corrected (audit `sp_over_bound`), `pay_margin_abs` can widen it.
pub fn mission_pay_unknown_max(c: &ServerChecks, p: &SettledPilot) -> i64 {
    pay_without_opponent(c, p.won.unwrap_or(false))
}

fn pay_without_opponent(c: &ServerChecks, won: bool) -> i64 {
    let t = 5_000 + if won { 3_000 } else { 1_000 };
    let pay = (t * ITEM_SP_PCT_MAX / 100).max(FLOOR_SP);
    pay + pay * c.pay_margin_pct / 100 + c.pay_margin_abs
}

/// Nachtrag 3 S2: what a purchase may count on from a battle that is not
/// settled yet: the pay that needs no opponent, for a win
/// ([`mission_pay_unknown_max`]). Never the value the client saved (an open
/// battle is a sortie the pilot can start himself).
pub fn open_battle_pay_max(c: &ServerChecks) -> i64 {
    pay_without_opponent(c, true)
}

/// Supply points in a pilot record.
pub fn sp_of(pilot: &[u8]) -> Option<i64> {
    let b = pilot.get(SP_OFFSET..SP_OFFSET + 4)?;
    Some(i64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
}

/// Set the supply points in a pilot record.
pub fn set_sp(pilot: &mut [u8], sp: i64) {
    let v = sp.clamp(0, SP_CAP) as u32;
    if let Some(b) = pilot.get_mut(SP_OFFSET..SP_OFFSET + 4) {
        b.copy_from_slice(&v.to_le_bytes());
    }
}

// ---- Campaign rules (W821) ---------------------------------------------------

/// Release (Freigabe) and purchase limits (Kaufgrenzen) of the campaign
/// rules (Konzept §1, §3.2, §4), W829: the decision of
/// `economy::authorize_purchase` without booking (`economy::preview_purchase`).
/// The purchase itself (`economy::buy`) decides again and books in the
/// transaction of the garage rows, so a refused VT is never handed out, also
/// in `observe`; this check only audits the refusals and prices what will be
/// handed out.
pub async fn purchase_rules(
    conn: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    vts: &[u16],
) -> Result<economy::PurchaseCheck, sqlx::Error> {
    economy::preview_purchase(conn, player, faction, vts).await
}

/// Audit code of a refusal by the campaign rules.
pub fn refusal_code(r: economy::Refusal) -> &'static str {
    match r {
        economy::Refusal::NotInCatalog => "not_in_catalog",
        economy::Refusal::Prize => "round_prize",
        economy::Refusal::NotReleased => "not_released",
        economy::Refusal::Limit => "limit",
        economy::Refusal::NoVoucher => "no_voucher",
        economy::Refusal::Hangar => "hangar",
        economy::Refusal::Slots => "garage_full",
    }
}

/// Price of VTs in supply points: Capcom prices under the campaign rules,
/// otherwise the shop's cost (the game charges ShopList cost x 100).
pub async fn price_of(conn: &mut PgConnection, rules: SteelboundRules, faction: Faction, vts: &[u16]) -> Result<i64, sqlx::Error> {
    if rules.enabled {
        return economy::capcom_price(conn, vts).await;
    }
    let mut price = 0;
    for &t in vts {
        let cost: Option<i32> = sqlx::query_scalar("SELECT cost FROM shop WHERE \"type\" = $1 AND faction::text = $2")
            .bind(t as i16)
            .bind(faction_text(faction))
            .fetch_optional(&mut *conn)
            .await?;
        price += i64::from(cost.unwrap_or(0)) * SHOP_COST_UNIT;
    }
    Ok(price)
}

/// The game charges ShopList cost x 100 supply points (`shop.cost`).
pub const SHOP_COST_UNIT: i64 = 100;

// ---- Database ------------------------------------------------------------------

/// Audit row of a check in `mode` (W919: the mode of that check; none in
/// `off`, the account is then only kept for the other checks).
pub(super) async fn audit(conn: &mut PgConnection, mode: Mode, action: &str, player: Uuid, detail: String) -> Result<(), sqlx::Error> {
    if mode == Mode::Off {
        return Ok(());
    }
    Audit::new(SERVER_CHECKS, action, detail).player(player).outcome(mode.outcome()).write(conn).await
}

/// Nachtrag 3 K2: [`audit`] for checks a client can repeat at will (a
/// refused purchase, NewUserInfo again, a round bonus): at most one row per
/// pilot, action, outcome and `reason` in the current turn (since the end of
/// the last turn that has ended, `settings.period`). Nachtrag 4: the key holds no value
/// from the client (`detail` = `reason` and the values of the first case
/// only), so changing values do not write new rows. Runs under the pilot's
/// lock ([`lock_pilot`]).
pub(super) async fn audit_once(conn: &mut PgConnection, mode: Mode, action: &str, player: Uuid, reason: &str, values: String) -> Result<(), sqlx::Error> {
    if mode == Mode::Off {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO audit_log (source, action, player_id, detail, outcome)
         SELECT 'server-checks', $1, $2, $3 || ' ' || $5, $4
         WHERE NOT EXISTS (
             SELECT 1 FROM audit_log WHERE source = 'server-checks' AND player_id = $2 AND action = $1
             AND split_part(detail, ' ', 1) = $3 AND outcome = $4
             AND at > coalesce((SELECT max(\"period\") FROM settings WHERE \"period\" <= now()), '-infinity'))",
    )
    .bind(action)
    .bind(player)
    .bind(reason)
    .bind(mode.outcome())
    .bind(values)
    .execute(&mut *conn)
    .await?;
    Ok(())
}


#[derive(sqlx::FromRow, Debug, Clone)]
struct Account {
    bound: i64,
    pending_reported: Option<i64>,
    pending_spent: i64,
    bonus_round: Option<i16>,
    /// W862: the strongest earlier unchecked save of the same pending period
    /// (a later save replaced it as `pending_reported`), with the purchases
    /// since it; compared with the bound together with the newest one.
    pending_peak: Option<i64>,
    pending_peak_spent: i64,
}

impl Account {
    fn new(bound: i64) -> Self {
        Account { bound, pending_reported: None, pending_spent: 0, bonus_round: None, pending_peak: None, pending_peak_spent: 0 }
    }
}

async fn account(conn: &mut PgConnection, player: Uuid) -> Result<Option<Account>, sqlx::Error> {
    sqlx::query_as(
        "SELECT bound, pending_reported, pending_spent, bonus_round, pending_peak, pending_peak_spent
         FROM sp_account WHERE player_id = $1 FOR UPDATE",
    )
        .bind(player)
        .fetch_optional(&mut *conn)
        .await
}

/// The account, opened with `base` when missing (`INSERT … ON CONFLICT DO
/// NOTHING`, then the row `FOR UPDATE`); `true` when it was opened here.
async fn open_account(conn: &mut PgConnection, player: Uuid, base: i64) -> Result<(Account, bool), sqlx::Error> {
    let opened: Option<bool> =
        sqlx::query_scalar("INSERT INTO sp_account (player_id, bound) VALUES ($1, $2) ON CONFLICT (player_id) DO NOTHING RETURNING true")
            .bind(player)
            .bind(base)
            .fetch_optional(&mut *conn)
            .await?;
    let a = account(conn, player).await?.ok_or(sqlx::Error::RowNotFound)?;
    Ok((a, opened.is_some()))
}

/// Store the account. The bound is not raised to 0 (S1): a purchase over it
/// in `observe` leaves a debt the next saves are compared with.
async fn store(conn: &mut PgConnection, player: Uuid, a: &Account) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO sp_account (player_id, bound, pending_reported, pending_spent, bonus_round, pending_peak, pending_peak_spent)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (player_id) DO UPDATE SET bound = excluded.bound, pending_reported = excluded.pending_reported,
             pending_spent = excluded.pending_spent, bonus_round = excluded.bonus_round,
             pending_peak = excluded.pending_peak, pending_peak_spent = excluded.pending_peak_spent, updated_at = now()",
    )
    .bind(player)
    .bind(a.bound.min(SP_CAP))
    .bind(a.pending_reported)
    .bind(a.pending_spent)
    .bind(a.bonus_round)
    .bind(a.pending_peak)
    .bind(a.pending_peak_spent)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The pilot has a battle the server has not settled yet: a result in an
/// open battle, or a sortie without result within the sortie window: a
/// recorded one (`battle_vt`, owned VTs) or, W919 Nachtrag 3, any VtSortie
/// the gateway saw (`sp_account.sortie_at`) without a result after it.
pub(super) async fn battle_pending(conn: &mut PgConnection, player: Uuid, now: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM gateway_result g JOIN battle b ON b.battle_id = g.battle_id
                        WHERE g.player_id = $1 AND b.settled_at IS NULL)
             OR EXISTS (SELECT 1 FROM battle_vt v WHERE v.player_id = $1 AND v.result_id IS NULL
                        AND v.sortied_at > $2 - make_interval(mins => $3) AND v.sortied_at <= $2)
             OR EXISTS (SELECT 1 FROM sp_account a WHERE a.player_id = $1
                        AND a.sortie_at > $2 - make_interval(mins => $3) AND a.sortie_at <= $2
                        AND NOT EXISTS (SELECT 1 FROM gateway_result g WHERE g.player_id = $1 AND g.at >= a.sortie_at))",
    )
    .bind(player)
    .bind(now)
    .bind(crate::core_api::gateway::SORTIE_WINDOW_MINUTES)
    .fetch_one(&mut *conn)
    .await
}

/// W919 K1: the minimum the game can have raised the pilot's supply points
/// to. The game does that only while the pilot has no VT: on entering the
/// HQ (`0x117EA0`) it sets supply points below 5 000 to 5 000 when the value
/// of his garage (`0x127A10`, the VT slots of the pilot record) is 0
/// (`0x117F36`), not on a purchase. So [`FLOOR_SP`] when the pilot has no VT,
/// otherwise 0.
///
/// Nachtrag 3 M1: over **all** sides of the pilot (one pilot, one account).
/// The game only sees the garage of the side it is on, so a changed client
/// (or DelUserInfo + NewUserInfo on an empty side) would get 5 000 on every
/// empty side and carry them back to the side with the VTs. Consequence for
/// an honest defector: whoever moves to a side where he has no VT while he
/// still owns VTs on another side does not get the game's 5 000 there; the
/// server keeps his real supply points (a save above them is corrected in
/// `enforce`, a purchase above them refused).
async fn floor(conn: &mut PgConnection, player: Uuid) -> Result<i64, sqlx::Error> {
    let empty: bool = sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM garage WHERE xuid = $1)")
        .bind(player)
        .fetch_one(&mut *conn)
        .await?;
    Ok(if empty { FLOOR_SP } else { 0 })
}

/// `bound` raised to the [`floor`] when there is one. Nachtrag 4: a floor of
/// 0 (the pilot has a VT) never lifts a debt to 0 (`max(0)` did).
fn raised(bound: i64, floor: i64) -> i64 {
    if floor > 0 { bound.max(floor) } else { bound }
}

/// The start value of an account the server opens now (NewUserInfo, a first
/// save or a purchase without an account). The game creates a pilot with
/// 5 000 and an empty VT list (`0x126E30`, the record zeroed, no remainder
/// of an earlier pilot); at the HQ it keeps 5 000 only as the floor of an
/// empty garage ([`floor`]). The server keeps the garage of a deleted pilot
/// (DelUserInfo), so a new pilot next to such VTs (on any side) starts at 0:
/// otherwise delete, create and buy is a loop of 5 000 each. "Empty" is the
/// game's garage value 0; every VT type has a value above 0 (eng_data
/// `+0xA0`, types 0..34, LOC_BOTS_VT_WAFFEN_DATEN), so no VT = value 0.
async fn start_value(conn: &mut PgConnection, player: Uuid) -> Result<i64, sqlx::Error> {
    Ok(if floor(conn, player).await? > 0 { START_SP } else { 0 })
}

/// Write the corrected supply points into the stored pilot record.
async fn correct_stored(conn: &mut PgConnection, player: Uuid, sp: i64) -> Result<(), sqlx::Error> {
    let v = sp.clamp(0, SP_CAP) as u32;
    sqlx::query("UPDATE accounts SET pilot = overlay(pilot PLACING $2 FROM $3 FOR 4) WHERE xuid = $1 AND pilot IS NOT NULL")
        .bind(player)
        .bind(v.to_le_bytes().to_vec())
        .bind(SP_OFFSET as i32 + 1)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// What a pilot save did to the supply points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveCheck {
    Off,
    Ok,
    /// Waits for the settlement of a battle.
    Pending,
    /// Above the bound: audited (observe) and corrected to this value (enforce).
    OverBound { reported: i64, allowed: i64 },
}

/// Compare a stored value with the account; `spent` = purchases since the
/// value was saved (already taken off the bound). W862: the earlier saves
/// that still wait ([`Account::pending_peak`], and `pending_reported` when
/// `reported` is a newer save) are compared first; one above the bound is
/// audited like the newest (the stored record is the newest one, so only
/// that is corrected).
async fn compare(conn: &mut PgConnection, c: &ServerChecks, player: Uuid, a: &mut Account, reported: i64, spent: i64) -> Result<SaveCheck, sqlx::Error> {
    let floor = floor(conn, player).await?;
    let newer = a.pending_reported != Some(reported) || a.pending_spent != spent;
    let earlier = [a.pending_peak.map(|r| (r, a.pending_peak_spent)), a.pending_reported.filter(|_| newer).map(|r| (r, a.pending_spent))];
    for (r, s) in earlier.into_iter().flatten() {
        let allowed = raised(a.bound + s, floor);
        if r > allowed {
            audit(conn, c.modes.save, "sp_over_bound", player, format!("reported {r} allowed {allowed} earlier_save")).await?;
        }
    }
    let allowed = raised(a.bound + spent, floor);
    a.pending_reported = None;
    a.pending_spent = 0;
    a.pending_peak = None;
    a.pending_peak_spent = 0;
    if reported <= allowed {
        a.bound = reported - spent;
        return Ok(SaveCheck::Ok);
    }
    audit(conn, c.modes.save, "sp_over_bound", player, format!("reported {reported} allowed {allowed}")).await?;
    if c.modes.save == Mode::Enforce {
        correct_stored(conn, player, allowed).await?;
        a.bound = allowed - spent;
    } else {
        // Observe (and off while the account is kept for another check):
        // measure every save on its own (calibration).
        a.bound = reported - spent;
    }
    Ok(SaveCheck::OverBound { reported, allowed })
}

/// W862: a new save while an earlier one still waits. The earlier ones are
/// not dropped: of the replaced `pending_reported` and the kept peak, the
/// one with the higher value after its purchases (`reported - spent`)
/// stays as the peak, unless the new save is at least as high (then a
/// check of the new save covers it: same bound, purchases after it are on
/// both). So a save with absurd supply points followed by a normal one
/// before the settlement is still compared (and audited) at the settlement.
fn keep_peak(a: &mut Account, reported: i64) {
    let best = [a.pending_peak.map(|r| (r, a.pending_peak_spent)), a.pending_reported.map(|r| (r, a.pending_spent))]
        .into_iter()
        .flatten()
        .max_by_key(|&(r, s)| r - s);
    (a.pending_peak, a.pending_peak_spent) = match best {
        Some((r, s)) if r - s > reported => (Some(r), s),
        _ => (None, 0),
    };
}

/// A pilot record was stored (SetUserInfo, AwardClaim): check its supply
/// points against the account. Run after the record is stored.
pub async fn check_save(pool: &PgPool, c: &ServerChecks, player: Uuid, pilot: &[u8], now: DateTime<Utc>) -> Result<SaveCheck, sqlx::Error> {
    if !c.modes.account() {
        return Ok(SaveCheck::Off);
    }
    let Some(reported) = sp_of(pilot) else { return Ok(SaveCheck::Off) };
    let mut tx = pool.begin().await?;
    lock_pilot(&mut tx, player).await?;
    // The value the save check compares (the start value after a correction).
    let mut checked = reported;
    let mut start = None;
    // W919 S1: no account yet = a pilot that skipped NewUserInfo (the game
    // always sends it for a new pilot, which opens the account). His account
    // starts with the start value like any new pilot's, never with the
    // reported one (that made `start_sp` void); a higher value is the start
    // value check's case. Start value: 0 next to VTs ([`start_value`]).
    let base = start_value(&mut tx, player).await?;
    let (mut a, opened) = open_account(&mut tx, player, base).await?;
    if opened && reported > base {
        let mode = c.modes.start_sp;
        audit(&mut tx, mode, "sp_new_pilot", player, format!("reported {reported} start {base} first_save")).await?;
        if mode == Mode::Enforce {
            correct_stored(&mut tx, player, base).await?;
            checked = base;
            start = Some(SaveCheck::OverBound { reported, allowed: base });
        }
    }
    let r = if battle_pending(&mut tx, player, now).await? {
        keep_peak(&mut a, checked);
        a.pending_reported = Some(checked);
        a.pending_spent = 0;
        SaveCheck::Pending
    } else {
        compare(&mut tx, c, player, &mut a, checked, 0).await?
    };
    store(&mut tx, player, &a).await?;
    tx.commit().await?;
    Ok(start.unwrap_or(r))
}

/// A new pilot (NewUserInfo): supply points must be the start value
/// ([`start_value`]: 5 000 only without any VT). Returns the record to store
/// (corrected in `enforce`).
pub async fn check_new_pilot(pool: &PgPool, c: &ServerChecks, player: Uuid, pilot: crate::core_api::PilotData) -> Result<crate::core_api::PilotData, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    check_new_pilot_in(&mut conn, c, player, pilot).await
}

/// [`check_new_pilot`] on a connection (its own transaction, a savepoint
/// when the connection is in one).
pub async fn check_new_pilot_in(conn: &mut PgConnection, c: &ServerChecks, player: Uuid, mut pilot: crate::core_api::PilotData) -> Result<crate::core_api::PilotData, sqlx::Error> {
    if !c.modes.account() {
        return Ok(pilot);
    }
    let mode = c.modes.start_sp;
    let reported = sp_of(&pilot).unwrap_or(0);
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    lock_pilot(&mut tx, player).await?;
    let start = start_value(&mut tx, player).await?;
    if reported != start {
        // `sp_new_pilot_garage`: a new pilot next to VTs that stayed
        // (DelUserInfo keeps the garage): the delete/create loop.
        let action = if start < START_SP { "sp_new_pilot_garage" } else { "sp_new_pilot" };
        audit_once(&mut tx, mode, action, player, "new_pilot", format!("reported {reported} start {start}")).await?;
    }
    // W919: NewUserInfo over a living pilot (the game sends it only when the
    // server has none: after DelUserInfo or on first contact) would reset
    // his account to the start value while his garage stays, once per
    // repetition. Such an account is never raised by it.
    let living: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM accounts WHERE xuid = $1 AND pilot IS NOT NULL)")
        .bind(player)
        .fetch_one(&mut *tx)
        .await?;
    let old = account(&mut tx, player).await?;
    // Nachtrag 4 MUSS 1: a debt never goes away with a new pilot (purchases
    // over the account during an open battle, S2, then DelUserInfo +
    // NewUserInfo would otherwise farm VTs); a living pilot is never raised.
    let bound = match (mode, &old) {
        (Mode::Enforce, Some(a)) if living => a.bound.min(start),
        (Mode::Enforce, Some(a)) => start + a.bound.min(0),
        (Mode::Enforce, None) => start,
        _ => reported,
    };
    if mode == Mode::Enforce {
        // The start value, never above the account (0 with a debt).
        let target = start.min(bound.max(0));
        if reported != target {
            set_sp(&mut pilot, target);
        }
    }
    if let Some(a) = old.as_ref().filter(|_| living) {
        audit_once(&mut tx, mode, "sp_new_pilot_living", player, "living", format!("bound {}", a.bound)).await?;
    }
    // Nachtrag 3 M2: only the bound is new; the round bonus already credited
    // (`bonus_round`) and saves waiting for a settlement stay, or every
    // delete/create would credit the round bonus again.
    let mut a = old.unwrap_or_else(|| Account::new(bound));
    a.bound = bound;
    store(&mut tx, player, &a).await?;
    tx.commit().await?;
    Ok(pilot)
}

/// Credit something the server knows the game adds (award, round bonus).
async fn credit(conn: &mut PgConnection, player: Uuid, amount: i64) -> Result<(), sqlx::Error> {
    if let Some(mut a) = account(conn, player).await? {
        a.bound = (a.bound + amount).min(SP_CAP);
        store(conn, player, &a).await?;
    }
    Ok(())
}

/// TradeUserInfo (W849, RE W848 §4.3 item 3): the game hands supply points
/// from one pilot to the other (`FUN_00109610`/`FUN_00109680`, kind 5); both
/// records arrive together. Only a conserved transfer moves on the account:
/// what one side gained and the other lost, at most the giver's bound; the
/// receiver's bound rises by it, the giver's falls by it. `sides`: (player,
/// supply points of the stored record before, of the traded record). Runs in
/// the caller's transaction. Returns the amount moved (0 = nothing).
pub async fn credit_trade(conn: &mut PgConnection, c: &ServerChecks, sides: [(Uuid, Option<i64>, Option<i64>); 2]) -> Result<i64, sqlx::Error> {
    if !c.modes.account() {
        return Ok(0);
    }
    let delta = |i: usize| match sides[i] {
        (_, Some(before), Some(after)) => Some(after - before),
        _ => None,
    };
    let (Some(d0), Some(d1)) = (delta(0), delta(1)) else { return Ok(0) };
    let (giver, receiver, amount) = match (d0, d1) {
        (g, r) if g < 0 && r > 0 => (0, 1, (-g).min(r)),
        (r, g) if g < 0 && r > 0 => (1, 0, (-g).min(r)),
        _ => return Ok(0),
    };
    // Both pilots' locks, sorted.
    lock_pilots(conn, &[sides[0].0, sides[1].0]).await?;
    let (Some(mut ag), Some(mut ar)) = (account(conn, sides[giver].0).await?, account(conn, sides[receiver].0).await?) else {
        return Ok(0);
    };
    // Nachtrag 5 (PO decision): supply points from the floor cannot be
    // handed over. A giver without any VT holds his floor only as long as
    // his garage is empty (the game raises him again at the next HQ visit),
    // so give away 5 000, be raised, give again would be an endless source
    // for the receiver. Only what lies above the giver's floor moves; the
    // receiver's save with the rest is corrected in `enforce` (intended).
    let giver_floor = floor(conn, sides[giver].0).await?;
    let wanted = amount;
    let amount = amount.min((ag.bound - giver_floor).max(0));
    if amount < wanted {
        audit_once(conn, c.modes.save, "sp_trade_refused", sides[giver].0, "trade_floor", format!("handed {wanted} moved {amount} floor {giver_floor}"))
            .await?;
    }
    if amount == 0 {
        return Ok(0);
    }
    ag.bound -= amount;
    ar.bound = (ar.bound + amount).min(SP_CAP);
    store(conn, sides[giver].0, &ag).await?;
    store(conn, sides[receiver].0, &ar).await?;
    audit(conn, c.modes.save, "sp_trade", sides[receiver].0, format!("received {amount}")).await?;
    Ok(amount)
}

/// AwardClaim: credit the award's supply points before the stored record is
/// checked. Upper bound: every ranked category with the highest amount of
/// the list (turn awards `turn_points`, round awards `round_points`).
pub async fn credit_award(pool: &PgPool, c: &ServerChecks, player: Uuid, ranked_categories: i64, is_turn: bool) -> Result<(), sqlx::Error> {
    if !c.modes.account() {
        return Ok(());
    }
    let cfg = crate::get_config();
    let list = if is_turn { &cfg.turn_points } else { &cfg.round_points };
    let amount = ranked_categories * i64::from(list.iter().copied().max().unwrap_or(0));
    let mut tx = pool.begin().await?;
    lock_pilot(&mut tx, player).await?;
    credit(&mut tx, player, amount).await?;
    tx.commit().await
}

/// AwardClaim, before the claim hands out VTs: a pilot without any VT has
/// been raised to the floor by the game when he entered the HQ (`0x117EA0`);
/// once the award VT is in his garage the server could no longer see that
/// ([`floor`] is then 0), and his honest save would be corrected.
pub async fn raise_to_floor(pool: &PgPool, c: &ServerChecks, player: Uuid) -> Result<(), sqlx::Error> {
    if !c.modes.account() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    lock_pilot(&mut tx, player).await?;
    if let Some(mut a) = account(&mut tx, player).await? {
        let floor = floor(&mut tx, player).await?;
        if floor > 0 && a.bound < floor {
            a.bound = floor;
            store(&mut tx, player, &a).await?;
        }
    }
    tx.commit().await
}

/// Ranked categories of the open award of a pilot (before the claim).
pub async fn award_categories(pool: &PgPool, player: Uuid, round: i16, turn: i16) -> Result<i64, sqlx::Error> {
    let ranks: Option<(Option<i32>, Option<i32>, Option<i32>, Option<i32>)> =
        sqlx::query_as("SELECT rank1, rank2, rank3, rank4 FROM awards WHERE xuid = $1 AND round = $2 AND turn = $3")
            .bind(player)
            .bind(round)
            .bind(turn)
            .fetch_optional(pool)
            .await?;
    Ok(ranks.map_or(0, |(a, b, c, d)| [a, b, c, d].iter().filter(|r| r.is_some()).count() as i64))
}

/// RoundPoints (SupplyPoint 0x1028): the game adds the bonus once per round
/// and pilot (`Pilot+0x14`). Nachtrag 3 M3: the round comes from the client,
/// so only the round just closed (the latest round in `settings` minus 1, the
/// round the game sends on its first HQ visit, RE ANALYSE_WENIG_SPIELER 7.6)
/// and only once per pilot (`bonus_round`). Returns whether it was credited;
/// otherwise the caller answers with 0 points (status 0, so the game stores
/// the round as claimed and does not ask again; status ≠ 0 would make it ask
/// at every HQ visit).
pub async fn credit_round_bonus(pool: &PgPool, c: &ServerChecks, player: Uuid, round: i16, amount: i64) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    credit_round_bonus_in(&mut conn, c, player, round, amount).await
}

/// [`credit_round_bonus`] on a connection (its own transaction, a savepoint
/// when the connection is in one).
pub async fn credit_round_bonus_in(conn: &mut PgConnection, c: &ServerChecks, player: Uuid, round: i16, amount: i64) -> Result<bool, sqlx::Error> {
    if !c.modes.account() {
        return Ok(true);
    }
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    lock_pilot(&mut tx, player).await?;
    let current: Option<i16> = sqlx::query_scalar("SELECT max(round) FROM settings").fetch_one(&mut *tx).await?;
    // Nachtrag 4 KANN 1: there is no round 0 (no bonus in round 1).
    let closed = round >= 1 && current.is_some_and(|cur| round == cur - 1);
    let mut credited = false;
    match account(&mut tx, player).await? {
        Some(mut a) if closed && a.bonus_round.is_none_or(|r| r < round) => {
            a.bound = (a.bound + amount).min(SP_CAP);
            a.bonus_round = Some(round);
            store(&mut tx, player, &a).await?;
            credited = true;
        }
        a => {
            let why = match a {
                None => "no_account",
                Some(_) if !closed => "not_the_closed_round",
                Some(_) => "already_credited",
            };
            let cur = current.map_or("-".to_string(), |r| r.to_string());
            audit_once(&mut tx, c.modes.save, "round_bonus_refused", player, why, format!("round {round} current {cur}")).await?;
        }
    }
    tx.commit().await?;
    Ok(credited)
}

/// A settled battle (battle.rs): add each pilot's highest mission pay to his
/// account, then check a save that waited for it.
pub async fn credit_battle(conn: &mut PgConnection, c: &ServerChecks, battle_id: i64, pilots: &[SettledPilot], now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    if !c.modes.account() {
        return Ok(());
    }
    // Every pilot's lock, sorted (no cycle with a trade or a purchase).
    let ids: Vec<Uuid> = pilots.iter().map(|p| p.player_id).collect();
    lock_pilots(conn, &ids).await?;
    for p in pilots {
        let Some(mut a) = account(conn, p.player_id).await? else { continue };
        // Nachtrag 3 S3: the floor only without any VT ([`floor`]); an HQ
        // visit without a VT before an award VT is raised by
        // [`raise_to_floor`], before a purchase by the purchase check.
        let floor = floor(conn, p.player_id).await?;
        match mission_pay_max(c, p) {
            Some(pay) => a.bound = (raised(a.bound, floor) + pay).min(SP_CAP),
            None => {
                // W862: never unbounded (was SP_CAP: a pilot could cause it
                // himself, e.g. kills without a sortie or a report nobody
                // pairs, and then store any value). Only the part of the pay
                // that needs no opponent; marked for the calibration.
                let pay = mission_pay_unknown_max(c, p);
                audit(conn, c.modes.save, "sp_pay_unknown", p.player_id, format!("battle {battle_id} credited {pay}")).await?;
                a.bound = (raised(a.bound, floor) + pay).min(SP_CAP);
            }
        }
        // The battle itself is settled in this transaction already.
        if let Some(reported) = a.pending_reported
            && !battle_pending(conn, p.player_id, now).await?
        {
            let spent = a.pending_spent;
            compare(conn, c, p.player_id, &mut a, reported, spent).await?;
        }
        store(conn, p.player_id, &a).await?;
    }
    Ok(())
}

/// Why a purchase was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurchaseCheck {
    Off,
    Ok { price: i64 },
    /// Refused (enforce) or only audited (observe, `refuse = false`).
    Refused { reason: &'static str, refuse: bool },
}

/// VtAdd: catalog, campaign rules (W821), price against the account. Run
/// before the purchase; [`purchase_done`] books it afterwards.
#[cfg(test)]
pub async fn check_purchase(pool: &PgPool, c: &ServerChecks, player: Uuid, faction: Faction, types: &[u16], now: DateTime<Utc>) -> Result<PurchaseCheck, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    check_purchase_in(&mut conn, c, player, faction, types, now).await
}

/// W919 M1/K1: the account at a purchase, in the caller's transaction (under
/// the pilot's lock), and the floor of the pilot now. Missing (the pilot
/// skipped NewUserInfo and has not saved yet; before, the purchase was then
/// neither compared nor booked): opened with the start value
/// ([`start_value`]: 5 000 without any VT, else 0), all the server can have
/// credited him, and audited by the purchase check (`sp_account_missing`).
/// Below the floor while the pilot has no VT at all: raised to it, as the
/// game has done before he reaches the shop ([`floor`]). Stored, so the
/// purchase is booked from there ([`purchase_done`] takes the price off
/// without any floor).
async fn purchase_account(conn: &mut PgConnection, c: &ServerChecks, player: Uuid) -> Result<(Account, i64), sqlx::Error> {
    let base = start_value(conn, player).await?;
    let (mut a, opened) = open_account(conn, player, base).await?;
    if opened {
        audit(conn, c.modes.purchase, "sp_account_missing", player, format!("opened with {base}")).await?;
    }
    let floor = floor(conn, player).await?;
    a.bound = raised(a.bound, floor);
    store(conn, player, &a).await?;
    Ok((a, floor))
}

/// [`check_purchase`] on a connection (in its own transaction, a savepoint
/// when the connection is in one).
pub async fn check_purchase_in(conn: &mut PgConnection, c: &ServerChecks, player: Uuid, faction: Faction, types: &[u16], now: DateTime<Utc>) -> Result<PurchaseCheck, sqlx::Error> {
    let mode = c.modes.purchase;
    if !c.modes.account() || types.is_empty() {
        return Ok(PurchaseCheck::Off);
    }
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    lock_pilot(&mut tx, player).await?;
    // The account the purchase is booked from, also with `purchase = "off"`
    // while the account is kept for another check.
    let (a, floor) = purchase_account(&mut tx, c, player).await?;
    if mode == Mode::Off {
        tx.commit().await?;
        return Ok(PurchaseCheck::Off);
    }
    let faction_enum = faction;
    let faction = faction_text(faction);
    let mut counts: Vec<(i16, i64)> = Vec::new();
    for &t in types {
        match counts.iter_mut().find(|e| e.0 == t as i16) {
            Some(e) => e.1 += 1,
            None => counts.push((t as i16, 1)),
        }
    }
    let period: (i16, i16) = sqlx::query_as("SELECT round, turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1")
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or((0, 0));
    let refuse = mode == Mode::Enforce;
    let mut price = 0i64;
    let mut reason = None;
    if c.rules.enabled {
        // W829: catalog, release and limits of the campaign rules. A refused
        // VT is audited here and not handed out by the purchase (status 2,
        // economy::buy); the account is checked for the rest.
        let rules = purchase_rules(&mut tx, player, faction_enum, types).await?;
        for &(t, r) in &rules.refused {
            audit_once(&mut tx, mode, "purchase_refused", player, refusal_code(r), format!("type {t}")).await?;
        }
        price = economy::capcom_price(&mut tx, &rules.granted).await?;
    } else {
        for &(t, n) in &counts {
            let cost: Option<i32> = sqlx::query_scalar("SELECT cost FROM shop WHERE \"type\" = $1 AND faction::text = $2 AND turn <= $3")
                .bind(t)
                .bind(faction)
                .bind(period.1)
                .fetch_optional(&mut *tx)
                .await?;
            match cost {
                // W829: shop.cost is in hundreds of supply points.
                Some(cost) => price += i64::from(cost) * SHOP_COST_UNIT * n,
                None => reason = reason.or(Some("not_in_catalog")),
            }
        }
    }
    if reason.is_none() {
        let available = match a.pending_reported {
            // Nachtrag 3 S2: the pay of an unsettled battle is not known yet:
            // at most the account plus the pay any battle can bring without
            // an opponent ([`open_battle_pay_max`]), and never more than the
            // game's own value; checked at the settlement.
            Some(r) if battle_pending(&mut tx, player, now).await? => {
                raised((r - a.pending_spent).min(a.bound + open_battle_pay_max(c)), floor)
            }
            _ => a.bound,
        };
        if price > available {
            reason = Some("price_not_covered");
        }
    }
    let r = match reason {
        None => PurchaseCheck::Ok { price },
        Some(reason) => {
            audit_once(&mut tx, mode, "purchase_refused", player, reason, format!("price {price}")).await?;
            PurchaseCheck::Refused { reason, refuse }
        }
    };
    tx.commit().await?;
    Ok(r)
}

/// VtAdd with the server checks (W829, the adapter's `add_vts`):
/// [`check_purchase`]; a purchase refused in `enforce` is answered with status
/// 2 and an empty list (the game takes back the supply points and stays in
/// the campaign, see `economy::VT_ADD_REFUSED`), never with an error (an
/// error signs the player out). Then the purchase: `economy::buy` under the
/// campaign rules (refused VTs are left out, status 2), otherwise upstream
/// `vt_add`. What was handed out is taken off the account.
///
/// Nachtrag 3 S1: check, campaign purchase and booking run in **one**
/// transaction on `conn` (a savepoint when `conn` is in one, as in the tests)
/// under the pilot's lock, so a second session of the same player waits and
/// sees the booked account. The upstream purchase (without the campaign
/// rules) uses the server's pool; the lock still serialises it with every
/// other purchase of the pilot.
pub async fn add_vts(conn: &mut PgConnection, c: &ServerChecks, client: &mut Client, vt_list: VTIDList, now: DateTime<Utc>) -> CommandResult {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    lock_pilot(&mut tx, client.xuid).await?;
    let check = check_purchase_in(&mut tx, c, client.xuid, client.faction, &vt_list, now).await?;
    if let PurchaseCheck::Refused { refuse: true, .. } = check {
        tx.commit().await?;
        return Ok(TxCommand::VtAdd { status: economy::VT_ADD_REFUSED, vt_list: Vec::new() });
    }
    let answer = if c.rules.enabled {
        let (status, bought) = economy::buy(&mut tx, client.xuid, client.faction, &vt_list).await?;
        TxCommand::VtAdd { status, vt_list: bought.into_iter().map(|(id, serial)| VTEntry::new(id, serial)).collect() }
    } else {
        // The pilot's lock is held here (W935 Nachtrag 2: not taken again).
        crate::command::vt_add_lock_held(client, vt_list).await?
    };
    // W919: booked whenever the account is kept, also with `purchase = "off"`
    // (the save check compares with the account).
    if c.modes.account()
        && let TxCommand::VtAdd { vt_list: bought, .. } = &answer
        && !bought.is_empty()
    {
        let types: Vec<u16> = bought.iter().map(|v| v.id()).collect();
        let price = price_of(&mut tx, c.rules, client.faction, &types).await?;
        purchase_done_in(&mut tx, c, client.xuid, price).await?;
    }
    tx.commit().await?;
    Ok(answer)
}

/// Book a purchase that went through.
#[cfg(test)]
pub async fn purchase_done(pool: &PgPool, c: &ServerChecks, player: Uuid, price: i64) -> Result<(), sqlx::Error> {
    let mut conn = pool.acquire().await?;
    purchase_done_in(&mut conn, c, player, price).await
}

/// [`purchase_done`] on a connection.
pub async fn purchase_done_in(conn: &mut PgConnection, c: &ServerChecks, player: Uuid, price: i64) -> Result<(), sqlx::Error> {
    if !c.modes.account() {
        return Ok(());
    }
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    lock_pilot(&mut tx, player).await?;
    // W919: opened and raised to the floor by the check before the purchase
    // ([`purchase_account`]); a missing one starts with the start value.
    let base = start_value(&mut tx, player).await?;
    let (mut a, _) = open_account(&mut tx, player, base).await?;
    a.bound -= price;
    if a.pending_reported.is_some() {
        a.pending_spent += price;
    }
    if a.pending_peak.is_some() {
        a.pending_peak_spent += price;
    }
    store(&mut tx, player, &a).await?;
    tx.commit().await
}

/// W959: why a VT can never be captured. Checked in every mode but `off`
/// ([`capture_captor`], [`capture_hard`]), before the battle window of
/// `modes.capture`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureRefusal {
    /// The captor has no side (`none`): the whole list is refused.
    NoSide,
    /// The captor has no sortie of his own in the sortie window (`battle_vt`
    /// of his side, as the battle window below): the whole list is refused.
    /// The game captures only right after a battle of the captor.
    NoSortie,
    /// The type is not a VT a pilot can fly (`core_api::ext::vt_playable`,
    /// 0..31 except 4; also anything above `i16`).
    BadType,
    /// No row in `garage`: a bot's VT (bots have no garage, KONZEPT §1/§3.4)
    /// or a VT that does not exist. Only this VT is left out (older clients
    /// name bot VTs honestly).
    NoGarage,
    /// The captor's own VT (on any side).
    OwnVt,
    /// A VT of a pilot of the captor's side (HSD, PRF, RB; see
    /// [`capture_hard`] for JAR).
    OwnSide,
    /// The owner's VT is not out on a sortie (in his hangar): only a VT lost
    /// in battle can be captured; the game keeps a destroyed VT `sortied`
    /// (no VtReturn, no VtDel after the mission, LOC_CAMPAIGN.md "VT je
    /// Gefecht").
    NotSortied,
}

impl CaptureRefusal {
    /// Reason of the audit row `capture_refused_hard`.
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureRefusal::NoSide => "no_side",
            CaptureRefusal::NoSortie => "no_sortie",
            CaptureRefusal::BadType => "bad_type",
            CaptureRefusal::NoGarage => "no_garage",
            CaptureRefusal::OwnVt => "own_vt",
            CaptureRefusal::OwnSide => "own_side",
            CaptureRefusal::NotSortied => "not_sortied",
        }
    }
}

/// W959 (review S1, S3): the captor himself. A pilot without a side, or
/// without a sortie of his own in the sortie window, captures nothing.
pub fn capture_captor(faction: &str, has_sortie: bool) -> Result<(), CaptureRefusal> {
    if faction == "none" {
        Err(CaptureRefusal::NoSide)
    } else if !has_sortie {
        Err(CaptureRefusal::NoSortie)
    } else {
        Ok(())
    }
}

/// W959: the hard capture rule on the VT's garage row (`xuid`, `faction` as
/// text, `sortied`): a VT can only be captured when it is in the garage of
/// another pilot of another side and out on a sortie. Without this a VT with
/// no row (a bot's) would be created in the captor's garage, and a VT in a
/// human's hangar would change hands (`ON CONFLICT ... DO UPDATE` of the
/// capture). Checked in the order of [`CaptureRefusal`].
///
/// **JAR (known limit, review S3):** a JAR pilot keeps the side `jar` in his
/// account, his garage and his sortie (`battle_vt.faction` is the account
/// side, `gateway::record_sortie`); the side he fights for is only known from
/// the results after the battle (`battle::decide`). So when captor or owner
/// is JAR the side is not decided here: `own_side` holds for HSD, PRF and RB
/// only, and JAR against JAR (possible on opposite sides) is left to the
/// battle window of `modes.capture`, so an honest JAR capture is never
/// refused by the hard rule.
pub fn capture_hard(row: Option<(Uuid, &str, bool)>, player: Uuid, faction: &str) -> Result<(), CaptureRefusal> {
    let Some((owner, side, sortied)) = row else {
        return Err(CaptureRefusal::NoGarage);
    };
    if owner == player {
        Err(CaptureRefusal::OwnVt)
    } else if side == faction && faction != "jar" {
        Err(CaptureRefusal::OwnSide)
    } else if !sortied {
        Err(CaptureRefusal::NotSortied)
    } else {
        Ok(())
    }
}

/// VtCapture: the VTs of the list that may be captured, on its own
/// transaction (tests; the service checks in the capture's transaction,
/// [`check_capture_in`]).
#[cfg(test)]
pub async fn check_capture(pool: &PgPool, c: &ServerChecks, player: Uuid, faction: Faction, vts: VTEntryList, now: DateTime<Utc>) -> Result<VTEntryList, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let allowed = check_capture_in(&mut tx, c, player, faction, vts, now).await?;
    tx.commit().await?;
    Ok(allowed)
}

/// Sorted VT keys without duplicates (W959 review S2).
fn capture_keys(vts: &VTEntryList) -> Vec<(u16, u32)> {
    let mut keys: Vec<(u16, u32)> = vts.iter().map(|v| (v.id(), v.serial())).collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// VtCapture: the VTs of the list that may be captured.
///
/// W959: in every mode but `off` the list is sorted by (type, serial), each
/// VT at most once, and a VT is left out unless the captor may capture at
/// all ([`capture_captor`]: a side, a sortie of his own in the window), its
/// type is playable and the hard rule holds ([`capture_hard`]); audit
/// `capture_refused_hard` with the reason, outcome `enforce`, at most one
/// row per pilot, reason and turn. The garage rows are locked in one query
/// in (type, serial) order (`FOR UPDATE`) until the caller's transaction
/// ends, so the capture in the same transaction moves exactly the rows that
/// were checked, and two captures lock in the same order.
///
/// The battle window (W820) follows `modes.capture` as before, for the VTs
/// that pass the hard rule: observe keeps them, enforce only the allowed
/// ones; refusals audited `capture_refused` (reason `outside_window`, at most
/// one row per pilot and turn).
pub async fn check_capture_in(conn: &mut PgConnection, c: &ServerChecks, player: Uuid, faction: Faction, vts: VTEntryList, now: DateTime<Utc>) -> Result<VTEntryList, sqlx::Error> {
    let mode = c.modes.capture;
    if mode == Mode::Off || vts.is_empty() {
        return Ok(vts);
    }
    let faction = faction_text(faction);
    let keys = capture_keys(&vts);
    let total = keys.len();
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    // audit_once runs under the pilot's lock (Nachtrag 3 K2); the capture
    // takes the same lock again.
    lock_pilot(&mut tx, player).await?;
    let window = crate::core_api::gateway::SORTIE_WINDOW_MINUTES;
    let has_sortie: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM battle_vt WHERE player_id = $1 AND faction::text = $2
                         AND sortied_at > $3 - make_interval(mins => $4) AND sortied_at <= $3)",
    )
    .bind(player)
    .bind(faction)
    .bind(now)
    .bind(window)
    .fetch_one(&mut *tx)
    .await?;
    if let Err(r) = capture_captor(faction, has_sortie) {
        audit_once(&mut tx, Mode::Enforce, "capture_refused_hard", player, r.as_str(), format!("{total} VTs")).await?;
        tx.commit().await?;
        return Ok(Vec::new());
    }
    let mut playable = Vec::with_capacity(total);
    for &(t, s) in &keys {
        if crate::core_api::ext::vt_playable(t) {
            playable.push((t, s));
        } else {
            audit_once(&mut tx, Mode::Enforce, "capture_refused_hard", player, CaptureRefusal::BadType.as_str(), format!("type {t}")).await?;
        }
    }
    // One query, (type, serial) order: the rows are locked in that order.
    let types: Vec<i16> = playable.iter().map(|&(t, _)| t as i16).collect();
    let serials: Vec<i64> = playable.iter().map(|&(_, s)| i64::from(s)).collect();
    let rows: Vec<(i16, i64, Uuid, String, bool)> = sqlx::query_as(
        "SELECT g.\"type\", g.\"serial\", g.xuid, g.faction::text, g.sortied FROM garage g
         WHERE (g.\"type\", g.\"serial\") IN (SELECT * FROM unnest($1::smallint[], $2::bigint[]))
         ORDER BY 1, 2 FOR UPDATE OF g",
    )
    .bind(&types)
    .bind(&serials)
    .fetch_all(&mut *tx)
    .await?;
    let rows: HashMap<(i16, i64), (Uuid, String, bool)> = rows.into_iter().map(|(t, s, x, f, o)| ((t, s), (x, f, o))).collect();
    let mut allowed = Vec::with_capacity(playable.len());
    let mut refused = 0;
    for (t, s) in playable {
        let row = rows.get(&(t as i16, i64::from(s)));
        if let Err(r) = capture_hard(row.map(|(x, f, o)| (*x, f.as_str(), *o)), player, faction) {
            audit_once(&mut tx, Mode::Enforce, "capture_refused_hard", player, r.as_str(), format!("type {t}")).await?;
            continue;
        }
        // Lost by an enemy (other side, other player, still out on the
        // sortie) whose sortie with this VT type started within the window
        // of the capturer's own open sortie: the same battle.
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM garage g
                 JOIN battle_vt v ON v.player_id = g.xuid AND v.faction = g.faction AND g.\"type\" = ANY (v.vt_types)
                 JOIN battle_vt me ON me.player_id = $3 AND me.faction::text = $4
                                  AND me.sortied_at > $5 - make_interval(mins => $6) AND me.sortied_at <= $5
                 WHERE g.\"type\" = $1 AND g.\"serial\" = $2 AND g.sortied
                   AND g.xuid <> $3 AND g.faction::text <> $4
                   AND abs(extract(epoch FROM v.sortied_at - me.sortied_at)) <= $7)",
        )
        .bind(t as i16)
        .bind(i64::from(s))
        .bind(player)
        .bind(faction)
        .bind(now)
        .bind(window)
        .bind(super::public::MATCH_WINDOW_SECS as f64)
        .fetch_one(&mut *tx)
        .await?;
        if ok || mode != Mode::Enforce {
            allowed.push(VTEntry::new(t, s));
        }
        if !ok {
            refused += 1;
        }
    }
    if refused > 0 {
        // Review hint 4: a client can repeat this at will (K2).
        audit_once(&mut tx, mode, "capture_refused", player, "outside_window", format!("{refused} of {total}")).await?;
    }
    tx.commit().await?;
    Ok(allowed)
}

pub fn faction_text(f: Faction) -> &'static str {
    match f {
        Faction::None => "none",
        Faction::Hsd => "hsd",
        Faction::Prf => "prf",
        Faction::Rb => "rb",
        Faction::Jar => "jar",
    }
}
