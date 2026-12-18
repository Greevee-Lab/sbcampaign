// SPDX-License-Identifier: AGPL-3.0-only
//! Supply of the Steelbound campaign rules (W830: K08, K09): circulation
//! limit, claims, vouchers, convoys and Time of Death.
//!
//! Rules: `KONZEPT_KAMPAGNE.md` §3.3 (Nachschub und Claims), §3.4 (what
//! happens to VTs), §8 (simulation), `KONZEPT_KAMPAGNE_VERLAUF.md` §4.4/§4.5
//! and the simulation `werkzeuge/econ_sim.py` (`allocate`).
//!
//! Strong Gen 2 and Gen 3 are not sold freely: a pilot needs a **voucher**
//! (Bezugsschein) of the tier for the side he buys for.
//!
//! - **Tiers** ([`Tier`], `shop.claim_tier`): strong Gen 2 (with Jaralaccs C
//!   and NS-R) and Gen 3 (with Jaralaccs Macabre). A voucher is for a tier;
//!   the holder chooses the model from the released catalog of the side.
//! - **Circulation limit** per side and tier = rate x active pilots x turn
//!   factor x underdog ([`circulation_limit`]); rates strong Gen 2 0.25,
//!   Gen 3 0.16, RB strong Gen 2 (Siegeszug) 0.40. In circulation are the VTs
//!   of the tier in the side's garages, the open vouchers and the pending Time
//!   of Death returns. A top-up ([`top_up`]) issues
//!   `floor(limit + carry - circulation)` vouchers and carries the fraction
//!   over (`circulation.carry`, exactly like `econ_sim.py`).
//! - **Active pilots** of a side: pilots with a rated battle on that side, the
//!   larger number of the turn before and of the running turn (at the start
//!   of a turn nobody has fought yet). Rated battles only through
//!   [`economy::rated_battles_by_pilot`] (result pairing of W820).
//! - **Claims** ([`claim_increments`]): +1 per active turn, split by the
//!   pilot's rated battles per side, x the side's underdog factor (<= 1.2),
//!   credited by the turn change (step `supply`). Kept per round. W852: the
//!   battles against a bot party up to the cap count too
//!   ([`economy::claim_battles_by_pilot`]).
//! - **Vouchers** go to the highest claim of the side and tier among the
//!   pilots without an open voucher of that tier (tie: a fixed lot per
//!   voucher). Valid until the end of the turn, at least 3/7 of a turn
//!   (72 h); after 4/7 of a turn (96 h) unused it moves on to the next
//!   ([`voucher_expiry`]); nobody left: lapsed. A purchase with it sets the
//!   claim of the tier to 0 ([`redeem_voucher`], called by
//!   [`economy::authorize_purchase`]).
//! - **Convoys** (K09): 2-3 per turn at random times, at least 12 h apart and
//!   not in the last hour before the turn change ([`convoy_schedule`]). The
//!   schedule is rolled at the start of the turn, deterministic from the
//!   round's secret start value and the turn, and secret until arrival:
//!   nothing about a convoy leaves the server before it arrived
//!   ([`arrived_convoys`]). Each arrival tops up every side and tier.
//! - **Time of Death** (K09): a destroyed strong Gen 2 / Gen 3 comes back
//!   24 h later at the full hour as a voucher of its side
//!   ([`time_of_death_due`]); a captured VT does not.
//!
//! All periods scale with the turn length (a 7-day turn: 72 h, 96 h, 12 h,
//! 1 h, 24 h and full hours), so the short test turns of `turn_minutes` keep
//! the same shape. Everything runs behind `[campaign] steelbound_rules`; the
//! service calls [`tick`] and wakes up at the next due time.

use super::economy;
use super::takt;
use crate::client::Faction;
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Tiers, rates, limits

/// Tier of the VTs handed out by voucher (`shop.claim_tier`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tier {
    /// Strong Gen 2, Jaralaccs C and NS-R.
    Gen2Strong,
    /// Gen 3, Jaralaccs Macabre.
    Gen3,
}

impl Tier {
    pub const ALL: [Tier; 2] = [Tier::Gen2Strong, Tier::Gen3];

    pub fn as_db(self) -> &'static str {
        match self {
            Tier::Gen2Strong => "gen2_strong",
            Tier::Gen3 => "gen3",
        }
    }

    pub fn from_db(s: &str) -> Option<Self> {
        match s {
            "gen2_strong" => Some(Tier::Gen2Strong),
            "gen3" => Some(Tier::Gen3),
            _ => None,
        }
    }
}

