// SPDX-License-Identifier: AGPL-3.0-only
//! Economy of the Steelbound campaign rules (W821: K06, K07, K13).
//!
//! Rules: `KONZEPT_KAMPAGNE.md` §1 (release by turn), §3.1/§3.2 (prices,
//! classes, purchase limits), §4 (JAR), §5 (underdog), §2 (farm brake), and the
//! simulation of §8 (`werkzeuge/econ_sim.py`, `faction_sim.py`).
//!
//! Everything here is behind the switch `[campaign] steelbound_rules = true`
//! (default `false` = upstream shop). The running season keeps upstream rules
//! until the operator turns the switch on with a new season.
//!
//! - **Catalog (K06):** class and Capcom price per VT type (`shop.class`,
//!   `shop.capcom_cost`, migration `fork/k06_economy.sql`). A VT is for sale
//!   from the catalog turn of its model (`shop.turn`, the Capcom release:
//!   Gen 1 turn 1–3, weak Gen 2 4–5, strong Gen 2 5–6, Gen 3 7, JAR 5–7), never
//!   before the floor of its class (Gen 1 1, weak Gen 2 4, strong Gen 2 5,
//!   Gen 3 7) and of its side (RB 3, JAR 5). Juggernaut and Earth Shaker
//!   (`prize`) are never sold.
//! - **Purchase limits (K07):** weak Gen 2 at most 2 at the same time per side,
//!   per turn `max(2, (battles + 1) / 3)` purchases; Jaralaccs N per turn
//!   `3 + battles / 2`. Counted per pilot, side and turn (`purchase_count`).
//!   One entry point for the purchase check: [`authorize_purchase`].
//! - **Underdog and farm brake (K13):** [`underdog_factors`],
//!   [`jar_underdog_bonus`], [`farm_divisor`].
//!
//! "Rated battles" (`gewertete Gefechte`) come from the result pairing of W820
//! (K01): [`rated_battles`], [`rated_battles_by_side`] and
//! [`farm_battle_number`] read the view `battle_scored_pilot` (W829).

use crate::client::Faction;
use sqlx::PgConnection;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Switch

/// `[campaign] steelbound_rules`: the campaign rules of this module and of
/// [`super::takt`]. Default `false` (upstream behaviour).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SteelboundRules {
    pub enabled: bool,
}

/// Parse `steelbound_rules` from the `[campaign]` table.
pub fn parse_rules(campaign: &toml::Table) -> SteelboundRules {
    let enabled = match campaign.get("steelbound_rules") {
        None => false,
        Some(v) => v.as_bool().expect("campaign.steelbound_rules must be true or false"),
    };
    SteelboundRules { enabled }
}

// ---------------------------------------------------------------------------
// Catalog and release (K06)

/// Class of a VT type (`shop.class`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VtClass {
    Gen1,
    Gen2Weak,
    Gen2Strong,
    Gen3,
    /// Juggernaut, Earth Shaker: only a round prize.
    Prize,
    /// Jaralaccs N: bought freely within the JAR limit.
    JarN,
    /// Jaralaccs C, NS-R, Macabre: by claim (K08).
    JarClaim,
}

impl VtClass {
    pub fn from_db(s: &str) -> Option<Self> {
        Some(match s {
            "gen1" => Self::Gen1,
            "gen2_weak" => Self::Gen2Weak,
            "gen2_strong" => Self::Gen2Strong,
            "gen3" => Self::Gen3,
            "prize" => Self::Prize,
            "jar_n" => Self::JarN,
            "jar_claim" => Self::JarClaim,
            _ => return None,
        })
    }

    pub fn as_db(self) -> &'static str {
        match self {
            Self::Gen1 => "gen1",
            Self::Gen2Weak => "gen2_weak",
            Self::Gen2Strong => "gen2_strong",
            Self::Gen3 => "gen3",
            Self::Prize => "prize",
            Self::JarN => "jar_n",
            Self::JarClaim => "jar_claim",
        }
    }

    /// First turn of a round in which the class is sold; `None` = never.
    pub fn first_turn(self) -> Option<i16> {
        match self {
            Self::Gen1 => Some(1),
            Self::Gen2Weak => Some(4),
            Self::Gen2Strong => Some(5),
            Self::Gen3 => Some(7),
            Self::JarN | Self::JarClaim => Some(5),
            Self::Prize => None,
        }
    }

    /// Classes that are handed out by claim and voucher (K08,
    /// [`super::supply`]); the upstream stock (`shop.vtstock`) is not used.
    pub fn by_claim(self) -> bool {
        matches!(self, Self::Gen2Strong | Self::Gen3 | Self::JarClaim)
    }
}

