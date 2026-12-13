// SPDX-License-Identifier: AGPL-3.0-only
//! Public export schema 2 (W822, K21): the war map (open war, KONZEPT
//! section 11.5) as static JSON.
//!
//! `--public-export` (`public::run`) calls [`run`] after the schema 1 file:
//!
//! ```text
//! <out_dir>/<campaign>/war/index.json                            list of the wars
//! <out_dir>/<campaign>/war/<n>/war.json                          war n, rewritten while it runs
//! <out_dir>/<campaign>/war/rounds/season-<s>-round-<r>.json      a finished round, written once
//! ```
//!
//! The layout is described in `docs/SCHEMA2.md`; the examples in
//! `testdata/schema2/` come from [`build_war`], [`build_index`] and
//! [`build_round`] (tests `meta_export_example_*`). Privacy rules as in
//! schema 1 (`public.rs`): display names or placeholders only, hidden players
//! left out.

use super::meta_map::{
    Change, MetaMap, Owner, SIDES, apply_rank, play_turn, possible_in_turn, rank_by, regions_per_side, turn_options,
};
use super::meta_store::{DecidedTurn, LiveTurn, WarRow, alive_of};
use super::public::{self, Placeholders, PublicConfig, TURNS_PER_ROUND};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Version of the layout.
pub const SCHEMA: u32 = 2;
/// Hard size limit of every file (the same as schema 1).
pub const MAX_BYTES: usize = public::MAX_BYTES;
/// Most VTs per side in `vt_mix`.
pub const VT_MIX: usize = 12;

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn side(i: usize) -> &'static str {
    SIDES[i]
}

fn owner(o: Owner) -> Value {
    o.map_or(Value::Null, |s| Value::from(side(s)))
}

fn owners_json(map: &MetaMap, owners: &[Owner]) -> Value {
    Value::Object(map.regions.iter().zip(owners).map(|(r, &o)| (r.id.clone(), owner(o))).collect())
}

fn change_json(map: &MetaMap, c: &Option<Change>) -> Value {
    match c {
        None => Value::Null,
        Some(c) => json!({"region": map.regions[c.region].id, "from": owner(c.from), "to": side(c.to), "hq": c.hq}),
    }
}

fn placement_json(rank: &[usize]) -> Value {
    rank.iter().map(|&s| side(s)).collect()
}

/// Per side in the order of the sides: `[hsd, prf, rb]`.
fn trio<T: Into<Value> + Copy>(v: [T; 3]) -> Value {
    Value::Array(v.iter().map(|&x| x.into()).collect())
}

/// The map: regions in the fixed order with name, HQ, start owner, neighbours, lore.
pub fn map_json(map: &MetaMap) -> Value {
    json!({
        "id": map.id,
        "name": map.name,
        "regions": map.regions.iter().map(|r| json!({
            "id": r.id,
            "name": r.name,
            "hq": r.hq.map(side),
            "start": owner(r.start),
            "neighbours": r.neighbours.iter().map(|&n| map.regions[n].id.clone()).collect::<Vec<_>>(),
            "missions": r.missions,
            "lore": r.lore,
        })).collect::<Vec<_>>(),
    })
}

/// Ownership after each decided turn of one war, starting from the map's start.
pub fn owners_after_turns(map: &MetaMap, turns: &[DecidedTurn]) -> Vec<Vec<Owner>> {
    let mut o = map.start_owners();
    turns
        .iter()
        .map(|t| {
            if let Some(c) = t.change {
                o[c.region] = Some(c.to);
            }
            o.clone()
        })
        .collect()
}

/// What happened in a turn, in one word.
fn event(t: &DecidedTurn) -> &'static str {
    match t.change {
        None => "no_change",
        Some(_) if t.war_won => "war_won",
        Some(c) if c.hq => "hq_fallen",
        Some(c) if c.from.is_none() => "neutral_taken",
        Some(_) => "region_taken",
    }
}

/// A pilot of the war leaderboard (sums over the war's decided turns).
#[derive(Debug, Clone)]
pub struct WarPilot {
    pub player: Uuid,
    pub name: Option<String>,
    pub side: Option<String>,
    pub points: i64,
    pub kills: i64,
    pub deaths: i64,
    pub wins: i64,
    pub sorties: i64,
}