/// Sides with a supply (JAR too: Jaralaccs C, NS-R, Macabre).
pub const SIDES: [Faction; 4] = [Faction::Hsd, Faction::Prf, Faction::Rb, Faction::Jar];

/// Circulation rate per active pilot (KONZEPT §3.3).
pub fn rate(faction: Faction, tier: Tier) -> f64 {
    match (faction, tier) {
        // RB has no Gen 3; its Siegeszug gets the higher rate (§8.1).
        (Faction::Rb, Tier::Gen2Strong) => 0.40,
        (_, Tier::Gen2Strong) => 0.25,
        (_, Tier::Gen3) => 0.16,
    }
}

/// Turn factor (KONZEPT §3.3): strong Gen 2 0.8 / 1.0 / 1.1 / 1.2 in turns
/// 5-8, Gen 3 0.8 / 1.0 in turns 7-8, 0 before.
pub fn turn_factor(tier: Tier, turn: i16) -> f64 {
    match (tier, turn) {
        (Tier::Gen2Strong, 5) => 0.8,
        (Tier::Gen2Strong, 6) => 1.0,
        (Tier::Gen2Strong, 7) => 1.1,
        (Tier::Gen2Strong, t) if t >= 8 => 1.2,
        (Tier::Gen3, 7) => 0.8,
        (Tier::Gen3, t) if t >= 8 => 1.0,
        _ => 0.0,
    }
}

/// Circulation limit of a side and tier: rate x active pilots x turn factor
/// x underdog (the underdog factor is kept within 1..=1.2).
pub fn circulation_limit(faction: Faction, tier: Tier, active: u32, turn: i16, underdog: f64) -> f64 {
    rate(faction, tier) * f64::from(active) * turn_factor(tier, turn) * underdog.clamp(1.0, economy::UNDERDOG_MAX)
}

/// One top-up (`econ_sim.py` `allocate`): `want = limit + carry - in
/// circulation`, issue `floor(want)`, carry the rest (never negative).
/// Returns (vouchers to issue, new carry).
pub fn top_up_count(limit: f64, carry: f64, in_circulation: u32) -> (u32, f64) {
    let want = limit + carry - f64::from(in_circulation);
    // A tiny epsilon: 0.16 x 25 x 1.0 must give 4, not 3.999...
    let n = (want + 1e-9).floor().max(0.0);
    let carry = (want - n).max(0.0).min(0.999_999_999);
    (n as u32, carry)
}

