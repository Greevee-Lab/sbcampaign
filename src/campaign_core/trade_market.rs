// SPDX-License-Identifier: AGPL-3.0-only
//! W850: trade market of a side (KONZEPT_KAMPAGNE.md §3.3; launcher page
//! "Trade", Core API `CampaignService` trade calls).
//!
//! A pilot offers one of his VTs on his side and names the VT type he wants
//! for it; any other pilot of the same side may accept by giving one of his
//! VTs of that type. The two pilots need not be online at the same time.
//!
//! Rules, all checked here, on the server (and again at the acceptance):
//! - **VT for VT only**, one against one.
//! - **Values** at most 30 % apart ([`hangar::values_close`], on the game value
//!   of the offered VT and of the wanted type). Unknown values refuse.
//! - **Hangar:** both hangars of the side within 600 after the swap.
//! - **Side:** offer and acceptance only on the pilot's current side
//!   (`accounts.faction`), only with VTs in the garage of that side, not
//!   sortied. Security review 13.12.2026 (N1): the acceptance also checks the
//!   **offerer** under his lock (not banned, no suspended identity, still on
//!   the offer's side); a side change closes his offers of the old side
//!   ([`close_off_side`]), and the board leaves out offers of banned,
//!   suspended or moved pilots.
//! - **Turn:** only while the turn of the offer's round runs (`settings`, now
//!   before the end of the latest turn). An offer is open 7 days at most and
//!   only in its round.
//! - **Limits:** at most [`MAX_OPEN`] open offers per pilot, one open offer per
//!   VT.
//!
//! **Races.** Locks are always taken in the same order: the pilots' hangar
//! locks ([`hangar::lock_pilot`], sorted), then the offer row (`FOR UPDATE`),
//! then the garage rows. Two acceptances of one offer: the second waits for
//! the row and then finds it closed (`no_offer`); exactly one swap happens.
//!
//! **Privacy.** The board names an offer by a random handle and its pilot by
//! the display name only (the caller resolves it); player ids never leave
//! this module's callers.

use super::{hangar, takt};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

/// Most open offers per pilot.
pub const MAX_OPEN: i64 = 5;
/// How long an offer stays open (the round's end closes it earlier).
pub const OFFER_DAYS: i64 = 7;
/// Most offers of others on the board.
pub const MAX_BOARD: i64 = 100;
/// Most own offers on the board (open and closed in the last 7 days).
pub const MAX_OWN: i64 = 20;
/// Most own VTs listed.
pub const MAX_VTS: i64 = 64;

/// Why a trade call is refused (nothing changed, except where noted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketRefusal {
    /// No running turn (none yet, or the turn is over and the turn change due).
    NoTurn,
    /// The VT or the offer is not on the pilot's current side.
    Side,
    /// The VT is not (any more) in the pilot's garage.
    NotOwned,
    /// The VT is sortied (in a battle).
    Busy,
    /// A value is unknown (no configuration for the type).
    UnknownValue,
    /// Values more than 30 % apart.
    Values,
    /// A hangar would be over 600 after the swap.
    Hangar,
    /// Already [`MAX_OPEN`] open offers.
    TooMany,
    /// The VT is in another open offer.
    AlreadyOffered,
    /// Offer unknown, closed or taken (also: it failed now, see the row).
    NoOffer,
    /// Offer expired (time or round over); closed now.
    Expired,
    /// Accepting one's own offer.
    OwnOffer,
    /// The VT given is not of the wanted type.
    NotWanted,
}

impl MarketRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoTurn => "no_turn",
            Self::Side => "wrong_side",
            Self::NotOwned => "vt_not_owned",
            Self::Busy => "vt_busy",
            Self::UnknownValue => "value_unknown",
            Self::Values => "values_apart",
            Self::Hangar => "hangar_full",
            Self::TooMany => "too_many_offers",
            Self::AlreadyOffered => "already_offered",
            Self::NoOffer => "no_offer",
            Self::Expired => "offer_expired",
            Self::OwnOffer => "own_offer",
            Self::NotWanted => "not_wanted",
        }
    }
}

type Refused<T> = Result<Result<T, MarketRefusal>, sqlx::Error>;

