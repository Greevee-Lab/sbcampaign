// SPDX-License-Identifier: AGPL-3.0-only
//! Hangar, trade and captures of the Steelbound campaign rules (W830: K10).
//!
//! Rules: `KONZEPT_KAMPAGNE.md` §3.3 and §3.4, `KONZEPT_KAMPAGNE_VERLAUF.md`
//! §4.3.
//!
//! - **Hangar:** 600 per pilot and side; a VT takes its game value (VT table
//!   `+0xA0`, Gen 1 ~10-20, Gen 2 ~30-65, Gen 3 ~70-100). A destroyed VT frees
//!   its place at once (the garage row is gone). Checked for purchases
//!   ([`super::economy::authorize_purchase`]), captures and trades.
//! - **Values:** game data, not in the repository. They are read from the
//!   server configuration, the same table as the server check of W820:
//!   `[server_checks] vt = { "<type>" = [value, generation], ... }`; this
//!   module uses the value. Without the table the hangar is not checked and
//!   trades are refused (values unknown); a type missing in the table takes
//!   no place.
//! - **Trade:** only VT for VT, values at most 30 % apart
//!   ([`values_close`]), by offer and acceptance ([`offer`], [`accept`]), so
//!   the two pilots need not be online at the same time. The game's own trade
//!   (`TradeVT`, both online) is checked the same way ([`trade_allowed`]).
//! - **Captures:** like the original; which VTs may be captured is the
//!   server check of W820 (K02, "only from the same battle"). This module
//!   only checks the hangar place ([`capture`]): a VT without place is lost,
//!   a strong Gen 2 / Gen 3 then goes back to the pool by Time of Death
//!   (KONZEPT §3.4 "ohne Platz: Pool").

use super::supply;
use crate::client::Faction;
#[cfg(test)]
use chrono::Duration as ChronoDuration;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use std::collections::HashMap;
use std::sync::OnceLock;
use uuid::Uuid;

/// Hangar place per pilot and side.
pub const CAPACITY: u32 = 600;
/// W935 Nachtrag 2: VTs per pilot and side, the slots of the game's VT list
/// (pilot record `+0x3C`, 60 entries; the game writes the server's list into
/// them without a bound, a 61st would overwrite the item counters behind).
/// Checked on every way into a garage, with or without the campaign rules:
/// purchase, capture, award, trade; `VtOwned` never lists more.
pub const VT_SLOTS: u32 = 60;
/// How long a trade offer stays open (the round's end closes it earlier).
#[cfg(test)]
pub const OFFER_DAYS: i64 = 7;

// ---------------------------------------------------------------------------
// Values (configuration)

static SPACE: OnceLock<HashMap<i16, u32>> = OnceLock::new();

/// Values per VT type from `[server_checks] vt` (first element of each pair).
pub fn parse_space(root: &toml::Table) -> Result<HashMap<i16, u32>, String> {
    let mut out = HashMap::new();
    let Some(vt) = root.get("server_checks").and_then(|t| t.get("vt")) else { return Ok(out) };
    let vt = vt.as_table().ok_or("server_checks.vt: not a table")?;
    for (k, v) in vt {
        let ty: i16 = k.parse().map_err(|_| format!("server_checks.vt: bad VT type {k:?}"))?;
        let value = v
            .as_array()
            .and_then(|a| a.first())
            .and_then(|x| x.as_integer())
            .filter(|x| (1..=1000).contains(x))
            .ok_or_else(|| format!("server_checks.vt.{k} must start with a value 1..1000"))?;
        out.insert(ty, value as u32);
    }
    Ok(out)
}

/// Read the values once at start (`main`).
pub fn init(root: &toml::Table) -> Result<(), String> {
    let _ = SPACE.set(parse_space(root)?);
    Ok(())
}

/// Set the values when nothing set them yet (tests).
#[cfg(test)]
pub fn init_with(values: HashMap<i16, u32>) {
    let _ = SPACE.set(values);
}

/// Are values configured?
pub fn configured() -> bool {
    SPACE.get().is_some_and(|m| !m.is_empty())
}

/// Hangar place of a VT type (`None`: unknown).
pub fn space(vt_type: i16) -> Option<u32> {
    SPACE.get().and_then(|m| m.get(&vt_type).copied())
}

/// Place of a VT for the hangar sum (unknown: none).
fn place(vt_type: i16) -> u32 {
    space(vt_type).unwrap_or(0)
}

/// Does `add` still fit into a hangar with `used` taken?
pub fn fits(used: u32, add: u32) -> bool {
    !configured() || used.saturating_add(add) <= CAPACITY
}