/// Everything `war.json` needs besides the decided turns.
#[derive(Debug, Clone, Default)]
pub struct WarStats {
    pub pilots: Vec<WarPilot>,
    /// (side, VT name, battles).
    pub vts: Vec<(String, String, i64)>,
    pub battles: i64,
}

/// Header shared by the files.
pub struct Header<'a> {
    pub campaign: &'a str,
    pub name: &'a str,
    pub side_names: &'a [String; 3],
    pub now: DateTime<Utc>,
}

fn head(h: &Header, kind: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("schema".into(), SCHEMA.into());
    m.insert("kind".into(), kind.into());
    m.insert("generated_at".into(), ts(h.now).into());
    m.insert("campaign".into(), json!({"id": h.campaign, "name": h.name}));
    m
}

/// War pilots under their shown names in the order of the war leaderboards:
/// points, then kills, then the name.
fn ranked<'a>(pilots: &'a [WarPilot], names: &Placeholders) -> Vec<(String, &'a WarPilot)> {
    let shown = |p: &WarPilot| public::clean_name(p.name.as_deref()).unwrap_or_else(|| names.label(&p.player));
    let mut rows: Vec<(String, &WarPilot)> = pilots.iter().map(|p| (shown(p), p)).collect();
    rows.sort_by(|a, b| b.1.points.cmp(&a.1.points).then(b.1.kills.cmp(&a.1.kills)).then(a.0.cmp(&b.0)));
    rows
}

/// One board: all pilots (`None`) or those of one side, at most `size`.
fn board_rows<'r, 'a>(
    rows: &'r [(String, &'a WarPilot)],
    filter: Option<&'r str>,
    size: usize,
) -> impl Iterator<Item = &'r (String, &'a WarPilot)> {
    rows.iter().filter(move |(_, p)| filter.is_none_or(|f| p.side.as_deref() == Some(f))).take(size)
}

/// W875: the players a war's leaderboards name (overall and per side, the
/// same selection as `war.json`). Their profiles stay after a round change,
/// so the names in the Hall of Fame keep their links.
pub fn board_players(pilots: &[WarPilot], names: &Placeholders, size: usize) -> Vec<(Uuid, usize)> {
    let rows = ranked(pilots, names);
    let mut out: std::collections::HashMap<Uuid, usize> = Default::default();
    for filter in std::iter::once(None).chain(SIDES.iter().map(|s| Some(*s))) {
        for (i, (_, p)) in board_rows(&rows, filter, size).enumerate() {
            let best = out.entry(p.player).or_insert(i + 1);
            *best = (*best).min(i + 1);
        }
    }
    let mut v: Vec<(Uuid, usize)> = out.into_iter().collect();
    v.sort();
    v
}

fn leaderboards(stats: &WarStats, names: &Placeholders, size: usize) -> Value {
    let rows = ranked(&stats.pilots, names);
    let board = |filter: Option<&str>| -> Vec<Value> {
        board_rows(&rows, filter, size)
            .enumerate()
            .map(|(i, (n, p))| {
                json!({
                    "rank": i + 1,
                    "pilot": n,
                    "side": p.side.as_deref().filter(|f| SIDES.contains(f)),
                    "points": p.points,
                    "kills": p.kills,
                    "deaths": p.deaths,
                    "wins": p.wins,
                    "sorties": p.sorties,
                })
            })
            .collect()
    };
    let mut m = Map::new();
    m.insert("overall".into(), Value::Array(board(None)));
    for s in SIDES {
        m.insert(s.into(), Value::Array(board(Some(s))));
    }
    Value::Object(m)
}

/// `{side: [{"vt", "battles"}]}`, most driven first, then by name; at most `VT_MIX`.
pub fn vt_mix(vts: &[(String, String, i64)]) -> Value {
    let mut m = Map::new();
    for s in SIDES {
        let mut list: Vec<(&str, i64)> = vts.iter().filter(|(f, _, _)| f == s).map(|(_, n, k)| (n.as_str(), *k)).collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        m.insert(s.into(), list.into_iter().take(VT_MIX).map(|(n, k)| json!({"vt": n, "battles": k})).collect());
    }
    Value::Object(m)
}