/// Claim increments of one pilot for one active turn: +1 split by the rated
/// battles per side, each share x the side's underdog factor. Sides without
/// battles and `none` get nothing.
pub fn claim_increments(battles: &[(Faction, u32)], underdog: impl Fn(Faction) -> f64) -> Vec<(Faction, f64)> {
    let counted = |f: Faction| !matches!(f, Faction::None);
    let total: u32 = battles.iter().filter(|(f, _)| counted(*f)).map(|&(_, n)| n).sum();
    if total == 0 {
        return Vec::new();
    }
    let mut out: Vec<(Faction, f64)> = Vec::new();
    for &(f, n) in battles.iter().filter(|(f, n)| counted(*f) && *n > 0) {
        let share = f64::from(n) / f64::from(total) * underdog(f).clamp(1.0, economy::UNDERDOG_MAX);
        match out.iter_mut().find(|(g, _)| *g as u8 == f as u8) {
            Some((_, v)) => *v += share,
            None => out.push((f, share)),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Times (all scaled with the turn length)

/// `len x num / den`, to the second.
fn part(len: ChronoDuration, num: i64, den: i64) -> ChronoDuration {
    ChronoDuration::seconds(len.num_seconds() * num / den)
}

fn chrono_len(turn_minutes: Option<u32>) -> ChronoDuration {
    ChronoDuration::from_std(super::turn::turn_length(turn_minutes)).expect("turn length fits")
}

/// When a voucher handed to a pilot at `at` moves on: valid until the end of
/// the turn, at least 3/7 of a turn (72 h), but after 4/7 of a turn (96 h)
/// it moves on (KONZEPT §3.3, KONZEPT_KAMPAGNE_VERLAUF §4.4).
pub fn voucher_expiry(at: DateTime<Utc>, turn_end: DateTime<Utc>, len: ChronoDuration) -> DateTime<Utc> {
    turn_end.max(at + part(len, 3, 7)).min(at + part(len, 4, 7))
}

/// Return time of a VT destroyed at `destroyed`: 1/7 of a turn later (24 h),
/// rounded up to the next full 1/168 of a turn (the full hour, UTC).
pub fn time_of_death_due(destroyed: DateTime<Utc>, len: ChronoDuration) -> DateTime<Utc> {
    let t = destroyed + part(len, 1, 7);
    let grain = part(len, 1, 168).num_seconds().max(1);
    let secs = t.timestamp();
    let rem = secs.rem_euclid(grain);
    if rem == 0 && t.timestamp_subsec_nanos() == 0 {
        t
    } else {
        Utc.timestamp_opt(secs - rem + grain, 0).single().expect("valid time")
    }
}

/// Seed of the convoy times of (round, turn) from the round's secret. May be
/// published after the turn; it says nothing about other turns.
pub fn turn_seed(secret: &str, round: i16, turn: i16) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"sbcampaign convoy v1\0");
    h.update(secret.as_bytes());
    h.update(round.to_be_bytes());
    h.update(turn.to_be_bytes());
    h.finalize().into()
}

fn draw(seed: &[u8; 32], label: &[u8], i: u32) -> u64 {
    let mut h = Sha256::new();
    h.update(seed);
    h.update(label);
    h.update(i.to_be_bytes());
    let d = h.finalize();
    u64::from_be_bytes(d[..8].try_into().expect("8 bytes"))
}

/// Convoy arrivals of a turn starting at `start` (length `len`): 2 or 3,
/// at least 12/168 of a turn apart (12 h), none in the last 1/168 (hour)
/// before the turn change. Deterministic from `seed`; every valid set of
/// times is equally likely (sorted draws, then the gaps added).
pub fn convoy_schedule(seed: &[u8; 32], start: DateTime<Utc>, len: ChronoDuration) -> Vec<DateTime<Utc>> {
    let k = 2 + (draw(seed, b"count", 0) % 2) as i64;
    let gap = part(len, 12, 168).num_seconds();
    let latest = len.num_seconds() - part(len, 1, 168).num_seconds() - 1; // strictly before the last hour
    let free = (latest - (k - 1) * gap).max(0);
    let mut u: Vec<i64> = (0..k as u32).map(|i| (draw(seed, b"time", i) % (free as u64 + 1)) as i64).collect();
    u.sort_unstable();
    u.iter().enumerate().map(|(i, &x)| start + ChronoDuration::seconds(x + i as i64 * gap)).collect()
}

// ---------------------------------------------------------------------------
// Database: claims and active pilots

/// Credit the claims of the active turn (round, turn): step `supply` of the
/// turn change (runs once per change, see `takt`). Underdog factor of the
/// side in that turn ([`economy::underdog_factor`]).
pub async fn credit_claims(c: &mut PgConnection, round: i16, turn: i16) -> Result<u32, sqlx::Error> {
    // W852: with the battles against a bot party up to the cap.
    let rows = economy::claim_battles_by_pilot(c, round, turn).await?;
    let mut factors: Vec<(u8, f64)> = Vec::new();
    for f in SIDES {
        factors.push((f as u8, economy::underdog_factor(c, round, turn, f).await?));
    }
    let factor = |f: Faction| factors.iter().find(|(g, _)| *g == f as u8).map(|&(_, x)| x).unwrap_or(1.0);
    let mut pilots: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    pilots.sort_unstable();
    pilots.dedup();
    for &p in &pilots {
        let battles: Vec<(Faction, u32)> = rows.iter().filter(|r| r.0 == p).map(|r| (r.1, r.2)).collect();
        for (f, inc) in claim_increments(&battles, factor) {
            for tier in Tier::ALL {
                sqlx::query(
                    "INSERT INTO claim (round, player_id, faction, tier, value, updated_at) VALUES ($1, $2, $3, $4, $5, now())
                     ON CONFLICT (round, player_id, faction, tier) DO UPDATE SET value = claim.value + EXCLUDED.value, updated_at = now()",
                )
                .bind(round)
                .bind(p)
                .bind(f)
                .bind(tier.as_db())
                .bind(inc)
                .execute(&mut *c)
                .await?;
            }
        }
    }
    Ok(pilots.len() as u32)
}

/// Claim of a pilot (0 without a row).
#[cfg(test)]
pub async fn claim_value(c: &mut PgConnection, round: i16, player: Uuid, faction: Faction, tier: Tier) -> Result<f64, sqlx::Error> {
    let v: Option<f64> = sqlx::query_scalar(
        "SELECT value FROM claim WHERE (round, player_id, faction, tier) = ($1, $2, $3, $4)",
    )
    .bind(round)
    .bind(player)
    .bind(faction)
    .bind(tier.as_db())
    .fetch_optional(c)
    .await?;
    Ok(v.unwrap_or(0.0))
}

/// Place of a pilot on the claim list of a side and tier (1 = next voucher)
/// and the length of the list, for the launcher ("Platz 2 für Gen 3").
pub async fn claim_place(c: &mut PgConnection, round: i16, player: Uuid, faction: Faction, tier: Tier) -> Result<Option<(u32, u32)>, sqlx::Error> {
    let r: Option<(i64, i64)> = sqlx::query_as(
        "SELECT place, total FROM (
             SELECT player_id, row_number() OVER (ORDER BY value DESC, player_id) AS place, count(*) OVER () AS total
             FROM claim WHERE round = $1 AND faction = $2 AND tier = $3
         ) x WHERE player_id = $4",
    )
    .bind(round)
    .bind(faction)
    .bind(tier.as_db())
    .bind(player)
    .fetch_optional(c)
    .await?;
    Ok(r.map(|(p, t)| (p as u32, t as u32)))
}

