// SPDX-License-Identifier: AGPL-3.0-only
//! W832 (K12): carry-over into the next round (KONZEPT_KAMPAGNE.md §3.5,
//! KONZEPT_KAMPAGNE_VERLAUF.md §6.2). Only with `[campaign] steelbound_rules`.
//!
//! **Round end** ([`round_end`], takt hook `carryover`, still in the old
//! round):
//! 1. Round rank ([`super::awards::round_rank`]).
//! 2. Every pilot with at least one active turn gets a `carryover` row for
//!    the new round, with the Gen 1 and Gen 2 of all his hangars as
//!    candidates (`carryover_vt`). He may take up to [`MAX_GEN1`] Gen 1 and,
//!    with a rank, [`MAX_GEN2`] Gen 2.
//! 3. Reset: the garage is emptied (the new round starts with empty
//!    hangars; the candidates wait in `carryover_vt`).
//! 4. Round prizes go straight into the hangar of the ranking side (new
//!    serial numbers): place 1 round prize 1, top 10 % round prize 2-3, top
//!    30 % round prize 4-10 (configuration `*_round_awards`). The upstream
//!    round awards (`give_round_award`, AwardClaim of turn 0) are not used
//!    under the rules: the round prize *is* the carry-over.
//! 5. Supply points for every pilot with a rank: 10 % of the supply points of
//!    the stored pilot record (at most 20 000) and +5 000 on the winner side
//!    (most map wins of the round's war tide, like RoundPoints). The server
//!    cannot write supply points into the game: they go to the ledger
//!    `sp_credit` (see [`super::scoring`], open question in the W832 report).
//!
//! **Choice** until the end of turn 1 of the new round ([`offer`],
//! [`choose`]; the launcher, K40). Afterwards the turn change chooses for
//! everybody who did not ([`auto_decide`]): the best values (hangar value,
//! then Capcom price). A choice is final; the VTs go into the garage at once
//! (same type and serial number, same side), within the hangar of 600.

use super::{awards, checks, hangar};
use crate::client::Faction;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

/// Gen 1 a pilot with an active turn may carry over.
pub const MAX_GEN1: usize = 3;
/// Gen 2 a pilot with a rank may carry over.
pub const MAX_GEN2: usize = 1;
// W935 Nachtrag 2: the new round starts with empty garages; a pilot gets at
// most one round prize and the carried VTs, far within the game's VT list.
const _: () = assert!(1 + MAX_GEN1 + MAX_GEN2 <= hangar::VT_SLOTS as usize);
/// Share of the supply points carried over, in percent, and its cap.
pub const SP_SHARE_PCT: i64 = 10;
pub const SP_SHARE_MAX: i64 = 20_000;
/// Supply points for the pilots of the winner side (with a rank).
pub const WINNER_BONUS: i64 = 5_000;

/// Supply points carried over from `sp`: 10 %, at most 20 000 (rounded down).
pub fn sp_carry(sp: i64) -> i64 {
    (sp.max(0) * SP_SHARE_PCT / 100).min(SP_SHARE_MAX)
}

/// Generation of a catalog class for the carry-over (`None`: not carried
/// over: Gen 3, round prizes, Jaralaccs Macabre).
pub fn generation(class: &str, claim_tier: Option<&str>) -> Option<i16> {
    match class {
        "gen1" => Some(1),
        "gen2_weak" | "gen2_strong" | "jar_n" => Some(2),
        "jar_claim" if claim_tier == Some("gen2_strong") => Some(2),
        _ => None,
    }
}

/// Winner sides of a round from its war tide rows `(hsd, prf, rb)`: the sides
/// with the most map wins (rank 0 of RoundPoints, `command::round_points`);
/// none when no map was won.
pub fn round_winners(tides: &[(i32, i32, i32)]) -> Vec<Faction> {
    let mut wins = [0u32; 3];
    for &(h, p, r) in tides {
        if h > p && h > r {
            wins[0] += 1;
        } else if p > h && p > r {
            wins[1] += 1;
        } else if r > p && r > h {
            wins[2] += 1;
        }
    }
    let best = *wins.iter().max().unwrap_or(&0);
    if best == 0 {
        return Vec::new();
    }
    [Faction::Hsd, Faction::Prf, Faction::Rb]
        .into_iter()
        .zip(wins)
        .filter(|&(_, w)| w == best)
        .map(|(f, _)| f)
        .collect()
}