/// Name of the archive of a round of the meta map.
pub fn round_file_name(season: i16, round: i16) -> String {
    format!("season-{season}-round-{round}.json")
}

/// One turn of the chronicle (compact: per side as `[hsd, prf, rb]`).
fn chronicle_entry(map: &MetaMap, t: &DecidedTurn) -> Value {
    json!({
        "week": t.week,
        "round": t.round,
        "turn": t.turn,
        "placement": placement_json(&t.rank),
        "won": trio(t.score.quotas.map(|q| q.won)),
        "possible": trio(t.score.quotas.map(|q| q.possible)),
        "event": event(t),
        "change": change_json(map, &t.change),
    })
}

/// Rounds as sections of the chronicle: (season, round, first week, last week).
fn round_sections(turns: &[DecidedTurn]) -> Vec<(i16, i16, i32, i32)> {
    let mut out: Vec<(i16, i16, i32, i32)> = Vec::new();
    for t in turns {
        match out.last_mut() {
            Some(s) if (s.0, s.1) == (t.season, t.round) => s.3 = t.week,
            _ => out.push((t.season, t.round, t.week, t.week)),
        }
    }
    out
}

/// The live state: the running turn as it stands, and every placement it can still end with.
fn live_json(map: &MetaMap, owners: &[Owner], alive: [bool; 3], l: &LiveTurn) -> Value {
    let out = play_turn(map, owners, alive, &l.score);
    let compared: Vec<usize> = (0..3).filter(|&s| alive[s] && possible_in_turn(s, l.turn) > 0).collect();
    let options: Vec<Value> = turn_options(map, owners, &compared)
        .into_iter()
        .map(|(p, c)| {
            let o = apply_rank(map, owners, p.clone());
            json!({"placement": placement_json(&p), "change": change_json(map, &c), "war_won": o.war_won.map(side)})
        })
        .collect();
    json!({
        "week": l.week,
        "round": l.round,
        "turn": l.turn,
        "ends_at": ts(l.ends_at),
        "placement": placement_json(&out.rank),
        "won": trio(l.score.quotas.map(|q| q.won)),
        "possible": trio(l.score.quotas.map(|q| q.possible)),
        "points": trio(l.score.points),
        "change": change_json(map, &out.change),
        "war_won": out.war_won.map(side),
        "owners": owners_json(map, &out.owners_after),
        "options": options,
    })
}

/// Build `war.json` of war `war` with its decided turns and, while it runs,
/// the live turn.
#[allow(clippy::too_many_arguments)]
pub fn build_war(
    h: &Header,
    map: &MetaMap,
    war: &WarRow,
    turns: &[DecidedTurn],
    live: Option<&LiveTurn>,
    stats: &WarStats,
    names: &mut Placeholders,
    leaderboard_size: usize,
) -> Value {
    // Placeholder numbers for every pilot first (the order of calls does not matter).
    names.assign(&stats.pilots.iter().map(|p| p.player).collect::<Vec<_>>());
    let after = owners_after_turns(map, turns);
    let owners = after.last().cloned().unwrap_or_else(|| map.start_owners());
    let ended = war.winner.is_some();
    let live = live.filter(|l| !ended && l.war == war.war);
    let alive = alive_of(turns);
    let regions = regions_per_side(&owners);
    let out_week = |s: usize| turns.iter().find(|t| t.change.is_some_and(|c| c.hq && c.from == Some(s))).map(|t| t.week);
    let sides: Vec<Value> = (0..3)
        .map(|s| {
            json!({
                "id": side(s),
                "name": h.side_names[s],
                "regions": regions[s],
                "hq": owners[map.hq_of(s)] == Some(s),
                "in_war": alive[s],
                "out_week": out_week(s),
                "turn_wins": turns.iter().filter(|t| t.change.is_some_and(|c| c.to == s)).count(),
            })
        })
        .collect();
    // Order of the sides on the map now: regions, then turns won, then the order of the sides.
    let keys = [0, 1, 2].map(|s| (regions[s], turns.iter().filter(|t| t.change.is_some_and(|c| c.to == s)).count()));
    let order = rank_by(&[0, 1, 2], &keys, |a, b| a.cmp(b));
    let sections: Vec<Value> = round_sections(turns)
        .into_iter()
        .map(|(s, r, a, b)| json!({"season": s, "round": r, "first_week": a, "last_week": b,
            "archive": format!("rounds/{}", round_file_name(s, r))}))
        .collect();
    let first = turns.first();
    let mut m = head(h, "war");
    m.insert(
        "war".into(),
        json!({
            "number": war.war,
            "status": if ended { "ended" } else { "running" },
            "started_at": ts(war.started_at),
            "ended_at": war.ended_at.map(ts),
            "winner": war.winner.map(side),
            "weeks": turns.len(),
            "first": first.map(|t| json!({"season": t.season, "round": t.round, "turn": t.turn})),
            "current": live.map(|l| json!({"week": l.week, "round": l.round, "turn": l.turn})),
        }),
    );
    m.insert("sides".into(), Value::Array(sides));
    m.insert("order".into(), placement_json(&order));
    m.insert("map".into(), map_json(map));
    m.insert("owners".into(), owners_json(map, &owners));
    m.insert("live".into(), live.map_or(Value::Null, |l| live_json(map, &owners, alive, l)));
    m.insert("rounds".into(), Value::Array(sections));
    m.insert("chronicle".into(), turns.iter().map(|t| chronicle_entry(map, t)).collect());
    m.insert("leaderboards".into(), leaderboards(stats, &*names, leaderboard_size));
    m.insert("vt_mix".into(), vt_mix(&stats.vts));
    m.insert("totals".into(), json!({"battles": stats.battles, "pilots": stats.pilots.len()}));
    Value::Object(m)
}