/// Active pilots of a side: the larger number of the turn before and the
/// running turn (pilots with at least one rated battle on that side).
pub async fn active_pilots(c: &mut PgConnection, round: i16, turn: i16, faction: Faction) -> Result<u32, sqlx::Error> {
    let mut best = 0u32;
    for t in [turn - 1, turn] {
        if t < 1 {
            continue;
        }
        let rows = economy::rated_battles_by_pilot(c, round, t).await?;
        let n = rows.iter().filter(|r| r.1 as u8 == faction as u8 && r.2 > 0).count() as u32;
        best = best.max(n);
    }
    Ok(best)
}

// ---------------------------------------------------------------------------
// Database: circulation and vouchers

/// Has the side a model of the tier released in `turn`?
pub async fn tier_released(c: &mut PgConnection, faction: Faction, tier: Tier, turn: i16) -> Result<bool, sqlx::Error> {
    let rows: Vec<(String, i16)> = sqlx::query_as(
        "SELECT class, turn FROM shop WHERE faction = $1 AND claim_tier = $2 AND class IS NOT NULL",
    )
    .bind(faction)
    .bind(tier.as_db())
    .fetch_all(c)
    .await?;
    Ok(rows.iter().any(|(class, t)| {
        economy::VtClass::from_db(class).is_some_and(|cl| economy::released(cl, faction, *t, turn))
    }))
}

/// VTs of a side and tier in circulation: in the side's garages, open
/// vouchers, pending Time of Death returns.
pub async fn in_circulation(c: &mut PgConnection, round: i16, faction: Faction, tier: Tier) -> Result<u32, sqlx::Error> {
    let n: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM garage g JOIN shop s USING (\"type\") WHERE g.faction = $2 AND s.claim_tier = $3)
              + (SELECT count(*) FROM voucher WHERE round = $1 AND faction = $2 AND tier = $3 AND state = 'open')
              + (SELECT count(*) FROM time_of_death WHERE round = $1 AND faction = $2 AND tier = $3 AND state = 'pending')",
    )
    .bind(round)
    .bind(faction)
    .bind(tier.as_db())
    .fetch_one(c)
    .await?;
    Ok(n as u32)
}

/// Where a top-up stands (also for the launcher and the tests).
#[derive(Clone)]
pub struct TopUp {
    pub faction: Faction,
    pub tier: Tier,
    pub active: u32,
    pub underdog: f64,
    pub limit: f64,
    pub in_circulation: u32,
    pub issued: u32,
    pub carry: f64,
}