/// A VT that may be carried over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Candidate {
    #[sqlx(rename = "type")]
    #[serde(rename = "type")]
    pub vt_type: i16,
    pub serial: i64,
    /// Side of the hangar ("hsd", "prf", "rb", "jar").
    pub faction: String,
    pub generation: i16,
    pub value: i32,
    pub cost: i32,
    pub chosen: bool,
}

/// The automatic choice: the best [`MAX_GEN1`] Gen 1 and, with a rank, the
/// best Gen 2, by hangar value, then Capcom price, then type and serial.
/// Pure.
pub fn auto_pick(cands: &[Candidate], ranked: bool) -> Vec<(i16, i64)> {
    let mut sorted: Vec<&Candidate> = cands.iter().collect();
    sorted.sort_by(|a, b| {
        b.value.cmp(&a.value).then(b.cost.cmp(&a.cost)).then(a.vt_type.cmp(&b.vt_type)).then(a.serial.cmp(&b.serial))
    });
    let gen2 = if ranked { MAX_GEN2 } else { 0 };
    let mut out: Vec<(i16, i64)> = sorted.iter().filter(|c| c.generation == 1).take(MAX_GEN1).map(|c| (c.vt_type, c.serial)).collect();
    out.extend(sorted.iter().filter(|c| c.generation == 2).take(gen2).map(|c| (c.vt_type, c.serial)));
    out
}

/// Why a choice was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChooseError {
    /// No carry-over for this pilot in this round.
    NoCarryover,
    /// Already chosen (by the pilot or automatically).
    Decided,
    /// Turn 1 of the round is over.
    TooLate,
    /// A VT that is not a candidate of the pilot, or twice.
    NotCandidate,
    /// More than 3 Gen 1.
    TooManyGen1,
    /// More than 1 Gen 2, or a Gen 2 without a rank.
    TooManyGen2,
    /// Does not fit into the hangar of its side (600) or its VT list (60,
    /// W935 Nachtrag 3).
    Hangar,
}

/// What the launcher shows (K40): candidates, limits, prize, supply points,
/// deadline.
#[derive(Debug, Clone, Serialize)]
pub struct Offer {
    pub round: i16,
    pub ranked: bool,
    pub winner_side: bool,
    /// End of turn 1 of the round (`None`: the round has not started yet);
    /// JSON: RFC 3339.
    #[serde(serialize_with = "rfc3339")]
    pub deadline: Option<DateTime<Utc>>,
    /// `None`: open; "pilot" or "auto".
    pub decided: Option<String>,
    pub max_gen1: usize,
    pub max_gen2: usize,
    pub candidates: Vec<Candidate>,
    /// Round prize in the hangar: (type, serial, side).
    pub prize: Option<(i16, i64, String)>,
    /// Supply points of the carry-over (ledger `sp_credit`): (reason, amount).
    pub supply_points: Vec<(String, i32)>,
}

fn rfc3339<S: serde::Serializer>(t: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
    match t {
        Some(t) => s.serialize_some(&t.to_rfc3339()),
        None => s.serialize_none(),
    }
}

/// What [`round_end`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoundEndSummary {
    pub pilots: usize,
    pub ranked: usize,
    pub candidates: usize,
    pub prizes: usize,
    pub garage_emptied: u64,
}

