// SPDX-License-Identifier: AGPL-3.0-only
//! W924 (K22, #269): the original item drops of the campaign, rolled and
//! checked by the server (`sql/fork/k22_item_drops.sql`).
//!
//! **The game** (RE W924, Steelbound `LOC_CAMPAIGN.md` §Item-Drops): after a
//! campaign battle won (result code 0/1) it rolls once, `rand() & 0xFF <= 8`
//! (9 of 256), and on a hit every pilot of the winning side gets one item,
//! drawn by weight from the pool of the current turn (an item is in the pool
//! from its first turn on). The item adds 1 to its counter in the pilot
//! record (`Pilot+0x21C + item`, 30 counters, at most 99), which travels with
//! every save. Only a win in the campaign rolls, never a draw, a loss, an
//! abort or a death.
//!
//! **Under Steelbound the server rolls** (PO 17.12.2026, ENH_ITEM_DROPS §7):
//!
//! 1. A pilot asks over the extension channel with the lobby key of his
//!    mission (W911; [`roll`]), right after the key claim. The key must be
//!    his newest claim within the sortie window: it is the key his result
//!    report will carry, so the drop belongs to exactly that battle.
//! 2. The server rolls **once per key** ([`ItemDrops::hits`], stored in
//!    `item_roll`), so every pilot of a lobby sees the same roll like in the
//!    game, and on a hit draws **this pilot's** item ([`ItemDrops::pick`],
//!    `item_drop` state `rolled`, at most one per pilot and key). Tier = the
//!    turn of the round, the last turn of a round 9 (decision §7.2: the two
//!    tier-9 items are reachable). Neither roll nor item can be chosen by the
//!    client; asking again returns the stored answer.
//! 3. The game credits exactly that item, and only after its own win check
//!    (Steelbound client `loc_items.c`).
//! 4. At the settlement of the battle with that key ([`settle_battle`]) the
//!    drop is **confirmed** for a pilot who reported a win himself and whose
//!    side won a scored battle (the K01 pairing, so a lobby of one side
//!    alone never drops; bots count as a party like for the war points).
//!    Every other drop of the key is refused. Empty places and bots never ask,
//!    so they never get anything.
//!
//! **Item account** (`item_account`, I5): per pilot the most he can hold of
//! each item: confirmed drops raise it by 1, a save that holds less lowers it
//! (the game used or lost the item; consumption is not modelled further, RE
//! §5 is only partly sure), a new or deleted pilot (death, decision §7.4)
//! sets it to 0. A stored pilot record above it is audited and, in
//! `enforce`, corrected to it ([`check_save`]). A save while a battle of
//! the pilot is not settled yet waits for the settlement (the game saves
//! before it reports, like the supply points, [`super::checks`]).
//!
//! Configuration (without the section: no rolls, no item check):
//!
//! ```toml
//! [item_drops]
//! mode = "enforce"   # check of stored records: "off" | "observe" | "enforce" (default "observe")
//! chance = 9         # hits per 256 battles (game: 9); 256 only in test campaigns
//! # Item index -> [drop weight, first turn]. Game data: kept in the server
//! # configuration, not in the repository.
//! items = { "0" = [200, 1], "1" = [100, 4] }
//! ```

use super::checks::{self, Mode};
use super::public::TURNS_PER_ROUND;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Item counters in the pilot record.
pub const ITEM_COUNT: usize = 30;
/// Offset of the first counter (`Pilot+0x21C`).
pub const ITEM_OFFSET: usize = 0x21C;
/// The game caps a counter here (`FUN_000FEDC0`).
pub const ITEM_MAX: i16 = 99;
/// The game's chance: `(rand() & 0xFF) <= 8`.
pub const CHANCE_GAME: u16 = 9;
/// Tier of the last turn of a round (decision §7.2).
pub const LAST_TURN_TIER: i16 = 9;
/// Wire value of "no item".
pub const NO_ITEM: u16 = 0xFFFF;

const KEYS: [&str; 3] = ["mode", "chance", "items"];

/// `[item_drops]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemDrops {
    /// The section is there: the server rolls and keeps item accounts.
    pub enabled: bool,
    /// Check of stored pilot records against the item account.
    pub mode: Mode,
    /// Hits per 256 battles.
    pub chance: u16,
    /// (item, weight, first turn), sorted by item.
    pub items: Vec<(u16, u32, i16)>,
}

