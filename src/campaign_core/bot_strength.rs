// SPDX-License-Identifier: AGPL-3.0-only
//! Bot strength table (Steelbound campaign concept §12, package K18).
//!
//! The Steelbound bots have a strength slider 0..300 (recruit 0, veteran 100,
//! ace 200, godlike 300). The bot lab measured an Elo for each strength
//! (W738, Bradley-Terry over mirrored bot-against-bot runs, smoothed to a
//! monotone curve). The table maps strength to Elo; between the measured points
//! it is linear. The internal Elo of the players uses the same scale, with the
//! bots as fixed anchors (§12.1), and the bot plan picks the strength for a
//! fair battle (§12.2).
//!
//! The table is data with a version: `data/bot_strength_table.toml`, written
//! by `w738_lab.py elo --table` in the Steelbound repository. It is measured
//! again whenever the bot AI changes. The server loads it once at start
//! ([`init`]): the file named in `[bots] strength_table`, or the copy built
//! into the binary. Every bot plan records the version it was computed with.

use std::sync::OnceLock;

/// The table built into the binary (the versioned file of this repository).
pub const BUILTIN_TABLE: &str = include_str!("../../data/bot_strength_table.toml");

/// Lowest and highest strength of the slider.
pub const STRENGTH_MIN: u16 = 0;
pub const STRENGTH_MAX: u16 = 300;
/// The bot plan picks strengths on this grid (§12.2: steps of 10).
pub const STRENGTH_STEP: u16 = 10;
/// Limit of the VT difference per member (value points) in the expectation
/// when a table has no `vt_diff_cap` (W840: measured up to 48, W828).
pub const VT_DIFF_CAP_DEFAULT: f64 = 50.0;
/// Tolerance of the bot plan (percentage points of the win chance) when a
/// table has no `plan_tolerance_pp` (W841, Steuer-Entscheid 12.12.).
pub const PLAN_TOLERANCE_PP_DEFAULT: f64 = 0.5;
/// Largest tolerance a table may set (a wider one would no longer balance).
pub const PLAN_TOLERANCE_PP_MAX: f64 = 5.0;