/// Sector wins per side and turn from schema 1 `sectors` (strict leader).
fn sector_wins_by_turn(doc: &Value) -> Vec<[i64; 3]> {
    let mut out = vec![[0i64; 3]; TURNS_PER_ROUND as usize];
    for s in doc["sectors"].as_array().into_iter().flatten() {
        let (Some(t), Some(l)) = (s["turn"].as_i64(), s["leader"].as_str()) else { continue };
        if let (Some(row), Some(i)) = (out.get_mut((t - 1) as usize), SIDES.iter().position(|x| *x == l)) {
            row[i] += 1;
        }
    }
    out
}

/// Build the archive of a finished round of the meta map from its decided
/// turns (with the ownership before and after each) and the schema 1
/// document of that round (`public::build_for_archive` on a snapshot of the round;
/// `Value::Null` when the campaign data of the round is gone, e.g. after a
/// season reset).
pub fn build_round(
    h: &Header,
    map: &MetaMap,
    season: i16,
    round: i16,
    turns: &[(DecidedTurn, Vec<Owner>, Vec<Owner>)],
    doc: &Value,
    vts: &[(String, String, i64)],
) -> Value {
    let wins = sector_wins_by_turn(doc);
    let turn_docs = doc["turns"].as_array().cloned().unwrap_or_default();
    let turns_json: Vec<Value> = (1..=TURNS_PER_ROUND)
        .map(|t| {
            let td = turn_docs.iter().find(|x| x["turn"].as_i64() == Some(i64::from(t))).cloned().unwrap_or(Value::Null);
            let meta = turns.iter().find(|(d, _, _)| d.turn == t);
            json!({
                "turn": t,
                "sector_wins": trio(wins[(t - 1) as usize]),
                "battles": td["battles"].as_i64().unwrap_or(0),
                "war_points": td.get("war_points").cloned().unwrap_or(json!({"hsd": 0, "prf": 0, "rb": 0})),
                "pilot": td.get("pilot").cloned().unwrap_or(Value::Null).as_object().map(|p| {
                    json!({"pilot": p.get("pilot"), "side": p.get("side"), "points": p.get("points"), "kills": p.get("kills")})
                }),
                "meta": meta.map(|(d, before, after)| json!({
                    "war": d.war,
                    "week": d.week,
                    "decided_at": ts(d.decided_at),
                    "placement": placement_json(&d.rank),
                    "won": trio(d.score.quotas.map(|q| q.won)),
                    "possible": trio(d.score.quotas.map(|q| q.possible)),
                    "points": trio(d.score.points),
                    "event": event(d),
                    "change": change_json(map, &d.change),
                    "owners_before": owners_json(map, before),
                    "owners_after": owners_json(map, after),
                })),
            })
        })
        .collect();
    let sectors: Vec<Value> = doc["sectors"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let mut o = Map::new();
            for k in ["index", "turn", "slot", "name", "played", "points", "share", "leader", "battles"] {
                o.insert(k.into(), s.get(k).cloned().unwrap_or(Value::Null));
            }
            Value::Object(o)
        })
        .collect();
    let mut m = head(h, "round");
    m.insert("season".into(), season.into());
    m.insert("round".into(), round.into());
    m.insert("wars".into(), {
        let mut w: Vec<i32> = turns.iter().map(|(d, _, _)| d.war).collect();
        w.dedup();
        w.into()
    });
    m.insert("turns".into(), Value::Array(turns_json));
    m.insert("sectors".into(), Value::Array(sectors));
    m.insert("leaderboards".into(), doc.get("leaderboards").cloned().unwrap_or(Value::Null));
    m.insert("vt_mix".into(), vt_mix(vts));
    m.insert("matches".into(), doc.get("matches").cloned().unwrap_or(json!([])));
    m.insert(
        "totals".into(),
        json!({
            "battles": doc["totals"]["battles_round"].as_i64().unwrap_or(0),
            "pilots": doc["totals"]["ranked_pilots"].as_i64().unwrap_or(0),
        }),
    );
    Value::Object(m)
}