impl ItemDrops {
    pub fn from_toml(root: &toml::Table) -> Result<Self, String> {
        let Some(t) = root.get("item_drops") else { return Ok(ItemDrops::default()) };
        let t = t.as_table().ok_or("item_drops: not a table")?;
        if let Some(k) = t.keys().find(|k| !KEYS.contains(&k.as_str())) {
            return Err(format!("item_drops: unknown key {k:?}"));
        }
        let mode = match t.get("mode") {
            None => Mode::Observe,
            Some(v) => Mode::parse(v, "mode").map_err(|_| "item_drops.mode must be \"off\", \"observe\" or \"enforce\"".to_string())?,
        };
        let chance = match t.get("chance") {
            None => CHANCE_GAME,
            Some(v) => v
                .as_integer()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|&n| n <= 256)
                .ok_or("item_drops.chance must be an integer 0..=256")?,
        };
        let mut items = Vec::new();
        if let Some(v) = t.get("items") {
            let tab = v.as_table().ok_or("item_drops.items: not a table")?;
            for (k, v) in tab {
                let item = k
                    .parse::<u16>()
                    .ok()
                    .filter(|&i| (i as usize) < ITEM_COUNT)
                    .ok_or_else(|| format!("item_drops.items: {k:?} is not an item 0..29"))?;
                let pair = v.as_array().filter(|a| a.len() == 2).ok_or_else(|| format!("item_drops.items.{k}: [weight, first turn]"))?;
                let weight = pair[0]
                    .as_integer()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|&n| n > 0 && n <= 1_000_000)
                    .ok_or_else(|| format!("item_drops.items.{k}: weight 1..=1000000"))?;
                let first = pair[1]
                    .as_integer()
                    .and_then(|n| i16::try_from(n).ok())
                    .filter(|&n| (1..=LAST_TURN_TIER).contains(&n))
                    .ok_or_else(|| format!("item_drops.items.{k}: first turn 1..={LAST_TURN_TIER}"))?;
                items.push((item, weight, first));
            }
        }
        if items.is_empty() {
            return Err("item_drops.items: no item".into());
        }
        items.sort_unstable();
        Ok(ItemDrops { enabled: true, mode, chance, items })
    }

    /// The roll hits: `byte` is one random byte (the game: `rand() & 0xFF`).
    pub fn hits(&self, byte: u8) -> bool {
        u16::from(byte) < self.chance
    }

    /// Items of a tier and their weights.
    pub fn pool(&self, tier: i16) -> impl Iterator<Item = (u16, u32)> + '_ {
        self.items.iter().filter(move |e| e.2 <= tier).map(|e| (e.0, e.1))
    }

    /// The item of a pilot: `r` modulo the weight sum of the pool, then the
    /// item whose weight range holds it (the game: `rand() % sum`, items in
    /// index order). `None`: empty pool.
    pub fn pick(&self, tier: i16, r: u32) -> Option<u16> {
        let sum: u64 = self.pool(tier).map(|(_, w)| u64::from(w)).sum();
        if sum == 0 {
            return None;
        }
        let mut x = u64::from(r) % sum;
        for (item, w) in self.pool(tier) {
            if x < u64::from(w) {
                return Some(item);
            }
            x -= u64::from(w);
        }
        None
    }
}

/// Item tier of a turn: the turn, the last turn of a round [`LAST_TURN_TIER`].
pub fn tier_of(turn: i16) -> i16 {
    if turn >= TURNS_PER_ROUND { LAST_TURN_TIER } else { turn.max(0) }
}

/// The 30 counters of a pilot record (`None`: record too short).
pub fn items_of(pilot: &[u8]) -> Option<[i16; ITEM_COUNT]> {
    let b = pilot.get(ITEM_OFFSET..ITEM_OFFSET + ITEM_COUNT)?;
    let mut out = [0i16; ITEM_COUNT];
    for (o, &v) in out.iter_mut().zip(b) {
        *o = i16::from(v);
    }
    Some(out)
}

/// Write the counters into a pilot record (clamped to 0..=99).
pub fn set_items(pilot: &mut [u8], items: &[i16; ITEM_COUNT]) {
    if let Some(b) = pilot.get_mut(ITEM_OFFSET..ITEM_OFFSET + ITEM_COUNT) {
        for (o, &v) in b.iter_mut().zip(items) {
            *o = v.clamp(0, ITEM_MAX) as u8;
        }
    }
}

/// Counters above the account: `(item, reported, allowed)`.
pub fn over(reported: &[i16; ITEM_COUNT], allowed: &[i16; ITEM_COUNT]) -> Vec<(usize, i16, i16)> {
    (0..ITEM_COUNT).filter(|&i| reported[i] > allowed[i]).map(|i| (i, reported[i], allowed[i])).collect()
}

fn values_text(over: &[(usize, i16, i16)]) -> String {
    over.iter().map(|(i, r, a)| format!("{i}:{r}>{a}")).collect::<Vec<_>>().join(" ")
}

// ---- Roll (extension channel) ----------------------------------------------