/// Top up the circulation of a side and tier (a convoy arrival or a Time of
/// Death return) and hand the new vouchers out. Nothing before the tier is
/// released for the side.
pub async fn top_up(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
    faction: Faction,
    tier: Tier,
    source: &str,
    now: DateTime<Utc>,
    turn_end: DateTime<Utc>,
    len: ChronoDuration,
) -> Result<Option<TopUp>, sqlx::Error> {
    if !tier_released(c, faction, tier, turn).await? {
        return Ok(None);
    }
    let active = active_pilots(c, round, turn, faction).await?;
    let underdog = economy::underdog_factor(c, round, turn, faction).await?;
    let limit = circulation_limit(faction, tier, active, turn, underdog);
    sqlx::query("INSERT INTO circulation (round, faction, tier) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
        .bind(round)
        .bind(faction)
        .bind(tier.as_db())
        .execute(&mut *c)
        .await?;
    let carry: f64 = sqlx::query_scalar("SELECT carry FROM circulation WHERE (round, faction, tier) = ($1, $2, $3) FOR UPDATE")
        .bind(round)
        .bind(faction)
        .bind(tier.as_db())
        .fetch_one(&mut *c)
        .await?;
    let circ = in_circulation(c, round, faction, tier).await?;
    let (issued, carry) = top_up_count(limit, carry, circ);
    sqlx::query(
        "UPDATE circulation SET carry = $4, \"limit\" = $5, active = $6, underdog = $7, updated_at = $8
         WHERE (round, faction, tier) = ($1, $2, $3)",
    )
    .bind(round)
    .bind(faction)
    .bind(tier.as_db())
    .bind(carry)
    .bind(limit)
    .bind(active as i32)
    .bind(underdog.clamp(1.0, economy::UNDERDOG_MAX))
    .bind(now)
    .execute(&mut *c)
    .await?;
    for _ in 0..issued {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO voucher (round, turn, faction, tier, source, issued_at) VALUES ($1, $2, $3, $4, $5, $6) RETURNING voucher_id",
        )
        .bind(round)
        .bind(turn)
        .bind(faction)
        .bind(tier.as_db())
        .bind(source)
        .bind(now)
        .fetch_one(&mut *c)
        .await?;
        assign(c, id, now, turn_end, len).await?;
    }
    Ok(Some(TopUp { faction, tier, active, underdog, limit, in_circulation: circ, issued, carry }))
}

/// Hand an open voucher without a holder to the highest claim of its side
/// and tier (pilots without an open voucher of that tier, not among the
/// earlier holders; tie: a fixed lot per voucher). Returns the new holder.
pub async fn assign(
    c: &mut PgConnection,
    voucher_id: i64,
    now: DateTime<Utc>,
    turn_end: DateTime<Utc>,
    len: ChronoDuration,
) -> Result<Option<Uuid>, sqlx::Error> {
    let holder: Option<Uuid> = sqlx::query_scalar(
        "SELECT k.player_id FROM voucher v
         JOIN claim k ON (k.round, k.faction, k.tier) = (v.round, v.faction, v.tier)
         WHERE v.voucher_id = $1 AND v.state = 'open' AND v.holder IS NULL
           AND k.player_id <> ALL (v.passed)
           AND NOT EXISTS (SELECT 1 FROM voucher o WHERE (o.round, o.faction, o.tier, o.holder) = (k.round, k.faction, k.tier, k.player_id)
                           AND o.state = 'open')
         ORDER BY k.value DESC, md5(k.player_id::text || ':' || v.voucher_id::text)
         LIMIT 1",
    )
    .bind(voucher_id)
    .fetch_optional(&mut *c)
    .await?;
    if let Some(p) = holder {
        sqlx::query("UPDATE voucher SET holder = $2, holder_since = $3, expires_at = $4 WHERE voucher_id = $1")
            .bind(voucher_id)
            .bind(p)
            .bind(now)
            .bind(voucher_expiry(now, turn_end, len))
            .execute(&mut *c)
            .await?;
    }
    Ok(holder)
}

/// Open vouchers a pilot holds for the tier of `vt_type` on a side (0 or 1).
pub async fn held_for_type(c: &mut PgConnection, round: i16, player: Uuid, faction: Faction, vt_type: i16) -> Result<u32, sqlx::Error> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM voucher v JOIN shop s ON s.claim_tier = v.tier
         WHERE s.\"type\" = $4 AND v.round = $1 AND v.holder = $2 AND v.faction = $3 AND v.state = 'open'",
    )
    .bind(round)
    .bind(player)
    .bind(faction)
    .bind(vt_type)
    .fetch_one(c)
    .await?;
    Ok(n as u32)
}