/// `war/index.json`: every war with its result, the running one marked.
pub fn build_index(h: &Header, wars: &[(WarRow, Vec<DecidedTurn>)]) -> Value {
    let list: Vec<Value> = wars
        .iter()
        .map(|(w, turns)| {
            json!({
                "war": w.war,
                "status": if w.winner.is_some() { "ended" } else { "running" },
                "started_at": ts(w.started_at),
                "ended_at": w.ended_at.map(ts),
                "weeks": turns.len(),
                "winner": w.winner.map(side),
                "path": format!("{}/war.json", w.war),
            })
        })
        .collect();
    let current = wars.iter().rev().find(|(w, _)| w.winner.is_none()).or(wars.last()).map(|(w, _)| w.war);
    let mut m = head(h, "war_index");
    m.insert("current".into(), current.into());
    m.insert("wars".into(), Value::Array(list));
    Value::Object(m)
}

/// Serialize with the size limit.
pub fn render(doc: &Value) -> Result<Vec<u8>, String> {
    let mut out = serde_json::to_vec(doc).map_err(|e| e.to_string())?;
    out.push(b'\n');
    if out.len() > MAX_BYTES {
        return Err(format!("schema 2 document too large ({} bytes, limit {MAX_BYTES})", out.len()));
    }
    Ok(out)
}

/// Render a round archive; the oldest matches give way when it is too large.
pub fn render_round(doc: &mut Value) -> Result<Vec<u8>, String> {
    public::fit_matches(doc, public::MATCH_FIT_BYTES);
    render(doc)
}

/// `<out_dir>/<campaign>/war`.
pub fn war_dir(cfg: &PublicConfig) -> PathBuf {
    cfg.out_dir.join(&cfg.campaign).join("war")
}

/// Write an archive file once: an existing file is never touched (immutable).
/// Returns true when it was written now.
pub fn write_once(path: &Path, data: &[u8]) -> std::io::Result<bool> {
    if path.try_exists()? {
        return Ok(false);
    }
    public::write_atomic(path, data)?;
    Ok(true)
}

/// Counters of one export run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExportStats {
    pub wars: usize,
    pub archives_written: usize,
    pub war_bytes: usize,
}

/// The schema 2 part of `--public-export`. Without a war nothing is written.
pub async fn run(
    pool: &PgPool,
    cfg: &PublicConfig,
    names: &mut Placeholders,
    now: DateTime<Utc>,
) -> Result<ExportStats, Box<dyn std::error::Error>> {
    let period = super::meta_store::current_period(pool).await?;
    export(pool, cfg, names, now, period).await
}

/// A round of the meta map is finished when its turn 8 is decided or a later
/// round has a decided turn.
fn finished_rounds(all: &[DecidedTurn]) -> Vec<(i16, i16)> {
    let mut rounds: Vec<(i16, i16)> = all.iter().map(|t| (t.season, t.round)).collect();
    rounds.dedup();
    let last = rounds.last().copied();
    rounds
        .into_iter()
        .filter(|&k| Some(k) != last || all.iter().any(|t| (t.season, t.round) == k && t.turn == TURNS_PER_ROUND))
        .collect()
}