/// The answer to a roll request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollOutcome {
    /// No `[item_drops]`, or no campaign clock.
    Unavailable,
    /// The key is not the pilot's newest claim within the sortie window.
    NotClaimed,
    /// Rolled: the pilot's item on a hit (`None`: no hit, or no item in the
    /// pool of the tier).
    Rolled { item: Option<u16>, tier: i16 },
}

fn random_u32() -> Result<u32, sqlx::Error> {
    let mut b = [0u8; 4];
    super::public::random_bytes(&mut b).map_err(|e| sqlx::Error::Protocol(format!("no random source: {e}")))?;
    Ok(u32::from_le_bytes(b))
}

/// A pilot asks for the roll of the battle with `key` (see the module
/// documentation). The same key always returns the same answer.
pub async fn roll(pool: &PgPool, c: &ItemDrops, player: Uuid, key: &[u8], now: DateTime<Utc>) -> Result<RollOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let r = roll_in(&mut tx, c, player, key, now, &mut || random_u32()).await?;
    tx.commit().await?;
    Ok(r)
}

/// [`roll`] in a transaction with a given random source (tests).
pub async fn roll_in(
    conn: &mut PgConnection,
    c: &ItemDrops,
    player: Uuid,
    key: &[u8],
    now: DateTime<Utc>,
    random: &mut (dyn FnMut() -> Result<u32, sqlx::Error> + Send),
) -> Result<RollOutcome, sqlx::Error> {
    if !c.enabled {
        return Ok(RollOutcome::Unavailable);
    }
    let Some((round, turn)): Option<(i16, i16)> =
        sqlx::query_as("SELECT round, turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_optional(&mut *conn).await?
    else {
        return Ok(RollOutcome::Unavailable);
    };
    roll_at(conn, c, player, key, now, (round, turn), random).await
}

/// [`roll_in`] in a given round and turn (the campaign clock; tests).
pub async fn roll_at(
    conn: &mut PgConnection,
    c: &ItemDrops,
    player: Uuid,
    key: &[u8],
    now: DateTime<Utc>,
    (round, turn): (i16, i16),
    random: &mut (dyn FnMut() -> Result<u32, sqlx::Error> + Send),
) -> Result<RollOutcome, sqlx::Error> {
    if !c.enabled {
        return Ok(RollOutcome::Unavailable);
    }
    super::hangar::lock_pilot(conn, player).await?;
    // The newest claim of the pilot (the key his result will carry).
    let newest: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT lobby_key FROM lobby_key_claim WHERE player_id = $1 AND at > $2 - make_interval(mins => $3) AND at <= $2
         ORDER BY at DESC, claim_id DESC LIMIT 1",
    )
    .bind(player)
    .bind(now)
    .bind(crate::core_api::gateway::SORTIE_WINDOW_MINUTES)
    .fetch_optional(&mut *conn)
    .await?;
    if newest.as_deref() != Some(key) {
        return Ok(RollOutcome::NotClaimed);
    }
    if turn < 1 {
        return Ok(RollOutcome::Unavailable);
    }
    // One roll per key; the first asker's roll stands (all pilots of the key
    // see the same, also under concurrency: ON CONFLICT DO NOTHING).
    let byte = (random()? & 0xFF) as u8;
    sqlx::query(
        "INSERT INTO item_roll (lobby_key, round, turn, tier, hit, rolled_at) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (lobby_key) DO NOTHING",
    )
    .bind(key)
    .bind(round)
    .bind(turn)
    .bind(tier_of(turn))
    .bind(c.hits(byte))
    .bind(now)
    .execute(&mut *conn)
    .await?;
    let (r_round, r_turn, tier, hit): (i16, i16, i16, bool) =
        sqlx::query_as("SELECT round, turn, tier, hit FROM item_roll WHERE lobby_key = $1").bind(key).fetch_one(&mut *conn).await?;
    if !hit {
        return Ok(RollOutcome::Rolled { item: None, tier });
    }
    let existing: Option<i16> = sqlx::query_scalar("SELECT item FROM item_drop WHERE player_id = $1 AND lobby_key = $2")
        .bind(player)
        .bind(key)
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(item) = existing {
        return Ok(RollOutcome::Rolled { item: Some(item as u16), tier });
    }
    let Some(item) = c.pick(tier, random()?) else { return Ok(RollOutcome::Rolled { item: None, tier }) };
    sqlx::query(
        "INSERT INTO item_drop (season_id, round, turn, tier, lobby_key, player_id, item, rolled_at)
         VALUES ((SELECT season_id FROM \"round\" WHERE round = $1), $1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(r_round)
    .bind(r_turn)
    .bind(tier)
    .bind(key)
    .bind(player)
    .bind(item as i16)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(RollOutcome::Rolled { item: Some(item), tier })
}

// ---- Settlement --------------------------------------------------------------

/// A pilot's report in a settled battle: he reported a win himself and his
/// side won the scored battle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettledReport {
    pub player_id: Uuid,
    pub won: bool,
}

/// Settle the drops of a battle (called from the battle settlement, in its
/// transaction, after the pilots' locks are taken by the pay booking).
/// `scored`: the battle outcome is `scored`; `reports`: every user report.
pub async fn settle_battle(
    conn: &mut PgConnection,
    c: &ItemDrops,
    battle_id: i64,
    scored: bool,
    reports: &[SettledReport],
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    if !c.enabled {
        return Ok(());
    }
    // Every reporter's lock, sorted (no cycle with a trade; the pay booking
    // took them already when the supply point account is kept).
    let mut ids: Vec<Uuid> = reports.iter().map(|r| r.player_id).collect();
    ids.sort();
    ids.dedup();
    for id in &ids {
        super::hangar::lock_pilot(conn, *id).await?;
    }
    let drops: Vec<(i64, Uuid, i16)> = sqlx::query_as(
        "SELECT d.drop_id, d.player_id, d.item FROM item_drop d JOIN battle b ON b.lobby_key = d.lobby_key
         WHERE b.battle_id = $1 AND d.state = 'rolled' ORDER BY d.player_id FOR UPDATE OF d",
    )
    .bind(battle_id)
    .fetch_all(&mut *conn)
    .await?;
    for (drop_id, player, item) in drops {
        let report = reports.iter().find(|r| r.player_id == player);
        let reason = match report {
            None => Some("no_report"),
            Some(_) if !scored => Some("not_scored"),
            Some(r) if !r.won => Some("not_won"),
            Some(_) => None,
        };
        sqlx::query(
            "UPDATE item_drop SET state = CASE WHEN $2::text IS NULL THEN 'confirmed' ELSE 'refused' END, reason = $2,
                 battle_id = $3, settled_at = $4 WHERE drop_id = $1",
        )
        .bind(drop_id)
        .bind(reason)
        .bind(battle_id)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        if reason.is_none() {
            let mut a = account_of(conn, player).await?;
            let i = item as usize;
            a.items[i] = (a.items[i] + 1).min(ITEM_MAX);
            store(conn, player, &a).await?;
        }
    }
    // Items the reporters handed over in a trade before this settlement
    // (I6): they move now, or are refused with a refused drop. Only the
    // receivers' accounts are touched (no pilot lock out of order); their
    // stored records are checked at their next save.
    for &player in &ids {
        resolve_trades_of_giver(conn, c, player, now).await?;
    }
    // Saves that waited for this battle.
    for &player in &ids {
        recheck(conn, c, player, now, false).await?;
    }
    Ok(())
}

/// A save of `player` waited (`pending`) and nothing holds it any more: check
/// the stored record now (`force`: also without a waiting save, after a trade
/// of his was resolved). Under the player's lock.
async fn recheck(conn: &mut PgConnection, c: &ItemDrops, player: Uuid, now: DateTime<Utc>, force: bool) -> Result<(), sqlx::Error> {
    let a = account_of(conn, player).await?;
    if !(a.pending || force) || waits(conn, player, now).await? {
        return Ok(());
    }
    let stored: Option<Vec<u8>> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1 AND pilot IS NOT NULL")
        .bind(player)
        .fetch_optional(&mut *conn)
        .await?;
    let mut a = a;
    a.pending = false;
    if let Some(reported) = stored.as_deref().and_then(items_of) {
        compare(conn, c, player, &mut a, &reported).await?;
    }
    store(conn, player, &a).await
}

/// Whether a check of the pilot's stored record has to wait: a battle of his
/// is not settled (the game saves before it reports). A trade that waits for
/// a drop does not hold the whole record: [`compare`] allows exactly its
/// amount of its item.
async fn waits(conn: &mut PgConnection, player: Uuid, now: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    checks::battle_pending(conn, player, now).await
}

/// Amounts of the pilot's trades that wait for a drop: `(incoming, outgoing)`
/// per item.
async fn waiting_trades(conn: &mut PgConnection, player: Uuid) -> Result<([i16; ITEM_COUNT], [i16; ITEM_COUNT]), sqlx::Error> {
    let rows: Vec<(bool, i16, i64)> = sqlx::query_as(
        "SELECT receiver_id = $1, item, sum(amount) FROM item_trade WHERE state = 'pending' AND (giver_id = $1 OR receiver_id = $1)
         GROUP BY 1, 2",
    )
    .bind(player)
    .fetch_all(&mut *conn)
    .await?;
    let (mut inc, mut out) = ([0i16; ITEM_COUNT], [0i16; ITEM_COUNT]);
    for (incoming, item, n) in rows {
        let i = item as usize;
        if i < ITEM_COUNT {
            let n = n.clamp(0, i64::from(ITEM_MAX)) as i16;
            if incoming {
                inc[i] = n;
            } else {
                out[i] = n;
            }
        }
    }
    Ok((inc, out))
}

// ---- Item account --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Account {
    items: [i16; ITEM_COUNT],
    pending: bool,
}

/// The pilot's account (all 0 when missing: a pilot starts without items in
/// the campaign, `FUN_00126E30` gives 99 only outside it). Under his lock.
async fn account_of(conn: &mut PgConnection, player: Uuid) -> Result<Account, sqlx::Error> {
    let row: Option<(Vec<i16>, bool)> = sqlx::query_as("SELECT items, pending FROM item_account WHERE player_id = $1 FOR UPDATE")
        .bind(player)
        .fetch_optional(&mut *conn)
        .await?;
    let mut items = [0i16; ITEM_COUNT];
    let mut pending = false;
    if let Some((v, p)) = row {
        for (o, x) in items.iter_mut().zip(v) {
            *o = x.clamp(0, ITEM_MAX);
        }
        pending = p;
    }
    Ok(Account { items, pending })
}

async fn store(conn: &mut PgConnection, player: Uuid, a: &Account) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO item_account (player_id, items, pending) VALUES ($1, $2, $3)
         ON CONFLICT (player_id) DO UPDATE SET items = excluded.items, pending = excluded.pending, updated_at = now()",
    )
    .bind(player)
    .bind(a.items.to_vec())
    .bind(a.pending)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Write counters into the stored pilot record.
