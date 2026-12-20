// SPDX-License-Identifier: AGPL-3.0-only
//! W820 K01/K03: battles from the results ledger, pairing, conflict rule and
//! war points of scored battles only (#205, Konzept §2, §4, §7).
//!
//! A battle is every report of the same round, turn and map within
//! [`MATCH_WINDOW_SECS`] of its first report, each pilot at most once per
//! kind (the grouping of W529, [`super::public::group_matches`], here kept in
//! the database as `battle`, `sql/fork/base_0100.sql`). The gateway
//! assigns every ledger row when it arrives ([`assign`]); a battle is
//! settled once its window is over ([`settle_due`]):
//!
//! - **paired** = at least two parties sent a result (`AddUserPoint` with the
//!   ten stats). A party is a side (HSD, PRF, RB); a JAR mercenary belongs to
//!   the side he fought for when that is clear (see [`decide`]), otherwise he
//!   is a party of his own.
//! - **Conflict** (two parties claim the win, or one party disagrees within):
//!   the party with the most supporting reports wins (its own win reports
//!   plus every loss report of the other parties); a tie annuls the battle
//!   and writes an audit row.
//! - Not paired (a side did not report) or annulled: no war points.
//! - **War points** (`AddMissionPoint`) of a scored battle count when the
//!   reporting pilot's own result agrees with the decided outcome. The game
//!   names the side the points are for; a JAR report counts for the side
//!   the mercenary fought for (K03).
//! - **Game rule of the war points** (W849, RE W848 §3): the game sends
//!   ⌊60/n⌋ for a win (n = humans of the pilot's side), 0 otherwise. A
//!   report above 0 counts only when the same pilot reported a win, and a
//!   side gets at most [`SIDE_WAR_POINTS_MAX`] per battle (reports in the
//!   order they arrived, bots of a side without humans included).
//!
//! - **Lobby key** (W911): a report carries the lobby key its pilot sent for
//!   this turn and map over the extension channel (`lobby_key`, drawn by the
//!   host per mission). A battle only ever takes reports of its own key, so
//!   two lobbies on the same map inside the window stay two battles (W910).
//!   A report without a key never reaches the ledger: the gateway refuses
//!   it (`no_lobby_key`, audit row).
//!
//! The scored battles are the views `battle_scored` and `battle_scored_pilot`
//! (W822 meta map, W823 Elo).

use super::audit::{Audit, SERVER_CHECKS};
use super::{checks::{self, ServerChecks}, economy, public::MATCH_WINDOW_SECS};
use chrono::{DateTime, Duration, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// A battle is settled this long after its window ended (reports of the last
/// second still find their battle).
pub const SETTLE_GRACE_SECS: i64 = 10;

/// War points of a side per battle at most: the game gives each of the n
/// humans of the winning side ⌊60/n⌋ (`FUN_0005C870` case 2, RE W848 §3),
/// so a side never gets more than 60 (W849).
pub const SIDE_WAR_POINTS_MAX: i64 = 60;

/// W911: a lobby key claim applies to the pilot's reports this long (the
/// sortie window, the longest battle the server takes).
pub const LOBBY_KEY_WINDOW_MINUTES: i32 = crate::core_api::gateway::SORTIE_WINDOW_MINUTES as i32;

/// Sides that can win the war tide.
pub const WAR_SIDES: [&str; 3] = ["hsd", "prf", "rb"];

fn war_side(f: &str) -> Option<&'static str> {
    WAR_SIDES.iter().copied().find(|s| *s == f)
}

// ---- Decision (pure) -------------------------------------------------------

/// One pilot's result report in a battle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The pilot's faction when he reported: hsd, prf, rb or jar.
    pub faction: String,
    /// `Some(true)` win, `Some(false)` loss, `None` without the ten stats.
    pub won: Option<bool>,
    /// JAR only: the side the game named in the pilot's war point report
    /// (AddMissionPoint), if it named HSD, PRF or RB.
    pub declared_side: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Scored,
    Unpaired,
    Annulled,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Scored => "scored",
            Outcome::Unpaired => "unpaired",
            Outcome::Annulled => "annulled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub outcome: Outcome,
    /// Winning party of a scored battle (a side, or "jar" for mercenaries
    /// whose side is unknown); None for a draw or when not scored.
    pub winner: Option<&'static str>,
    pub draw: bool,
    /// consistent, majority, draw, tie, one_side, no_result
    pub note: &'static str,
    /// Per report: the side the pilot fought for (None: JAR, side unknown).
    pub sides: Vec<Option<&'static str>>,
    /// Per report: the pilot's result agrees with the decided outcome.
    pub agrees: Vec<bool>,
    /// Supporting reports per claiming party (conflicts only), for the audit.
    pub support: Vec<(&'static str, usize)>,
}

