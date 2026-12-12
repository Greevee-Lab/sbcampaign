// SPDX-License-Identifier: AGPL-3.0-only
//! W852: combat value of every VT type ("Kampfwert", Steelbound campaign
//! concept §12.1 and §12.3; user decision 12.12.2026).
//!
//! The VT value `+0xA0` is the price of a VT (Conquest points, hangar
//! place), not its strength: the bot lab (W828) measured a lineup of "weak
//! Gen 2" (Blade, Prominence M1, Scare Face II, Yellow Jacket) **weaker** than
//! a Gen-1 lineup, although its value sum is twice as high. So the
//! expectation of a battle and the bot plan use a combat value per VT type on
//! the Elo scale instead of `c` x value:
//!
//! - **Expectation:** D = team 0 - team 1 + (combat sum 0 - combat sum 1) /
//!   team size, the combat sum over every member with a known VT (players
//!   and bots); it replaces the `c` term when the strength table has a
//!   `[vt_combat]` section ([`combat_term`]).
//! - **Start values** per class from the table (`[vt_combat]`, versioned).
//!   The bot lab measured whole lineups (4 VTs of the class + 1 Vitzh, Gen 1
//!   = 0): weak Gen 2 -367, strong Gen 2 +154, Gen 3 +171. One member of
//!   five moves the team mean by a fifth of its value, so a VT is worth 5/4
//!   of its lineup: -458.75, +192.5, +213.75 (provisional until W853 measures
//!   the start values).
//! - **Tracking** like Elo, in every rated battle (in the same transaction
//!   and order as the players' Elo, [`super::rating::apply_rated_battle`]):
//!   side i moves by `rate` x (result - expectation); each VT type of the side
//!   gets its share (members of that type / members of the side). The rate
//!   is small (the players carry the Elo, the VT values only follow), the
//!   distance to the start value is bounded (`max_drift`). Deterministic: a
//!   pure function of the values before, the battle and the expectation.
//! - **Never public**: tables `core.vt_rating` / `core.vt_rating_event`, read
//!   by the bot plan and the Elo only (the public export does not read them).

use super::{economy::VtClass, rating::Outcome};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;

/// VT types 0..31 (type 4 is unused).
pub const VT_SLOTS: usize = 32;
/// Largest step rate a table may set (Elo points per battle and side).
pub const RATE_MAX: f64 = 50.0;
/// Largest distance to the start value a table may allow.
pub const MAX_DRIFT_MAX: f64 = 1000.0;

/// Class of a VT type, the same as `sql/fork/k06_economy.sql` (a test
/// compares both).
pub fn vt_class(vt_type: u16) -> Option<VtClass> {
    Some(match vt_type {
        0 | 1 | 2 | 5 | 7 | 8 | 9 | 26 | 27 | 31 => VtClass::Gen1,
        6 | 10 | 13 | 14 | 22 | 23 | 30 => VtClass::Gen2Weak,
        11 | 12 | 21 | 24 | 25 => VtClass::Gen2Strong,
        15 | 19 | 20 => VtClass::Gen3,
        3 | 29 => VtClass::Prize,
        18 => VtClass::JarN,
        16 | 17 | 28 => VtClass::JarClaim,
        _ => return None,
    })
}

/// The `[vt_combat]` section of the strength table.
#[derive(Debug, Clone, PartialEq)]
pub struct VtCombatConfig {
    /// Version of the start values (recorded with every tracked value; a new
    /// version starts again from its start values).
    pub version: String,
    /// Step of a side per battle: `rate` x (result - expectation).
    pub rate: f64,
    /// Largest distance of a tracked value from its start value.
    pub max_drift: f64,
    /// Start value per VT type (index = type).
    pub seeds: [f64; VT_SLOTS],
}

impl VtCombatConfig {
    /// Parse the section: `version`, `rate`, `max_drift`, one start value per
    /// class (`gen1`, `gen2_weak`, `gen2_strong`, `gen3`, `jar_n`,
    /// `jar_claim`, `prize`) and optional `types = [[type, value], ...]` for
    /// single types.
    pub fn parse(t: &toml::Table) -> Result<Self, String> {
        let num = |k: &str| -> Result<f64, String> {
            let v = t.get(k).ok_or_else(|| format!("vt_combat.{k} missing"))?;
            let x = v.as_float().or_else(|| v.as_integer().map(|i| i as f64)).ok_or_else(|| format!("vt_combat.{k} is not a number"))?;
            if x.is_finite() { Ok(x) } else { Err(format!("vt_combat.{k} must be finite")) }
        };
        let version = t
            .get("version")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty() && v.len() <= 64 && v.chars().all(|c| c.is_ascii_graphic()))
            .ok_or("vt_combat.version missing or not 1..64 printable ASCII characters")?
            .to_owned();
        let rate = num("rate")?;
        if !(0.0..=RATE_MAX).contains(&rate) {
            return Err(format!("vt_combat.rate must be in 0..{RATE_MAX}"));
        }
        let max_drift = num("max_drift")?;
        if !(0.0..=MAX_DRIFT_MAX).contains(&max_drift) {
            return Err(format!("vt_combat.max_drift must be in 0..{MAX_DRIFT_MAX}"));
        }
        let class_value = |c: VtClass| -> Result<f64, String> {
            let x = num(c.as_db())?;
            if x.abs() > 2000.0 { Err(format!("vt_combat.{} must be within +-2000", c.as_db())) } else { Ok(x) }
        };
        let mut seeds = [0.0; VT_SLOTS];
        for (t, s) in seeds.iter_mut().enumerate() {
            if let Some(c) = vt_class(t as u16) {
                *s = class_value(c)?;
            }
        }
        if let Some(types) = t.get("types") {
            for row in types.as_array().ok_or("vt_combat.types is not a list")? {
                let r = row.as_array().filter(|r| r.len() == 2).ok_or("vt_combat.types: a row is not [type, value]")?;
                let ty = r[0]
                    .as_integer()
                    .and_then(|x| u16::try_from(x).ok())
                    .filter(|&x| vt_class(x).is_some())
                    .ok_or("vt_combat.types: unknown VT type")?;
                let x = r[1].as_float().or_else(|| r[1].as_integer().map(|i| i as f64)).filter(|x| x.is_finite() && x.abs() <= 2000.0);
                seeds[usize::from(ty)] = x.ok_or("vt_combat.types: value is not a number within +-2000")?;
            }
        }
        Ok(Self { version, rate, max_drift, seeds })
    }
}