/// Do `add` more VTs still fit into a side's VT list with `count` taken
/// ([`VT_SLOTS`])?
pub fn slots_fit(count: u32, add: u32) -> bool {
    count.saturating_add(add) <= VT_SLOTS
}

/// Trade rule: the values are at most 30 % apart, measured on the larger
/// (`|a - b| <= 0.3 x max`); both must be known and above 0. KONZEPT example:
/// Prominence M2 (60) for Siegeszug (60) yes, Quasar (85) for Vitzh (10) no.
pub fn values_close(a: u32, b: u32) -> bool {
    a > 0 && b > 0 && 10 * a.abs_diff(b) <= 3 * a.max(b)
}

// ---------------------------------------------------------------------------
// Database

/// Serialise hangar changes of one pilot (purchase, capture, trade) until the
/// end of the transaction.
pub async fn lock_pilot(c: &mut PgConnection, player: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(super::locks::PILOT)
        .bind(player)
        .execute(c)
        .await?;
    Ok(())
}

/// [`lock_pilot`] for several pilots in one order (sorted, each once), so
/// two transactions that lock the same pilots cannot wait for each other
/// (trade, settlement, item hand-over; W937: one helper instead of a copy at
/// every such place).
pub async fn lock_pilots(c: &mut PgConnection, players: &[Uuid]) -> Result<(), sqlx::Error> {
    let mut sorted = players.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for p in sorted {
        lock_pilot(&mut *c, p).await?;
    }
    Ok(())
}

/// [`lock_pilot`] only if it is free now (W932 S2: a lock out of the sorted
/// order is never waited for). `true`: held (also when this transaction
/// held it already).
pub async fn try_lock_pilot(c: &mut PgConnection, player: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1, hashtext($2::text))").bind(super::locks::PILOT).bind(player).fetch_one(c).await
}

/// Place taken in a pilot's hangar on a side.
pub async fn used(c: &mut PgConnection, player: Uuid, faction: Faction) -> Result<u32, sqlx::Error> {
    let types: Vec<i16> = sqlx::query_scalar("SELECT \"type\" FROM garage WHERE xuid = $1 AND faction = $2")
        .bind(player)
        .bind(faction)
        .fetch_all(c)
        .await?;
    Ok(types.iter().map(|&t| place(t)).sum())
}