/// Decide a battle from its result reports (see the module documentation).
pub fn decide(reports: &[Report]) -> Decision {
    // Sides: HSD/PRF/RB as reported; JAR from the war point report.
    let mut sides: Vec<Option<&'static str>> = reports
        .iter()
        .map(|r| match r.faction.as_str() {
            "jar" => r.declared_side.as_deref().and_then(war_side),
            f => war_side(f),
        })
        .collect();
    // JAR without a named side: the one side whose pilots all reported the
    // same result as the mercenary (his team mates).
    for i in 0..reports.len() {
        if sides[i].is_some() || reports[i].faction != "jar" {
            continue;
        }
        let Some(won) = reports[i].won else { continue };
        let mates: Vec<&'static str> = WAR_SIDES
            .iter()
            .copied()
            .filter(|s| {
                let mut of_side = reports.iter().zip(&sides).filter(|(r, side)| r.faction != "jar" && **side == Some(*s));
                let mut any = false;
                let all = of_side.all(|(r, _)| {
                    any |= r.won.is_some();
                    r.won.is_none_or(|w| w == won)
                });
                all && any
            })
            .collect();
        if let [one] = mates.as_slice() {
            sides[i] = Some(*one);
        }
    }
    let party = |i: usize| sides[i].unwrap_or("jar");

    // Parties that sent a result, with their win and loss reports.
    let mut parties: Vec<(&'static str, usize, usize)> = Vec::new();
    for (i, r) in reports.iter().enumerate() {
        let Some(won) = r.won else { continue };
        let p = party(i);
        let e = match parties.iter_mut().find(|e| e.0 == p) {
            Some(e) => e,
            None => {
                parties.push((p, 0, 0));
                parties.last_mut().unwrap()
            }
        };
        if won {
            e.1 += 1;
        } else {
            e.2 += 1;
        }
    }

    let none = |outcome, note| Decision {
        outcome,
        winner: None,
        draw: false,
        note,
        sides: sides.clone(),
        agrees: vec![false; reports.len()],
        support: Vec::new(),
    };
    if parties.len() < 2 {
        return none(Outcome::Unpaired, if parties.is_empty() { "no_result" } else { "one_side" });
    }

    let claimants: Vec<&(&'static str, usize, usize)> = parties.iter().filter(|p| p.1 > 0).collect();
    let mixed = parties.iter().any(|p| p.1 > 0 && p.2 > 0);
    let mut support = Vec::new();
    let (winner, draw, note) = if claimants.is_empty() {
        (None, true, "draw")
    } else if claimants.len() == 1 && !mixed {
        (Some(claimants[0].0), false, "consistent")
    } else {
        let losses: usize = parties.iter().map(|p| p.2).sum();
        support = claimants.iter().map(|p| (p.0, p.1 + losses - p.2)).collect();
        let best = support.iter().map(|s| s.1).max().unwrap_or(0);
        let top: Vec<&(&'static str, usize)> = support.iter().filter(|s| s.1 == best).collect();
        if top.len() != 1 {
            let mut d = none(Outcome::Annulled, "tie");
            d.support = support;
            return d;
        }
        (Some(top[0].0), false, "majority")
    };
    let agrees = reports
        .iter()
        .enumerate()
        .map(|(i, r)| match (r.won, winner) {
            (None, _) => false,
            (Some(won), None) => !won,
            (Some(won), Some(w)) => won == (party(i) == w),
        })
        .collect();
    Decision { outcome: Outcome::Scored, winner, draw, note, sides, agrees, support }
}

/// Result of one report from its ten stats (stat7 = 1 per mission, stat6 =
/// win flag), like [`super::public::pilot_result`].
pub fn won_of(points: &[i64]) -> Option<bool> {
    super::public::pilot_result(points).map(|r| r == "win")
}

// ---- Database ----------------------------------------------------------------

/// Put a ledger row into its battle: the newest open battle of the same
/// round, turn and map whose first report is at most the window older than
/// this one and that has no report of this kind from the same player yet;
/// otherwise a new battle. Runs in the caller's transaction.
///
/// W862, battles with a bot plan: the server knows of a planned lobby only
/// its host (the other accounts are unconfirmed claims of the host, W835
/// review H1) and the number of humans per side. So the host's own report
/// goes into the battle of his open plan (`battle.plan_id`; a battle
/// without a plan is taken over only while its reporters fit the plan), and
/// any other report joins a plan's battle only while it fits the plan's
/// humans per side ([`super::bot_result::fits_plan`]). A lobby of one host
/// with bots therefore never shares its battle with humans of another
/// lobby on the same map, and its bot result (bound by the plan,
/// `bot_result::pending_for`) is never judged against a foreign battle.
pub async fn assign(conn: &mut PgConnection, result_id: i64) -> Result<i64, sqlx::Error> {
    type Row = (i16, i16, i16, Uuid, String, String, DateTime<Utc>, Vec<u8>);
    let (round, turn, map, player, kind, faction, at, key): Row = sqlx::query_as(
        "SELECT round, turn, \"map\", player_id, kind, faction::text, at, lobby_key FROM gateway_result WHERE result_id = $1",
    )
    .bind(result_id)
    .fetch_one(&mut *conn)
    .await?;
    // One battle per sector at a time: serialize the assignment per sector.
    sqlx::query("SELECT pg_advisory_xact_lock($1, $2)")
        .bind(super::locks::BATTLE_SECTOR)
        .bind(i32::from(round) * 1000 + i32::from(turn) * 10 + i32::from(map))
        .execute(&mut *conn)
        .await?;
    let own_plan = super::bot_result::open_plan_of_host(conn, player, round, turn, map, at).await?;
    let open: Vec<(i64, Option<Uuid>)> = sqlx::query_as(
        "SELECT b.battle_id, b.plan_id FROM battle b
         WHERE b.settled_at IS NULL AND b.round = $1 AND b.turn = $2 AND b.\"map\" = $3
           AND b.opened_at <= $4 AND $4 - b.opened_at <= make_interval(secs => $5)
           AND b.lobby_key = $8
           AND NOT EXISTS (SELECT 1 FROM gateway_result g
                           WHERE g.battle_id = b.battle_id AND g.player_id = $6 AND g.kind = $7)
         ORDER BY b.opened_at DESC, b.battle_id DESC",
    )
    .bind(round)
    .bind(turn)
    .bind(map)
    .bind(at)
    .bind(MATCH_WINDOW_SECS as f64)
    .bind(player)
    .bind(&kind)
    .bind(&key)
    .fetch_all(&mut *conn)
    .await?;
    let mut chosen = None;
    for (id, battle_plan) in open {
        let fits = match (battle_plan, &own_plan) {
            (None, None) => true,
            // The host's own plan battle, never another plan's.
            (Some(p), Some(own)) => p == own.plan_id,
            (Some(p), None) => match super::bot_result::plan_by_id(conn, p).await? {
                Some(plan) => super::bot_result::fits_plan(&plan, &with_reporter(battle_members(conn, id).await?, player, &faction)),
                None => false,
            },
            (None, Some(own)) => super::bot_result::fits_plan(own, &with_reporter(battle_members(conn, id).await?, player, &faction)),
        };
        if fits {
            chosen = Some((id, battle_plan));
            break;
        }
    }
    let plan_id = own_plan.as_ref().map(|p| p.plan_id);
    let battle_id = match chosen {
        Some((id, None)) if plan_id.is_some() => {
            // The host takes over a battle that fits his plan.
            sqlx::query("UPDATE battle SET plan_id = $2 WHERE battle_id = $1").bind(id).bind(plan_id).execute(&mut *conn).await?;
            id
        }
        Some((id, _)) => id,
        None => {
            sqlx::query_scalar(
                "INSERT INTO battle (round, turn, \"map\", opened_at, plan_id, lobby_key)
                 VALUES ($1, $2, $3, $4, $5, $6) RETURNING battle_id",
            )
            .bind(round)
            .bind(turn)
            .bind(map)
            .bind(at)
            .bind(plan_id)
            .bind(&key)
            .fetch_one(&mut *conn)
            .await?
        }
    };
    sqlx::query("UPDATE gateway_result SET battle_id = $2 WHERE result_id = $1")
        .bind(result_id)
        .bind(battle_id)
        .execute(&mut *conn)
        .await?;
    Ok(battle_id)
}

/// The reporters of a battle (player, faction), user reports first.
async fn battle_members(conn: &mut PgConnection, battle_id: i64) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT player_id, faction::text FROM gateway_result WHERE battle_id = $1 AND annulled_at IS NULL
         ORDER BY kind DESC, result_id",
    )
    .bind(battle_id)
    .fetch_all(&mut *conn)
    .await
}

fn with_reporter(mut members: Vec<(Uuid, String)>, player: Uuid, faction: &str) -> Vec<(Uuid, String)> {
    members.push((player, faction.to_owned()));
    members
}

/// Settle every battle whose window (plus grace) ended before `now`.
/// Returns the number of battles settled.
pub async fn settle_due(pool: &PgPool, c: &ServerChecks, now: DateTime<Utc>) -> Result<usize, sqlx::Error> {
    settle_due_in(pool, c, now, None).await
}

/// [`settle_due`] for the battles of one round only (`Some(round)`).
pub async fn settle_due_in(pool: &PgPool, c: &ServerChecks, now: DateTime<Utc>, round: Option<i16>) -> Result<usize, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    settle_due_on(&mut conn, c, now, round).await
}