/// The running turn: the latest `settings` row, if its end is still ahead.
pub async fn running_turn(c: &mut PgConnection, now: DateTime<Utc>) -> Result<Option<takt::Period>, sqlx::Error> {
    Ok(takt::latest_period(c).await?.filter(|p| p.period > now))
}

/// The pilot's current side ("hsd", "prf", "rb", "jar"; `None` without one).
async fn side_of(c: &mut PgConnection, player: Uuid) -> Result<Option<String>, sqlx::Error> {
    let s: Option<String> = sqlx::query_scalar("SELECT faction::text FROM accounts WHERE xuid = $1")
        .bind(player)
        .fetch_optional(c)
        .await?;
    Ok(s.filter(|s| s != "none"))
}

/// May the pilot's open offers still be taken (security review 13.12.2026,
/// N1)? Not with a campaign ban (`accounts.banned`) or a suspended identity
/// (the rule of the public export, `public::HIDDEN`), and only on the side
/// he is on now. Read under his pilot lock. Returns why not (the reason the
/// offer is closed with: `suspended` or `wrong_side`), `None` when it may.
async fn offerer_blocked(c: &mut PgConnection, player: Uuid, side: &str) -> Result<Option<&'static str>, sqlx::Error> {
    let (banned, suspended): (bool, bool) = sqlx::query_as(
        "SELECT COALESCE((SELECT banned FROM public.accounts WHERE xuid = $1), false),
                EXISTS (SELECT 1 FROM core.identity WHERE player_id = $1 AND suspended)",
    )
    .bind(player)
    .fetch_one(&mut *c)
    .await?;
    if banned || suspended {
        return Ok(Some("suspended"));
    }
    if side_of(c, player).await?.as_deref() != Some(side) {
        return Ok(Some(MarketRefusal::Side.as_str()));
    }
    Ok(None)
}

/// Close the pilot's open offers that are not on his current side
/// (`accounts.faction`; without a side all of them) as `failed` /
/// `wrong_side`: an offer holds only on the offerer's current side. Called
/// where the side changes (the game's SetUserFaction and DelUserInfo,
/// `command.rs`), after the change in the same transaction. An acceptance
/// holds the offer row (`FOR UPDATE`) while it checks the offerer: either it
/// finishes first (the swap happened before the side change) or it waits
/// for this transaction and finds the offer closed. Returns the number of
/// offers closed.
pub async fn close_off_side(c: &mut PgConnection, player: Uuid, now: DateTime<Utc>) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE trade_market m SET state = 'failed', reason = $2, closed_at = $3
         WHERE m.from_player = $1 AND m.state = 'open'
           AND m.side IS DISTINCT FROM (SELECT a.faction FROM accounts a WHERE a.xuid = $1)",
    )
    .bind(player)
    .bind(MarketRefusal::Side.as_str())
    .bind(now)
    .execute(c)
    .await?;
    Ok(r.rows_affected())
}

/// A garage row, locked.
struct Row {
    owner: Uuid,
    side: String,
    sortied: bool,
}

async fn garage_row(c: &mut PgConnection, vt_type: i16, serial: i64) -> Result<Option<Row>, sqlx::Error> {
    let r: Option<(Uuid, String, bool)> =
        sqlx::query_as("SELECT xuid, faction::text, sortied FROM garage WHERE \"type\" = $1 AND \"serial\" = $2 FOR UPDATE")
            .bind(vt_type)
            .bind(serial)
            .fetch_optional(c)
            .await?;
    Ok(r.map(|(owner, side, sortied)| Row { owner, side, sortied }))
}

/// Values of the two VT types, at most 30 % apart.
fn values(give: i16, want: i16) -> Result<(u32, u32), MarketRefusal> {
    let (Some(g), Some(w)) = (hangar::space(give), hangar::space(want)) else {
        return Err(MarketRefusal::UnknownValue);
    };
    if !hangar::values_close(g, w) {
        return Err(MarketRefusal::Values);
    }
    Ok((g, w))
}

/// Does the hangar still fit after giving `gives` and taking `takes`?
async fn hangar_after(c: &mut PgConnection, player: Uuid, side: &str, gives: u32, takes: u32) -> Result<bool, sqlx::Error> {
    let faction: crate::client::Faction = sqlx::query_scalar("SELECT $1::faction").bind(side).fetch_one(&mut *c).await?;
    let used = hangar::used(c, player, faction).await?;
    Ok(hangar::fits(used.saturating_sub(gives), takes))
}