/// Use a voucher for a purchase of `vt_type` (in the purchase transaction):
/// the pilot's open voucher of the type's tier and side becomes `used` and
/// the pilot's claim of the tier goes to 0. `false` without a voucher.
pub async fn redeem_voucher(c: &mut PgConnection, round: i16, player: Uuid, faction: Faction, vt_type: i16) -> Result<bool, sqlx::Error> {
    let tier: Option<String> = sqlx::query_scalar(
        "UPDATE voucher SET state = 'used', closed_at = now(), used_type = $4
         WHERE voucher_id = (
             SELECT v.voucher_id FROM voucher v JOIN shop s ON s.claim_tier = v.tier
             WHERE s.\"type\" = $4 AND v.round = $1 AND v.holder = $2 AND v.faction = $3 AND v.state = 'open'
             ORDER BY v.expires_at LIMIT 1 FOR UPDATE OF v)
         RETURNING tier",
    )
    .bind(round)
    .bind(player)
    .bind(faction)
    .bind(vt_type)
    .fetch_optional(&mut *c)
    .await?;
    let Some(tier) = tier else { return Ok(false) };
    sqlx::query("UPDATE claim SET value = 0, updated_at = now() WHERE (round, player_id, faction, tier) = ($1, $2, $3, $4)")
        .bind(round)
        .bind(player)
        .bind(faction)
        .bind(tier)
        .execute(c)
        .await?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Database: Time of Death

/// Tier of a VT type (`None`: not handed out by voucher).
pub async fn tier_of(c: &mut PgConnection, vt_type: i16) -> Result<Option<Tier>, sqlx::Error> {
    let t: Option<Option<String>> = sqlx::query_scalar("SELECT claim_tier FROM shop WHERE \"type\" = $1")
        .bind(vt_type)
        .fetch_optional(c)
        .await?;
    Ok(t.flatten().as_deref().and_then(Tier::from_db))
}

/// Note a destroyed VT of `faction` for its Time of Death return (only strong
/// Gen 2 / Gen 3; idempotent while the return is pending). Returns the due
/// time when one was noted.
pub async fn note_time_of_death(
    c: &mut PgConnection,
    vt_type: i16,
    serial: i64,
    faction: Faction,
    now: DateTime<Utc>,
    turn_minutes: Option<u32>,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    let Some(tier) = tier_of(c, vt_type).await? else { return Ok(None) };
    if matches!(faction, Faction::None) {
        return Ok(None);
    }
    let Some(p) = takt::latest_period(c).await? else { return Ok(None) };
    let due = time_of_death_due(now, chrono_len(turn_minutes));
    let r = sqlx::query(
        "INSERT INTO time_of_death (\"type\", \"serial\", round, faction, tier, destroyed_at, due_at) VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (\"type\", \"serial\") DO UPDATE SET round = EXCLUDED.round, faction = EXCLUDED.faction, tier = EXCLUDED.tier,
             destroyed_at = EXCLUDED.destroyed_at, due_at = EXCLUDED.due_at, state = 'pending', done_at = NULL
         WHERE time_of_death.state <> 'pending'",
    )
    .bind(vt_type)
    .bind(serial)
    .bind(p.round)
    .bind(faction)
    .bind(tier.as_db())
    .bind(now)
    .bind(due)
    .execute(c)
    .await?;
    Ok((r.rows_affected() == 1).then_some(due))
}

/// VtDel under the campaign rules: delete the pilot's destroyed VTs and note
/// the Time of Death of strong Gen 2 / Gen 3, in one transaction. Returns the
/// number of deleted VTs.
pub async fn vt_destroyed(
    c: &mut PgConnection,
    player: Uuid,
    faction: Faction,
    vts: &[(u16, u32)],
    now: DateTime<Utc>,
    turn_minutes: Option<u32>,
) -> Result<u32, sqlx::Error> {
    let mut tx = sqlx::Connection::begin(c).await?;
    let mut n = 0;
    for &(t, s) in vts {
        let gone: Option<Faction> = sqlx::query_scalar(
            "DELETE FROM garage WHERE xuid = $1 AND faction = $2 AND \"type\" = $3 AND \"serial\" = $4 RETURNING faction",
        )
        .bind(player)
        .bind(faction)
        .bind(t as i16)
        .bind(i64::from(s))
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(f) = gone {
            n += 1;
            note_time_of_death(&mut tx, t as i16, i64::from(s), f, now, turn_minutes).await?;
        }
    }
    tx.commit().await?;
    Ok(n)
}

/// A captured VT does not come back by Time of Death (KONZEPT §3.4).
pub async fn cancel_time_of_death(c: &mut PgConnection, vt_type: i16, serial: i64, now: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE time_of_death SET state = 'captured', done_at = $3 WHERE \"type\" = $1 AND \"serial\" = $2 AND state = 'pending'",
    )
    .bind(vt_type)
    .bind(serial)
    .bind(now)
    .execute(c)
    .await?;
    Ok(r.rows_affected() == 1)
}

// ---------------------------------------------------------------------------
// Database: convoys

/// Secret start value of the round (created once, never exported).
async fn round_secret(c: &mut PgConnection, round: i16) -> Result<String, sqlx::Error> {
    sqlx::query(
        "INSERT INTO convoy_seed (round, secret) VALUES ($1, replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''))
         ON CONFLICT DO NOTHING",
    )
    .bind(round)
    .execute(&mut *c)
    .await?;
    sqlx::query_scalar("SELECT secret FROM convoy_seed WHERE round = $1").bind(round).fetch_one(c).await
}