/// Export at the campaign period `period` (round, turn, end of the turn).
pub async fn export(
    pool: &PgPool,
    cfg: &PublicConfig,
    names: &mut Placeholders,
    now: DateTime<Utc>,
    period: (i16, i16, DateTime<Utc>),
) -> Result<ExportStats, Box<dyn std::error::Error>> {
    use super::meta_store;
    let map = MetaMap::hai_shi_dao();
    let wars = meta_store::wars(pool).await?;
    let mut stats = ExportStats::default();
    if wars.is_empty() {
        return Ok(stats);
    }
    let h = Header { campaign: &cfg.campaign, name: &cfg.name, side_names: &cfg.side_names, now };
    let dir = war_dir(cfg);
    let live = meta_store::live_turn(pool, period, cfg.map_base).await?;
    let vt_names = meta_store::vt_names(pool).await?;
    let all = meta_store::all_turns(pool).await?;

    // Ownership before and after every decided turn (per war, from its start).
    let mut before_after: Vec<(Vec<Owner>, Vec<Owner>)> = Vec::with_capacity(all.len());
    let mut owners_by_war: std::collections::HashMap<i32, Vec<Owner>> = Default::default();
    for t in &all {
        let o = owners_by_war.entry(t.war).or_insert_with(|| map.start_owners());
        let before = o.clone();
        if let Some(c) = t.change {
            o[c.region] = Some(c.to);
        }
        before_after.push((before, o.clone()));
    }
    // Archives of finished rounds that have none yet; an existing one is never touched.
    let current_season = all.last().map(|t| t.season);
    for (season, round) in finished_rounds(&all) {
        let path = dir.join("rounds").join(round_file_name(season, round));
        if path.try_exists()? {
            continue;
        }
        let turns: Vec<(DecidedTurn, Vec<Owner>, Vec<Owner>)> = all
            .iter()
            .zip(&before_after)
            .filter(|(t, _)| (t.season, t.round) == (season, round))
            .map(|(t, (b, a))| (t.clone(), b.clone(), a.clone()))
            .collect();
        // The campaign data of the round exists only in the season it was played in.
        let (doc, vts) = if Some(season) == current_season {
            let mut snap = public::collect(pool, cfg, Some(round)).await?;
            // The whole round is over: every turn closed.
            snap.period.round = round;
            snap.period.turn = TURNS_PER_ROUND + 1;
            let doc = public::build_for_archive(cfg, &snap, names);
            let vts: Vec<(String, String, i64)> =
                snap.side_vts.iter().map(|(f, t, n)| (f.clone(), public::vt_display_name(&snap.vt_names, *t), *n)).collect();
            (doc, vts)
        } else {
            (Value::Null, Vec::new())
        };
        let mut doc = build_round(&h, map, season, round, &turns, &doc, &vts);
        let bytes = render_round(&mut doc)?;
        if write_once(&path, &bytes)? {
            stats.archives_written += 1;
        }
    }

    let mut listed = Vec::new();
    for w in &wars {
        let turns: Vec<DecidedTurn> = all.iter().filter(|t| t.war == w.war).cloned().collect();
        let path = dir.join(w.war.to_string()).join("war.json");
        let ended_file = || {
            std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| {
                v["war"]["status"] == "ended" && v["chronicle"].as_array().map(Vec::len) == Some(turns.len())
            })
        };
        if !(w.winner.is_some() && ended_file()) {
            // An ended war is written one last time, then it does not change any more.
            let st = meta_store::war_stats(pool, w.war, &vt_names).await?;
            let doc = build_war(&h, map, w, &turns, live.as_ref(), &st, names, cfg.leaderboard_size);
            let bytes = render(&doc)?;
            public::write_atomic(&path, &bytes)?;
            stats.war_bytes = stats.war_bytes.max(bytes.len());
        }
        listed.push((w.clone(), turns));
    }
    stats.wars = listed.len();
    let bytes = render(&build_index(&h, &listed))?;
    public::write_atomic(&dir.join("index.json"), &bytes)?;
    Ok(stats)
}