async fn lock_pilots(c: &mut PgConnection, a: Uuid, b: Uuid) -> Result<(), sqlx::Error> {
    let mut both = [a, b];
    both.sort_unstable();
    hangar::lock_pilot(c, both[0]).await?;
    if both[1] != both[0] {
        hangar::lock_pilot(c, both[1]).await?;
    }
    Ok(())
}

/// Offer the own VT `give` for a VT of type `want_type`. Returns the handle.
pub async fn create(
    c: &mut PgConnection,
    player: Uuid,
    give: (i16, i64),
    want_type: i16,
    now: DateTime<Utc>,
) -> Refused<Uuid> {
    let mut tx = sqlx::Connection::begin(c).await?;
    let Some(turn) = running_turn(&mut tx, now).await? else { return Ok(Err(MarketRefusal::NoTurn)) };
    hangar::lock_pilot(&mut tx, player).await?;
    let Some(side) = side_of(&mut tx, player).await? else { return Ok(Err(MarketRefusal::Side)) };
    // Open offers of this VT by a pilot who no longer holds it (it moved by the
    // game's trade, a capture or a loss) would block its slot: close them
    // first, before the garage row is locked (lock order offer row -> garage).
    close_stale(&mut tx, give, now).await?;
    let Some(row) = garage_row(&mut tx, give.0, give.1).await? else { return Ok(Err(MarketRefusal::NotOwned)) };
    if row.owner != player {
        return Ok(Err(MarketRefusal::NotOwned));
    }
    if row.side != side {
        return Ok(Err(MarketRefusal::Side));
    }
    if row.sortied {
        return Ok(Err(MarketRefusal::Busy));
    }
    let (gv, wv) = match values(give.0, want_type) {
        Ok(v) => v,
        Err(r) => return Ok(Err(r)),
    };
    if !hangar_after(&mut tx, player, &side, gv, wv).await? {
        return Ok(Err(MarketRefusal::Hangar));
    }
    // The pilot's offers that ran out are closed first (they would hold the
    // VT's open slot and count against the limit).
    expire_own(&mut tx, player, turn.round, now).await?;
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM trade_market WHERE from_player = $1 AND state = 'open'")
        .bind(player)
        .fetch_one(&mut *tx)
        .await?;
    if open >= MAX_OPEN {
        return Ok(Err(MarketRefusal::TooMany));
    }
    let handle: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO trade_market (round, side, from_player, give_type, give_serial, want_type, created_at, expires_at)
         VALUES ($1, $2::faction, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING RETURNING handle",
    )
    .bind(turn.round)
    .bind(&side)
    .bind(player)
    .bind(give.0)
    .bind(give.1)
    .bind(want_type)
    .bind(now)
    .bind(now + ChronoDuration::days(OFFER_DAYS))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(handle) = handle else { return Ok(Err(MarketRefusal::AlreadyOffered)) };
    tx.commit().await?;
    Ok(Ok(handle))
}

/// Close the open offers of a VT whose offering pilot no longer holds it on
/// the offer's side (`failed`, `vt_not_owned`).
async fn close_stale(c: &mut PgConnection, vt: (i16, i64), now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE trade_market m SET state = 'failed', reason = 'vt_not_owned', closed_at = $3
         WHERE m.state = 'open' AND m.give_type = $1 AND m.give_serial = $2
           AND NOT EXISTS (SELECT 1 FROM garage g WHERE g.\"type\" = m.give_type AND g.\"serial\" = m.give_serial
                           AND g.xuid = m.from_player AND g.faction = m.side)",
    )
    .bind(vt.0)
    .bind(vt.1)
    .bind(now)
    .execute(c)
    .await?;
    Ok(())
}

/// Close the pilot's open offers that ran out (time or round).
async fn expire_own(c: &mut PgConnection, player: Uuid, round: i16, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE trade_market SET state = 'expired', closed_at = $3
         WHERE from_player = $1 AND state = 'open' AND (expires_at <= $3 OR round <> $2)",
    )
    .bind(player)
    .bind(round)
    .bind(now)
    .execute(c)
    .await?;
    Ok(())
}