/// VTs in a pilot's garage on a side (sortied ones too: they come back),
/// for [`VT_SLOTS`].
pub async fn vt_count(c: &mut PgConnection, player: Uuid, faction: Faction) -> Result<u32, sqlx::Error> {
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM garage WHERE xuid = $1 AND faction = $2")
        .bind(player)
        .bind(faction)
        .fetch_one(c)
        .await?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// W935 Nachtrag 2: does a swap keep both VT lists within [`VT_SLOTS`]? `a`
/// gives `a.2` and takes `b.2` onto side `a.1`, `b` the other way round.
/// Takes both pilots' locks ([`lock_pilots`]) so the count holds until
/// the end of the transaction. A side over the bound already (data from
/// before the bound) may still trade as long as its list does not grow.
pub async fn swap_slots(
    c: &mut PgConnection,
    a: (Uuid, Faction, &[(i16, i64)]),
    b: (Uuid, Faction, &[(i16, i64)]),
) -> Result<bool, sqlx::Error> {
    lock_pilots(c, &[a.0, b.0]).await?;
    for (me, other) in [(a, b), (b, a)] {
        let (player, side, gives) = me;
        let before = vt_count(c, player, side).await?;
        let mut leaving = 0u32;
        for &(t, s) in gives {
            if garage_vt(c, t, s).await?.is_some_and(|g| g.xuid == player && g.faction as u8 == side as u8) {
                leaving += 1;
            }
        }
        let after = before.saturating_sub(leaving).saturating_add(other.2.len() as u32);
        if after > VT_SLOTS && after > before {
            return Ok(false);
        }
    }
    Ok(true)
}

/// VtCapture under the campaign rules, after the capture check of W820: the
/// VTs that fit go to the captor's hangar (like upstream: the row moves or is
/// created) and do not come back by Time of Death; a VT without place is lost
/// (the loser's row goes too) and a strong Gen 2 / Gen 3 goes back to its
/// side's pool by Time of Death. Returns the captured VTs.
pub async fn capture(
    c: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    vts: &[(u16, u32)],
    now: DateTime<Utc>,
    turn_minutes: Option<u32>,
) -> Result<Vec<(u16, u32)>, sqlx::Error> {
    let mut tx = sqlx::Connection::begin(c).await?;
    lock_pilot(&mut tx, player).await?;
    let mut taken = used(&mut tx, player, faction).await?;
    let mut count = vt_count(&mut tx, player, faction).await?;
    let mut out = Vec::with_capacity(vts.len());
    for &(t, s) in vts {
        let (ty, serial) = (t as i16, i64::from(s));
        // W935 Nachtrag 2: a full VT list (60) is no place either.
        if fits(taken, place(ty)) && slots_fit(count, 1) {
            sqlx::query(
                "INSERT INTO garage (\"type\", \"serial\", xuid, faction) VALUES ($3, $4, $1, $2)
                 ON CONFLICT (\"type\", \"serial\") DO UPDATE SET sortied = false, faction = excluded.faction, xuid = excluded.xuid",
            )
            .bind(player)
            .bind(faction)
            .bind(ty)
            .bind(serial)
            .execute(&mut *tx)
            .await?;
            supply::cancel_time_of_death(&mut tx, ty, serial, now).await?;
            taken += place(ty);
            count += 1;
            out.push((t, s));
        } else {
            let lost: Option<Faction> = sqlx::query_scalar(
                "DELETE FROM garage WHERE \"type\" = $1 AND \"serial\" = $2 AND xuid <> $3 RETURNING faction",
            )
            .bind(ty)
            .bind(serial)
            .bind(player)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(f) = lost {
                supply::note_time_of_death(&mut tx, ty, serial, f, now, turn_minutes).await?;
            }
            // Without a row the loser's VtDel already noted the return.
        }
    }
    tx.commit().await?;
    Ok(out)
}

/// One VT of a garage.
#[derive(Clone, Copy, sqlx::FromRow)]
pub struct GarageVt {
    pub xuid: Uuid,
    #[sqlx(rename = "type")]
    pub vt_type: i16,
    pub serial: i64,
    pub faction: Faction,
    pub sortied: bool,
}

async fn garage_vt(c: &mut PgConnection, vt_type: i16, serial: i64) -> Result<Option<GarageVt>, sqlx::Error> {
    sqlx::query_as("SELECT xuid, \"type\", \"serial\", faction, sortied FROM garage WHERE \"type\" = $1 AND \"serial\" = $2 FOR UPDATE")
        .bind(vt_type)
        .bind(serial)
        .fetch_optional(c)
        .await
}

/// Why a trade is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeRefusal {
    /// A VT is not (any more) in the pilot's garage, or is sortied.
    NotOwned,
    /// Nothing for something (VT against VT only).
    Empty,
    /// A value is unknown (no configuration for the type).
    UnknownValue,
    /// Values more than 30 % apart.
    Values,
    /// A hangar would be over 600 after the trade.
    Hangar,
    /// A VT list would be over [`VT_SLOTS`] after the trade (W935 Nachtrag 2).
    Slots,
    /// Offer unknown, not for this pilot, or no longer open.
    #[cfg(test)]
    NoOffer,
    /// Offer expired (time or round over).
    #[cfg(test)]
    Expired,
}

impl TradeRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotOwned => "vt_not_owned",
            Self::Empty => "vt_for_vt_only",
            Self::UnknownValue => "value_unknown",
            Self::Values => "values_apart",
            Self::Hangar => "hangar_full",
            Self::Slots => "garage_full",
            #[cfg(test)]
            Self::NoOffer => "no_offer",
            #[cfg(test)]
            Self::Expired => "offer_expired",
        }
    }
}

/// Value sum of a list of VT types (`None` when one is unknown).
fn value_sum(types: &[i16]) -> Option<u32> {
    types.iter().map(|&t| space(t)).sum()
}