/// First turn in which a side can buy anything: RB from turn 3, JAR from 5.
pub fn side_first_turn(faction: Faction) -> Option<i16> {
    match faction {
        Faction::Hsd | Faction::Prf => Some(1),
        Faction::Rb => Some(3),
        Faction::Jar => Some(5),
        Faction::None => None,
    }
}

/// First turn in which a VT of `class` (catalog turn `catalog_turn`, side
/// `faction`) is for sale; `None` = never (round prizes, no side). W829: also
/// the release of the bot plan's catalog (`bot_plan::load_catalog`).
pub fn release_turn(class: VtClass, faction: Faction, catalog_turn: i16) -> Option<i16> {
    match (class.first_turn(), side_first_turn(faction)) {
        (Some(c), Some(s)) => Some(c.max(s).max(catalog_turn)),
        _ => None,
    }
}

/// Is a VT of `class` (catalog turn `catalog_turn`, side `faction`) for sale in `turn`?
pub fn released(class: VtClass, faction: Faction, catalog_turn: i16, turn: i16) -> bool {
    release_turn(class, faction, catalog_turn).is_some_and(|first| turn >= first)
}

/// ShopList cost field: the game charges `cost x 100` supply points.
pub fn shop_cost(capcom_cost: i32) -> u16 {
    u16::try_from(capcom_cost / 100).expect("capcom_cost / 100 fits the ShopList cost (checked by the schema)")
}

// ---------------------------------------------------------------------------
// Purchase limits (K07)

/// Weak Gen 2: at most this many at the same time per pilot and side.
pub const WEAK_GEN2_MAX_OWNED: u32 = 2;

/// Weak Gen 2 purchases per turn: one per 3 rated battles, at least 2.
///
/// Counted like the simulation (`econ_sim.py`, `t2a_per_3`): the battle the
/// pilot buys for counts, so the third purchase comes after 8 battles, the
/// fourth after 11.
pub fn weak_gen2_turn_limit(battles: u32) -> u32 {
    2.max((battles + 1) / 3)
}

/// Jaralaccs N purchases per turn: 3 plus one per 2 rated battles
/// (`faction_sim.py`, `3 + int(0.5 * turn_battles)`).
pub fn jar_n_turn_limit(battles: u32) -> u32 {
    3 + battles / 2
}

/// What a pilot already has, for one limited class.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LimitState {
    /// Rated battles of the pilot on this side in this turn.
    pub battles: u32,
    /// Purchases of the class on this side in this turn.
    pub bought: u32,
    /// VTs of the class in the pilot's garage of this side.
    pub owned: u32,
}

/// How many more VTs of `class` the pilot may buy now; `None` = no limit of
/// this module (Gen 1; claim classes are limited by stock/voucher).
pub fn remaining(class: VtClass, s: LimitState) -> Option<u32> {
    match class {
        VtClass::Gen2Weak => Some(
            weak_gen2_turn_limit(s.battles)
                .saturating_sub(s.bought)
                .min(WEAK_GEN2_MAX_OWNED.saturating_sub(s.owned)),
        ),
        VtClass::JarN => Some(jar_n_turn_limit(s.battles).saturating_sub(s.bought)),
        VtClass::Prize => Some(0),
        _ => None,
    }
}

/// Why a VT of a purchase was not handed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Unknown type, other side's catalog, or pilot without a side.
    NotInCatalog,
    /// Round prize (Juggernaut, Earth Shaker).
    Prize,
    /// Not released in this turn.
    NotReleased,
    /// Weak Gen 2 / Jaralaccs N limit of the turn or of the garage reached.
    Limit,
    /// Claim class (strong Gen 2, Gen 3) without a voucher of the pilot (K08).
    NoVoucher,
    /// No place left in the pilot's hangar on this side (K10).
    Hangar,
    /// The pilot's VT list on this side is full ([`super::hangar::VT_SLOTS`],
    /// W935 Nachtrag 2).
    Slots,
}

