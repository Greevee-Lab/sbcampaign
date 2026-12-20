// SPDX-License-Identifier: AGPL-3.0-only
//! Weekly calibration report of the bot plans (Steelbound campaign concept
//! §12.2 "measurement", package K19). Admin only: written into the status
//! directory of the host (`[bots] report_dir`, default
//! `/var/lib/steelcore/status`, mode 0640), never public.
//!
//! Per week (Monday 06:00 UTC, the turn change, to the next) and in total:
//! - predicted against real win rate of side 0 in bands of 5 % (40-45 %,
//!   45-50 %, ...), over the plans of rated battles;
//! - win rate of the players per Elo fifth (players of the window ordered by
//!   their current Elo, weakest fifth first);
//! - share of plans "at the limit" (a bot side at 0 or 300, or held at its
//!   floor `min_strength_vs_humans` against players while the plan misses
//!   50 % beyond the plan tolerance, W978).
//!
//! Run: `sbcampaign <config> --calibration-report` (unit
//! `steelcore-calibration`, weekly timer).

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use sqlx::PgPool;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Default output directory: the host's status directory (admin only).
pub const DEFAULT_REPORT_DIR: &str = "/var/lib/steelcore/status";

/// A plan of the window and, if its battle was rated, the score of side 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanOutcome {
    pub win_chance: f64,
    pub at_limit: bool,
    /// 1 side 0 won, 0 lost, 0.5 draw; None: not rated (yet).
    pub outcome: Option<f64>,
}

/// A player of the window: current Elo, score and rated battles in the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerWindow {
    pub rating: f64,
    pub wins: f64,
    pub games: u32,
}

/// One band of predicted win chances.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    /// Lower end in percent (0, 5, ..., 95).
    pub from_pct: u32,
    pub plans: u32,
    /// Mean predicted win chance of side 0.
    pub predicted: f64,
    /// Real win rate of side 0 (draw = half).
    pub actual: f64,
}

/// One Elo fifth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fifth {
    pub players: u32,
    pub games: u32,
    /// Win rate (draw = half).
    pub win_rate: f64,
    pub elo_min: f64,
    pub elo_max: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub plans: u32,
    pub rated_plans: u32,
    pub at_limit: u32,
    pub bands: Vec<Band>,
    /// Weakest fifth first; None where there are too few players.
    pub fifths: [Option<Fifth>; 5],
}

/// Band of a win chance: 0..19 (5 % each).
pub fn band_of(p: f64) -> u32 {
    ((p * 20.0).floor().max(0.0) as u32).min(19)
}

/// Aggregate plans and players of a window.
pub fn summarize(plans: &[PlanOutcome], players: &[PlayerWindow]) -> Summary {
    let mut acc: HashMap<u32, (u32, f64, f64)> = HashMap::new();
    for p in plans {
        if let Some(o) = p.outcome {
            let e = acc.entry(band_of(p.win_chance)).or_default();
            e.0 += 1;
            e.1 += p.win_chance;
            e.2 += o;
        }
    }
    let mut bands: Vec<Band> = acc
        .into_iter()
        .map(|(b, (n, pr, ac))| Band {
            from_pct: b * 5,
            plans: n,
            predicted: pr / f64::from(n),
            actual: ac / f64::from(n),
        })
        .collect();
    bands.sort_by_key(|b| b.from_pct);

    // Fifths like the concept's simulation (elo_sim.py): n / 5 players each,
    // the rest in the strongest fifth.
    let mut order: Vec<&PlayerWindow> = players.iter().filter(|p| p.games > 0).collect();
    order.sort_by(|a, b| a.rating.total_cmp(&b.rating));
    let q = (order.len() / 5).max(1);
    let fifths = std::array::from_fn(|j| {
        let lo = (j * q).min(order.len());
        let hi = if j < 4 { ((j + 1) * q).min(order.len()) } else { order.len() };
        let grp = &order[lo..hi.max(lo)];
        if grp.is_empty() {
            return None;
        }
        let games: u32 = grp.iter().map(|p| p.games).sum();
        Some(Fifth {
            players: grp.len() as u32,
            games,
            win_rate: grp.iter().map(|p| p.wins).sum::<f64>() / f64::from(games.max(1)),
            elo_min: grp.first().map_or(0.0, |p| p.rating),
            elo_max: grp.last().map_or(0.0, |p| p.rating),
        })
    });
    Summary {
        plans: plans.len() as u32,
        rated_plans: plans.iter().filter(|p| p.outcome.is_some()).count() as u32,
        at_limit: plans.iter().filter(|p| p.at_limit).count() as u32,
        bands,
        fifths,
    }
}

/// The last complete week before `now`: from Monday 06:00 UTC (turn change)
/// to the next.
pub fn last_week(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let day = now.date_naive();
    let monday = day - Duration::days(i64::from(day.weekday().num_days_from_monday()));
    let mut end = Utc.from_utc_datetime(&monday.and_hms_opt(6, 0, 0).expect("06:00"));
    if end > now {
        end -= Duration::days(7);
    }
    (end - Duration::days(7), end)
}