/// Roll the convoy schedule of (round, turn) that starts at `start` (once;
/// the same times again, deterministic from the secret and the turn).
pub async fn ensure_schedule(
    c: &mut PgConnection,
    round: i16,
    turn: i16,
    start: DateTime<Utc>,
    len: ChronoDuration,
) -> Result<Vec<DateTime<Utc>>, sqlx::Error> {
    let have: Vec<DateTime<Utc>> = sqlx::query_scalar("SELECT arrives_at FROM convoy WHERE round = $1 AND turn = $2 ORDER BY n")
        .bind(round)
        .bind(turn)
        .fetch_all(&mut *c)
        .await?;
    if !have.is_empty() {
        return Ok(have);
    }
    let secret = round_secret(c, round).await?;
    let times = convoy_schedule(&turn_seed(&secret, round, turn), start, len);
    for (i, &t) in times.iter().enumerate() {
        sqlx::query("INSERT INTO convoy (round, turn, n, arrives_at) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
            .bind(round)
            .bind(turn)
            .bind(i as i16 + 1)
            .bind(t)
            .execute(&mut *c)
            .await?;
    }
    Ok(times)
}

/// Convoys of a turn that have arrived: (number, arrival, vouchers issued).
/// The only reading of convoys for anything that leaves the server (public
/// export, Discord, launcher): a convoy that has not arrived is not listed.
#[cfg(test)]
pub async fn arrived_convoys(c: &mut PgConnection, round: i16, turn: i16) -> Result<Vec<(i16, DateTime<Utc>, i32)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT n, arrived_at, issued FROM convoy WHERE round = $1 AND turn = $2 AND arrived_at IS NOT NULL ORDER BY n",
    )
    .bind(round)
    .bind(turn)
    .fetch_all(c)
    .await
}

/// Seed of the convoy times of (round, turn), hex, once the turn is over
/// (`now` at or after its end); before that `None`.
#[cfg(test)]
pub async fn published_turn_seed(c: &mut PgConnection, round: i16, turn: i16, now: DateTime<Utc>) -> Result<Option<String>, sqlx::Error> {
    let end: Option<DateTime<Utc>> = sqlx::query_scalar("SELECT \"period\" FROM settings WHERE round = $1 AND turn = $2")
        .bind(round)
        .bind(turn)
        .fetch_optional(&mut *c)
        .await?;
    if !end.is_some_and(|e| e <= now) {
        return Ok(None);
    }
    let secret: Option<String> = sqlx::query_scalar("SELECT secret FROM convoy_seed WHERE round = $1")
        .bind(round)
        .fetch_optional(c)
        .await?;
    Ok(secret.map(|s| turn_seed(&s, round, turn).iter().map(|b| format!("{b:02x}")).collect()))
}

// ---------------------------------------------------------------------------
// Turn change and service tick

/// Step `supply` of the turn change at the end of (round, turn): credit the
/// claims of the ending turn and roll the convoys of the next turn, which
/// starts at `next_start`.
pub async fn turn_change(
    c: &mut PgConnection,
    ending: (i16, i16),
    next: (i16, i16),
    next_start: DateTime<Utc>,
    turn_minutes: Option<u32>,
) -> Result<(), sqlx::Error> {
    credit_claims(c, ending.0, ending.1).await?;
    ensure_schedule(c, next.0, next.1, next_start, chrono_len(turn_minutes)).await?;
    Ok(())
}

/// What one [`tick`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tick {
    /// Vouchers issued (convoys and Time of Death).
    pub issued: u32,
    /// Convoys that arrived.
    pub convoys: u32,
    /// Time of Death returns.
    pub returned: u32,
    /// Vouchers that moved on to the next pilot.
    pub moved: u32,
    /// Vouchers that lapsed (nobody left).
    pub lapsed: u32,
    /// Waiting vouchers handed out.
    pub assigned: u32,
    /// Next time something is due (convoy, return, voucher expiry).
    pub next_due: Option<DateTime<Utc>>,
}

