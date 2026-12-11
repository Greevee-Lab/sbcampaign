// SPDX-License-Identifier: AGPL-3.0-only
//! Public export schema 2 (W822, K21): the season war map as static JSON.
//!
//! `--public-export` (`public::run`) calls [`run`] after the schema 1 file:
//!
//! ```text
//! <out_dir>/<campaign>/seasons/index.json          list of the seasons
//! <out_dir>/<campaign>/seasons/<n>/season.json     the season, rewritten every time
//! <out_dir>/<campaign>/seasons/<n>/round-<k>.json  a decided round, written once
//! ```
//!
//! The layout is described in `docs/SCHEMA2.md`; the example
//! `testdata/schema2/season.json` comes from [`build_season`] (test
//! `meta_export_example_matches_testdata`). Privacy rules as in schema 1
//! (`public.rs`): display names or placeholders only, hidden players left out.

use super::meta_map::{
    Change, MetaMap, Owner, Quota, ROUNDS_PER_SEASON, RoundOutcome, SIDES, finale_options, play_round, possible,
    season_standing,
};
use super::meta_store::{DecidedRound, LiveRound, SeasonRow};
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
    o.map_or(Value::Null, |s| json!(side(s)))
}

/// `{"won", "possible", "ratio"}`, ratio rounded to 4 places.
pub fn quota_json(q: &Quota) -> Value {
    json!({"won": q.won, "possible": q.possible, "ratio": (q.ratio() * 10_000.0).round() / 10_000.0})
}

fn quotas_json(q: &[Quota; 3]) -> Value {
    json!({"hsd": quota_json(&q[0]), "prf": quota_json(&q[1]), "rb": quota_json(&q[2])})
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

fn placement_json(rank: &[usize; 3]) -> Value {
    json!(rank.map(side))
}

fn per_side<T: Into<Value> + Copy>(v: [T; 3]) -> Value {
    json!({"hsd": v[0].into(), "prf": v[1].into(), "rb": v[2].into()})
}

/// The static map part (`map`).
pub fn map_json(map: &MetaMap) -> Value {
    let regions: Vec<Value> = map
        .regions
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "hq": r.hq.map(side),
                "start": owner(r.start),
                "neighbours": r.neighbours.iter().map(|&n| map.regions[n].id.clone()).collect::<Vec<_>>(),
                "missions": r.missions,
                "lore": r.lore,
            })
        })
        .collect();
    json!({"id": map.id, "name": map.name, "regions": regions})
}

/// Ownership after each decided round, starting from the map's start.
pub fn owners_after_rounds(map: &MetaMap, rounds: &[DecidedRound]) -> Vec<Vec<Owner>> {
    let mut o = map.start_owners();
    rounds
        .iter()
        .map(|r| {
            if let Some(c) = r.change {
                o[c.region] = Some(c.to);
            }
            o.clone()
        })
        .collect()
}

/// A pilot of the season leaderboard (sums over the season's rounds).
#[derive(Debug, Clone)]
pub struct SeasonPilot {
    pub player: Uuid,
    pub name: Option<String>,
    pub side: Option<String>,
    pub points: i64,
    pub kills: i64,
    pub deaths: i64,
    pub wins: i64,
    pub sorties: i64,
}