/// Status byte of the VtAdd answer when not every VT was handed out.
///
/// Read from the Line of Contact XBE (only reading, W821): the purchase state
/// machine `FUN_001185a0` first takes `count x price` supply points off the
/// pilot and saves it, then sends VtGet (`0x1042`). The answer parser
/// `FUN_001204b0` accepts status 0 and 2; any other status goes to
/// `FUN_0011faa0`, the campaign error that signs the player out. With status
/// 0 or 2 the game compares the number of VTs in the answer with the number it
/// asked for: if fewer came back it restores the pilot from its backup, takes
/// only `received x price` off and saves the pilot again. So status 2 with a
/// shorter (or empty) list refuses without an error screen and without losing
/// supply points. The game shows no own message for it; the shop simply
/// offers what the next ShopList allows.
pub const VT_ADD_REFUSED: u8 = 2;

/// Result of [`authorize_purchase`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurchaseCheck {
    /// Round and turn the check used.
    pub round: i16,
    pub turn: i16,
    /// VT types to hand out, in the order of the request.
    pub granted: Vec<u16>,
    /// VT types not handed out, with the reason.
    pub refused: Vec<(u16, Refusal)>,
}

impl PurchaseCheck {
    /// Status byte of the VtAdd answer.
    pub fn status(&self) -> u8 {
        if self.refused.is_empty() { 0 } else { VT_ADD_REFUSED }
    }
}

/// One catalog row as the rules see it.
#[derive(Clone, sqlx::FromRow)]
pub struct CatalogRow {
    #[sqlx(rename = "type")]
    pub vt_type: i16,
    pub faction: Faction,
    pub class: String,
    pub capcom_cost: i32,
    pub turn: i16,
    pub vtstock: Option<i16>,
}

/// Current round and turn (latest settings row).
pub async fn current_turn(c: &mut PgConnection) -> Result<(i16, i16), sqlx::Error> {
    sqlx::query_as("SELECT round, turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1")
        .fetch_one(c)
        .await
}

/// Decide a purchase (VtAdd) under the campaign rules and book it.
///
/// **The one entry point for the purchase check** (also for the server check
/// of W820/K02): catalog of the pilot's side, release by turn, never a round
/// prize, weak Gen 2 and Jaralaccs N limits, place in the hangar (K10), a
/// voucher for claim classes (K08; it is used up and the claim goes to 0).
/// The counters and vouchers of the granted VTs are booked in `tx`, so call it in the
/// transaction that also writes the garage rows; on rollback nothing counts.
/// Locks the catalog rows of the requested types (like upstream `vt_add`) and
/// the pilot's counter rows, so two purchases of one pilot cannot both use
/// the last place.
pub async fn authorize_purchase(
    tx: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    vt_types: &[u16],
) -> Result<PurchaseCheck, sqlx::Error> {
    decide_purchase(tx, player, faction, vt_types, true).await
}

/// [`authorize_purchase`] without booking and without locks: the same
/// decision for the server check before the purchase (W829,
/// `checks::purchase_rules`). Writes nothing; the purchase itself decides
/// again with [`authorize_purchase`] in its own transaction.
pub async fn preview_purchase(
    c: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    vt_types: &[u16],
) -> Result<PurchaseCheck, sqlx::Error> {
    decide_purchase(c, player, faction, vt_types, false).await
}

