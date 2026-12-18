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
//! - **Start values** from the table (`[vt_combat]`, versioned). W852 had
//!   one provisional value per class from whole lineups (W828). W865: the
//!   bot lab W853 measured every bot type (Vitzh = 0) with its uncertainty
//!   `sd` (median +-460, 4 to 8 runs per type). Each measured value is shrunk
//!   to the mean of its generation by its `sd` ([`shrink`]: normal prior with
//!   the spread of the types around their generation, `prior_tau`, plus the
//!   uncertainty of the generation mean), and no value goes beyond +-`cap`
//!   (600): the measurement resolves no more (see the table's comment).
//! - **Tracking** like Elo, in the same transaction and order as the players'
//!   Elo ([`super::rating::apply_rated_battle`]), but **only from paired
//!   battles with humans on both sides** (security review 13.12.2026, M1;
//!   [`super::rating::RatedBattle::tracks_combat_values`]): a bot battle
//!   rests on the host's report alone (no counter report), so a single host
//!   could otherwise move the values every player's bot plan uses. Bot
//!   battles and unpaired reports never move them (the players' Elo, claims
//!   and war points of bot battles stay as decided, user 12.12.2026).
//!   Side i moves by (result - expectation); each VT type of the side gets
//!   its share (members of that type / members of the side) times its rate.
//!   The rate is small (the players carry the Elo, the VT values only
//!   follow); W865: it grows with the uncertainty of the start value
//!   ([`VtCombatConfig::rate_of`]), so an uncertain type follows faster and
//!   the reference Vitzh stays 0. The distance to the start value is bounded
//!   (`max_drift`, and `cap`). Deterministic: a pure function of the values
//!   before, the battle and the expectation.
//! - **Bound per turn** (second barrier, against two humans who arrange
//!   their results): within one turn (Monday 06:00 UTC to Monday 06:00 UTC,
//!   [`turn_window`]) a type moves at most `turn_drift` (default
//!   [`TURN_DRIFT_DEFAULT`] = 10) away from its value at the first tracked
//!   battle of that turn ([`bound_turn`], [`load_turn_base`]).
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
/// Largest move of a type within one turn when the table names no
/// `turn_drift` (security review 13.12.2026, M1). Why 10: one battle moves a
/// type at most by its rate (a whole side of that type, result against an
/// expectation of 0): 8 at the reference uncertainty, about 13 for the most
/// uncertain types (`rate` 8 x sd 502 / 300). So one turn takes at most about
/// one such battle's worth; 10 Elo of a type move the win chance of a side
/// made of it by at most 1.4 percentage points. Two humans who arrange their
/// results need 40 turns (40 weeks) for the full `max_drift` of 400, in plain
/// sight of `core.vt_rating_event`; honest values still follow (they move
/// both ways and slowly anyway).
pub const TURN_DRIFT_DEFAULT: f64 = 10.0;

/// Class of a VT type, the same as `shop.class` in `sql/fork/base_0100_data.sql` (a test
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

/// Largest absolute combat value, measured value or uncertainty a table may
/// name.
pub const VALUE_MAX: f64 = 2000.0;

/// The `[vt_combat]` section of the strength table.
#[derive(Debug, Clone, PartialEq)]
pub struct VtCombatConfig {
    /// Version of the start values (recorded with every tracked value; a new
    /// version starts again from its start values).
    pub version: String,
    /// Step of a side per battle: `rate` x (result - expectation); with
    /// `rate_sd_ref` the step of a type at that uncertainty ([`Self::rate_of`]).
    pub rate: f64,
    /// W865: uncertainty at which a type moves by `rate`; `None` = every type
    /// moves by `rate` (the rule of W852).
    pub rate_sd_ref: Option<f64>,
    /// Largest distance of a tracked value from its start value.
    pub max_drift: f64,
    /// Largest move of a type within one turn ([`bound_turn`]; table key
    /// `turn_drift`, default [`TURN_DRIFT_DEFAULT`]).
    pub turn_drift: f64,
    /// W865: no start value and no tracked value beyond +-`cap`
    /// ([`VALUE_MAX`] when the table names none).
    pub cap: f64,
    /// Start value per VT type (index = type).
    pub seeds: [f64; VT_SLOTS],
    /// W865: uncertainty (1 sd) of the start value per VT type: the posterior
    /// of a measured type, the prior of its class for an unmeasured one, 0
    /// for the reference (Vitzh) and in tables without `prior_tau`.
    pub sds: [f64; VT_SLOTS],
}

/// W865: a measured value shrunk to the mean of its class (normal prior,
/// normal measurement): prior mean `mu`, prior variance `prior_var` (the
/// spread of the types around their class plus the uncertainty of the class
/// mean), measured value `x` with uncertainty `sd`. Returns (posterior mean,
/// posterior sd); `sd` = 0 keeps the measurement (the reference).
pub fn shrink(mu: f64, prior_var: f64, x: f64, sd: f64) -> (f64, f64) {
    if sd <= 0.0 {
        return (x, 0.0);
    }
    let v = sd * sd;
    let w = prior_var / (prior_var + v);
    (mu + w * (x - mu), (prior_var * v / (prior_var + v)).sqrt())
}