/// Round end of `round` (takt hook `carryover`, in the step's transaction).
pub async fn round_end(c: &mut PgConnection, cfg: &crate::CampaignConfig, round: i16) -> Result<RoundEndSummary, sqlx::Error> {
    let new_round = round + 1;
    let ranks = awards::round_rank(c, cfg, round).await?;
    let tides: Vec<(i32, i32, i32)> =
        sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1").bind(round).fetch_all(&mut *c).await?;
    let winners = round_winners(&tides);
    let mut sum = RoundEndSummary::default();

    for (e, place, _prize, _vt) in &ranks {
        let ranked = place.is_some();
        let winner = ranked && winners.iter().any(|w| *w as u8 == e.faction as u8);
        sqlx::query(
            "INSERT INTO carryover (round, player_id, ranked, winner_side) VALUES ($1, $2, $3, $4)
             ON CONFLICT (round, player_id) DO NOTHING",
        )
        .bind(new_round)
        .bind(e.player)
        .bind(ranked)
        .bind(winner)
        .execute(&mut *c)
        .await?;
        // Candidates: Gen 1 and Gen 2 of every hangar of the pilot.
        let rows: Vec<(i16, i64, Faction, String, Option<String>, Option<i32>)> = sqlx::query_as(
            "SELECT g.\"type\", g.\"serial\", g.faction, s.class, s.claim_tier, s.capcom_cost
             FROM garage g JOIN shop s ON s.\"type\" = g.\"type\"
             WHERE g.xuid = $1 AND s.class IS NOT NULL ORDER BY g.\"type\", g.\"serial\"",
        )
        .bind(e.player)
        .fetch_all(&mut *c)
        .await?;
        for (t, serial, faction, class, tier, cost) in rows {
            let Some(generation) = generation(&class, tier.as_deref()) else { continue };
            sqlx::query(
                "INSERT INTO carryover_vt (round, player_id, faction, \"type\", \"serial\", generation, value, cost)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING",
            )
            .bind(new_round)
            .bind(e.player)
            .bind(faction)
            .bind(t)
            .bind(serial)
            .bind(generation)
            .bind(hangar::space(t).unwrap_or(0) as i32)
            .bind(cost.unwrap_or(0))
            .execute(&mut *c)
            .await?;
            sum.candidates += 1;
        }
        if ranked {
            sum.ranked += 1;
            let pilot: Option<Vec<u8>> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1")
                .bind(e.player)
                .fetch_optional(&mut *c)
                .await?
                .flatten();
            let sp = pilot.as_deref().and_then(checks::sp_of).unwrap_or(0);
            credit(c, e.player, new_round, "carryover_sp", sp_carry(sp)).await?;
            if winner {
                credit(c, e.player, new_round, "winner_side", WINNER_BONUS).await?;
            }
        }
        sum.pilots += 1;
    }

    // Reset: the new round starts with empty hangars.
    sum.garage_emptied = sqlx::query("DELETE FROM garage").execute(&mut *c).await?.rows_affected();

    // Round prizes straight into the hangar of the ranking side.
    for (e, _, _, vt) in &ranks {
        let Some(t) = vt else { continue };
        let t = *t as i16;
        let serial: i64 = sqlx::query_scalar("UPDATE shop SET \"serial\" = \"serial\" + 1 WHERE \"type\" = $1 RETURNING \"serial\" - 1")
            .bind(t)
            .fetch_one(&mut *c)
            .await?;
        sqlx::query("INSERT INTO garage (xuid, \"type\", \"serial\", faction) VALUES ($1, $2, $3, $4)")
            .bind(e.player)
            .bind(t)
            .bind(serial)
            .bind(e.faction)
            .execute(&mut *c)
            .await?;
        sqlx::query("UPDATE carryover SET prize_type = $3, prize_serial = $4, prize_faction = $5 WHERE (round, player_id) = ($1, $2)")
            .bind(new_round)
            .bind(e.player)
            .bind(t)
            .bind(serial)
            .bind(e.faction)
            .execute(&mut *c)
            .await?;
        sum.prizes += 1;
    }
    Ok(sum)
}

async fn credit(c: &mut PgConnection, player: Uuid, round: i16, reason: &str, amount: i64) -> Result<(), sqlx::Error> {
    if amount <= 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO sp_credit (player_id, round, turn, reason, amount) VALUES ($1, $2, 1, $3, $4)
         ON CONFLICT (player_id, round, reason) WHERE reason <> 'jar_underdog' DO NOTHING",
    )
    .bind(player)
    .bind(round)
    .bind(reason)
    .bind(amount as i32)
    .execute(c)
    .await?;
    Ok(())
}