async fn correct_stored(conn: &mut PgConnection, player: Uuid, items: &[i16; ITEM_COUNT]) -> Result<(), sqlx::Error> {
    let mut b = [0u8; ITEM_COUNT];
    for (o, &v) in b.iter_mut().zip(items) {
        *o = v.clamp(0, ITEM_MAX) as u8;
    }
    sqlx::query(
        "UPDATE accounts SET pilot = overlay(pilot PLACING $2 FROM $3 FOR $4)
         WHERE xuid = $1 AND pilot IS NOT NULL AND octet_length(pilot) >= $3 + $4 - 1",
    )
    .bind(player)
    .bind(b.to_vec())
    .bind(ITEM_OFFSET as i32 + 1)
    .bind(ITEM_COUNT as i32)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// What a save did to the items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveCheck {
    Off,
    Ok,
    /// Waits for the settlement of a battle.
    Pending,
    /// Counters above the account: `(item, reported, allowed)`; corrected in
    /// `enforce`.
    Over(Vec<(usize, i16, i16)>),
}

/// Compare stored counters with the account and lower the account to them.
/// Trades waiting for a drop (I6) count as held: the receiver may show their
/// amount on top of his account, the giver keeps it in his account although
/// his record shows it no longer. The audit key holds no client value
/// (reason `over_account`, values in the first row of the turn only, W919
/// Nachtrag 4).
async fn compare(conn: &mut PgConnection, c: &ItemDrops, player: Uuid, a: &mut Account, reported: &[i16; ITEM_COUNT]) -> Result<SaveCheck, sqlx::Error> {
    let (inc, out) = waiting_trades(conn, player).await?;
    let mut allowed = a.items;
    let mut keep = [0i16; ITEM_COUNT];
    for i in 0..ITEM_COUNT {
        allowed[i] = (a.items[i] + inc[i]).min(ITEM_MAX);
        keep[i] = reported[i].min(allowed[i]);
        a.items[i] = a.items[i].min(reported[i] + out[i]);
    }
    let o = over(reported, &allowed);
    if o.is_empty() {
        return Ok(SaveCheck::Ok);
    }
    checks::audit_once(conn, c.mode, "item_over_account", player, "over_account", values_text(&o)).await?;
    if c.mode == Mode::Enforce {
        correct_stored(conn, player, &keep).await?;
    }
    Ok(SaveCheck::Over(o))
}