/// Rule check of a swap: `a` gives `a_gives` and takes `b_gives`, `b` the
/// other way round. Every VT must be in its giver's garage and not sortied,
/// both lists non-empty, the value sums at most 30 % apart, and both hangars
/// within 600 and both VT lists within [`VT_SLOTS`] afterwards (a receiver
/// takes the VTs on `*_side`).
pub async fn swap_check(
    c: &mut PgConnection,
    a: (Uuid, Faction, &[(i16, i64)]),
    b: (Uuid, Faction, &[(i16, i64)]),
) -> Result<Result<(), TradeRefusal>, sqlx::Error> {
    if a.2.is_empty() || b.2.is_empty() {
        return Ok(Err(TradeRefusal::Empty));
    }
    lock_pilots(c, &[a.0, b.0]).await?;
    // Rows of the giver; the place they free on the receiving side.
    let mut freed = [0u32; 2];
    for (i, (giver, side, list)) in [a, b].into_iter().enumerate() {
        for &(t, s) in list {
            match garage_vt(c, t, s).await? {
                Some(g) if g.xuid == giver && !g.sortied => {
                    if g.faction as u8 == side as u8 {
                        freed[i] += place(t);
                    }
                }
                _ => return Ok(Err(TradeRefusal::NotOwned)),
            }
        }
    }
    let types = |l: &[(i16, i64)]| l.iter().map(|&(t, _)| t).collect::<Vec<_>>();
    let (Some(va), Some(vb)) = (value_sum(&types(a.2)), value_sum(&types(b.2))) else {
        return Ok(Err(TradeRefusal::UnknownValue));
    };
    if !values_close(va, vb) {
        return Ok(Err(TradeRefusal::Values));
    }
    for (i, (p, side, _)) in [a, b].into_iter().enumerate() {
        let takes = if i == 0 { vb } else { va };
        let now_used = used(c, p, side).await?;
        if !fits(now_used.saturating_sub(freed[i]), takes) {
            return Ok(Err(TradeRefusal::Hangar));
        }
    }
    if !swap_slots(c, a, b).await? {
        return Ok(Err(TradeRefusal::Slots));
    }
    Ok(Ok(()))
}

/// The game's own trade (`TradeVT`, both online) under the campaign rules:
/// the same check as an offer. `Err` carries the trade error text.
pub async fn trade_allowed(
    c: &mut PgConnection,
    a: (Uuid, Faction, &[(u16, u32)]),
    b: (Uuid, Faction, &[(u16, u32)]),
) -> Result<(), &'static str> {
    let conv = |l: &[(u16, u32)]| l.iter().map(|&(t, s)| (t as i16, i64::from(s))).collect::<Vec<_>>();
    let (la, lb) = (conv(a.2), conv(b.2));
    match swap_check(c, (a.0, a.1, &la), (b.0, b.1, &lb)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(r)) => Err(r.as_str()),
        Err(_) => Err("database"),
    }
}

/// An open trade offer.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Offer {
    pub offer_id: i64,
    pub round: i16,
    pub from_player: Uuid,
    pub to_player: Uuid,
    pub give_type: i16,
    pub give_serial: i64,
    pub want_type: i16,
    pub want_serial: i64,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[cfg(test)]
async fn current_round(c: &mut PgConnection) -> Result<Option<i16>, sqlx::Error> {
    Ok(super::takt::latest_period(c).await?.map(|p| p.round))
}

/// Offer `give` (own VT) for `want` (the other pilot's VT). Checked now
/// (ownership, values, hangars) and again at the acceptance. Returns the
/// offer id.
#[cfg(test)]
pub async fn offer(
    c: &mut PgConnection,
    from: Uuid,
    to: Uuid,
    give: (i16, i64),
    want: (i16, i64),
    now: DateTime<Utc>,
) -> Result<Result<i64, TradeRefusal>, sqlx::Error> {
    if from == to {
        return Ok(Err(TradeRefusal::NotOwned));
    }
    let Some(round) = current_round(c).await? else { return Ok(Err(TradeRefusal::Expired)) };
    let mut tx = sqlx::Connection::begin(c).await?;
    let (Some(g), Some(w)) = (garage_vt(&mut tx, give.0, give.1).await?, garage_vt(&mut tx, want.0, want.1).await?) else {
        return Ok(Err(TradeRefusal::NotOwned));
    };
    if g.xuid != from || w.xuid != to {
        return Ok(Err(TradeRefusal::NotOwned));
    }
    if let Err(r) = swap_check(&mut tx, (from, g.faction, &[give]), (to, w.faction, &[want])).await? {
        return Ok(Err(r));
    }
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO trade_offer (round, from_player, to_player, give_type, give_serial, want_type, want_serial, created_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT DO NOTHING RETURNING offer_id",
    )
    .bind(round)
    .bind(from)
    .bind(to)
    .bind(give.0)
    .bind(give.1)
    .bind(want.0)
    .bind(want.1)
    .bind(now)
    .bind(now + ChronoDuration::days(OFFER_DAYS))
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    // The same pair already has an open offer: that one stands.
    Ok(id.ok_or(TradeRefusal::NoOffer))
}

#[cfg(test)]
async fn close_offer(c: &mut PgConnection, id: i64, state: &str, reason: Option<&str>, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE trade_offer SET state = $2, reason = $3, closed_at = $4 WHERE offer_id = $1")
        .bind(id)
        .bind(state)
        .bind(reason)
        .bind(now)
        .execute(c)
        .await?;
    Ok(())
}