/// Everything `season.json` needs besides the meta rounds.
#[derive(Debug, Clone, Default)]
pub struct SeasonStats {
    pub pilots: Vec<SeasonPilot>,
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

fn leaderboards(stats: &SeasonStats, names: &Placeholders, size: usize) -> Value {
    let shown = |p: &SeasonPilot| public::clean_name(p.name.as_deref()).unwrap_or_else(|| names.label(&p.player));
    let mut rows: Vec<(String, &SeasonPilot)> = stats.pilots.iter().map(|p| (shown(p), p)).collect();
    rows.sort_by(|a, b| b.1.points.cmp(&a.1.points).then(b.1.kills.cmp(&a.1.kills)).then(a.0.cmp(&b.0)));
    let board = |filter: Option<&str>| -> Vec<Value> {
        rows.iter()
            .filter(|(_, p)| filter.is_none_or(|f| p.side.as_deref() == Some(f)))
            .take(size)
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

/// Season standing as `standing`, and the result once the season ended.
fn standing_json(map: &MetaMap, owners: &[Owner], quotas: &[[Quota; 3]], rounds: &[DecidedRound]) -> Value {
    let st = season_standing(owners, quotas);
    let mut sides = Map::new();
    for s in 0..3 {
        sides.insert(
            side(s).into(),
            json!({
                "regions": st.regions[s],
                "quota_sum": (st.quota_sum[s] as f64 / super::meta_map::QUOTA_UNITS as f64 * 10_000.0).round() / 10_000.0,
                "round_wins": rounds.iter().filter(|r| r.rank[0] == s).count(),
                "hq": owners[map.hq_of(s)] == Some(s),
            }),
        );
    }
    json!({"order": st.order.map(side), "decided_by": st.decided_by.as_str(), "sides": sides})
}

/// Whether the decided rounds end the season (round 5, or an HQ fell).
pub fn season_over(rounds: &[DecidedRound]) -> bool {
    rounds.iter().any(|r| r.round >= ROUNDS_PER_SEASON || r.change.is_some_and(|c| c.hq))
}

/// Build `season.json`.
pub fn build_season(
    h: &Header,
    map: &MetaMap,
    season: &SeasonRow,
    rounds: &[DecidedRound],
    live: Option<&LiveRound>,
    stats: &SeasonStats,
    names: &mut Placeholders,
    leaderboard_size: usize,
) -> Value {
    // Placeholder numbers for every pilot first (the order of calls does not matter).
    names.assign(&stats.pilots.iter().map(|p| p.player).collect::<Vec<_>>());
    let after = owners_after_rounds(map, rounds);
    let owners = after.last().cloned().unwrap_or_else(|| map.start_owners());
    let over = season_over(rounds);
    let live = live.filter(|_| !over);
    let mut quotas: Vec<[Quota; 3]> = rounds.iter().map(|r| r.quotas).collect();

    let rounds_json: Vec<Value> = rounds
        .iter()
        .zip(&after)
        .map(|(r, o)| {
            json!({
                "round": r.round,
                "campaign_round": r.campaign_round,
                "decided_at": ts(r.decided_at),
                "placement": placement_json(&r.rank),
                "quotas": quotas_json(&r.quotas),
                "change": change_json(map, &r.change),
                "owners": owners_json(map, o),
                "archive": round_file_name(r.round),
            })
        })
        .collect();

    let (live_json, projected) = match live {
        None => (Value::Null, owners.clone()),
        Some(l) => {
            let final_round = l.round == ROUNDS_PER_SEASON;
            let out: RoundOutcome = play_round(map, &owners, &l.quotas, final_round);
            quotas.push(l.quotas);
            let options: Vec<Value> = if final_round {
                finale_options(map, &owners, &quotas)
                    .into_iter()
                    .map(|(p, c, st)| {
                        json!({
                            "placement": placement_json(&p),
                            "change": change_json(map, &c),
                            "winner": side(st.order[0]),
                            "regions": per_side(st.regions.map(|n| n as u64)),
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let v = json!({
                "round": l.round,
                "campaign_round": l.campaign_round,
                "final": final_round,
                "turn": l.turn,
                "after_turn": l.after_turn,
                "placement": placement_json(&out.rank),
                "quotas": quotas_json(&l.quotas),
                "change": change_json(map, &out.change),
                "owners": owners_json(map, &out.owners_after),
                "options": options,
            });
            (v, out.owners_after)
        }
    };

    let mut chronicle: Vec<Value> = rounds
        .iter()
        .map(|r| match r.change {
            None => json!({"round": r.round, "event": "no_change", "side": side(r.rank[0])}),
            Some(c) if c.hq => json!({"round": r.round, "event": "hq_fallen", "side": side(c.to),
                "region": map.regions[c.region].id, "from": owner(c.from)}),
            Some(c) if c.from.is_none() => json!({"round": r.round, "event": "neutral_taken", "side": side(c.to),
                "region": map.regions[c.region].id}),
            Some(c) => json!({"round": r.round, "event": "region_taken", "side": side(c.to),
                "region": map.regions[c.region].id, "from": owner(c.from)}),
        })
        .collect();

    let result = if over {
        let st = season_standing(&owners, &quotas);
        let last = rounds.last().expect("over needs rounds");
        let fallen = rounds.iter().find_map(|r| r.change.filter(|c| c.hq));
        chronicle.push(json!({"round": last.round, "event": "season_won", "side": side(st.order[0]),
            "decided_by": st.decided_by.as_str()}));
        json!({
            "winner": side(st.order[0]),
            "decided_by": st.decided_by.as_str(),
            "regions": per_side(st.regions.map(|n| n as u64)),
            "quota_sum": per_side(st.quota_sum.map(|u| (u as f64 / super::meta_map::QUOTA_UNITS as f64 * 10_000.0).round() / 10_000.0)),
            "hq_fallen": fallen.map(|c| json!({"region": map.regions[c.region].id, "side": owner(c.from), "by": side(c.to)})),
            "ended_round": last.round,
        })
    } else {
        Value::Null
    };

    let current_round = if over { None } else { live.map(|l| l.round) };
    json!({
        "schema": SCHEMA,
        "kind": "season",
        "generated_at": ts(h.now),
        "campaign": {"id": h.campaign, "name": h.name},
        "season": {
            "number": season.season,
            "rounds": ROUNDS_PER_SEASON,
            "status": if over { "ended" } else { "running" },
            "current_round": current_round,
            "first_campaign_round": season.first_round,
            "started_at": ts(season.started_at),
            "ended_at": season.ended_at.map(ts),
        },
        "sides": (0..3).map(|i| json!({"id": side(i), "name": h.side_names[i]})).collect::<Vec<_>>(),
        "map": map_json(map),
        "owners": owners_json(map, &owners),
        "rounds": rounds_json,
        "live": live_json,
        "standing": standing_json(map, &projected, &quotas, rounds),
        "result": result,
        "chronicle": chronicle,
        "leaderboards": leaderboards(stats, &*names, leaderboard_size),
        "vt_mix": vt_mix(&stats.vts),
        "totals": {"battles": stats.battles, "pilots": stats.pilots.len()},
    })
}

pub fn round_file_name(round: i16) -> String {
    format!("round-{round}.json")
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

/// Build `round-<k>.json` from the decided round and the schema 1 document of
/// that round (`public::build_all` on a snapshot of the round).
pub fn build_round(
    h: &Header,
    map: &MetaMap,
    season: i32,
    round: &DecidedRound,
    owners_before: &[Owner],
    owners_after: &[Owner],
    doc: &Value,
    vts: &[(String, String, i64)],
) -> Value {
    let wins = sector_wins_by_turn(doc);
    let turn_docs = doc["turns"].as_array().cloned().unwrap_or_default();
    let turns: Vec<Value> = (1..=TURNS_PER_ROUND)
        .map(|t| {
            let td = turn_docs.iter().find(|x| x["turn"].as_i64() == Some(i64::from(t))).cloned().unwrap_or(Value::Null);
            let w = wins[(t - 1) as usize];
            let poss = [0, 1, 2].map(|s| i64::from(possible(s, t) - possible(s, t - 1)));
            json!({
                "turn": t,
                "sector_wins": per_side(w),
                "possible": per_side(poss),
                "battles": td["battles"].as_i64().unwrap_or(0),
                "war_points": td.get("war_points").cloned().unwrap_or(json!({"hsd": 0, "prf": 0, "rb": 0})),
                "pilot": td.get("pilot").cloned().unwrap_or(Value::Null).as_object().map(|p| {
                    json!({"pilot": p.get("pilot"), "side": p.get("side"), "points": p.get("points"), "kills": p.get("kills")})
                }),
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
    json!({
        "schema": SCHEMA,
        "kind": "round",
        "generated_at": ts(h.now),
        "campaign": {"id": h.campaign, "name": h.name},
        "season": season,
        "round": round.round,
        "campaign_round": round.campaign_round,
        "final": round.round == ROUNDS_PER_SEASON,
        "decided_at": ts(round.decided_at),
        "placement": placement_json(&round.rank),
        "quotas": quotas_json(&round.quotas),
        "change": change_json(map, &round.change),
        "owners_before": owners_json(map, owners_before),
        "owners_after": owners_json(map, owners_after),
        "turns": turns,
        "sectors": sectors,
        "leaderboards": doc.get("leaderboards").cloned().unwrap_or(Value::Null),
        "vt_mix": vt_mix(vts),
        "matches": doc.get("matches").cloned().unwrap_or(json!([])),
        "totals": {
            "battles": doc["totals"]["battles_round"].as_i64().unwrap_or(0),
            "pilots": doc["totals"]["ranked_pilots"].as_i64().unwrap_or(0),
        },
    })
}

/// `seasons/index.json`.
pub fn build_index(h: &Header, seasons: &[(SeasonRow, Vec<DecidedRound>)], current_round: Option<(i32, i16)>) -> Value {
    let map = MetaMap::hai_shi_dao();
    let list: Vec<Value> = seasons
        .iter()
        .map(|(s, rounds)| {
            let over = season_over(rounds);
            let winner = over.then(|| {
                let after = owners_after_rounds(map, rounds);
                let q: Vec<[Quota; 3]> = rounds.iter().map(|r| r.quotas).collect();
                side(season_standing(after.last().expect("rounds"), &q).order[0])
            });
            let round = if over {
                rounds.last().map(|r| r.round)
            } else {
                current_round.filter(|(n, _)| *n == s.season).map(|(_, r)| r).or(rounds.last().map(|r| r.round))
            };
            json!({
                "season": s.season,
                "status": if over { "ended" } else { "running" },
                "round": round,
                "winner": winner,
                "hq_fallen": rounds.iter().any(|r| r.change.is_some_and(|c| c.hq)),
                "path": format!("seasons/{}/season.json", s.season),
            })
        })
        .collect();
    let current = seasons
        .iter()
        .rev()
        .find(|(_, r)| !season_over(r))
        .or(seasons.last())
        .map(|(s, _)| s.season);
    json!({
        "schema": SCHEMA,
        "kind": "season_index",
        "generated_at": ts(h.now),
        "campaign": {"id": h.campaign, "name": h.name},
        "current": current,
        "seasons": list,
    })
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

/// `<out_dir>/<campaign>/seasons`.
pub fn seasons_dir(cfg: &PublicConfig) -> PathBuf {
    cfg.out_dir.join(&cfg.campaign).join("seasons")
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
    pub seasons: usize,
    pub archives_written: usize,
    pub season_bytes: usize,
}

/// The schema 2 part of `--public-export`. Without a meta season nothing is written.
pub async fn run(
    pool: &PgPool,
    cfg: &PublicConfig,
    names: &mut Placeholders,
    now: DateTime<Utc>,
) -> Result<ExportStats, Box<dyn std::error::Error>> {
    let period = super::meta_store::current_period(pool).await?;
    export(pool, cfg, names, now, period, None).await
}

/// Export at the campaign period `period` (campaign round, turn); `only`
/// limits it to one season (tests on a shared database).
pub async fn export(
    pool: &PgPool,
    cfg: &PublicConfig,
    names: &mut Placeholders,
    now: DateTime<Utc>,
    period: (i16, i16),
    only: Option<i32>,
) -> Result<ExportStats, Box<dyn std::error::Error>> {
    use super::meta_store;
    let map = MetaMap::hai_shi_dao();
    let seasons: Vec<SeasonRow> =
        meta_store::seasons(pool).await?.into_iter().filter(|s| only.is_none_or(|o| o == s.season)).collect();
    let mut stats = ExportStats::default();
    if seasons.is_empty() {
        return Ok(stats);
    }
    let h = Header { campaign: &cfg.campaign, name: &cfg.name, side_names: &cfg.side_names, now };
    let dir = seasons_dir(cfg);
    let live = meta_store::live_round(pool, period, cfg.map_base, only).await?;
    let vt_names = meta_store::vt_names(pool).await?;
    let mut all = Vec::new();
    for s in &seasons {
        let rounds = meta_store::decided_rounds(pool, s.season).await?;
        let sdir = dir.join(s.season.to_string());
        // Archives of decided rounds that have none yet; an existing one is never touched.
        let after = owners_after_rounds(map, &rounds);
        for (i, r) in rounds.iter().enumerate() {
            let path = sdir.join(round_file_name(r.round));
            if path.try_exists()? {
                continue;
            }
            let mut snap = public::collect(pool, cfg.battles, Some(r.campaign_round)).await?;
            // The whole round is over: every turn closed.
            snap.period.round = r.campaign_round;
            snap.period.turn = TURNS_PER_ROUND + 1;
            let (doc, _) = public::build_all(cfg, &snap, names);
            let vts: Vec<(String, String, i64)> =
                snap.side_vts.iter().map(|(f, t, n)| (f.clone(), public::vt_display_name(&snap.vt_names, *t), *n)).collect();
            let before = if i == 0 { map.start_owners() } else { after[i - 1].clone() };
            let mut doc = build_round(&h, map, s.season, r, &before, &after[i], &doc, &vts);
            let bytes = render_round(&mut doc)?;
            if write_once(&path, &bytes)? {
                stats.archives_written += 1;
            }
        }
        let path = sdir.join("season.json");
        let ended_file = || {
            std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| {
                v["season"]["status"] == "ended" && v["rounds"].as_array().map(Vec::len) == Some(rounds.len())
            })
        };
        if !(season_over(&rounds) && ended_file()) {
            // An ended season is written one last time, then it does not change any more.
            let l = live.as_ref().filter(|l| l.season == s.season);
            let mut campaign_rounds: Vec<i16> = rounds.iter().map(|r| r.campaign_round).collect();
            campaign_rounds.extend(l.map(|l| l.campaign_round));
            let st = meta_store::season_stats(pool, &campaign_rounds, &vt_names).await?;
            let doc = build_season(&h, map, s, &rounds, l, &st, names, cfg.leaderboard_size);
            let bytes = render(&doc)?;
            public::write_atomic(&path, &bytes)?;
            stats.season_bytes = stats.season_bytes.max(bytes.len());
        }
        all.push((s.clone(), rounds));
    }
    stats.seasons = all.len();
    let current = live.as_ref().map(|l| (l.season, l.round));
    let bytes = render(&build_index(&h, &all, current))?;
    public::write_atomic(&dir.join("index.json"), &bytes)?;
    Ok(stats)
}