/// Withdraw an own open offer.
pub async fn withdraw(c: &mut PgConnection, player: Uuid, handle: Uuid, now: DateTime<Utc>) -> Refused<()> {
    let r = sqlx::query(
        "UPDATE trade_market SET state = 'cancelled', closed_at = $3 WHERE handle = $1 AND from_player = $2 AND state = 'open'",
    )
    .bind(handle)
    .bind(player)
    .bind(now)
    .execute(c)
    .await?;
    Ok(if r.rows_affected() == 1 { Ok(()) } else { Err(MarketRefusal::NoOffer) })
}

#[derive(sqlx::FromRow)]
struct OpenOffer {
    offer_id: i64,
    round: i16,
    side: String,
    from_player: Uuid,
    give_type: i16,
    give_serial: i64,
    want_type: i16,
    expires_at: DateTime<Utc>,
    state: String,
}

async fn fail(c: &mut PgConnection, id: i64, state: &str, reason: Option<&str>, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE trade_market SET state = $2, reason = $3, closed_at = $4 WHERE offer_id = $1")
        .bind(id)
        .bind(state)
        .bind(reason)
        .bind(now)
        .execute(c)
        .await?;
    Ok(())
}

/// Accept the offer `handle` by giving the own VT (wanted type, `serial`).
///
/// A refusal on the acceptor's side (wrong side, VT not owned, wrong type,
/// own hangar) changes nothing. When the offer cannot work any more (the
/// offerer banned, suspended or no longer on the offer's side, the offered VT
/// is gone, values, the offerer's hangar) it is closed as failed and the
/// acceptor gets `no_offer`; an expired one is closed as expired.
pub async fn accept(c: &mut PgConnection, player: Uuid, handle: Uuid, serial: i64, now: DateTime<Utc>) -> Refused<()> {
    let turn = running_turn(c, now).await?;
    accept_in(c, turn, player, handle, serial, now).await
}