/// [`settle_due_in`] on a connection; every battle in its own transaction (a
/// savepoint when the connection is in one, W829 time-lapse test).
pub async fn settle_due_on(conn: &mut PgConnection, c: &ServerChecks, now: DateTime<Utc>, round: Option<i16>) -> Result<usize, sqlx::Error> {
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT battle_id FROM battle WHERE settled_at IS NULL AND opened_at <= $1 AND ($2::smallint IS NULL OR round = $2)
         ORDER BY opened_at, battle_id",
    )
    .bind(now - Duration::seconds(MATCH_WINDOW_SECS + SETTLE_GRACE_SECS))
    .bind(round)
    .fetch_all(&mut *conn)
    .await?;
    let mut settled = 0;
    for id in due {
        // W932 S2: one battle's error (e.g. a deadlock abort) does not hold
        // every battle after it until the next tick.
        match settle_one(conn, c, id, now).await {
            Ok(true) => settled += 1,
            Ok(false) => {}
            Err(e) => {
                let _ = systemd_log!(3, "battle settlement: battle {}: {}", id, e);
            }
        }
    }
    // W835 (K17): bot results without a battle, old unused plans.
    if c.rules.enabled {
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        super::bot_result::sweep(&mut tx, now).await?;
        tx.commit().await?;
    }
    Ok(settled)
}

/// Settle the battles of the gateway every few seconds until cancelled, then
/// apply the Elo of the scored ones (W829, only marked under the campaign
/// rules) on the core pool.
pub async fn settle_loop(pool: PgPool, core: PgPool, cancel: tokio_util::sync::CancellationToken) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tick.tick() => {
                if let Err(e) = settle_due(&pool, checks::config(), Utc::now()).await {
                    let _ = systemd_log!(3, "battle settlement: {}", e);
                }
                // W924 (K22), W932 S2/K4: expired rolls, hand-overs left
                // open, stored records that waited for a settlement.
                match pool.acquire().await {
                    Ok(mut conn) => {
                        if let Err(e) = super::items::sweep_on(&mut conn, &checks::config().items, Utc::now()).await {
                            let _ = systemd_log!(3, "item sweep: {}", e);
                        }
                    }
                    Err(e) => {
                        let _ = systemd_log!(3, "item sweep: {}", e);
                    }
                }
                if let Err(e) = rate_due(&pool, &core, super::bot_strength::table()).await {
                    let _ = systemd_log!(3, "battle Elo: {}", e);
                }
            }
        }
    }
}

// ---- Elo of scored battles (W829: W820 -> W823 K15) --------------------------