/// A pilot record was stored (SetUserInfo, AwardClaim): check its item
/// counters against the account. Run after the record is stored.
pub async fn check_save(pool: &PgPool, c: &ItemDrops, player: Uuid, pilot: &[u8], now: DateTime<Utc>) -> Result<SaveCheck, sqlx::Error> {
    if !c.enabled || c.mode == Mode::Off {
        return Ok(SaveCheck::Off);
    }
    let Some(reported) = items_of(pilot) else { return Ok(SaveCheck::Off) };
    resolve_trades_of(pool, c, player, now).await?;
    let mut tx = pool.begin().await?;
    super::hangar::lock_pilot(&mut tx, player).await?;
    let mut a = account_of(&mut tx, player).await?;
    let r = if waits(&mut tx, player, now).await? {
        a.pending = true;
        SaveCheck::Pending
    } else {
        a.pending = false;
        compare(&mut tx, c, player, &mut a, &reported).await?
    };
    store(&mut tx, player, &a).await?;
    tx.commit().await?;
    Ok(r)
}

/// A new pilot (NewUserInfo): no items (the game creates a campaign pilot
/// without, decision §7.4: a dead pilot's items are gone). Sets the account
/// to 0 and returns the record to store (counters 0 in `enforce`).
pub async fn check_new_pilot(
    pool: &PgPool,
    c: &ItemDrops,
    player: Uuid,
    mut pilot: crate::core_api::PilotData,
) -> Result<crate::core_api::PilotData, sqlx::Error> {
    if !c.enabled {
        return Ok(pilot);
    }
    let mut tx = pool.begin().await?;
    super::hangar::lock_pilot(&mut tx, player).await?;
    reset_in(&mut tx, player).await?;
    if c.mode != Mode::Off
        && let Some(reported) = items_of(&pilot)
    {
        let o = over(&reported, &[0; ITEM_COUNT]);
        if !o.is_empty() {
            checks::audit_once(&mut tx, c.mode, "item_new_pilot", player, "new_pilot", values_text(&o)).await?;
            if c.mode == Mode::Enforce {
                set_items(&mut pilot, &[0; ITEM_COUNT]);
            }
        }
    }
    tx.commit().await?;
    Ok(pilot)
}