/// End of turn 1 of `round` = the end of the choice (`None` before it exists).
pub async fn deadline(c: &mut PgConnection, round: i16) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar("SELECT \"period\" FROM settings WHERE round = $1 AND turn = 1").bind(round).fetch_optional(c).await
}

async fn candidates(c: &mut PgConnection, round: i16, player: Uuid) -> Result<Vec<Candidate>, sqlx::Error> {
    sqlx::query_as(
        "SELECT \"type\", \"serial\", faction::text AS faction, generation, value, cost, chosen FROM carryover_vt
         WHERE round = $1 AND player_id = $2 ORDER BY generation, value DESC, cost DESC, \"type\", \"serial\"",
    )
    .bind(round)
    .bind(player)
    .fetch_all(c)
    .await
}

/// Launcher (K40): the carry-over of a pilot into `round` (`None`: nothing
/// to carry over).
///
/// Account API: `GET carryover?round=<n>` -> [`Offer`] as JSON.
pub async fn offer(c: &mut PgConnection, player: Uuid, round: i16) -> Result<Option<Offer>, sqlx::Error> {
    let row: Option<(bool, bool, Option<String>, Option<i16>, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT ranked, winner_side, decided, prize_type, prize_serial, prize_faction::text FROM carryover
         WHERE round = $1 AND player_id = $2",
    )
    .bind(round)
    .bind(player)
    .fetch_optional(&mut *c)
    .await?;
    let Some((ranked, winner_side, decided, prize_type, prize_serial, prize_faction)) = row else { return Ok(None) };
    let supply_points: Vec<(String, i32)> = sqlx::query_as(
        "SELECT reason, amount FROM sp_credit WHERE player_id = $1 AND round = $2 AND reason <> 'jar_underdog' ORDER BY reason",
    )
    .bind(player)
    .bind(round)
    .fetch_all(&mut *c)
    .await?;
    Ok(Some(Offer {
        round,
        ranked,
        winner_side,
        deadline: deadline(c, round).await?,
        decided,
        max_gen1: MAX_GEN1,
        max_gen2: if ranked { MAX_GEN2 } else { 0 },
        candidates: candidates(c, round, player).await?,
        prize: match (prize_type, prize_serial, prize_faction) {
            (Some(t), Some(s), Some(f)) => Some((t, s, f)),
            _ => None,
        },
        supply_points,
    }))
}

/// Launcher (K40): choose the VTs to carry over into `round` (final). The
/// chosen VTs go into the garage at once. `Ok(Err(_))`: refused, nothing
/// changed.
///
/// Account API: `POST carryover {"round": n, "vts": [[type, serial], ...]}`
/// -> `{"status": "ok"}` or `{"status": "<ChooseError>"}`.
pub async fn choose(
    tx: &mut PgConnection,
    player: Uuid,
    round: i16,
    picks: &[(i16, i64)],
    now: DateTime<Utc>,
) -> Result<Result<(), ChooseError>, sqlx::Error> {
    let row: Option<(bool, Option<String>)> =
        sqlx::query_as("SELECT ranked, decided FROM carryover WHERE round = $1 AND player_id = $2 FOR UPDATE")
            .bind(round)
            .bind(player)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((ranked, decided)) = row else { return Ok(Err(ChooseError::NoCarryover)) };
    if decided.is_some() {
        return Ok(Err(ChooseError::Decided));
    }
    if deadline(tx, round).await?.is_some_and(|d| now >= d) {
        return Ok(Err(ChooseError::TooLate));
    }
    if let Err(e) = apply(tx, player, round, picks, ranked).await? {
        return Ok(Err(e));
    }
    mark(tx, player, round, "pilot", now).await?;
    Ok(Ok(()))
}