/// [`accept`] in the given running turn (`None`: no running turn).
pub async fn accept_in(
    c: &mut PgConnection,
    turn: Option<takt::Period>,
    player: Uuid,
    handle: Uuid,
    serial: i64,
    now: DateTime<Utc>,
) -> Refused<()> {
    let Some(turn) = turn.filter(|t| t.period > now) else { return Ok(Err(MarketRefusal::NoTurn)) };
    let mut tx = sqlx::Connection::begin(c).await?;
    // Who offered (unlocked read), to take the pilot locks first.
    let from: Option<Uuid> = sqlx::query_scalar("SELECT from_player FROM trade_market WHERE handle = $1 AND state = 'open'")
        .bind(handle)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(from) = from else { return Ok(Err(MarketRefusal::NoOffer)) };
    if from == player {
        return Ok(Err(MarketRefusal::OwnOffer));
    }
    lock_pilots(&mut tx, from, player).await?;
    // The row, locked; a parallel acceptance that won finds it closed here.
    let o: Option<OpenOffer> = sqlx::query_as(
        "SELECT offer_id, round, side::text AS side, from_player, give_type, give_serial, want_type, expires_at, state
         FROM trade_market WHERE handle = $1 FOR UPDATE",
    )
    .bind(handle)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(o) = o.filter(|o| o.state == "open" && o.from_player == from) else {
        return Ok(Err(MarketRefusal::NoOffer));
    };
    if o.expires_at <= now || o.round != turn.round {
        fail(&mut tx, o.offer_id, "expired", None, now).await?;
        tx.commit().await?;
        return Ok(Err(MarketRefusal::Expired));
    }
    // N1 (security review 13.12.2026): the offerer, under his pilot lock: not
    // banned or suspended, still on the offer's side. Otherwise the offer is
    // dead: closed as failed, the acceptor gets `no_offer` ("this offer is no
    // longer available"; why is the offerer's business, not the acceptor's).
    if let Some(why) = offerer_blocked(&mut tx, o.from_player, &o.side).await? {
        fail(&mut tx, o.offer_id, "failed", Some(why), now).await?;
        tx.commit().await?;
        return Ok(Err(MarketRefusal::NoOffer));
    }
    // The acceptor's side and VT.
    if side_of(&mut tx, player).await?.as_deref() != Some(o.side.as_str()) {
        return Ok(Err(MarketRefusal::Side));
    }
    let Some(take) = garage_row(&mut tx, o.want_type, serial).await? else {
        return Ok(Err(match sqlx::query_scalar::<_, i16>("SELECT \"type\" FROM garage WHERE xuid = $1 AND \"serial\" = $2")
            .bind(player)
            .bind(serial)
            .fetch_optional(&mut *tx)
            .await?
        {
            Some(_) => MarketRefusal::NotWanted,
            None => MarketRefusal::NotOwned,
        }));
    };
    if take.owner != player {
        return Ok(Err(MarketRefusal::NotOwned));
    }
    if take.side != o.side {
        return Ok(Err(MarketRefusal::Side));
    }
    if take.sortied {
        return Ok(Err(MarketRefusal::Busy));
    }
    // The offered VT, still the offerer's on the side?
    let give = garage_row(&mut tx, o.give_type, o.give_serial).await?;
    let give_ok = give.as_ref().is_some_and(|g| g.owner == o.from_player && g.side == o.side);
    if !give_ok {
        fail(&mut tx, o.offer_id, "failed", Some(MarketRefusal::NotOwned.as_str()), now).await?;
        tx.commit().await?;
        return Ok(Err(MarketRefusal::NoOffer));
    }
    if give.is_some_and(|g| g.sortied) {
        return Ok(Err(MarketRefusal::Busy));
    }
    let (gv, wv) = match values(o.give_type, o.want_type) {
        Ok(v) => v,
        Err(r) => {
            fail(&mut tx, o.offer_id, "failed", Some(r.as_str()), now).await?;
            tx.commit().await?;
            return Ok(Err(MarketRefusal::NoOffer));
        }
    };
    if !hangar_after(&mut tx, player, &o.side, wv, gv).await? {
        return Ok(Err(MarketRefusal::Hangar));
    }
    if !hangar_after(&mut tx, o.from_player, &o.side, gv, wv).await? {
        fail(&mut tx, o.offer_id, "failed", Some(MarketRefusal::Hangar.as_str()), now).await?;
        tx.commit().await?;
        return Ok(Err(MarketRefusal::NoOffer));
    }
    // The swap: each VT stays on the side and changes owner.
    for (t, s, owner) in [(o.give_type, o.give_serial, player), (o.want_type, serial, o.from_player)] {
        sqlx::query("UPDATE garage SET xuid = $3, sortied = false WHERE \"type\" = $1 AND \"serial\" = $2")
            .bind(t)
            .bind(s)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE trade_market SET state = 'accepted', taker = $2, take_serial = $3, closed_at = $4 WHERE offer_id = $1")
        .bind(o.offer_id)
        .bind(player)
        .bind(serial)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    // Other open offers of these two VTs cannot work any more.
    sqlx::query(
        "UPDATE trade_market SET state = 'failed', reason = 'vt_not_owned', closed_at = $5
         WHERE state = 'open' AND (give_type, give_serial) IN (($1, $2), ($3, $4))",
    )
    .bind(o.give_type)
    .bind(o.give_serial)
    .bind(o.want_type)
    .bind(serial)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ok(()))
}

/// One offer on the board.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct BoardOffer {
    pub handle: Uuid,
    pub side: String,
    pub from_player: Uuid,
    pub give_type: i16,
    pub want_type: i16,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// "open", "accepted", "cancelled", "expired", "failed" (an open offer
    /// that ran out reads "expired").
    pub state: String,
    pub reason: Option<String>,
}

/// One own VT of the side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardVt {
    pub vt_type: i16,
    pub serial: i64,
    pub sortied: bool,
    /// In an own open offer.
    pub offered: bool,
}

/// What the launcher's trade page shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Board {
    pub round: i16,
    pub turn: i16,
    pub turn_ends_at: Option<DateTime<Utc>>,
    /// Trading possible now (a running turn).
    pub open: bool,
    /// The pilot's current side ("none" without one).
    pub side: String,
    /// Hangar of the side.
    pub used: u32,
    /// Own VTs of the side (at most [`MAX_VTS`]).
    pub vts: Vec<BoardVt>,
    /// Open offers of other pilots of the side (at most [`MAX_BOARD`], oldest
    /// first), then the own ones (open and recently closed, newest first).
    pub offers: Vec<BoardOffer>,
}