/// The pilot was deleted (DelUserInfo: death or a new start): his items are
/// gone (decision §7.4), and so are his drops of battles not settled yet.
pub async fn pilot_deleted(pool: &PgPool, c: &ItemDrops, player: Uuid, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    if !c.enabled {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    super::hangar::lock_pilot(&mut tx, player).await?;
    reset_in(&mut tx, player).await?;
    sqlx::query("UPDATE item_drop SET state = 'refused', reason = 'pilot_deleted', settled_at = $2 WHERE player_id = $1 AND state = 'rolled'")
        .bind(player)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    // His trades that wait: nothing moves to or from a deleted pilot.
    sqlx::query(
        "UPDATE item_trade SET state = 'refused', reason = 'pilot_deleted', settled_at = $2
         WHERE state = 'pending' AND (giver_id = $1 OR receiver_id = $1)",
    )
    .bind(player)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

// ---- Trade (I6) ----------------------------------------------------------------

/// How long a drop not settled yet can still be confirmed: a result comes
/// within the sortie window, the battle settles a match window later.
fn rolled_open_since(now: DateTime<Utc>) -> DateTime<Utc> {
    now - chrono::Duration::minutes(i64::from(crate::core_api::gateway::SORTIE_WINDOW_MINUTES))
        - chrono::Duration::seconds(super::public::MATCH_WINDOW_SECS + super::battle::SETTLE_GRACE_SECS)
}

/// A trade refused in `enforce`: the caller drops its transaction (nothing
/// is stored) and writes the audit row afterwards ([`TradeRefused::audit`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeRefused {
    pub reason: &'static str,
    pub player: Uuid,
    values: String,
}

impl TradeRefused {
    /// Wire reason of the refusal (`trade refused (...)`).
    pub fn wire(&self) -> &'static str {
        match self.reason {
            "other_side" => "item_other_side",
            _ => "item_not_owned",
        }
    }

    async fn audit_in(&self, conn: &mut PgConnection, c: &ItemDrops) -> Result<(), sqlx::Error> {
        checks::audit_once(conn, c.mode, "item_trade_refused", self.player, self.reason, self.values.clone()).await
    }

    /// The audit row of the refusal, in its own transaction.
    pub async fn audit(&self, pool: &PgPool, c: &ItemDrops) -> Result<(), sqlx::Error> {
        let mut tx = pool.begin().await?;
        self.audit_in(&mut tx, c).await?;
        tx.commit().await
    }
}

/// One side of a TradeUserInfo: the pilot, his stored record before and the
/// traded record.
pub struct TradeParty<'a> {
    pub player: Uuid,
    pub before: Option<&'a [u8]>,
    pub after: &'a [u8],
}

/// Items one side hands to the other: `(giver index, item, amount)`. Only
/// what one side lost and the other gained (the game's trade object kind 2,
/// `FUN_00109610`/`FUN_00109680`); a gain without a loss is not a hand-over
/// (the save check catches it).
pub fn handed_over(before: [&[i16; ITEM_COUNT]; 2], after: [&[i16; ITEM_COUNT]; 2]) -> Vec<(usize, usize, i16)> {
    let mut out = Vec::new();
    for i in 0..ITEM_COUNT {
        let d0 = after[0][i] - before[0][i];
        let d1 = after[1][i] - before[1][i];
        if d0 < 0 && d1 > 0 {
            out.push((0, i, (-d0).min(d1)));
        } else if d1 < 0 && d0 > 0 {
            out.push((1, i, (-d1).min(d0)));
        }
    }
    out
}