/// Accept an offer made to `player`: everything is checked again; if it
/// holds, the two VTs change owner (each lands on the side of the VT its new
/// owner gave), else the offer fails with the reason.
#[cfg(test)]
pub async fn accept(c: &mut PgConnection, offer_id: i64, player: Uuid, now: DateTime<Utc>) -> Result<Result<(), TradeRefusal>, sqlx::Error> {
    let round = current_round(c).await?;
    let mut tx = sqlx::Connection::begin(c).await?;
    let o: Option<Offer> = sqlx::query_as(
        "SELECT offer_id, round, from_player, to_player, give_type, give_serial, want_type, want_serial, created_at, expires_at
         FROM trade_offer WHERE offer_id = $1 AND to_player = $2 AND state = 'open' FOR UPDATE",
    )
    .bind(offer_id)
    .bind(player)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(o) = o else { return Ok(Err(TradeRefusal::NoOffer)) };
    if o.expires_at <= now || Some(o.round) != round {
        close_offer(&mut tx, o.offer_id, "expired", None, now).await?;
        tx.commit().await?;
        return Ok(Err(TradeRefusal::Expired));
    }
    let give = (o.give_type, o.give_serial);
    let want = (o.want_type, o.want_serial);
    let rows = (garage_vt(&mut tx, give.0, give.1).await?, garage_vt(&mut tx, want.0, want.1).await?);
    let check = match rows {
        (Some(g), Some(w)) if g.xuid == o.from_player && w.xuid == o.to_player => {
            match swap_check(&mut tx, (o.from_player, g.faction, &[give]), (o.to_player, w.faction, &[want])).await? {
                Ok(()) => Ok((g.faction, w.faction)),
                Err(r) => Err(r),
            }
        }
        _ => Err(TradeRefusal::NotOwned),
    };
    let (from_side, to_side) = match check {
        Ok(s) => s,
        Err(r) => {
            close_offer(&mut tx, o.offer_id, "failed", Some(r.as_str()), now).await?;
            tx.commit().await?;
            return Ok(Err(r));
        }
    };
    for (vt, owner, side) in [(give, o.to_player, to_side), (want, o.from_player, from_side)] {
        sqlx::query("UPDATE garage SET xuid = $3, faction = $4, sortied = false WHERE \"type\" = $1 AND \"serial\" = $2")
            .bind(vt.0)
            .bind(vt.1)
            .bind(owner)
            .bind(side)
            .execute(&mut *tx)
            .await?;
    }
    close_offer(&mut tx, o.offer_id, "accepted", None, now).await?;
    // Other open offers with one of these VTs cannot work any more.
    sqlx::query(
        "UPDATE trade_offer SET state = 'failed', reason = 'vt_not_owned', closed_at = $5
         WHERE state = 'open' AND ((give_type, give_serial) IN (($1, $2), ($3, $4)) OR (want_type, want_serial) IN (($1, $2), ($3, $4)))",
    )
    .bind(give.0)
    .bind(give.1)
    .bind(want.0)
    .bind(want.1)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ok(()))
}

/// Decline (by the receiver) or cancel (by the sender) an open offer.
#[cfg(test)]
pub async fn withdraw(c: &mut PgConnection, offer_id: i64, player: Uuid, now: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE trade_offer SET state = CASE WHEN to_player = $2 THEN 'declined' ELSE 'cancelled' END, closed_at = $3
         WHERE offer_id = $1 AND state = 'open' AND $2 IN (from_player, to_player)",
    )
    .bind(offer_id)
    .bind(player)
    .bind(now)
    .execute(c)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Open offers to or from a pilot (expired ones are closed first).
#[cfg(test)]
pub async fn open_offers(c: &mut PgConnection, player: Uuid, now: DateTime<Utc>) -> Result<Vec<Offer>, sqlx::Error> {
    sqlx::query("UPDATE trade_offer SET state = 'expired', closed_at = $2 WHERE state = 'open' AND expires_at <= $2 AND $1 IN (from_player, to_player)")
        .bind(player)
        .bind(now)
        .execute(&mut *c)
        .await?;
    sqlx::query_as(
        "SELECT offer_id, round, from_player, to_player, give_type, give_serial, want_type, want_serial, created_at, expires_at
         FROM trade_offer WHERE state = 'open' AND $1 IN (from_player, to_player) ORDER BY offer_id",
    )
    .bind(player)
    .fetch_all(c)
    .await
}