/// Strength 0..300 -> Elo, with version.
#[derive(Debug, Clone, PartialEq)]
pub struct StrengthTable {
    /// Version of the measurement (recorded in every bot plan).
    pub version: String,
    /// Elo of strength 0 (recruit); the curve is relative to it.
    pub base: f64,
    /// Factor `c` of the VT difference in the expectation (§12.1), Elo per
    /// value point of the mean VT value per member; measured by the bot lab
    /// (K83, W828: 3.5).
    pub vt_factor: f64,
    /// The VT difference per member that enters the expectation is limited to
    /// +-this many value points (W840: 50; the lab measured up to 48).
    pub vt_diff_cap: f64,
    /// Tolerance of the bot plan (§12.2, W841): strength pairs whose win
    /// chance lies within this many percentage points of 50 % count as equally
    /// fair; among them the bots nearest to the players' Elo mean win.
    pub plan_tolerance_pp: f64,
    /// Tolerance of the VT choice (W865, user wish "rather cheap, efficient
    /// models"): a lineup with fewer Gen-3 bots that brings the win chance
    /// within this many percentage points of 50 % is taken before one with
    /// more Gen 3; only then the plan tolerance counts. At least
    /// `plan_tolerance_pp`, at most [`PLAN_TOLERANCE_PP_MAX`]; a table
    /// without it takes `plan_tolerance_pp` (the rule of W852).
    pub vt_tolerance_pp: f64,
    /// Lowest strength of bots that face players (W978, user decision
    /// 20.12.2026): a bot side whose opposing side has players gets strengths
    /// from this value up to 300 only. Below veteran (100) the bots lack the
    /// defender and escort roles (W973), and a player alone often got
    /// opponents at strength 10. Bots on a side against bots only (a player's
    /// own bots against a side without players) keep the whole grid from 0.
    /// A multiple of [`STRENGTH_STEP`], at most [`STRENGTH_MAX`]; a table
    /// without it takes 0 (the rule before W978).
    pub min_strength_vs_humans: u16,
    /// Measured points (strength, Elo above `base`), strictly increasing in
    /// strength, non-decreasing in Elo, from 0 to 300.
    pub points: Vec<(u16, f64)>,
    /// W852: combat value per VT type (`[vt_combat]`). With it the VT part of
    /// the expectation is the combat value difference
    /// ([`super::vt_combat::combat_term`]) instead of `c` x value; without it
    /// the rule of W840 (`vt_factor`, `vt_diff_cap`).
    pub vt_combat: Option<super::vt_combat::VtCombatConfig>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum StrengthTableError {
    #[error("bot strength table: {0}")]
    Invalid(String),
}

fn invalid(msg: impl Into<String>) -> StrengthTableError {
    StrengthTableError::Invalid(msg.into())
}

impl StrengthTable {
    /// Parse and check a table (TOML: `version`, `base`, `vt_factor`,
    /// `vt_diff_cap`, `plan_tolerance_pp`, `points = [[strength, elo, runs],
    /// ...]`, optional `[vt_combat]` (W852); missing `vt_factor` = 0, missing `vt_diff_cap` =
    /// [`VT_DIFF_CAP_DEFAULT`], missing `plan_tolerance_pp` =
    /// [`PLAN_TOLERANCE_PP_DEFAULT`], missing `vt_tolerance_pp` (W865) =
    /// `plan_tolerance_pp`, missing `min_strength_vs_humans` (W978) = 0).
    pub fn parse(text: &str) -> Result<Self, StrengthTableError> {
        let root: toml::Table = text.parse().map_err(|e| invalid(format!("not TOML: {e}")))?;
        let version = root
            .get("version")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty() && v.len() <= 64 && v.chars().all(|c| c.is_ascii_graphic()))
            .ok_or_else(|| invalid("version missing or not 1..64 printable ASCII characters"))?
            .to_owned();
        let num = |v: &toml::Value| v.as_float().or_else(|| v.as_integer().map(|i| i as f64));
        let base = root.get("base").and_then(num).ok_or_else(|| invalid("base missing"))?;
        let vt_factor = match root.get("vt_factor") {
            Some(v) => num(v).ok_or_else(|| invalid("vt_factor is not a number"))?,
            None => 0.0,
        };
        let vt_diff_cap = match root.get("vt_diff_cap") {
            Some(v) => num(v).ok_or_else(|| invalid("vt_diff_cap is not a number"))?,
            None => VT_DIFF_CAP_DEFAULT,
        };
        let plan_tolerance_pp = match root.get("plan_tolerance_pp") {
            Some(v) => num(v).ok_or_else(|| invalid("plan_tolerance_pp is not a number"))?,
            None => PLAN_TOLERANCE_PP_DEFAULT,
        };
        let vt_tolerance_pp = match root.get("vt_tolerance_pp") {
            Some(v) => num(v).ok_or_else(|| invalid("vt_tolerance_pp is not a number"))?,
            None => plan_tolerance_pp,
        };
        let min_strength_vs_humans = match root.get("min_strength_vs_humans") {
            Some(v) => v
                .as_integer()
                .and_then(|s| u16::try_from(s).ok())
                .ok_or_else(|| invalid("min_strength_vs_humans is not a strength 0..300"))?,
            None => 0,
        };
        let raw = root.get("points").and_then(|v| v.as_array()).ok_or_else(|| invalid("points missing"))?;
        let mut points = Vec::with_capacity(raw.len());
        for p in raw {
            let row = p.as_array().filter(|r| r.len() >= 2).ok_or_else(|| invalid("a point is not [strength, elo, ...]"))?;
            let s = row[0]
                .as_integer()
                .and_then(|s| u16::try_from(s).ok())
                .filter(|&s| s <= STRENGTH_MAX)
                .ok_or_else(|| invalid("strength outside 0..300"))?;
            let e = num(&row[1]).ok_or_else(|| invalid("elo is not a number"))?;
            points.push((s, e));
        }
        let vt_combat = match root.get("vt_combat") {
            Some(v) => Some(
                super::vt_combat::VtCombatConfig::parse(v.as_table().ok_or_else(|| invalid("vt_combat is not a table"))?)
                    .map_err(invalid)?,
            ),
            None => None,
        };
        let t = Self { version, base, vt_factor, vt_diff_cap, plan_tolerance_pp, vt_tolerance_pp, min_strength_vs_humans, points, vt_combat };
        t.check()?;
        Ok(t)
    }