/// Check and apply picks: candidates of the pilot, limits, hangar per side;
/// then into the garage and marked chosen. Nothing is written when refused.
async fn apply(tx: &mut PgConnection, player: Uuid, round: i16, picks: &[(i16, i64)], ranked: bool) -> Result<Result<(), ChooseError>, sqlx::Error> {
    let cands = candidates(tx, round, player).await?;
    let mut chosen: Vec<&Candidate> = Vec::with_capacity(picks.len());
    for &(t, s) in picks {
        let Some(cand) = cands.iter().find(|c| c.vt_type == t && c.serial == s) else { return Ok(Err(ChooseError::NotCandidate)) };
        if chosen.iter().any(|c| c.vt_type == t && c.serial == s) {
            return Ok(Err(ChooseError::NotCandidate));
        }
        chosen.push(cand);
    }
    if chosen.iter().filter(|c| c.generation == 1).count() > MAX_GEN1 {
        return Ok(Err(ChooseError::TooManyGen1));
    }
    let gen2 = chosen.iter().filter(|c| c.generation == 2).count();
    if gen2 > if ranked { MAX_GEN2 } else { 0 } {
        return Ok(Err(ChooseError::TooManyGen2));
    }
    hangar::lock_pilot(tx, player).await?;
    for side in [Faction::Hsd, Faction::Prf, Faction::Rb, Faction::Jar] {
        let name = side_name(side);
        let need: u32 = chosen.iter().filter(|c| c.faction == name).map(|c| hangar::space(c.vt_type).unwrap_or(0)).sum();
        if need > 0 && !hangar::fits(hangar::used(tx, player, side).await?, need) {
            return Ok(Err(ChooseError::Hangar));
        }
        // W935 Nachtrag 3 (K1): the VT list of the side stays within
        // hangar::VT_SLOTS (60) too, also after purchases in turn 1.
        let add = u32::try_from(chosen.iter().filter(|c| c.faction == name).count()).unwrap_or(u32::MAX);
        if add > 0 && !hangar::slots_fit(hangar::vt_count(tx, player, side).await?, add) {
            return Ok(Err(ChooseError::Hangar));
        }
    }
    for c in &chosen {
        sqlx::query("INSERT INTO garage (xuid, \"type\", \"serial\", faction) VALUES ($1, $2, $3, $4::faction)")
            .bind(player)
            .bind(c.vt_type)
            .bind(c.serial)
            .bind(&c.faction)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE carryover_vt SET chosen = true WHERE round = $1 AND \"type\" = $2 AND \"serial\" = $3")
            .bind(round)
            .bind(c.vt_type)
            .bind(c.serial)
            .execute(&mut *tx)
            .await?;
    }
    Ok(Ok(()))
}

async fn mark(tx: &mut PgConnection, player: Uuid, round: i16, how: &str, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE carryover SET decided = $3, decided_at = $4 WHERE round = $1 AND player_id = $2")
        .bind(round)
        .bind(player)
        .bind(how)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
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

/// End of the choice (turn change at the end of turn 1 of `round`): the
/// automatic choice for every pilot who did not choose. A pick that no
/// longer fits the hangar (bought meanwhile) is left out. Returns the
/// number of pilots.
pub async fn auto_decide(tx: &mut PgConnection, round: i16, now: DateTime<Utc>) -> Result<usize, sqlx::Error> {
    let open: Vec<(Uuid, bool)> =
        sqlx::query_as("SELECT player_id, ranked FROM carryover WHERE round = $1 AND decided IS NULL ORDER BY player_id FOR UPDATE")
            .bind(round)
            .fetch_all(&mut *tx)
            .await?;
    for &(player, ranked) in &open {
        let cands = candidates(tx, round, player).await?;
        let mut picks = auto_pick(&cands, ranked);
        // Drop the last pick (the Gen 2 first, then the weakest Gen 1) until
        // the rest fits.
        while apply(tx, player, round, &picks, ranked).await? == Err(ChooseError::Hangar) {
            if picks.pop().is_none() {
                break;
            }
        }
        mark(tx, player, round, "auto", now).await?;
    }
    Ok(open.len())
}