/// One pilot of a scored battle as the Elo sees him: player, the side he
/// fought for (None: JAR whose side the pairing could not tell), his VT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoredPilot {
    pub player_id: Uuid,
    pub side: Option<String>,
    pub vt_type: Option<i16>,
}

/// The rated battle (`rating::RatedBattle`) of a scored battle: side 0 and 1
/// are the two sides with players (W835: or with counted bots, K17), in the
/// order HSD, PRF, RB; a pilot counts once, on the side he fought for; a JAR
/// pilot without a known side is left out. W835: the bots of a counted bot
/// result are fixed anchors with the strength of their plan (§12.1), their
/// VT values count in the side's VT sum, and the plan id is kept.
/// `fought_at` = the battle's first report. `human_paired` (M1, security
/// review 13.12.2026): no bot party and humans on both sides; only then the
/// battle moves the combat values of the VT types. Err: why the battle cannot
/// be rated.
pub fn rated_battle(
    battle_id: i64,
    fought_at: DateTime<Utc>,
    winner: Option<&str>,
    draw: bool,
    pilots: &[ScoredPilot],
    bots: Option<&super::bot_result::BattleBots>,
) -> Result<super::rating::RatedBattle, &'static str> {
    use super::rating::{Outcome as EloOutcome, RatedBattle, RatedSide};
    let present: Vec<&'static str> = WAR_SIDES
        .iter()
        .copied()
        .filter(|s| {
            pilots.iter().any(|p| p.side.as_deref() == Some(*s))
                || bots.is_some_and(|b| b.sides.iter().zip(b.count).any(|(x, n)| x == s && n > 0))
        })
        .collect();
    if present.len() != 2 {
        return Err("not_two_sides");
    }
    let mut sides: [RatedSide; 2] = std::array::from_fn(|_| RatedSide { humans: Vec::new(), bots: 0, bot_strength: None, vt_sum: 0, vt_types: Vec::new() });
    let mut seen = std::collections::HashSet::new();
    for p in pilots {
        let Some(i) = present.iter().position(|s| p.side.as_deref() == Some(*s)) else { continue };
        if !seen.insert(p.player_id) {
            continue;
        }
        sides[i].humans.push(p.player_id);
        let vt = p.vt_type.and_then(|t| u16::try_from(t).ok()).and_then(super::bot_plan::vt_data);
        sides[i].vt_sum += vt.map_or(0, |v| v.value);
        if let Some(v) = vt {
            sides[i].vt_types.push(v.vt_type);
        }
    }
    if let Some(b) = bots {
        for j in 0..2 {
            if b.count[j] == 0 {
                continue;
            }
            let i = present.iter().position(|s| *s == b.sides[j]).ok_or("bot_side_not_present")?;
            sides[i].bots = b.count[j];
            sides[i].bot_strength = b.strength[j];
            sides[i].vt_sum += b.vt_sum[j];
            sides[i].vt_types.extend_from_slice(&b.vt_types[j]);
        }
    }
    // W852: one order of the members' types, so the combat sums have the same
    // bits whatever order the rows came in.
    for s in &mut sides {
        s.vt_types.sort_unstable();
    }
    let outcome = match (draw, winner) {
        (true, _) => EloOutcome::Draw,
        (false, Some(w)) => EloOutcome::Won(present.iter().position(|s| *s == w).ok_or("winner_not_a_side")?),
        (false, None) => return Err("no_winner"),
    };
    // M1 (security review 13.12.2026): paired between humans = scored from
    // two parties' reports (the caller rates scored battles only), no bot
    // party, humans on both sides.
    let human_paired = bots.is_none_or(|b| !b.bot_only) && sides.iter().all(|s| !s.humans.is_empty());
    Ok(RatedBattle { battle_id, fought_at, plan_id: bots.map(|b| b.plan_id), sides, outcome, human_paired })
}

/// Apply the Elo of every battle marked 'due' (see `battle.elo` in `sql/fork/base_0100.sql`), in
/// time order, each once. A battle that cannot be rated is marked 'skipped'
/// with an audit row; a database error stops the run (retried next time, the
/// order of the updates matters). Returns the number of battles rated.
pub async fn rate_due(
    campaign: &PgPool,
    core: &PgPool,
    table: &super::bot_strength::StrengthTable,
) -> Result<usize, super::rating::RatingError> {
    let mut conn = campaign.acquire().await?;
    rate_due_on(&mut conn, core, table).await
}

