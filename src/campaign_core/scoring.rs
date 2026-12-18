// SPDX-License-Identifier: AGPL-3.0-only
//! W832 (K13 applied): farm brake on ranking and war points, JAR underdog
//! bonus (KONZEPT_KAMPAGNE.md §2, §4, §10; numbers and functions of W821 in
//! [`super::economy`]).
//!
//! **Farm brake.** Per pilot, sector and turn the scored battles 1-6 count
//! fully, 7-12 half, from 13 a quarter ([`economy::farm_divisor`]), only for
//! war points and the rankings; the mission pay is the game's and stays full.
//! Upstream books the ranking stats (`AddUserPoint`, leaderboard) when the
//! report arrives, before anyone knows whether the battle is scored or which
//! battle of the pilot it is. With `[campaign] steelbound_rules` and
//! `[server_checks] paired_results` ([`deferred`]) the gateway therefore
//! only records the report; the settlement of a **scored** battle books it
//! ([`apply_user_points`], `battle::settle_one`) with the brake, and the war
//! points of the same battle with the same battle number. The applied values
//! are kept in `gateway_result.applied_points`, so an annulment takes back
//! exactly what was booked (`gateway_annul.sql`). Unpaired or annulled
//! battles add nothing to the rankings (like the war points since W820).
//!
//! Which stats are "ranking points": the additive positive stats kills
//! (stat3), kill points (stat4), base captures (stat8) and captures (stat9)
//! are braked ([`BRAKED_STATS`]). Rates keep their weight (hits/shots,
//! wins/missions: braking both parts would only blur the rate), deaths and
//! tippings are never reduced (that would reward farming).
//!
//! **JAR underdog bonus.** 2 000 supply points for a JAR pilot who won a
//! scored battle for a side with an underdog factor above 1
//! ([`economy::jar_underdog_bonus`]). The server cannot pay supply points:
//! the game computes them and stores them in the pilot record. The bonus is
//! therefore written to the ledger `sp_credit` (once per result); how it
//! reaches the game is an open question (W832 report).

use super::economy;
use crate::client::Faction;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

/// 0-based indices of the stats the farm brake reduces: stat3 kills, stat4
/// kill points, stat8 base captures, stat9 captures.
pub const BRAKED_STATS: [usize; 4] = [2, 3, 7, 8];

/// Are ranking points booked at the settlement (farm brake) instead of on
/// arrival? Needs the campaign rules and the result pairing.
pub fn deferred(c: &super::checks::ServerChecks) -> bool {
    c.rules.enabled && c.paired_results
}

/// The ten stats of a report after the farm brake for the `n`-th scored
/// battle of the pilot in its sector and turn (rounded down).
pub fn brake_stats(points: &[i64], n: u32) -> Vec<i64> {
    points
        .iter()
        .enumerate()
        .map(|(i, &p)| if BRAKED_STATS.contains(&i) { economy::farm_points(p, n) } else { p })
        .collect()
}

/// Side name of the database (`faction::text`) as [`Faction`].
pub fn faction_of(s: &str) -> Faction {
    match s {
        "hsd" => Faction::Hsd,
        "prf" => Faction::Prf,
        "rb" => Faction::Rb,
        "jar" => Faction::Jar,
        _ => Faction::None,
    }
}