/// The supply work that is due at `now`, in one transaction: close the
/// vouchers and returns of earlier rounds, roll the convoys of the running
/// turn if missing, move on expired vouchers, Time of Death returns, convoy
/// arrivals, hand out waiting vouchers. Idempotent.
pub async fn tick(c: &mut PgConnection, now: DateTime<Utc>, turn_minutes: Option<u32>) -> Result<Tick, sqlx::Error> {
    let mut out = Tick::default();
    let Some(p) = takt::latest_period(c).await? else { return Ok(out) };
    let len = chrono_len(turn_minutes);
    let (round, turn, turn_end) = (p.round, p.turn, p.period);
    let mut tx = sqlx::Connection::begin(c).await?;

    // A new round starts without vouchers (no claim tier in turn 1).
    sqlx::query("UPDATE voucher SET state = 'void', closed_at = $2 WHERE state = 'open' AND round < $1")
        .bind(round)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE time_of_death SET state = 'void', done_at = $2 WHERE state = 'pending' AND round < $1")
        .bind(round)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    ensure_schedule(&mut tx, round, turn, turn_end - len, len).await?;

    // Vouchers past their time move on to the next pilot.
    let expired: Vec<(i64, Uuid)> = sqlx::query_as(
        "SELECT voucher_id, holder FROM voucher WHERE state = 'open' AND holder IS NOT NULL AND expires_at <= $1
         ORDER BY expires_at, voucher_id FOR UPDATE",
    )
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    for (id, holder) in expired {
        sqlx::query(
            "UPDATE voucher SET passed = array_append(passed, $2), holder = NULL, holder_since = NULL, expires_at = NULL
             WHERE voucher_id = $1",
        )
        .bind(id)
        .bind(holder)
        .execute(&mut *tx)
        .await?;
        if assign(&mut tx, id, now, turn_end, len).await?.is_some() {
            out.moved += 1;
        } else {
            sqlx::query("UPDATE voucher SET state = 'lapsed', closed_at = $2 WHERE voucher_id = $1")
                .bind(id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            out.lapsed += 1;
        }
    }

    // Time of Death returns: the piece is back in the pool, the side is
    // topped up again.
    let returns: Vec<(Faction, String)> = sqlx::query_as(
        "UPDATE time_of_death SET state = 'returned', done_at = $2 WHERE state = 'pending' AND round = $1 AND due_at <= $2
         RETURNING faction, tier",
    )
    .bind(round)
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    out.returned = returns.len() as u32;
    let mut pairs: Vec<(Faction, Tier)> = returns.iter().filter_map(|(f, t)| Some((*f, Tier::from_db(t)?))).collect();
    pairs.sort_by_key(|&(f, t)| (f as u8, t));
    pairs.dedup_by_key(|&mut (f, t)| (f as u8, t));
    for (f, t) in pairs {
        if let Some(u) = top_up(&mut tx, round, turn, f, t, "time_of_death", now, turn_end, len).await? {
            out.issued += u.issued;
        }
    }

    // Convoy arrivals: every side and tier is topped up.
    let arrived: Vec<i16> = sqlx::query_scalar(
        "UPDATE convoy SET arrived_at = $3 WHERE round = $1 AND turn = $2 AND arrived_at IS NULL AND arrives_at <= $3 RETURNING n",
    )
    .bind(round)
    .bind(turn)
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    for n in arrived {
        let mut issued = 0;
        for f in SIDES {
            for t in Tier::ALL {
                if let Some(u) = top_up(&mut tx, round, turn, f, t, "convoy", now, turn_end, len).await? {
                    issued += u.issued;
                }
            }
        }
        sqlx::query("UPDATE convoy SET issued = $4 WHERE (round, turn, n) = ($1, $2, $3)")
            .bind(round)
            .bind(turn)
            .bind(n)
            .bind(issued as i32)
            .execute(&mut *tx)
            .await?;
        out.issued += issued;
        out.convoys += 1;
    }

    // Vouchers nobody could take yet.
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT voucher_id FROM voucher WHERE state = 'open' AND holder IS NULL AND round = $1 ORDER BY voucher_id FOR UPDATE",
    )
    .bind(round)
    .fetch_all(&mut *tx)
    .await?;
    for id in waiting {
        if assign(&mut tx, id, now, turn_end, len).await?.is_some() {
            out.assigned += 1;
        }
    }

    out.next_due = sqlx::query_scalar(
        "SELECT min(t) FROM (
             SELECT min(arrives_at) AS t FROM convoy WHERE round = $1 AND turn = $2 AND arrived_at IS NULL
             UNION ALL SELECT min(due_at) FROM time_of_death WHERE round = $1 AND state = 'pending'
             UNION ALL SELECT min(expires_at) FROM voucher WHERE round = $1 AND state = 'open' AND holder IS NOT NULL
         ) x",
    )
    .bind(round)
    .bind(turn)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(out)
}