/// Combat values in use: the start values, overlaid with the tracked values
/// of the same version.
#[derive(Debug, Clone, PartialEq)]
pub struct CombatValues {
    pub version: String,
    pub values: [f64; VT_SLOTS],
}

impl CombatValues {
    pub fn seeds(cfg: &VtCombatConfig) -> Self {
        Self { version: cfg.version.clone(), values: cfg.seeds }
    }

    /// Combat value of a type (0 for a type outside 0..31).
    pub fn get(&self, vt_type: u16) -> f64 {
        self.values.get(usize::from(vt_type)).copied().unwrap_or(0.0)
    }

    /// Sum over the members (in the given order: the same order gives the same
    /// bits).
    pub fn sum(&self, types: &[u16]) -> f64 {
        types.iter().map(|&t| self.get(t)).sum()
    }
}

/// The VT part of D with combat values: (combat sum 0 - combat sum 1) / team
/// size (mean size of the two sides; 0 without members).
pub fn combat_term(values: &CombatValues, types: [&[u16]; 2], team_size: f64) -> f64 {
    if team_size <= 0.0 {
        return 0.0;
    }
    (values.sum(types[0]) - values.sum(types[1])) / team_size
}

/// The change of one VT type in one battle.
#[derive(Debug, Clone, PartialEq)]
pub struct VtStep {
    pub vt_type: u16,
    pub before: f64,
    pub after: f64,
}

/// Tracking of one rated battle (pure): side i moves by `rate` x (result_i -
/// expectation_i), each VT type of the side by its share (members of the type
/// / `members[i]`, the side's members including those without a known VT);
/// a type on both sides gets both shares. The result stays within
/// `max_drift` of the start value. One step per type of the battle, sorted by
/// type.
pub fn track(
    cfg: &VtCombatConfig,
    values: &CombatValues,
    types: [&[u16]; 2],
    members: [usize; 2],
    expected0: f64,
    outcome: Outcome,
) -> Vec<VtStep> {
    let mut change = std::collections::BTreeMap::<u16, f64>::new();
    for i in 0..2 {
        let expected = if i == 0 { expected0 } else { 1.0 - expected0 };
        let n = members[i].max(types[i].len()).max(1) as f64;
        let per_member = cfg.rate * (outcome.score(i) - expected) / n;
        for &t in types[i] {
            if usize::from(t) < VT_SLOTS {
                *change.entry(t).or_insert(0.0) += per_member;
            }
        }
    }
    change
        .into_iter()
        .map(|(t, d)| {
            let seed = cfg.seeds[usize::from(t)];
            let before = values.get(t);
            let after = (before + d).clamp(seed - cfg.max_drift, seed + cfg.max_drift);
            VtStep { vt_type: t, before, after }
        })
        .collect()
}

// ---- Database (core) ----------------------------------------------------------

/// The values in use (on a core connection): the start values of `cfg`,
/// overlaid with the tracked values of the same version. Rows of other
/// versions are history (a new version starts from its start values).
pub async fn load_values(core: &mut PgConnection, cfg: &VtCombatConfig) -> Result<CombatValues, sqlx::Error> {
    let rows: Vec<(i16, f64)> = sqlx::query_as("SELECT vt_type, rating FROM vt_rating WHERE seed_version = $1")
        .bind(&cfg.version)
        .fetch_all(&mut *core)
        .await?;
    let mut v = CombatValues::seeds(cfg);
    for (t, r) in rows {
        if let Some(slot) = usize::try_from(t).ok().and_then(|t| v.values.get_mut(t)) {
            *slot = r;
        }
    }
    Ok(v)
}

/// Write the steps of one battle (inside the Elo transaction).
pub async fn apply_steps(
    core: &mut PgConnection,
    cfg: &VtCombatConfig,
    battle_id: i64,
    fought_at: DateTime<Utc>,
    expected0: f64,
    steps: &[VtStep],
) -> Result<(), sqlx::Error> {
    for s in steps {
        sqlx::query(
            "INSERT INTO vt_rating (seed_version, vt_type, rating, games, updated_at) VALUES ($1, $2, $3, 1, $4)
             ON CONFLICT (seed_version, vt_type) DO UPDATE
             SET rating = EXCLUDED.rating, games = vt_rating.games + 1,
                 updated_at = GREATEST(vt_rating.updated_at, EXCLUDED.updated_at)",
        )
        .bind(&cfg.version)
        .bind(s.vt_type as i16)
        .bind(s.after)
        .bind(fought_at)
        .execute(&mut *core)
        .await?;
        sqlx::query(
            "INSERT INTO vt_rating_event (vt_type, seed_version, battle_id, fought_at, rating_before, rating_after, expected)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(s.vt_type as i16)
        .bind(&cfg.version)
        .bind(battle_id)
        .bind(fought_at)
        .bind(s.before)
        .bind(s.after)
        .bind(expected0)
        .execute(&mut *core)
        .await?;
    }
    Ok(())
}