/// [`rate_due`] with the campaign side on a connection.
pub async fn rate_due_on(
    campaign: &mut PgConnection,
    core: &PgPool,
    table: &super::bot_strength::StrengthTable,
) -> Result<usize, super::rating::RatingError> {
    use super::rating::{self, RatingError};
    let due: Vec<(i64, DateTime<Utc>, Option<String>, bool)> = sqlx::query_as(
        "SELECT battle_id, opened_at, winner::text, draw FROM battle WHERE elo = 'due' ORDER BY opened_at, battle_id",
    )
    .fetch_all(&mut *campaign)
    .await?;
    let mut rated = 0;
    for (battle_id, fought_at, winner, draw) in due {
        let rows: Vec<(Uuid, Option<String>, Option<i16>)> = sqlx::query_as(
            // W835: the rows of `battle_scored_pilot` without its `ranked` filter
            // (a battle over the bot cap is still rated).
            "SELECT g.player_id, g.side::text, v.vt_type FROM gateway_result g
             LEFT JOIN battle_vt v ON v.result_id = g.result_id
             WHERE g.battle_id = $1 AND g.kind = 'user_points' AND g.annulled_at IS NULL ORDER BY g.result_id",
        )
        .bind(battle_id)
        .fetch_all(&mut *campaign)
        .await?;
        let pilots: Vec<ScoredPilot> =
            rows.into_iter().map(|(player_id, side, vt_type)| ScoredPilot { player_id, side, vt_type }).collect();
        // W835 (K17): the counted bots of the battle with the plan's strength.
        let bots = super::bot_result::counted_for(&mut *campaign, battle_id).await?;
        let skip = match rated_battle(battle_id, fought_at, winner.as_deref(), draw, &pilots, bots.as_ref()) {
            Err(why) => Some(why),
            Ok(b) => match rating::apply_rated_battle(core, table, &b).await {
                Ok(_) => None,
                Err(RatingError::Invalid(_, why)) => Some(why),
                // A player the core does not know (foreign key): never ratable.
                Err(RatingError::Db(e)) if e.as_database_error().and_then(|d| d.code()).as_deref() == Some("23503") => {
                    Some("unknown_player")
                }
                Err(e) => return Err(e),
            },
        };
        if let Some(why) = skip {
            Audit::new(SERVER_CHECKS, "elo_skipped", format!("battle {battle_id} {why}")).write(&mut *campaign).await?;
        } else {
            rated += 1;
        }
        sqlx::query("UPDATE battle SET elo = $2 WHERE battle_id = $1")
            .bind(battle_id)
            .bind(if skip.is_some() { "skipped" } else { "done" })
            .execute(&mut *campaign)
            .await?;
    }
    Ok(rated)
}

/// One ledger row of a battle.
#[derive(sqlx::FromRow)]
struct Row {
    result_id: i64,
    player_id: Uuid,
    identity_id: Uuid,
    kind: String,
    faction: String,
    points: Vec<i64>,
    applied: bool,
    vt_types: Option<Vec<i16>>,
    vt_type: Option<i16>,
    /// W865: seconds from the pilot's sortie to this report (None: no sortie).
    fought_secs: Option<i64>,
    /// When the report arrived (W933 N1: the item drop's report window).
    at: DateTime<Utc>,
}

/// A user report of a settled battle, for the pay check (K02).
#[derive(Debug, Clone)]
pub struct SettledPilot {
    pub player_id: Uuid,
    pub won: Option<bool>,
    pub points: Vec<i64>,
    /// The VT type the pilot fought with (battle_vt), if known.
    pub own_vt: Option<i16>,
    /// The opponents of the battle (opposing parties' reports, W835: the
    /// enemy bots of a counted bot result).
    pub enemies: Vec<Enemy>,
    /// W865: opponent places the battle can have had without a report: with a
    /// counted bot plan the plan's humans of the other side(s) that did not
    /// report (bots are known), without a plan the free places of the other
    /// side ([`checks::OPPONENTS_MAX`] minus the known opponents).
    pub unseen_opponents: i64,
    /// W865: seconds from the pilot's sortie to his report (an upper bound of
    /// the mission time), None when unknown.
    pub fought_secs: Option<i64>,
}

/// An opponent of a pilot for the pay check (W849, RE W848 §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enemy {
    /// VT types the opponent took into the battle (battle_vt; a bot: its
    /// plan VT). Empty: unknown.
    pub vts: Vec<i16>,
    /// VTs the opponent can have fought in: a human's sortied VTs (at least
    /// his reported losses), a bot's losses + 1.
    pub lives: i64,
}

/// W862: the map is one of a turn's maps, `map_base ..= map_base + 2`
/// (`[public] map_base`). The war tide stores `map + (turn - 1) x 3`; any
/// other map would land in a sector of another turn.
pub fn map_of_turn(map: i16, map_base: i16) -> bool {
    (map_base..map_base + super::public::SECTORS_PER_TURN).contains(&map)
}

/// Advisory lock key of the war tide of (round, turn): the war step of the
/// turn change holds it exclusively while it decides the turn
/// ([`lock_turn_for_war`]), a settlement shares it while it books
/// ([`war_tide_closed`]). So a battle is booked either before the decision
/// (and counts in it) or not at all.
fn turn_lock_key(round: i16, turn: i16) -> i32 {
    i32::from(round) * 100 + i32::from(turn)
}

/// W862: the war step of the turn change takes this before it reads the war
/// tide of (round, turn); runs in the step's transaction.
pub async fn lock_turn_for_war(conn: &mut PgConnection, round: i16, turn: i16) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, $2)").bind(super::locks::TURN_WAR).bind(turn_lock_key(round, turn)).execute(&mut *conn).await?;
    Ok(())
}

/// W862: why the war tide of (round, turn, map) takes no more war points, or
/// None. `bad_map`: not one of the turn's maps (defense in depth behind the
/// gateway); `turn_decided`: the war step of the turn change decided the
/// turn already (journal `takt_step` of this season; a campaign reset
/// empties it), so a battle booked now would turn a sector after its
/// decision. Holds the shared turn lock until the caller's transaction ends.
pub async fn war_tide_closed(conn: &mut PgConnection, round: i16, turn: i16, map: i16) -> Result<Option<&'static str>, sqlx::Error> {
    let base = super::meta_store::map_base();
    if !map_of_turn(map, base) || super::public::sector_of(turn, map, base).is_none() {
        return Ok(Some("bad_map"));
    }
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1, $2)").bind(super::locks::TURN_WAR).bind(turn_lock_key(round, turn)).execute(&mut *conn).await?;
    let decided: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM takt_step WHERE round = $1 AND turn = $2 AND step = $3)")
        .bind(round)
        .bind(turn)
        .bind(super::takt::Step::War.name())
        .fetch_one(&mut *conn)
        .await?;
    Ok(decided.then_some("turn_decided"))
}