    fn check(&self) -> Result<(), StrengthTableError> {
        let finite = self.base.is_finite() && self.vt_factor.is_finite() && self.points.iter().all(|p| p.1.is_finite());
        if !finite {
            return Err(invalid("numbers must be finite"));
        }
        if !(self.vt_diff_cap.is_finite() && self.vt_diff_cap >= 0.0) {
            return Err(invalid("vt_diff_cap must be a finite number >= 0"));
        }
        if !(self.plan_tolerance_pp.is_finite() && (0.0..=PLAN_TOLERANCE_PP_MAX).contains(&self.plan_tolerance_pp)) {
            return Err(invalid(format!("plan_tolerance_pp must be a number in 0..{PLAN_TOLERANCE_PP_MAX}")));
        }
        if !(self.vt_tolerance_pp.is_finite() && (self.plan_tolerance_pp..=PLAN_TOLERANCE_PP_MAX).contains(&self.vt_tolerance_pp)) {
            return Err(invalid(format!("vt_tolerance_pp must be a number in plan_tolerance_pp..{PLAN_TOLERANCE_PP_MAX}")));
        }
        if self.min_strength_vs_humans > STRENGTH_MAX || self.min_strength_vs_humans % STRENGTH_STEP != 0 {
            return Err(invalid(format!(
                "min_strength_vs_humans must be a multiple of {STRENGTH_STEP} in {STRENGTH_MIN}..{STRENGTH_MAX}"
            )));
        }
        if self.points.first().map(|p| p.0) != Some(STRENGTH_MIN) || self.points.last().map(|p| p.0) != Some(STRENGTH_MAX) {
            return Err(invalid("points must start at strength 0 and end at 300"));
        }
        for w in self.points.windows(2) {
            if w[1].0 <= w[0].0 {
                return Err(invalid("strengths must increase"));
            }
            if w[1].1 < w[0].1 {
                return Err(invalid("the curve must not fall (isotonic)"));
            }
        }
        Ok(())
    }

    /// Elo of a bot of this strength (linear between the measured points,
    /// clamped to 0..300).
    pub fn elo(&self, strength: u16) -> f64 {
        let s = strength.min(STRENGTH_MAX);
        for w in self.points.windows(2) {
            let ((s0, e0), (s1, e1)) = (w[0], w[1]);
            if s <= s1 {
                return self.base + e0 + (e1 - e0) * f64::from(s - s0) / f64::from(s1 - s0);
            }
        }
        self.base + self.points.last().map_or(0.0, |p| p.1)
    }

    /// Elo of a veteran (strength 100): the start value of every player (§12.1).
    pub fn veteran(&self) -> f64 {
        self.elo(100)
    }

    /// W852: the start values of the combat values (None: the table has no
    /// `[vt_combat]`, the VT part is `c` x value).
    pub fn combat_seeds(&self) -> Option<super::vt_combat::CombatValues> {
        self.vt_combat.as_ref().map(super::vt_combat::CombatValues::seeds)
    }

    /// The strength grid of the bot plan: 0, 10, ..., 300.
    pub fn grid() -> impl Iterator<Item = u16> + Clone {
        Self::grid_from(STRENGTH_MIN)
    }

    /// The strength grid from `min` (a grid value): min, min + 10, ..., 300.
    pub fn grid_from(min: u16) -> impl Iterator<Item = u16> + Clone {
        debug_assert!(min <= STRENGTH_MAX && min % STRENGTH_STEP == 0, "grid_from({min}): not a grid value");
        (min..=STRENGTH_MAX).step_by(usize::from(STRENGTH_STEP))
    }

    /// Lowest strength of a bot side (W978): [`Self::min_strength_vs_humans`]
    /// when the opposing side has players, else 0.
    pub fn floor(&self, faces_humans: bool) -> u16 {
        if faces_humans { self.min_strength_vs_humans } else { STRENGTH_MIN }
    }
}

/// Chance that a team with Elo advantage `d` wins: 1 / (1 + 10^(-d/400)).
pub fn win_chance(d: f64) -> f64 {
    1.0 / (1.0 + 10f64.powf(-d / 400.0))
}

static TABLE: OnceLock<StrengthTable> = OnceLock::new();

/// Load the table once at server start: `[bots] strength_table` (path) if
/// set, otherwise the built-in copy. A broken table stops the start.
pub fn init(root: &toml::Table) -> Result<&'static StrengthTable, Box<dyn std::error::Error>> {
    let path = root.get("bots").and_then(|b| b.get("strength_table")).and_then(|p| p.as_str());
    let table = match path {
        Some(p) => StrengthTable::parse(&std::fs::read_to_string(p).map_err(|e| format!("bots.strength_table {p}: {e}"))?)?,
        None => StrengthTable::parse(BUILTIN_TABLE)?,
    };
    Ok(TABLE.get_or_init(|| table))
}

/// The table loaded at start (the built-in copy if [`init`] did not run, e.g.
/// in one-shot tools and tests).
pub fn table() -> &'static StrengthTable {
    TABLE.get_or_init(|| StrengthTable::parse(BUILTIN_TABLE).expect("built-in bot strength table"))
}