/// Book a user_points report of a scored battle on the leaderboard with the
/// farm brake (in the settlement's transaction, after the battle row says
/// `scored`). Returns the battle number `n` (also for the war points of the
/// same pilot and battle).
#[allow(clippy::too_many_arguments)]
pub async fn apply_user_points(
    tx: &mut PgConnection,
    result_id: i64,
    player: Uuid,
    faction: &str,
    (round, turn, map): (i16, i16, i16),
    points: &[i64],
    now: DateTime<Utc>,
) -> Result<u32, sqlx::Error> {
    let n = economy::farm_battle_number(tx, result_id).await?.unwrap_or(1);
    let mut applied = brake_stats(points, n);
    applied.resize(10, 0);
    sqlx::query(
        "INSERT INTO leaderboard (xuid, faction, round, turn, \"map\", stat1, stat2, stat3, stat4, stat5, stat6, stat7, stat8, stat9, stat10)
         VALUES ($1, $2::faction, $3, $4, $5, $6[1], $6[2], $6[3], $6[4], $6[5], $6[6], $6[7], $6[8], $6[9], $6[10])
         ON CONFLICT (xuid, faction, round, turn, \"map\") DO UPDATE SET
             stat1 = leaderboard.stat1 + excluded.stat1, stat2 = leaderboard.stat2 + excluded.stat2,
             stat3 = leaderboard.stat3 + excluded.stat3, stat4 = leaderboard.stat4 + excluded.stat4,
             stat5 = leaderboard.stat5 + excluded.stat5, stat6 = leaderboard.stat6 + excluded.stat6,
             stat7 = leaderboard.stat7 + excluded.stat7, stat8 = leaderboard.stat8 + excluded.stat8,
             stat9 = leaderboard.stat9 + excluded.stat9, stat10 = leaderboard.stat10 + excluded.stat10",
    )
    .bind(player)
    .bind(faction)
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(&applied)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE gateway_result SET applied_at = $2, applied_points = $3, farm_n = $4 WHERE result_id = $1")
        .bind(result_id)
        .bind(now)
        .bind(&applied)
        .bind(n.min(i16::MAX as u32) as i16)
        .execute(&mut *tx)
        .await?;
    Ok(n)
}

/// War points of a scored battle after the farm brake of the reporting
/// pilot's battle number `n`.
pub fn braked_war_points(points: i64, n: u32) -> i64 {
    economy::farm_points(points, n)
}

/// Note the applied war points of a mission_points report. W835:
/// `applied_points` is always what was booked (also without a farm brake
/// number, e.g. the fixed war points of a bot-only battle), so an annulment
/// takes back exactly that.
pub async fn mark_war_points(tx: &mut PgConnection, result_id: i64, points: i64, n: Option<u32>, now: DateTime<Utc>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE gateway_result SET applied_at = $2, applied_points = $3, farm_n = $4 WHERE result_id = $1")
        .bind(result_id)
        .bind(now)
        .bind(vec![points])
        .bind(n.map(|n| n.min(i16::MAX as u32) as i16))
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// JAR underdog bonus of one pilot of a scored battle: written to
/// `sp_credit` (once per result) when the pilot is JAR, fought for a side
/// with an underdog factor above 1 in this turn and that side won. Returns
/// the amount (0 = none).
pub async fn credit_jar_bonus(
    tx: &mut PgConnection,
    result_id: i64,
    player: Uuid,
    faction: &str,
    (round, turn): (i16, i16),
    fought_for: Option<&str>,
    won: bool,
) -> Result<u32, sqlx::Error> {
    if faction != "jar" {
        return Ok(0);
    }
    let Some(side) = fought_for else { return Ok(0) };
    let factor = economy::underdog_factor(tx, round, turn, faction_of(side)).await?;
    let bonus = economy::jar_underdog_bonus(Faction::Jar, factor, won);
    if bonus > 0 {
        sqlx::query(
            "INSERT INTO sp_credit (player_id, round, turn, reason, amount, result_id)
             VALUES ($1, $2, $3, 'jar_underdog', $4, $5) ON CONFLICT (result_id) DO NOTHING",
        )
        .bind(player)
        .bind(round)
        .bind(turn)
        .bind(bonus as i32)
        .bind(result_id)
        .execute(&mut *tx)
        .await?;
    }
    Ok(bonus)
}

/// Open supply point credits of a pilot (ledger `sp_credit`, not delivered):
/// `(reason, round, turn, amount)`. For the launcher and the audit.
#[cfg(test)]
pub async fn open_credits(c: &mut PgConnection, player: Uuid) -> Result<Vec<(String, i16, i16, i32)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT reason, round, turn, amount FROM sp_credit WHERE player_id = $1 AND delivered_at IS NULL
         ORDER BY round, turn, credit_id",
    )
    .bind(player)
    .fetch_all(c)
    .await
}