/// Add war points to the war tide (same map numbering as the upstream
/// AddMissionPoint handler).
async fn add_war_points(conn: &mut PgConnection, round: i16, turn: i16, map: i16, side: &str, points: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO wartide (round, \"map\", hsd, prf, rb)
         VALUES ($1, $2, CASE WHEN $3 = 'hsd' THEN $4 ELSE 0 END, CASE WHEN $3 = 'prf' THEN $4 ELSE 0 END,
                 CASE WHEN $3 = 'rb' THEN $4 ELSE 0 END)
         ON CONFLICT (round, \"map\") DO UPDATE SET hsd = wartide.hsd + excluded.hsd,
             prf = wartide.prf + excluded.prf, rb = wartide.rb + excluded.rb",
    )
    .bind(round)
    .bind(map + (turn - 1) * 3)
    .bind(side)
    .bind(points as i32)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn settle_one(conn: &mut PgConnection, c: &ServerChecks, battle_id: i64, now: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    let Some((round, turn, map)): Option<(i16, i16, i16)> = sqlx::query_as(
        "SELECT round, turn, \"map\" FROM battle WHERE battle_id = $1 AND settled_at IS NULL FOR UPDATE SKIP LOCKED",
    )
    .bind(battle_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT g.result_id, g.player_id, g.identity_id, g.kind, g.faction::text AS faction, g.points,
                g.applied_at IS NOT NULL AS applied, v.vt_types, v.vt_type,
                floor(EXTRACT(EPOCH FROM (g.at - v.sortied_at)))::bigint AS fought_secs, g.at
         FROM gateway_result g LEFT JOIN battle_vt v ON v.result_id = g.result_id
         WHERE g.battle_id = $1 AND g.annulled_at IS NULL ORDER BY g.result_id FOR UPDATE OF g",
    )
    .bind(battle_id)
    .fetch_all(&mut *tx)
    .await?;
    let users: Vec<&Row> = rows.iter().filter(|r| r.kind == "user_points").collect();
    let missions: Vec<&Row> = rows.iter().filter(|r| r.kind == "mission_points").collect();
    let reports: Vec<Report> = users
        .iter()
        .map(|u| Report {
            faction: u.faction.clone(),
            won: won_of(&u.points),
            declared_side: missions
                .iter()
                .find(|m| m.player_id == u.player_id && war_side(&m.faction).is_some())
                .map(|m| m.faction.clone()),
        })
        .collect();
    // W835 (K17): the pending bot result of the battle's plan takes part
    // (campaign rules only, W862: bound by the plan); a rejected one is
    // audited and left out.
    let pending = if c.rules.enabled {
        super::bot_result::pending_for(&mut tx, battle_id).await?
    } else {
        None
    };
    // `ranked = false`: a bot-only battle of the host above the cap of the
    // turn (W835): scored for the Elo only, no war or ranking points, not in
    // the views of the scored battles (awards, claims, underdog).
    let mut ranked = true;
    // A battle without a human opponent (the bots were a party): the humans'
    // own war points are the fixed bot values too (W835 review 2).
    let mut bot_only = false;
    let (d, bots) = match pending {
        None => (decide(&reports), None),
        Some(b) => {
            let humans: Vec<super::bot_result::HumanFacts> = users
                .iter()
                .zip(&reports)
                .map(|(u, r)| {
                    let (kills, losses) = super::bot_result::kills_losses(&u.points);
                    super::bot_result::HumanFacts { player_id: u.player_id, won: r.won, kills, losses }
                })
                .collect();
            // W977b: the host flew a stronger VT than his plan was made for
            // (his own sortie, battle_vt): audit, and per
            // `bot_host_vt_above_plan` the result is rejected.
            let decision = match super::bot_result::settle_decision(&b, &reports, &humans) {
                Ok(bd) => {
                    let flown = users.iter().find(|u| u.player_id == b.host).and_then(|u| u.vt_type);
                    super::bot_result::host_vt_gate(&mut tx, &b, flown, c.bots.host_vt_above_plan).await?.map(|()| bd)
                }
                Err(why) => Err(why),
            };
            match decision {
                Ok(bd) => {
                    bot_only = !bd.bot_parties.is_empty();
                    if bot_only {
                        sqlx::query("UPDATE battle SET bot_only = true WHERE battle_id = $1").bind(battle_id).execute(&mut *tx).await?;
                        // One settlement per host at a time: two parallel
                        // settlements must not both see the same count.
                        sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))").bind(super::locks::HOST_SETTLEMENT).bind(b.host).execute(&mut *tx).await?;
                        let before = super::bot_result::bot_only_count(&mut tx, b.host, round, turn).await?;
                        ranked = before < c.bots.bot_only_per_turn;
                    }
                    super::bot_result::mark_counted(&mut tx, b.result_id, battle_id, now, bot_only, ranked).await?;
                    if !ranked {
                        sqlx::query("UPDATE battle SET ranked = false WHERE battle_id = $1").bind(battle_id).execute(&mut *tx).await?;
                        Audit::new(SERVER_CHECKS, "battle_unranked", format!("battle {battle_id} bot_cap"))
                            .player(b.host)
                            .write(&mut tx).await?;
                    }
                    (bd.decision, Some(b))
                }
                Err(why) => {
                    super::bot_result::mark_rejected(&mut tx, &b, battle_id, why, now).await?;
                    (decide(&reports), None)
                }
            }
        }
    };

    sqlx::query("UPDATE battle SET settled_at = $2, outcome = $3, winner = $4::faction, draw = $5, note = $6 WHERE battle_id = $1")
        .bind(battle_id)
        .bind(now)
        .bind(d.outcome.as_str())
        .bind(d.winner)
        .bind(d.draw)
        .bind(d.note)
        .execute(&mut *tx)
        .await?;
    // W829: a scored battle feeds the internal Elo (K15) under the campaign
    // rules; rate_due applies it on the core pool after this commit.
    if c.rules.enabled && d.outcome == Outcome::Scored {
        sqlx::query("UPDATE battle SET elo = 'due' WHERE battle_id = $1").bind(battle_id).execute(&mut *tx).await?;
    }
    for (u, side) in users.iter().zip(&d.sides) {
        sqlx::query("UPDATE gateway_result SET side = $2::faction WHERE result_id = $1")
            .bind(u.result_id)
            .bind(*side)
            .execute(&mut *tx)
            .await?;
    }
    let support = d.support.iter().map(|(p, n)| format!("{p}:{n}")).collect::<Vec<_>>().join(" ");
    match (d.outcome, d.note) {
        (Outcome::Annulled, _) => Audit::new(SERVER_CHECKS, "battle_annulled", format!("battle {battle_id} tie {support}"))
            .write(&mut tx).await?,
        (Outcome::Scored, "majority") => {
            Audit::new(SERVER_CHECKS, "battle_conflict", format!("battle {battle_id} majority {support}")).write(&mut tx).await?
        }
        _ => {}
    }

    // W832 (K13): ranking points of a scored battle with the farm brake
    // (reports that waited for the settlement, scoring::deferred), and the
    // JAR underdog bonus. `farm_n`: battle number per reporting pilot.
    let mut farm_n: Vec<(Uuid, u32)> = Vec::new();
    // W835: not in a bot-only battle: nobody checks the humans' own stats
    // there (no ranking points, no JAR bonus).
    if d.outcome == Outcome::Scored && ranked && !bot_only {
        for (i, u) in users.iter().enumerate() {
            if !u.applied {
                let n = super::scoring::apply_user_points(&mut tx, u.result_id, u.player_id, &u.faction, (round, turn, map), &u.points, now).await?;
                farm_n.push((u.player_id, n));
            }
            if c.rules.enabled {
                let won = !d.draw && d.sides[i].is_some() && d.sides[i] == d.winner;
                super::scoring::credit_jar_bonus(&mut tx, u.result_id, u.player_id, &u.faction, (round, turn), d.sides[i], won).await?;
            }
        }
    }

    // War points: only scored battles, only reporters whose result agrees;
    // W849: above 0 only with the reporter's own win, at most
    // SIDE_WAR_POINTS_MAX per side and battle (raw values, before the brake).
    let mut side_raw: Vec<(&'static str, i64)> = Vec::new();
    let mut side_budget = |side: &'static str, points: i64| -> i64 {
        let e = match side_raw.iter_mut().find(|e| e.0 == side) {
            Some(e) => e,
            None => {
                side_raw.push((side, 0));
                side_raw.last_mut().unwrap()
            }
        };
        let p = points.clamp(0, SIDE_WAR_POINTS_MAX - e.1);
        e.1 += p;
        p
    };
    // W862: a battle of a turn the war step decided already (or on a map that
    // is not the turn's) never reaches the war tide; checked once per battle
    // under the shared turn lock, held until this transaction ends.
    let closed = if d.outcome == Outcome::Scored && ranked {
        let closed = war_tide_closed(&mut tx, round, turn, map).await?;
        if let Some(why) = closed {
            Audit::new(SERVER_CHECKS, "war_tide_closed", format!("battle {battle_id} round {round} turn {turn} map {map} {why}"))
                .write(&mut tx).await?;
        }
        closed
    } else {
        None
    };
    for m in &missions {
        if m.applied {
            continue; // applied when it arrived ([server_checks] paired_results off)
        }
        let reporter = users.iter().position(|u| u.player_id == m.player_id);
        if !ranked {
            Audit::new(SERVER_CHECKS, "war_points_dropped", format!("battle {battle_id} bot_cap"))
                .identity(m.identity_id)
                .player(m.player_id)
                .write(&mut tx).await?;
            continue;
        }
        let agrees = d.outcome == Outcome::Scored && reporter.is_some_and(|i| d.agrees[i]);
        let side = match war_side(&m.faction) {
            Some(s) => Some(s),
            // K03: a JAR report counts for the side the mercenary fought for.
            None if m.faction == "jar" => reporter.and_then(|i| d.sides[i]),
            None => None,
        };
        let won = reporter.is_some_and(|i| reports[i].won == Some(true));
        let points = if bot_only {
            // W835 review 2: the reporter's own number would be unchecked
            // here (no human opponent pairs it): fixed like the game counts,
            // W849: ⌊bot_win_war_points / n⌋ for a win, n = humans of the
            // side in the battle, otherwise 0.
            if won && !d.draw && side.is_some() && side == d.winner {
                let n = d.sides.iter().filter(|s| **s == side).count().max(1) as i64;
                c.bots.win_war_points / n
            } else {
                0
            }
        } else {
            m.points.first().copied().unwrap_or(0)
        };
        if agrees && points > 0 && !won {
            // W849: the game sends war points only with a win.
            Audit::new(SERVER_CHECKS, "war_points_dropped", format!("battle {battle_id} not_won"))
                .identity(m.identity_id)
                .player(m.player_id)
                .write(&mut tx).await?;
            continue;
        }
        match (agrees, side) {
            (true, Some(_)) if closed.is_some() => {
                let why = closed.unwrap_or_default();
                Audit::new(SERVER_CHECKS, "war_points_dropped", format!("battle {battle_id} {why}"))
                    .identity(m.identity_id)
                    .player(m.player_id)
                    .write(&mut tx).await?
            }
            (true, Some(side)) => {
                let capped = side_budget(side, points);
                if capped < points {
                    Audit::new(SERVER_CHECKS, "war_points_capped", format!("battle {battle_id} {points} -> {capped}"))
                        .identity(m.identity_id)
                        .player(m.player_id)
                        .write(&mut tx).await?;
                }
                let points = capped;
                // W832 (K13): farm brake under the campaign rules, with the
                // battle number of the reporter's own result.
                let n = if c.rules.enabled {
                    match farm_n.iter().find(|(p, _)| *p == m.player_id) {
                        Some(&(_, n)) => Some(n),
                        None => match reporter {
                            Some(i) => economy::farm_battle_number(&mut tx, users[i].result_id).await?,
                            None => None,
                        },
                    }
                } else {
                    None
                };
                let points = n.map_or(points, |n| super::scoring::braked_war_points(points, n));
                add_war_points(&mut tx, round, turn, map, side, points).await?;
                super::scoring::mark_war_points(&mut tx, m.result_id, points, n, now).await?;
            }
            (true, None) => {
                Audit::new(SERVER_CHECKS, "war_points_dropped", format!("battle {battle_id} jar_side_unknown"))
                    .identity(m.identity_id)
                    .player(m.player_id)
                    .write(&mut tx).await?
            }
            (false, _) if d.outcome == Outcome::Scored => {
                Audit::new(SERVER_CHECKS, "war_points_dropped", format!("battle {battle_id} disagrees"))
                    .identity(m.identity_id)
                    .player(m.player_id)
                    .write(&mut tx).await?
            }
            (false, _) => {}
        }
    }

    // W835 (K17): fixed war points of the bots (never from the host's own
    // report), with the farm brake of the host's battle number (the same
    // factor for both sides); none above the cap.
    if let Some(b) = &bots {
        let raw: Vec<i64> =
            if ranked && closed.is_none() { super::bot_result::bot_war_points(b, &c.bots) } else { vec![0; b.bots.len()] };
        let n = match farm_n.iter().find(|(p, _)| *p == b.host) {
            Some(&(_, n)) => Some(n),
            None => match users.iter().find(|u| u.player_id == b.host) {
                Some(u) => economy::farm_battle_number(&mut tx, u.result_id).await?,
                None => None,
            },
        };
        for (bot, p) in b.bots.iter().zip(raw) {
            let p = side_budget(b.sides[bot.side], p);
            let p = n.map_or(p, |n| super::scoring::braked_war_points(p, n));
            if p != 0 {
                add_war_points(&mut tx, round, turn, map, b.sides[bot.side], p).await?;
            }
            super::bot_result::mark_war_points(&mut tx, b.result_id, bot.idx, p).await?;
        }
    }

    // K02: the pay of every pilot of the battle (whatever the pairing says:
    // the game paid its pilots in any case).
    let pilots: Vec<SettledPilot> = users
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let mine = d.sides[i].unwrap_or("jar");
            let enemies = users
                .iter()
                .enumerate()
                .filter(|(j, _)| d.sides[*j].unwrap_or("jar") != mine)
                .map(|(_, o)| {
                    let vts = o.vt_types.clone().unwrap_or_default();
                    let losses = super::bot_result::kills_losses(&o.points).1;
                    Enemy { lives: (vts.len() as i64).max(losses), vts }
                })
                // W835 (K17): the enemy bots of a counted bot result.
                .chain(bots.iter().flat_map(|b| {
                    b.bots.iter().filter(|x| b.sides[x.side] != mine).map(|x| Enemy { vts: vec![x.vt_type], lives: x.losses.max(0) + 1 })
                }))
                .collect();
            // W865: opponents the battle can have had without a report (the
            // kill bound of the pay check gives each of them lives by time).
            let humans_of = |side: &str| {
                let mut seen: Vec<Uuid> = users.iter().enumerate().filter(|(j, _)| d.sides[*j] == Some(side)).map(|(_, o)| o.player_id).collect();
                seen.sort_unstable();
                seen.dedup();
                seen.len() as i64
            };
            let unseen_opponents = match &bots {
                Some(b) if b.sides.contains(&mine) => {
                    (0..2).filter(|&k| b.sides[k] != mine).map(|k| (b.humans[k] as i64 - humans_of(b.sides[k])).max(0)).sum()
                }
                _ => {
                    let mut known: Vec<Uuid> =
                        users.iter().enumerate().filter(|(j, _)| d.sides[*j].unwrap_or("jar") != mine).map(|(_, o)| o.player_id).collect();
                    known.sort_unstable();
                    known.dedup();
                    (checks::OPPONENTS_MAX - known.len() as i64).max(0)
                }
            };
            SettledPilot {
                player_id: u.player_id,
                won: reports[i].won,
                points: u.points.clone(),
                own_vt: u.vt_type,
                enemies,
                unseen_opponents,
                fought_secs: u.fought_secs,
            }
        })
        .collect();
    checks::credit_battle(&mut tx, c, battle_id, &pilots, now).await?;
    // W924 (K22): item drops of the battle's key; a drop counts for a pilot
    // who reported a win himself and whose side won the scored battle.
    let item_reports: Vec<super::items::SettledReport> = users
        .iter()
        .enumerate()
        .map(|(i, u)| super::items::SettledReport {
            player_id: u.player_id,
            reported_at: u.at,
            won: d.outcome == Outcome::Scored
                && !d.draw
                && d.sides[i].is_some()
                && d.sides[i] == d.winner
                && reports[i].won == Some(true),
        })
        .collect();
    super::items::settle_battle(&mut tx, &c.items, battle_id, d.outcome == Outcome::Scored, &item_reports, now).await?;

    tx.commit().await?;
    Ok(true)
}