impl VtCombatConfig {
    /// Step rate of a VT type (W865): `rate` x sd / `rate_sd_ref`, at most
    /// [`RATE_MAX`]; uncertain types follow faster, the reference (sd 0) not
    /// at all. Without `rate_sd_ref` every type moves by `rate`.
    pub fn rate_of(&self, vt_type: u16) -> f64 {
        match self.rate_sd_ref {
            Some(r) => (self.rate * self.sds.get(usize::from(vt_type)).copied().unwrap_or(0.0) / r).min(RATE_MAX),
            None => self.rate,
        }
    }

    /// Parse the section: `version`, `rate`, `max_drift`, one start value per
    /// class (`gen1`, `gen2_weak`, `gen2_strong`, `gen3`, `jar_n`,
    /// `jar_claim`, `prize`) and optional `types = [[type, value], ...]` for
    /// single types. Optional `turn_drift` (0..[`MAX_DRIFT_MAX`], default
    /// [`TURN_DRIFT_DEFAULT`]): the bound per turn ([`bound_turn`]).
    ///
    /// W865 (measured values, W853), all optional: `prior_tau` (spread of the
    /// types around their class), `<class>_sd` (uncertainty of the class
    /// value, default 0), `measured = [[type, value, sd], ...]` (needs
    /// `prior_tau`; each type shrunk to its class value with [`shrink`],
    /// prior variance `prior_tau`^2 + `<class>_sd`^2), `cap` (bound of every
    /// start and tracked value) and `rate_sd_ref` (needs `prior_tau`: the
    /// step rate per type, [`Self::rate_of`]). The class value is the prior
    /// mean of the class; an unmeasured type keeps it with the prior sd.
    pub fn parse(t: &toml::Table) -> Result<Self, String> {
        let get_num = |k: &str| -> Result<Option<f64>, String> {
            let Some(v) = t.get(k) else { return Ok(None) };
            let x = v.as_float().or_else(|| v.as_integer().map(|i| i as f64)).ok_or_else(|| format!("vt_combat.{k} is not a number"))?;
            if x.is_finite() { Ok(Some(x)) } else { Err(format!("vt_combat.{k} must be finite")) }
        };
        let num = |k: &str| -> Result<f64, String> { get_num(k)?.ok_or_else(|| format!("vt_combat.{k} missing")) };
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
        let turn_drift = get_num("turn_drift")?.unwrap_or(TURN_DRIFT_DEFAULT);
        if !(0.0..=MAX_DRIFT_MAX).contains(&turn_drift) {
            return Err(format!("vt_combat.turn_drift must be in 0..{MAX_DRIFT_MAX}"));
        }
        let class_value = |c: VtClass| -> Result<f64, String> {
            let x = num(c.as_db())?;
            if x.abs() > VALUE_MAX { Err(format!("vt_combat.{} must be within +-{VALUE_MAX}", c.as_db())) } else { Ok(x) }
        };
        let class_sd = |c: VtClass| -> Result<f64, String> {
            let k = format!("{}_sd", c.as_db());
            match get_num(&k)? {
                Some(x) if !(0.0..=VALUE_MAX).contains(&x) => Err(format!("vt_combat.{k} must be in 0..{VALUE_MAX}")),
                x => Ok(x.unwrap_or(0.0)),
            }
        };
        let positive = |k: &str| -> Result<Option<f64>, String> {
            match get_num(k)? {
                Some(x) if !(x > 0.0 && x <= VALUE_MAX) => Err(format!("vt_combat.{k} must be in 0..{VALUE_MAX} and above 0")),
                x => Ok(x),
            }
        };
        let prior_tau = positive("prior_tau")?;
        let rate_sd_ref = positive("rate_sd_ref")?;
        if rate_sd_ref.is_some() && prior_tau.is_none() {
            return Err("vt_combat.rate_sd_ref needs prior_tau".into());
        }
        let cap = positive("cap")?.unwrap_or(VALUE_MAX);
        let row_num = |v: &toml::Value| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)).filter(|x| x.is_finite());
        let row_type = |v: &toml::Value, what: &str| -> Result<u16, String> {
            v.as_integer()
                .and_then(|x| u16::try_from(x).ok())
                .filter(|&x| vt_class(x).is_some())
                .ok_or_else(|| format!("vt_combat.{what}: unknown VT type"))
        };
        let mut seeds = [0.0; VT_SLOTS];
        let mut sds = [0.0; VT_SLOTS];
        // Prior variance per type (W865): prior_tau^2 + class sd^2.
        let mut prior_var = [0.0; VT_SLOTS];
        for t in 0..VT_SLOTS {
            if let Some(c) = vt_class(t as u16) {
                seeds[t] = class_value(c)?;
                let csd = class_sd(c)?;
                if let Some(tau) = prior_tau {
                    prior_var[t] = tau * tau + csd * csd;
                    sds[t] = prior_var[t].sqrt();
                }
            }
        }
        let mut set = [false; VT_SLOTS];
        if let Some(types) = t.get("types") {
            for row in types.as_array().ok_or("vt_combat.types is not a list")? {
                let r = row.as_array().filter(|r| r.len() == 2).ok_or("vt_combat.types: a row is not [type, value]")?;
                let ty = usize::from(row_type(&r[0], "types")?);
                let x = row_num(&r[1]).filter(|x| x.abs() <= VALUE_MAX);
                seeds[ty] = x.ok_or_else(|| format!("vt_combat.types: value is not a number within +-{VALUE_MAX}"))?;
                set[ty] = true;
            }
        }
        if let Some(measured) = t.get("measured") {
            if prior_tau.is_none() {
                return Err("vt_combat.measured needs prior_tau".into());
            }
            for row in measured.as_array().ok_or("vt_combat.measured is not a list")? {
                let r = row.as_array().filter(|r| r.len() == 3).ok_or("vt_combat.measured: a row is not [type, value, sd]")?;
                let ty = usize::from(row_type(&r[0], "measured")?);
                if set[ty] {
                    return Err(format!("vt_combat.measured: type {ty} named twice"));
                }
                let x = row_num(&r[1])
                    .filter(|x| x.abs() <= VALUE_MAX)
                    .ok_or_else(|| format!("vt_combat.measured: value is not a number within +-{VALUE_MAX}"))?;
                let sd = row_num(&r[2])
                    .filter(|x| (0.0..=VALUE_MAX).contains(x))
                    .ok_or_else(|| format!("vt_combat.measured: sd is not a number in 0..{VALUE_MAX}"))?;
                (seeds[ty], sds[ty]) = shrink(seeds[ty], prior_var[ty], x, sd);
                set[ty] = true;
            }
        }
        for s in &mut seeds {
            *s = s.clamp(-cap, cap);
        }
        Ok(Self { version, rate, rate_sd_ref, max_drift, turn_drift, cap, seeds, sds })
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
/// a type on both sides gets both shares. W865: the rate is the type's
/// ([`VtCombatConfig::rate_of`], by the uncertainty of its start value). The
/// result stays within `max_drift` of the start value and within +-`cap`.
/// One step per type of the battle, sorted by type.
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
        let per_member = (outcome.score(i) - expected) / n;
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
            let lo = (seed - cfg.max_drift).max(-cfg.cap);
            let hi = (seed + cfg.max_drift).min(cfg.cap);
            let after = (before + cfg.rate_of(t) * d).clamp(lo, hi);
            VtStep { vt_type: t, before, after }
        })
        .collect()
}