/// The board of the pilot's side. Read only (the caller may run it in a
/// read-only transaction).
pub async fn board(c: &mut PgConnection, player: Uuid, now: DateTime<Utc>) -> Result<Board, sqlx::Error> {
    let mut out = Board { side: "none".to_owned(), ..Default::default() };
    let Some(latest) = takt::latest_period(c).await? else { return Ok(out) };
    out.round = latest.round;
    out.turn = latest.turn;
    out.turn_ends_at = Some(latest.period);
    out.open = latest.period > now;
    let Some(side) = side_of(c, player).await? else { return Ok(out) };
    out.side = side.clone();

    let faction: crate::client::Faction = sqlx::query_scalar("SELECT $1::faction").bind(&side).fetch_one(&mut *c).await?;
    out.used = hangar::used(c, player, faction).await?;
    let vts: Vec<(i16, i64, bool, bool)> = sqlx::query_as(
        "SELECT g.\"type\", g.\"serial\", g.sortied,
                EXISTS (SELECT 1 FROM trade_market m WHERE m.state = 'open' AND m.from_player = g.xuid
                        AND m.give_type = g.\"type\" AND m.give_serial = g.\"serial\"
                        AND m.expires_at > $3 AND m.round = $4)
         FROM garage g WHERE g.xuid = $1 AND g.faction = $2::faction ORDER BY g.\"type\", g.\"serial\" LIMIT $5",
    )
    .bind(player)
    .bind(&side)
    .bind(now)
    .bind(latest.round)
    .bind(MAX_VTS)
    .fetch_all(&mut *c)
    .await?;
    out.vts = vts.into_iter().map(|(vt_type, serial, sortied, offered)| BoardVt { vt_type, serial, sortied, offered }).collect();

    if out.open {
        // Others' open offers of the side in this round whose VT is still
        // there; banned or suspended pilots and pilots who left the side
        // are left out (N1).
        out.offers = sqlx::query_as(
            "SELECT m.handle, m.side::text AS side, m.from_player, m.give_type, m.want_type, m.created_at, m.expires_at,
                    m.state, m.reason
             FROM trade_market m
             JOIN garage g ON g.\"type\" = m.give_type AND g.\"serial\" = m.give_serial
                          AND g.xuid = m.from_player AND g.faction = m.side
             JOIN accounts a ON a.xuid = m.from_player AND NOT a.banned AND a.faction = m.side
             WHERE m.state = 'open'
               AND NOT EXISTS (SELECT 1 FROM core.identity i WHERE i.player_id = m.from_player AND i.suspended) AND m.side = $1::faction AND m.round = $2 AND m.expires_at > $3
               AND m.from_player <> $4
             ORDER BY m.created_at, m.offer_id LIMIT $5",
        )
        .bind(&side)
        .bind(latest.round)
        .bind(now)
        .bind(player)
        .bind(MAX_BOARD)
        .fetch_all(&mut *c)
        .await?;
    }
    // Own offers as they stand now (read only): an open offer that ran out
    // reads "expired", one whose VT left the garage "failed" / "vt_not_owned".
    let own: Vec<BoardOffer> = sqlx::query_as(
        "SELECT m.handle, m.side::text AS side, m.from_player, m.give_type, m.want_type, m.created_at, m.expires_at,
                CASE WHEN m.state = 'open' AND (m.expires_at <= $2 OR m.round <> $3) THEN 'expired'
                     WHEN m.state = 'open' AND g.xuid IS NULL THEN 'failed'
                     ELSE m.state END AS state,
                CASE WHEN m.state = 'open' AND m.expires_at > $2 AND m.round = $3 AND g.xuid IS NULL
                     THEN 'vt_not_owned' ELSE m.reason END AS reason
         FROM trade_market m
         LEFT JOIN garage g ON g.\"type\" = m.give_type AND g.\"serial\" = m.give_serial
                           AND g.xuid = m.from_player AND g.faction = m.side
         WHERE m.from_player = $1 AND (m.state = 'open' OR m.closed_at > $2 - make_interval(days => $4))
         ORDER BY m.created_at DESC, m.offer_id DESC LIMIT $5",
    )
    .bind(player)
    .bind(now)
    .bind(latest.round)
    .bind(OFFER_DAYS as i32)
    .bind(MAX_OWN)
    .fetch_all(&mut *c)
    .await?;
    out.offers.extend(own);
    Ok(out)
}