/// The decision of [`authorize_purchase`]; `book` = lock and book the counters.
async fn decide_purchase(
    tx: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    vt_types: &[u16],
    book_it: bool,
) -> Result<PurchaseCheck, sqlx::Error> {
    let (round, turn) = current_turn(tx).await?;
    let mut check = PurchaseCheck { round, turn, ..Default::default() };
    if vt_types.is_empty() {
        return Ok(check);
    }

    let ids: Vec<i16> = vt_types.iter().filter_map(|&t| i16::try_from(t).ok()).collect();
    let sql = if book_it {
        "SELECT \"type\", faction, class, capcom_cost, turn, vtstock FROM shop
         WHERE \"type\" = ANY($1) AND class IS NOT NULL AND capcom_cost IS NOT NULL
         ORDER BY \"type\" FOR UPDATE"
    } else {
        "SELECT \"type\", faction, class, capcom_cost, turn, vtstock FROM shop
         WHERE \"type\" = ANY($1) AND class IS NOT NULL AND capcom_cost IS NOT NULL
         ORDER BY \"type\""
    };
    let rows: Vec<CatalogRow> = sqlx::query_as(sql).bind(&ids).fetch_all(&mut *tx).await?;

    // Limits of the requested limited classes (counter rows locked for this pilot).
    let wants = |c: VtClass| rows.iter().any(|r| VtClass::from_db(&r.class) == Some(c) && same_side(r.faction, faction));
    let mut left_weak = None;
    if wants(VtClass::Gen2Weak) {
        let s = limit_state(tx, player, faction, round, turn, VtClass::Gen2Weak, book_it).await?;
        left_weak = remaining(VtClass::Gen2Weak, s);
    }
    let mut left_jar_n = None;
    if wants(VtClass::JarN) {
        let s = limit_state(tx, player, faction, round, turn, VtClass::JarN, book_it).await?;
        left_jar_n = remaining(VtClass::JarN, s);
    }
    // Hangar place on this side (K10), serialised per pilot.
    // The preview neither locks nor uses vouchers (W832 merge of W829 + W830).
    let mut taken = 0u32;
    let mut count = 0u32;
    if !matches!(faction, Faction::None) {
        if book_it {
            super::hangar::lock_pilot(tx, player).await?;
        }
        taken = super::hangar::used(tx, player, faction).await?;
        count = super::hangar::vt_count(tx, player, faction).await?;
    }
    let mut vouchers_left: std::collections::HashMap<super::supply::Tier, u32> = std::collections::HashMap::new();
    let mut booked_weak = 0u32;
    let mut booked_jar_n = 0u32;

    for &t in vt_types {
        let row = rows.iter().find(|r| i32::from(r.vt_type) == i32::from(t));
        let Some(row) = row.filter(|r| same_side(r.faction, faction)) else {
            check.refused.push((t, Refusal::NotInCatalog));
            continue;
        };
        let Some(class) = VtClass::from_db(&row.class) else {
            check.refused.push((t, Refusal::NotInCatalog));
            continue;
        };
        if class == VtClass::Prize {
            check.refused.push((t, Refusal::Prize));
            continue;
        }
        if !released(class, faction, row.turn, turn) {
            check.refused.push((t, Refusal::NotReleased));
            continue;
        }
        let need = super::hangar::space(row.vt_type).unwrap_or(0);
        if !super::hangar::fits(taken, need) {
            check.refused.push((t, Refusal::Hangar));
            continue;
        }
        if !super::hangar::slots_fit(count, 1) {
            check.refused.push((t, Refusal::Slots));
            continue;
        }
        let left = match class {
            VtClass::Gen2Weak => left_weak.as_mut(),
            VtClass::JarN => left_jar_n.as_mut(),
            _ => None,
        };
        if let Some(left) = left {
            if *left == 0 {
                check.refused.push((t, Refusal::Limit));
                continue;
            }
            *left -= 1;
            match class {
                VtClass::Gen2Weak => booked_weak += 1,
                _ => booked_jar_n += 1,
            }
        }
        if class.by_claim() {
            let has = if book_it {
                super::supply::redeem_voucher(tx, round, player, faction, row.vt_type).await?
            } else {
                preview_voucher(tx, round, player, faction, row.vt_type, &mut vouchers_left).await?
            };
            if !has {
                check.refused.push((t, Refusal::NoVoucher));
                continue;
            }
        }
        taken += need;
        count += 1;
        check.granted.push(t);
    }

    if book_it {
        book(tx, player, faction, round, turn, VtClass::Gen2Weak, booked_weak).await?;
        book(tx, player, faction, round, turn, VtClass::JarN, booked_jar_n).await?;
    }
    Ok(check)
}

/// Voucher check of [`preview_purchase`]: like
/// [`super::supply::redeem_voucher`], but only counts the pilot's open
/// vouchers of the type's tier (per request, in `left`) and writes nothing.
async fn preview_voucher(
    c: &mut PgConnection,
    round: i16,
    player: Uuid,
    faction: Faction,
    vt_type: i16,
    left: &mut std::collections::HashMap<super::supply::Tier, u32>,
) -> Result<bool, sqlx::Error> {
    let Some(tier) = super::supply::tier_of(c, vt_type).await? else { return Ok(false) };
    let n = match left.get(&tier) {
        Some(&n) => n,
        None => super::supply::held_for_type(c, round, player, faction, vt_type).await?,
    };
    left.insert(tier, n.saturating_sub(1));
    Ok(n > 0)
}