/// The turn that holds `t` under the Steelbound rules: from the turn change
/// (Monday 06:00 UTC) at or before `t` to the next one. The core serves every
/// campaign of the instance and does not know a campaign's short test turns
/// (`turn_minutes`); there the window stays the calendar turn (stricter).
pub fn turn_window(t: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let end = super::takt::next_change_after(t);
    (end - chrono::Duration::days(7), end)
}

/// The second barrier (security review 13.12.2026, M1), pure: no step ends
/// more than `turn_drift` away from `turn_base`, the value of its type at the
/// first tracked battle of the turn ([`load_turn_base`]). A value that is
/// already outside that band (a late battle of an earlier turn) is never
/// pushed further out; it may only move back towards the band.
pub fn bound_turn(cfg: &VtCombatConfig, turn_base: &CombatValues, steps: Vec<VtStep>) -> Vec<VtStep> {
    steps
        .into_iter()
        .map(|s| {
            let base = turn_base.get(s.vt_type);
            let lo = (base - cfg.turn_drift).min(s.before);
            let hi = (base + cfg.turn_drift).max(s.before);
            VtStep { after: s.after.clamp(lo, hi), ..s }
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

/// The base of the per-turn bound for a battle fought at `fought_at` (on a
/// core connection, under the Elo lock): per type the value before its first
/// tracked battle of that turn ([`turn_window`], in the order the battles
/// were applied), else the value in use (`current`). Read from
/// `core.vt_rating_event`, so it needs no table of its own and is the same
/// whatever process applies the battle.
pub async fn load_turn_base(
    core: &mut PgConnection,
    cfg: &VtCombatConfig,
    current: &CombatValues,
    fought_at: DateTime<Utc>,
) -> Result<CombatValues, sqlx::Error> {
    let (from, to) = turn_window(fought_at);
    let rows: Vec<(i16, f64)> = sqlx::query_as(
        "SELECT DISTINCT ON (vt_type) vt_type, rating_before FROM vt_rating_event
         WHERE seed_version = $1 AND fought_at >= $2 AND fought_at < $3
         ORDER BY vt_type, vt_rating_event_id",
    )
    .bind(&cfg.version)
    .bind(from)
    .bind(to)
    .fetch_all(&mut *core)
    .await?;
    let mut base = current.clone();
    for (t, r) in rows {
        if let Some(slot) = usize::try_from(t).ok().and_then(|t| base.values.get_mut(t)) {
            *slot = r;
        }
    }
    Ok(base)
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