/// TradeUserInfo (I6, ENH_ITEM_DROPS §4/§7.5): move handed-over items on
/// the item accounts, in the caller's transaction, after both records are
/// stored; the caller holds both pilots' locks.
///
/// - Only between pilots of the same side (`same_side`): otherwise audited,
///   and in `enforce` the whole trade is refused (`Err`).
/// - Only what the giver's account covers moves at once. An item he holds
///   from a drop of a battle not settled yet waits (`item_trade` 'pending')
///   and moves when the drop is confirmed. Anything beyond is audited, and
///   in `enforce` the whole trade is refused.
/// - Then both stored records are checked like a save (a receiver's gain
///   that is no hand-over is corrected in `enforce`).
///
/// Repeating a trade cannot double it: the trade token admits one
/// TradeUserInfo, and a refused trade stores nothing (the caller's
/// transaction is dropped).
pub async fn credit_trade(
    conn: &mut PgConnection,
    c: &ItemDrops,
    same_side: bool,
    parties: [TradeParty<'_>; 2],
    now: DateTime<Utc>,
) -> Result<Result<(), TradeRefused>, sqlx::Error> {
    if !c.enabled {
        return Ok(Ok(()));
    }
    let enforce = c.mode == Mode::Enforce;
    let ids = [parties[0].player, parties[1].player];
    let (Some(a0), Some(a1)) = (items_of(parties[0].after), items_of(parties[1].after)) else { return Ok(Ok(())) };
    let zero = [0i16; ITEM_COUNT];
    let b0 = parties[0].before.and_then(items_of).unwrap_or(zero);
    let b1 = parties[1].before.and_then(items_of).unwrap_or(zero);
    let moves = handed_over([&b0, &b1], [&a0, &a1]);

    // Accounts in a fixed order (both rows locked).
    let first = usize::from(ids[1] < ids[0]);
    let mut acc = [Account { items: zero, pending: false }, Account { items: zero, pending: false }];
    acc[first] = account_of(conn, ids[first]).await?;
    acc[1 - first] = account_of(conn, ids[1 - first]).await?;

    if !moves.is_empty() && !same_side {
        let refused = TradeRefused { reason: "other_side", player: ids[moves[0].0], values: values_text(&[]) };
        if enforce {
            return Ok(Err(refused));
        }
        refused.audit_in(conn, c).await?;
    } else {
        for &(g, i, n) in &moves {
            let r = 1 - g;
            let covered = n.min(acc[g].items[i]);
            let short = n - covered;
            // Drops of the giver not settled yet, minus what already waits.
            let open: i64 = sqlx::query_scalar(
                "SELECT (SELECT count(*) FROM item_drop WHERE player_id = $1 AND item = $2 AND state = 'rolled' AND rolled_at > $3)
                      - (SELECT coalesce(sum(amount), 0) FROM item_trade WHERE giver_id = $1 AND item = $2 AND state = 'pending')",
            )
            .bind(ids[g])
            .bind(i as i16)
            .bind(rolled_open_since(now))
            .fetch_one(&mut *conn)
            .await?;
            let wait = short.min(open.clamp(0, i64::from(ITEM_MAX)) as i16);
            let beyond = short - wait;
            if beyond > 0 {
                let refused = TradeRefused { reason: "not_owned", player: ids[g], values: values_text(&[(i, n, covered + wait)]) };
                if enforce {
                    return Ok(Err(refused));
                }
                refused.audit_in(conn, c).await?;
            }
            if covered > 0 {
                acc[g].items[i] -= covered;
                acc[r].items[i] = (acc[r].items[i] + covered).min(ITEM_MAX);
                trade_row(conn, ids[g], ids[r], i, covered, "applied", now).await?;
                checks::audit(conn, c.mode, "item_trade", ids[r], format!("item {i} received {covered}")).await?;
            }
            if wait > 0 {
                trade_row(conn, ids[g], ids[r], i, wait, "pending", now).await?;
            }
        }
    }
    for k in [first, 1 - first] {
        store(conn, ids[k], &acc[k]).await?;
    }
    // Both stored records, checked like a save.
    if c.mode != Mode::Off {
        for (k, after) in [(0, &a0), (1, &a1)] {
            let mut a = account_of(conn, ids[k]).await?;
            if waits(conn, ids[k], now).await? {
                a.pending = true;
            } else {
                a.pending = false;
                compare(conn, c, ids[k], &mut a, after).await?;
            }
            store(conn, ids[k], &a).await?;
        }
    }
    Ok(Ok(()))
}

async fn trade_row(conn: &mut PgConnection, giver: Uuid, receiver: Uuid, item: usize, amount: i16, state: &str, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO item_trade (giver_id, receiver_id, item, amount, state, traded_at, settled_at)
         VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $5 = 'applied' THEN $6 END)",
    )
    .bind(giver)
    .bind(receiver)
    .bind(item as i16)
    .bind(amount)
    .bind(state)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Move the waiting trades of `giver` whose drops are settled (or can no
/// longer be): what his account covers now moves to the receiver, the rest
/// is refused. Touches the receivers' accounts only (their records are
/// checked at their next save). Under the giver's lock.
async fn resolve_trades_of_giver(conn: &mut PgConnection, c: &ItemDrops, giver: Uuid, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    let waiting: Vec<(i64, Uuid, i16, i16)> = sqlx::query_as(
        "SELECT t.trade_id, t.receiver_id, t.item, t.amount FROM item_trade t
         WHERE t.giver_id = $1 AND t.state = 'pending'
           AND NOT EXISTS (SELECT 1 FROM item_drop d WHERE d.player_id = t.giver_id AND d.item = t.item
                           AND d.state = 'rolled' AND d.rolled_at > $2)
         ORDER BY t.trade_id FOR UPDATE",
    )
    .bind(giver)
    .bind(rolled_open_since(now))
    .fetch_all(&mut *conn)
    .await?;
    for (trade_id, receiver, item, amount) in waiting {
        let i = item as usize;
        let mut g = account_of(conn, giver).await?;
        let moved = amount.min(g.items[i]);
        if moved > 0 {
            let mut r = account_of(conn, receiver).await?;
            g.items[i] -= moved;
            r.items[i] = (r.items[i] + moved).min(ITEM_MAX);
            store(conn, giver, &g).await?;
            store(conn, receiver, &r).await?;
            checks::audit(conn, c.mode, "item_trade", receiver, format!("item {i} received {moved}")).await?;
        } else {
            checks::audit_once(conn, c.mode, "item_trade_refused", giver, "drop_refused", values_text(&[(i, amount, 0)])).await?;
        }
        sqlx::query(
            "UPDATE item_trade SET state = CASE WHEN $2 > 0 THEN 'applied' ELSE 'refused' END, amount = CASE WHEN $2 > 0 THEN $2 ELSE amount END,
                 reason = CASE WHEN $2 = 0 THEN 'drop_refused' WHEN $2 < amount THEN 'short' END, settled_at = $3
             WHERE trade_id = $1",
        )
        .bind(trade_id)
        .bind(moved)
        .bind(now)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Before a save of `player`: resolve the waiting trades he is part of, each
/// in its own transaction under both pilots' locks (sorted, like a trade),
/// and check both stored records that waited for it.
async fn resolve_trades_of(pool: &PgPool, c: &ItemDrops, player: Uuid, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    let pairs: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT giver_id, receiver_id FROM item_trade WHERE state = 'pending' AND (giver_id = $1 OR receiver_id = $1)",
    )
    .bind(player)
    .fetch_all(pool)
    .await?;
    for (giver, receiver) in pairs {
        let mut tx = pool.begin().await?;
        let mut both = [giver, receiver];
        both.sort();
        super::hangar::lock_pilot(&mut tx, both[0]).await?;
        super::hangar::lock_pilot(&mut tx, both[1]).await?;
        resolve_trades_of_giver(&mut tx, c, giver, now).await?;
        if c.mode != Mode::Off {
            for p in both {
                recheck(&mut tx, c, p, now, true).await?;
            }
        }
        tx.commit().await?;
    }
    Ok(())
}

async fn reset_in(conn: &mut PgConnection, player: Uuid) -> Result<(), sqlx::Error> {
    store(conn, player, &Account { items: [0; ITEM_COUNT], pending: false }).await
}

/// The item account of a pilot (tests, launcher view later).
pub async fn account_items(pool: &PgPool, player: Uuid) -> Result<Option<[i16; ITEM_COUNT]>, sqlx::Error> {
    let row: Option<Vec<i16>> =
        sqlx::query_scalar("SELECT items FROM item_account WHERE player_id = $1").bind(player).fetch_optional(pool).await?;
    Ok(row.map(|v| {
        let mut out = [0i16; ITEM_COUNT];
        for (o, x) in out.iter_mut().zip(v) {
            *o = x;
        }
        out
    }))
}

#[cfg(test)]
#[path = "items_tests.rs"]
mod tests;