/// Price of VTs under the campaign rules: Capcom price per type (types
/// without a catalog row cost nothing; they are refused anyway).
pub async fn capcom_price(c: &mut PgConnection, vt_types: &[u16]) -> Result<i64, sqlx::Error> {
    let ids: Vec<i16> = vt_types.iter().filter_map(|&t| i16::try_from(t).ok()).collect();
    let rows: Vec<(i16, i32)> =
        sqlx::query_as("SELECT \"type\", capcom_cost FROM shop WHERE \"type\" = ANY($1) AND capcom_cost IS NOT NULL")
            .bind(&ids)
            .fetch_all(&mut *c)
            .await?;
    Ok(ids
        .iter()
        .filter_map(|t| rows.iter().find(|(r, _)| r == t).map(|&(_, cost)| i64::from(cost)))
        .sum())
}

/// ShopList of a pilot under the campaign rules: `(type, limit, cost)` per VT
/// the pilot can buy now. Released VTs of the pilot's side at the Capcom
/// price; Gen 1 without a limit, weak Gen 2 and Jaralaccs N with what is left
/// of the pilot's limits, claim classes with the pilot's vouchers (K08), all
/// at most what still fits into the hangar (K10). VTs the pilot cannot buy
/// (limit 0) are left out; the game would hide them anyway.
pub async fn shop_offer(c: &mut PgConnection, player: Uuid, faction: Faction) -> Result<Vec<(u16, u32, u16)>, sqlx::Error> {
    if matches!(faction, Faction::None) {
        return Ok(Vec::new());
    }
    let (round, turn) = current_turn(c).await?;
    let rows: Vec<CatalogRow> = sqlx::query_as(
        "SELECT \"type\", faction, class, capcom_cost, turn, vtstock FROM shop
         WHERE faction = $1 AND class IS NOT NULL AND capcom_cost IS NOT NULL ORDER BY \"type\"",
    )
    .bind(faction)
    .fetch_all(&mut *c)
    .await?;
    let mut left: std::collections::HashMap<&'static str, Option<u32>> = std::collections::HashMap::new();
    let free = super::hangar::CAPACITY.saturating_sub(super::hangar::used(c, player, faction).await?);
    let free_slots = super::hangar::VT_SLOTS.saturating_sub(super::hangar::vt_count(c, player, faction).await?);
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let Some(class) = VtClass::from_db(&row.class) else { continue };
        if class == VtClass::Prize || !released(class, faction, row.turn, turn) {
            continue;
        }
        let limit = match class {
            VtClass::Gen2Weak | VtClass::JarN => {
                let l = match left.get(class.as_db()) {
                    Some(&l) => l,
                    None => {
                        let s = limit_state(c, player, faction, round, turn, class, false).await?;
                        let l = remaining(class, s);
                        left.insert(class.as_db(), l);
                        l
                    }
                };
                l.unwrap_or(u32::MAX)
            }
            _ if class.by_claim() => super::supply::held_for_type(c, round, player, faction, row.vt_type).await?,
            _ => u32::MAX,
        };
        let limit = match super::hangar::space(row.vt_type) {
            Some(need) if super::hangar::configured() => limit.min(free / need),
            _ => limit,
        };
        let limit = limit.min(free_slots);
        if limit > 0 {
            out.push((row.vt_type as u16, limit, shop_cost(row.capcom_cost)));
        }
    }
    Ok(out)
}