/// Plans and players of a window (`from` None = since the start).
pub async fn collect(
    campaign: &PgPool,
    core: &PgPool,
    from: Option<DateTime<Utc>>,
    to: DateTime<Utc>,
) -> Result<(Vec<PlanOutcome>, Vec<PlayerWindow>), sqlx::Error> {
    let plans: Vec<(Uuid, f64, bool)> = sqlx::query_as(
        "SELECT plan_id, win_chance, at_limit FROM battle_plan
         WHERE ($1::timestamptz IS NULL OR created_at >= $1) AND created_at < $2",
    )
    .bind(from)
    .bind(to)
    .fetch_all(campaign)
    .await?;
    let ids: Vec<Uuid> = plans.iter().map(|p| p.0).collect();
    // Score of side 0 per plan, from any rated player of the battle.
    let outcomes: Vec<(Uuid, f64)> = sqlx::query_as(
        "SELECT DISTINCT ON (plan_id) plan_id, CASE WHEN side = 0 THEN result ELSE 1 - result END
         FROM rating_event WHERE plan_id = ANY($1) ORDER BY plan_id, rating_event_id",
    )
    .bind(&ids)
    .fetch_all(core)
    .await?;
    let outcomes: HashMap<Uuid, f64> = outcomes.into_iter().collect();
    let plans = plans
        .into_iter()
        .map(|(id, win_chance, at_limit)| PlanOutcome { win_chance, at_limit, outcome: outcomes.get(&id).copied() })
        .collect();
    let players: Vec<(f64, f64, i64)> = sqlx::query_as(
        "SELECT r.rating, sum(e.result), count(*) FROM rating_event e JOIN rating r USING (player_id)
         WHERE ($1::timestamptz IS NULL OR e.fought_at >= $1) AND e.fought_at < $2
         GROUP BY r.player_id, r.rating",
    )
    .bind(from)
    .bind(to)
    .fetch_all(core)
    .await?;
    let players = players
        .into_iter()
        .map(|(rating, wins, games)| PlayerWindow { rating, wins, games: u32::try_from(games).unwrap_or(u32::MAX) })
        .collect();
    Ok((plans, players))
}

fn pct(x: f64) -> String {
    format!("{:.0} %", 100.0 * x)
}

fn render_summary(out: &mut String, title: &str, s: &Summary) {
    use std::fmt::Write;
    let _ = writeln!(out, "## {title}\n");
    let limit = if s.plans > 0 { pct(f64::from(s.at_limit) / f64::from(s.plans)) } else { "-".into() };
    let _ = writeln!(out, "Plans: {}, rated: {}, at the limit (bots at 0 or 300, or held at their floor): {} ({limit})\n", s.plans, s.rated_plans, s.at_limit);
    let _ = writeln!(out, "| Predicted win chance side 0 | Plans | Mean predicted | Real |\n|---|---|---|---|");
    for b in &s.bands {
        let _ = writeln!(out, "| {}-{} % | {} | {} | {} |", b.from_pct, b.from_pct + 5, b.plans, pct(b.predicted), pct(b.actual));
    }
    if s.bands.is_empty() {
        let _ = writeln!(out, "| - | 0 | - | - |");
    }
    let _ = writeln!(out, "\n| Elo fifth (weakest first) | Players | Battles | Win rate | Elo |\n|---|---|---|---|---|");
    for (i, f) in s.fifths.iter().enumerate() {
        match f {
            Some(f) => {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {:.0}-{:.0} |",
                    i + 1,
                    f.players,
                    f.games,
                    pct(f.win_rate),
                    f.elo_min,
                    f.elo_max
                );
            }
            None => {
                let _ = writeln!(out, "| {} | 0 | 0 | - | - |", i + 1);
            }
        }
    }
    out.push('\n');
}

/// The report text (Markdown, admin only).
pub fn render(from: DateTime<Utc>, to: DateTime<Utc>, table_version: &str, week: &Summary, total: &Summary) -> String {
    let mut out = format!(
        "# Bot plan calibration (admin only, never public)\n\nWeek {} to {} (UTC). Strength table {table_version}.\n\n",
        from.format("%Y-%m-%d %H:%M"),
        to.format("%Y-%m-%d %H:%M")
    );
    render_summary(&mut out, "Week", week);
    render_summary(&mut out, "Since the start", total);
    out
}

/// File of the report of the week starting `from`.
pub fn report_path(dir: &Path, from: DateTime<Utc>) -> PathBuf {
    dir.join(format!("calibration-{}.md", from.format("%Y-%m-%d")))
}

/// Write a file atomically, readable by the owner and the group only.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no parent directory"))?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| std::io::Error::other("bad file name"))?;
    let tmp = dir.join(format!(".{name}.tmp"));
    {
        let mut f = std::fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o640))?;
        }
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Collect, render and write the report of the last complete week; returns
/// the file.
pub async fn write_report(campaign: &PgPool, core: &PgPool, dir: &Path, now: DateTime<Utc>) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let (from, to) = last_week(now);
    let (plans, players) = collect(campaign, core, Some(from), to).await?;
    let week = summarize(&plans, &players);
    let (plans, players) = collect(campaign, core, None, to).await?;
    let total = summarize(&plans, &players);
    let text = render(from, to, &super::bot_strength::table().version, &week, &total);
    let path = report_path(dir, from);
    write_private(&path, text.as_bytes())?;
    Ok(path)
}

/// `sbcampaign <config> --calibration-report`.
pub async fn run(campaign: &PgPool, root: &toml::Table) -> Result<(), Box<dyn std::error::Error>> {
    super::bot_strength::init(root)?;
    let dir = root
        .get("bots")
        .and_then(|b| b.get("report_dir"))
        .and_then(|d| d.as_str())
        .unwrap_or(DEFAULT_REPORT_DIR);
    let core = super::connect_core(campaign).await?;
    let path = write_report(campaign, &core, Path::new(dir), Utc::now()).await?;
    eprintln!("calibration report: {}", path.display());
    Ok(())
}