/// VtAdd under the campaign rules: [`authorize_purchase`], then serial numbers
/// and garage rows for the granted VTs, all in one transaction. Returns the
/// status byte (0, or [`VT_ADD_REFUSED`] when something was not handed out)
/// and `(type, serial)` of every new VT. The upstream stock is not used:
/// claim classes need a voucher, the others are limited per pilot.
pub async fn buy(c: &mut PgConnection, player: Uuid, faction: Faction, request: &[u16]) -> Result<(u8, Vec<(u16, u32)>), sqlx::Error> {
    let mut tx = sqlx::Connection::begin(c).await?;
    let check = authorize_purchase(&mut tx, player, faction, request).await?;
    let mut counts: Vec<(u16, i64)> = Vec::new();
    for &t in &check.granted {
        match counts.iter_mut().find(|(u, _)| *u == t) {
            Some((_, n)) => *n += 1,
            None => counts.push((t, 1)),
        }
    }
    let mut out = Vec::with_capacity(check.granted.len());
    for (t, n) in counts {
        let first: i64 = sqlx::query_scalar(
            "UPDATE shop SET \"serial\" = \"serial\" + $2 WHERE \"type\" = $1 RETURNING \"serial\" - $2",
        )
        .bind(t as i16)
        .bind(n)
        .fetch_one(&mut *tx)
        .await?;
        for i in 0..n {
            let serial = first + i;
            sqlx::query("INSERT INTO garage (xuid, \"type\", \"serial\", faction) VALUES ($1, $2, $3, $4)")
                .bind(player)
                .bind(t as i16)
                .bind(serial)
                .bind(faction)
                .execute(&mut *tx)
                .await?;
            out.push((t, serial as u32));
        }
    }
    tx.commit().await?;
    Ok((check.status(), out))
}

fn same_side(a: Faction, b: Faction) -> bool {
    a as u8 == b as u8 && !matches!(b, Faction::None)
}

/// Limit state of one class for a pilot and side in (round, turn). With
/// `lock` (inside the purchase transaction) the pilot's counter row is created
/// with 0 if missing and locked.
pub async fn limit_state(
    c: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    round: i16,
    turn: i16,
    class: VtClass,
    lock: bool,
) -> Result<LimitState, sqlx::Error> {
    if matches!(faction, Faction::None) {
        return Ok(LimitState::default());
    }
    if lock {
        sqlx::query(
            "INSERT INTO purchase_count (player_id, faction, round, turn, class) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT DO NOTHING",
        )
        .bind(player)
        .bind(faction)
        .bind(round)
        .bind(turn)
        .bind(class.as_db())
        .execute(&mut *c)
        .await?;
    }
    let sql = if lock {
        "SELECT bought FROM purchase_count
         WHERE (player_id, faction, round, turn, class) = ($1, $2, $3, $4, $5) FOR UPDATE"
    } else {
        "SELECT bought FROM purchase_count
         WHERE (player_id, faction, round, turn, class) = ($1, $2, $3, $4, $5)"
    };
    let bought: i32 = sqlx::query_scalar(sql)
        .bind(player)
        .bind(faction)
        .bind(round)
        .bind(turn)
        .bind(class.as_db())
        .fetch_optional(&mut *c)
        .await?
        .unwrap_or(0);
    let owned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM garage g JOIN shop s USING (\"type\")
         WHERE g.xuid = $1 AND g.faction = $2 AND s.class = $3",
    )
    .bind(player)
    .bind(faction)
    .bind(class.as_db())
    .fetch_one(&mut *c)
    .await?;
    let battles = rated_battles(c, player, faction, round, turn).await?;
    Ok(LimitState { battles, bought: bought as u32, owned: owned as u32 })
}

async fn book(
    c: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    round: i16,
    turn: i16,
    class: VtClass,
    n: u32,
) -> Result<(), sqlx::Error> {
    if n == 0 {
        return Ok(());
    }
    sqlx::query(
        "UPDATE purchase_count SET bought = bought + $6
         WHERE (player_id, faction, round, turn, class) = ($1, $2, $3, $4, $5)",
    )
    .bind(player)
    .bind(faction)
    .bind(round)
    .bind(turn)
    .bind(class.as_db())
    .bind(n as i32)
    .execute(c)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Rated battles (interface to W820/K01)

/// Rated battles of a pilot on a side in (round, turn), for the purchase
/// limits (K07).
///
/// W829: the scored battles of the result pairing (W820/K01): settled,
/// paired, not annulled; one row per battle and pilot. Counted on the side
/// the pilot played (`faction`; a JAR pilot's battles count for JAR,
/// whichever side he fought for). W835: with the bot-only battles up to the
/// cap (view `battle_counted_pilot`): a real battle against bots of at least
/// 5 minutes; 6 of them alone never lift the weak Gen 2 limit above its
/// floor ((6 + 1) / 3 = 2) and add at most 3 Jaralaccs N purchases.
pub async fn rated_battles(
    c: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    round: i16,
    turn: i16,
) -> Result<u32, sqlx::Error> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM battle_counted_pilot
         WHERE player_id = $1 AND faction = $2 AND round = $3 AND turn = $4",
    )
    .bind(player)
    .bind(faction)
    .bind(round)
    .bind(turn)
    .fetch_one(c)
    .await?;
    Ok(n as u32)
}

/// Rated battles per pilot and side in (round, turn): `(pilot, side,
/// battles)`, for the claims and active pilots of K08 ([`super::supply`]).
/// From the scored battles like [`rated_battles`] (W832 merge: switched
/// from `gateway_result` to `battle_scored_pilot`).
pub async fn rated_battles_by_pilot(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
) -> Result<Vec<(Uuid, Faction, u32)>, sqlx::Error> {
    let rows: Vec<(Uuid, Faction, i64)> = sqlx::query_as(
        "SELECT player_id, faction, count(*) FROM battle_scored_pilot
         WHERE round = $1 AND turn = $2
         GROUP BY player_id, faction ORDER BY player_id, faction",
    )
    .bind(round)
    .bind(turn)
    .fetch_all(c)
    .await?;
    Ok(rows.into_iter().map(|(p, f, n)| (p, f, n as u32)).collect())
}

/// W852 (user decision 12.12.2026): battles per pilot and side in (round,
/// turn) for the **claims** (K08): the scored battles plus the battles
/// against a bot party up to the cap (view `battle_counted_pilot`, like the
/// purchase limits): a turn with only bot battles is an active turn, and they
/// count in the split by side. Bounded by the rules of the bot results: at
/// most `bot_only_battles_per_turn` (6) per host and turn, at least
/// `bot_min_battle_secs` (300 s), one open plan per host. The active pilots
/// and the underdog activity stay with the scored battles
/// ([`rated_battles_by_pilot`], [`rated_battles_by_side`]).
pub async fn claim_battles_by_pilot(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
) -> Result<Vec<(Uuid, Faction, u32)>, sqlx::Error> {
    let rows: Vec<(Uuid, Faction, i64)> = sqlx::query_as(
        "SELECT player_id, faction, count(*) FROM battle_counted_pilot
         WHERE round = $1 AND turn = $2
         GROUP BY player_id, faction ORDER BY player_id, faction",
    )
    .bind(round)
    .bind(turn)
    .fetch_all(c)
    .await?;
    Ok(rows.into_iter().map(|(p, f, n)| (p, f, n as u32)).collect())
}

/// Rated battles per side in (round, turn) (pilot battles, the activity of
/// the underdog factor), from the scored battles like [`rated_battles`]:
/// grouped by the side the pilots played, so JAR mercenaries never add to the
/// activity of HSD, PRF or RB (as before W829).
pub async fn rated_battles_by_side(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
) -> Result<Vec<(Faction, u32)>, sqlx::Error> {
    let rows: Vec<(Faction, i64)> = sqlx::query_as(
        "SELECT faction, count(*) FROM battle_scored_pilot
         WHERE round = $1 AND turn = $2
         GROUP BY faction",
    )
    .bind(round)
    .bind(turn)
    .fetch_all(c)
    .await?;
    Ok(rows.into_iter().map(|(f, n)| (f, n as u32)).collect())
}

// ---------------------------------------------------------------------------
// Underdog and farm brake (K13)

/// Highest underdog factor.
pub const UNDERDOG_MAX: f64 = 1.2;
/// JAR underdog bonus per won battle, in supply points.
pub const JAR_UNDERDOG_BONUS: u32 = 2000;

/// Sides at war in `turn` (the underdog compares only these): HSD and PRF,
/// RB from turn 3. JAR never.
pub fn war_sides(turn: i16) -> Vec<Faction> {
    let mut v = vec![Faction::Hsd, Faction::Prf];
    if turn >= 3 {
        v.push(Faction::Rb);
    }
    v
}

/// Underdog factor per side from the activity of the measured turn:
/// `min(1.2, sqrt(activity of the biggest side / own activity))`, 1 for the
/// biggest side (KONZEPT_KAMPAGNE_VERLAUF §4.4, `faction_sim.py`). Only the
/// sides of [`war_sides`] of `measured_turn`; a side without battles gets the
/// maximum as long as another side was active; without any activity all get 1.
pub fn underdog_factors(activity: &[(Faction, u32)], measured_turn: i16) -> Vec<(Faction, u32, f64)> {
    let sides = war_sides(measured_turn);
    let act = |f: Faction| {
        activity
            .iter()
            .filter(|(g, _)| *g as u8 == f as u8)
            .map(|&(_, n)| n)
            .sum::<u32>()
    };
    let big = sides.iter().map(|&f| act(f)).max().unwrap_or(0);
    sides
        .into_iter()
        .map(|f| {
            let own = act(f);
            let factor = if own >= big {
                1.0
            } else if own == 0 {
                UNDERDOG_MAX
            } else {
                UNDERDOG_MAX.min((f64::from(big) / f64::from(own)).sqrt())
            };
            (f, own, factor)
        })
        .collect()
}

/// Underdog bonus of a JAR pilot for one battle: 2 000 SP when they fought
/// for a side with less activity (underdog factor above 1) and won.
pub fn jar_underdog_bonus(pilot_side: Faction, fought_for_factor: f64, won: bool) -> u32 {
    if matches!(pilot_side, Faction::Jar) && won && fought_for_factor > 1.0 {
        JAR_UNDERDOG_BONUS
    } else {
        0
    }
}

/// Underdog factor of a side in (round, turn); 1 for JAR, a side without a
/// row or before the first change wrote one.
pub async fn underdog_factor(c: &mut PgConnection, round: i16, turn: i16, faction: Faction) -> Result<f64, sqlx::Error> {
    if !matches!(faction, Faction::Hsd | Faction::Prf | Faction::Rb) {
        return Ok(1.0);
    }
    let f: Option<f64> =
        sqlx::query_scalar("SELECT factor FROM underdog WHERE round = $1 AND turn = $2 AND faction = $3")
            .bind(round)
            .bind(turn)
            .bind(faction)
            .fetch_optional(c)
            .await?;
    Ok(f.unwrap_or(1.0))
}

/// Compute and store the underdog factors of (round, turn) from the rated
/// battles of the measured turn. Idempotent (same rows again).
pub async fn store_underdog(
    c: &mut PgConnection,
    measured: (i16, i16),
    for_turn: (i16, i16),
) -> Result<Vec<(Faction, u32, f64)>, sqlx::Error> {
    let activity = rated_battles_by_side(c, measured.0, measured.1).await?;
    let factors = underdog_factors(&activity, measured.1);
    for &(f, act, factor) in &factors {
        sqlx::query(
            "INSERT INTO underdog (round, turn, faction, activity, factor) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (round, turn, faction) DO UPDATE SET activity = EXCLUDED.activity, factor = EXCLUDED.factor",
        )
        .bind(for_turn.0)
        .bind(for_turn.1)
        .bind(f)
        .bind(act as i32)
        .bind(factor)
        .execute(&mut *c)
        .await?;
    }
    Ok(factors)
}

/// Farm brake: divisor of the war and ranking points of the `n`-th rated
/// battle (1-based) of a pilot in one sector and turn: 1–6 full (1), 7–12 half
/// (2), from 13 a quarter (4). Mission pay (supply points) is never braked,
/// and there is no reduction for meeting the same opponent again.
pub fn farm_divisor(n: u32) -> i64 {
    match n {
        0..=6 => 1,
        7..=12 => 2,
        _ => 4,
    }
}

/// Points after the farm brake (rounded down).
pub fn farm_points(points: i64, n: u32) -> i64 {
    points.div_euclid(farm_divisor(n))
}

/// Position of a result among the pilot's rated battles in its sector and turn
/// (1-based, by arrival), the `n` of [`farm_divisor`]. Rated battles as in
/// [`rated_battles`]; `None` when the result is not part of a scored battle.
pub async fn farm_battle_number(c: &mut PgConnection, result_id: i64) -> Result<Option<u32>, sqlx::Error> {
    let n: Option<i64> = sqlx::query_scalar(
        "SELECT count(*) FROM battle_scored_pilot s
         JOIN gateway_result g ON g.result_id = s.result_id
         JOIN battle_scored_pilot rs ON rs.result_id = $1
         JOIN gateway_result r ON r.result_id = rs.result_id
         WHERE s.player_id = rs.player_id AND s.round = rs.round AND s.turn = rs.turn AND s.\"map\" = rs.\"map\"
           AND (g.at, g.result_id) <= (r.at, r.result_id)
         GROUP BY rs.result_id",
    )
    .bind(result_id)
    .fetch_optional(c)
    .await?;
    Ok(n.map(|n| n as u32))
}
