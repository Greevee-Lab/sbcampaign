// SPDX-License-Identifier: AGPL-3.0-only
//! Public export schema 2 (W822, K21; fields, rule b and operation names
//! W880): the war on the strategic board as static JSON.
//!
//! `--public-export` (`public::run`) calls [`run`] after the schema 1 file:
//!
//! ```text
//! <out_dir>/<campaign>/war/index.json                            list of the wars
//! <out_dir>/<campaign>/war/<n>/war.json                          war n, rewritten while it runs
//! <out_dir>/<campaign>/war/rounds/season-<s>-round-<r>.json      a finished round, written once
//! <out_dir>/<campaign>/war/<n>/leaderboard[-<k>].json             W880 addendum 6: every pilot of war n
//! <out_dir>/<campaign>/war/rounds/season-<s>-round-<r>/leaderboard[-<k>].json   every pilot of a finished round, once
//! <out_dir>/<campaign>/war/rounds/season-<s>-round-<r>/turn-<t>[-<k>].json      every pilot of a decided turn, once
//! ```
//!
//! The layout is described in `docs/SCHEMA2.md`; the examples in
//! `testdata/schema2/` come from [`build_war`], [`build_index`] and
//! [`build_round`] (tests `meta_export_example_*`). Privacy rules as in
//! schema 1 (`public.rs`): display names or placeholders only, hidden players
//! left out.

use super::meta_map::{
    Board, FIELDS_PER_REGION, Fields, MetaBoard, MetaMap, Order, Owner, SIDES, Take, orders, play_turn,
    possible_in_turn, rank_by, separated_by, stakes, turn_options,
};
use super::leaderboard as lb;
use super::meta_store::{DecidedTurn, LiveTurn, WarRow, boards_after, round_orders};
use super::operation::Operations;
use super::public::{self, Placeholders, PublicConfig, TURNS_PER_ROUND};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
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

/// Fields of every region: `{region: {"hsd", "prf", "rb", "neutral"}}`.
fn fields_json(map: &MetaMap, board: &Board) -> Value {
    Value::Object(
        map.regions
            .iter()
            .zip(&board.fields)
            .map(|(r, f): (_, &Fields)| {
                (r.id.clone(), json!({"hsd": f.sides[0], "prf": f.sides[1], "rb": f.sides[2], "neutral": f.neutral}))
            })
            .collect(),
    )
}

/// The fields of a turn in order, from the board before it: zone, from, to,
/// whether it was a field of the source's HQ, and the change of the zone's
/// owner it caused.
fn takes_json(map: &MetaMap, before: &Board, takes: &[Take]) -> Value {
    let mut b = before.clone();
    takes
        .iter()
        .map(|t| {
            let hq = t.from.is_some() && map.regions[t.region].hq == t.from;
            let flip = b.apply(t);
            json!({
                "zone": map.regions[t.region].id,
                "from": owner(t.from),
                "to": side(t.to),
                "hq": hq,
                "owner_change": flip.map(|(a, z)| json!({"from": owner(a), "to": owner(z)})),
            })
        })
        .collect()
}

/// Code word of operation (season, round) ("Cobalt"; W880 addendum 1: the
/// word only, without "Operation").
fn operation(ops: &Operations, season: i16, round: i16) -> Value {
    ops.word(season, round).map_or(Value::Null, Value::from)
}

/// The orders of a round (KRIEG_UND_KAMPAGNE.md 8.2/8.7): the attack orders
/// issued at its start (`until_turn`: 8, or the turn that decided the war),
/// and "consolidate" for the side that decided the war in turn `decided.1`
/// (from the next turn on; none when that was the last turn).
fn orders_json(map: &MetaMap, ords: &[Order], decided: Option<(usize, i16)>) -> Value {
    let until = decided.map_or(TURNS_PER_ROUND, |d| d.1);
    let mut v: Vec<Value> = ords
        .iter()
        .filter(|o| o.from_turn <= until)
        .map(|o| {
            json!({"side": side(o.side), "kind": "attack", "zone": map.regions[o.region].id,
                "from_turn": o.from_turn, "until_turn": until})
        })
        .collect();
    if let Some((w, t)) = decided.filter(|d| d.1 < TURNS_PER_ROUND) {
        v.push(json!({"side": side(w), "kind": "consolidate", "zone": null, "from_turn": t + 1,
            "until_turn": TURNS_PER_ROUND}));
    }
    Value::Array(v)
}

/// What the 3 sectors of turn `turn` are fought for on `board` (8.3):
/// sector index of the round as in the campaign export, zone, attacker,
/// defender. Empty when the board does not move (decided).
fn stakes_json(map: &MetaMap, ords: &[Order], board: &Board, turn: i16) -> Value {
    stakes(ords, board, turn)
        .into_iter()
        .map(|st| {
            json!({
                "sector": (turn - 1) * public::SECTORS_PER_TURN + st.slot,
                "zone": map.regions[st.region].id,
                "attacker": side(st.attacker),
                "defender": owner(st.defender),
            })
        })
        .collect()
}

/// The fields of a turn per (zone, from, to) in the order they fell, with
/// their number (8.7 `moves`).
fn moves_json(map: &MetaMap, takes: &[Take]) -> Value {
    let mut groups: Vec<(usize, Owner, usize, i16)> = Vec::new();
    for t in takes {
        match groups.iter_mut().find(|g| (g.0, g.1, g.2) == (t.region, t.from, t.to)) {
            Some(g) => g.3 += 1,
            None => groups.push((t.region, t.from, t.to, 1)),
        }
    }
    groups
        .into_iter()
        .map(|(r, f, to, n)| json!({"zone": map.regions[r].id, "from": owner(f), "to": side(to), "n": n}))
        .collect()
}

fn placement_json(rank: &[usize]) -> Value {
    rank.iter().map(|&s| side(s)).collect()
}

/// Per side in the order of the sides: `[hsd, prf, rb]`.
fn trio<T: Into<Value> + Copy>(v: [T; 3]) -> Value {
    Value::Array(v.iter().map(|&x| x.into()).collect())
}

/// The strategic board: the zones in map order (region id, name, lore, kind,
/// HQ, start owner, neighbours) and the fields per zone.
pub fn board_json(map: &MetaMap, board: &MetaBoard) -> Value {
    json!({
        "name": board.name,
        "fields_per_zone": FIELDS_PER_REGION,
        "zones": map.regions.iter().zip(&board.zones).map(|(r, z)| json!({
            "id": r.id,
            "zone": z.zone,
            "name": z.name,
            "lore": z.lore,
            "kind": z.kind,
            "hq": r.hq.map(side),
            "start": owner(r.start),
            "neighbours": r.neighbours.iter().map(|&n| map.regions[n].id.clone()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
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

/// What happened in a turn, in one word, from the board before and after it.
/// `war_decided`, `hq_fallen` (a side lost its last field), `neutral_taken` /
/// `region_taken` (a zone changed owner), `fields_taken`, `frozen` (decided
/// before: nothing moves), `no_change`.
fn event(t: &DecidedTurn, before: &Board, after: &Board) -> &'static str {
    if t.frozen {
        return "frozen";
    }
    if t.takes.is_empty() {
        return "no_change";
    }
    if t.war_won {
        return "war_decided";
    }
    if (0..3).any(|s| before.total(s) > 0 && after.total(s) == 0) {
        return "hq_fallen";
    }
    let flips: Vec<usize> = (0..before.owners.len()).filter(|&r| before.owners[r] != after.owners[r]).collect();
    match flips.first() {
        None => "fields_taken",
        Some(_) if flips.iter().any(|&r| before.owners[r].is_some()) => "region_taken",
        Some(_) => "neutral_taken",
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
    /// Length of a turn (`[public] turn_length`), for the end of a decided
    /// war's round; None: not shown.
    pub turn_secs: Option<i64>,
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

/// One turn of the chronicle (compact: per side as `[hsd, prf, rb]`, the
/// fields taken as `[zone, from, to]`; operation and season are in the
/// round sections, decision and frozen turns in `event`).
fn chronicle_entry(map: &MetaMap, t: &DecidedTurn, before: &Board, after: &Board) -> Value {
    json!({
        "week": t.week,
        "round": t.round,
        "turn": t.turn,
        "placement": placement_json(&t.rank),
        "won": trio(t.score.quotas.map(|q| q.won)),
        "possible": trio(t.score.quotas.map(|q| q.possible)),
        "event": event(t, before, after),
        // Schema 2 keeps the key of the region model (before W880): always null.
        "change": Value::Null,
        "k": t.k,
        "takes": t.takes.iter().map(|x| json!([map.regions[x.region].id, owner(x.from), side(x.to)])).collect::<Vec<_>>(),
        "fields": trio(after.totals()),
        "war_ended": t.war_ended,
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

/// The live state: the running turn as it stands, and every placement it can
/// still end with. While the war is decided the board is frozen: no fields,
/// no options.
fn live_json(map: &MetaMap, board: &Board, decided: Option<usize>, l: &LiveTurn, ords: &[Order], ops: &Operations) -> Value {
    let out = play_turn(map, board, decided, l.turn, &l.score, ords);
    let alive = board.alive();
    let compared: Vec<usize> = (0..3).filter(|&s| alive[s] && possible_in_turn(s, l.turn) > 0).collect();
    let options: Vec<Value> = if decided.is_some() {
        Vec::new()
    } else {
        turn_options(map, board, &compared, l.turn, ords)
            .into_iter()
            .map(|o| {
                json!({
                    "placement": placement_json(&o.rank),
                    "takes": takes_json(map, board, &o.takes),
                    "decides_with": o.decides_with,
                })
            })
            .collect()
    };
    json!({
        "week": l.week,
        "round": l.round,
        "season": l.season,
        "operation": operation(ops, l.season, l.round),
        "turn": l.turn,
        "ends_at": ts(l.ends_at),
        "stakes": if decided.is_some() { json!([]) } else { stakes_json(map, ords, board, l.turn) },
        "placement": placement_json(&out.rank),
        // W880 addendum 5: what separates each two neighbouring places (a tie is visible).
        "separated_by": separated_by(&l.score, &out.rank),
        "won": trio(l.score.quotas.map(|q| q.won)),
        "possible": trio(l.score.quotas.map(|q| q.possible)),
        "points": trio(l.score.points),
        "k": out.k,
        "takes": takes_json(map, board, &out.takes),
        "frozen": out.frozen,
        "decides": out.decided.map(side),
        "war_won": out.decided.map(side),
        "ends_war": out.ends_war,
        "owners": owners_json(map, &out.board_after.owners),
        "fields": fields_json(map, &out.board_after),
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
    ops: &Operations,
) -> Value {
    // Placeholder numbers for every pilot first (the order of calls does not matter).
    names.assign(&stats.pilots.iter().map(|p| p.player).collect::<Vec<_>>());
    let boards = boards_after(map, turns);
    let start = Board::start(map);
    let board = boards.last().cloned().unwrap_or_else(|| start.clone());
    let before = |i: usize| if i == 0 { &start } else { &boards[i - 1] };
    let ended = war.winner.is_some();
    let live = live.filter(|l| !ended && l.war == war.war);
    let alive = board.alive();
    let regions = board.regions_per_side();
    let fields = board.totals();
    let out_week = |s: usize| {
        turns.iter().enumerate().find(|(i, _)| before(*i).total(s) > 0 && boards[*i].total(s) == 0)
    };
    // A turn won: place 1 got at least one field.
    let turn_wins = |s: usize| turns.iter().filter(|t| t.takes.first().is_some_and(|k| k.to == s)).count();
    let sides: Vec<Value> = (0..3)
        .map(|s| {
            json!({
                "id": side(s),
                "name": h.side_names[s],
                "regions": regions[s],
                "fields": fields[s],
                "hq": board.owners[map.hq_of(s)] == Some(s),
                "in_war": alive[s],
                "out_week": out_week(s).map(|(_, t)| t.week),
                "turn_wins": turn_wins(s),
            })
        })
        .collect();
    // Order of the sides on the board now: fields, then regions, then turns won, then the order of the sides.
    let keys = [0, 1, 2].map(|s| (fields[s], regions[s], turn_wins(s)));
    let order = rank_by(&[0, 1, 2], &keys, |a, b| a.cmp(b));
    // Decision of the war in round (season, round): (side, turn).
    let decided_in = |s: i16, r: i16| war.decided.filter(|d| (d.season, d.round) == (s, r)).map(|d| (d.side, d.turn));
    let sections: Vec<Value> = round_sections(turns)
        .into_iter()
        .map(|(s, r, a, b)| {
            let first_i = turns.iter().position(|t| (t.season, t.round) == (s, r)).expect("section of these turns");
            let ords = orders(map, before(first_i));
            let round_turns: Vec<Value> = turns
                .iter()
                .enumerate()
                .filter(|(_, t)| (t.season, t.round) == (s, r))
                .map(|(i, t)| {
                    let st = if t.frozen { json!([]) } else { stakes_json(map, &ords, before(i), t.turn) };
                    json!({"turn": t.turn, "week": t.week, "stakes": st, "moves": moves_json(map, &t.takes)})
                })
                .collect();
            json!({"season": s, "round": r, "operation": operation(ops, s, r), "number": ops.number(s, r),
                "first_week": a, "last_week": b, "archive": format!("rounds/{}", round_file_name(s, r)),
                "orders": orders_json(map, &ords, decided_in(s, r)), "turns": round_turns})
        })
        .collect();
    // The running operation: the live round, else the round of the last decided turn.
    let current_key = live.map(|l| (l.season, l.round)).or(turns.last().map(|t| (t.season, t.round)));
    let operation_doc = current_key.map(|(s, r)| {
        let ords = round_orders(map, turns, &board, s, r);
        json!({"name": operation(ops, s, r), "number": ops.number(s, r), "season": s, "round": r,
            "orders": orders_json(map, &ords, decided_in(s, r))})
    });
    let first = turns.first();
    let last = turns.last();
    // Rule b: decided, ends with the round of the decision.
    let decided = war.decided.map(|d| {
        let (cur_round, cur_turn, cur_end) = match live {
            Some(l) => (l.round, l.turn, Some(l.ends_at)),
            None => last.map_or((d.round, d.turn, None), |t| (t.round, t.turn, None)),
        };
        let left = if cur_round == d.round { (TURNS_PER_ROUND - cur_turn).max(0) } else { 0 };
        let ends_at = match (cur_end, h.turn_secs) {
            (Some(e), Some(secs)) if !ended => decided_ends_at(e, secs, left).map(ts),
            _ => None,
        };
        json!({
            "side": side(d.side),
            "week": d.week,
            "season": d.season,
            "round": d.round,
            "turn": d.turn,
            "operation": operation(ops, d.season, d.round),
            "ends_with": {"season": d.season, "round": d.round, "operation": operation(ops, d.season, d.round), "turn": TURNS_PER_ROUND},
            "turns_left": if ended { 0 } else { left },
            "ends_at": ends_at,
        })
    });
    let last_week = last.map(|t| {
        let i = turns.len() - 1;
        json!({
            "week": t.week,
            "season": t.season,
            "round": t.round,
            "operation": operation(ops, t.season, t.round),
            "turn": t.turn,
            "event": event(t, before(i), &boards[i]),
            "k": t.k,
            "takes": takes_json(map, before(i), &t.takes),
            "change": Value::Null,
        })
    });
    let mut m = head(h, "war");
    m.insert(
        "war".into(),
        json!({
            "number": war.war,
            "status": if ended { "ended" } else { "running" },
            "model": "fields",
            "started_at": ts(war.started_at),
            "ended_at": war.ended_at.map(ts),
            "winner": war.winner.map(side),
            "decided": decided,
            "weeks": turns.len(),
            "week": live.map_or(turns.len() as i32, |l| l.week),
            "first": first.map(|t| json!({"season": t.season, "round": t.round, "turn": t.turn,
                "operation": operation(ops, t.season, t.round)})),
            "current": live.map(|l| json!({"week": l.week, "season": l.season, "round": l.round, "turn": l.turn,
                "operation": operation(ops, l.season, l.round)})),
        }),
    );
    m.insert("operation".into(), operation_doc.unwrap_or(Value::Null));
    m.insert("sides".into(), Value::Array(sides));
    m.insert("order".into(), placement_json(&order));
    m.insert("map".into(), map_json(map));
    m.insert("board".into(), board_json(map, MetaBoard::get()));
    m.insert("owners".into(), owners_json(map, &board.owners));
    m.insert("fields".into(), fields_json(map, &board));
    m.insert("last_week".into(), last_week.unwrap_or(Value::Null));
    m.insert(
        "live".into(),
        live.map_or(Value::Null, |l| {
            let ords = round_orders(map, turns, &board, l.season, l.round);
            live_json(map, &board, war.decided.map(|d| d.side), l, &ords, ops)
        }),
    );
    m.insert("rounds".into(), Value::Array(sections));
    m.insert(
        "chronicle".into(),
        turns.iter().enumerate().map(|(i, t)| chronicle_entry(map, t, before(i), &boards[i])).collect(),
    );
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
#[allow(clippy::too_many_arguments)]
pub fn build_round(
    h: &Header,
    map: &MetaMap,
    season: i16,
    round: i16,
    turns: &[(DecidedTurn, Board, Board)],
    doc: &Value,
    vts: &[(String, String, i64)],
    ops: &Operations,
) -> Value {
    let wins = sector_wins_by_turn(doc);
    // Orders of the operation from the board before its first decided turn;
    // the decision of a war in this round.
    let ords = turns.first().map(|(_, b, _)| orders(map, b)).unwrap_or_default();
    // Review 13.12. (W880): no index into `rank` (an empty placement must not panic).
    let decided = turns
        .iter()
        .find(|(d, _, _)| d.war_won)
        .and_then(|(d, _, a)| a.holder().or_else(|| d.rank.first().copied()).map(|s| (s, d.turn)));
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
                    "event": event(d, before, after),
                    "change": Value::Null,
                    "k": d.k,
                    "takes": takes_json(map, before, &d.takes),
                    "stakes": if d.frozen { json!([]) } else { stakes_json(map, &ords, before, d.turn) },
                    "moves": moves_json(map, &d.takes),
                    "decided": d.war_won,
                    "frozen": d.frozen,
                    "war_ended": d.war_ended,
                    "owners_before": owners_json(map, &before.owners),
                    "owners_after": owners_json(map, &after.owners),
                    "fields_before": fields_json(map, before),
                    "fields_after": fields_json(map, after),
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
    m.insert("operation".into(), operation(ops, season, round));
    m.insert("number".into(), ops.number(season, round).into());
    m.insert("orders".into(), if turns.is_empty() { json!([]) } else { orders_json(map, &ords, decided) });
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
pub fn build_index(h: &Header, wars: &[(WarRow, Vec<DecidedTurn>)], ops: &Operations) -> Value {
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
                "model": "fields",
                "decided": w.decided.map(|d| json!({"side": side(d.side), "week": d.week, "season": d.season,
                    "round": d.round, "turn": d.turn, "operation": operation(ops, d.season, d.round)})),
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

/// W880 addendum 6: links of `index.json` to the leaderboard files (only
/// files that exist, `exists` gets the path relative to `war/`): per war
/// `leaderboard`, and `rounds[]` (every round with a decided turn, oldest
/// first) with its archive, its leaderboard and the leaderboard of every
/// decided turn. W983: next to every `leaderboard` link the link of the
/// list vs. bots (`leaderboard_vs_bots`, `vs-bots/...`; null until it exists).
pub fn add_leaderboard_links(doc: &mut Value, all: &[DecidedTurn], ops: &Operations, exists: &dyn Fn(&str) -> bool) {
    let link = |p: String| if exists(&p) { Value::from(p) } else { Value::Null };
    let bots = |stem: String| link(lb::page_name(&lb::Part::Bots.stem(&stem), 1));
    for w in doc["wars"].as_array_mut().into_iter().flatten() {
        let n = w["war"].as_i64().unwrap_or(0);
        w["leaderboard"] = link(lb::page_name(&lb::war_stem(n as i32), 1));
        w["leaderboard_vs_bots"] = bots(lb::war_stem(n as i32));
    }
    let mut keys: Vec<(i16, i16)> = all.iter().map(|t| (t.season, t.round)).collect();
    keys.dedup();
    let rounds: Vec<Value> = keys
        .into_iter()
        .map(|(season, round)| {
            let turns: Vec<&DecidedTurn> = all.iter().filter(|t| (t.season, t.round) == (season, round)).collect();
            let mut wars: Vec<i32> = turns.iter().map(|t| t.war).collect();
            wars.dedup();
            json!({
                "season": season,
                "round": round,
                "number": ops.number(season, round),
                "operation": operation(ops, season, round),
                "wars": wars,
                "archive": link(format!("rounds/{}", round_file_name(season, round))),
                "leaderboard": link(lb::page_name(&lb::round_stem(season, round), 1)),
                "leaderboard_vs_bots": bots(lb::round_stem(season, round)),
                "turns": turns.iter().map(|t| json!({
                    "turn": t.turn,
                    "week": t.week,
                    "war": t.war,
                    "leaderboard": link(lb::page_name(&lb::turn_stem(season, round, t.turn), 1)),
                    "leaderboard_vs_bots": bots(lb::turn_stem(season, round, t.turn)),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    if let Some(m) = doc.as_object_mut() {
        m.insert("rounds".into(), Value::Array(rounds));
    }
}

/// W880 addendum 6: header and scope of a leaderboard file.
pub fn leaderboard_head(h: &Header, scope: &str, fields: Value) -> Map<String, Value> {
    let mut m = head(h, "leaderboard");
    m.insert("scope".into(), scope.into());
    if let Value::Object(f) = fields {
        m.extend(f);
    }
    m
}

/// W880 addendum 6: the pages of one leaderboard from the stored turns
/// `turns` (in order; `None`: a turn without stored pilots). `places`: the
/// award places of the turn (turn files only).
pub fn leaderboard_pages(
    head: &Map<String, Value>,
    stem: &str,
    turns: &[Option<Vec<lb::Named>>],
    names: &mut Placeholders,
    vt_names: &std::collections::HashMap<i16, String>,
    places: bool,
) -> Vec<(String, Value)> {
    let rows = lb::aggregate(turns, names, places);
    let totals = lb::totals(&rows);
    lb::page_docs(head, stem, lb::rows_json(&rows, vt_names, places), totals)
}

/// W983: [`leaderboard_pages`] for the part `part`. vs. bots: the header
/// says so (`versus: "bots"`) and names the row keys that are the pilot's
/// own report, not cross-checked (`host_reported`, [`lb::HOST_REPORTED`]);
/// no awards (neither the header's `awards` nor the row keys).
#[allow(clippy::too_many_arguments)]
pub fn leaderboard_pages_part(
    head: &Map<String, Value>,
    stem: &str,
    turns: &[Option<Vec<lb::Named>>],
    names: &mut Placeholders,
    vt_names: &std::collections::HashMap<i16, String>,
    places: bool,
    part: lb::Part,
) -> Vec<(String, Value)> {
    if part == lb::Part::Players {
        return leaderboard_pages(head, stem, turns, names, vt_names, places);
    }
    let rows = lb::aggregate_part(turns, names, false, part);
    let totals = lb::totals(&rows);
    let mut head = head.clone();
    head.insert("versus".into(), "bots".into());
    head.insert("host_reported".into(), json!(lb::HOST_REPORTED));
    let mut pages = lb::page_docs(&head, &part.stem(stem), lb::rows_json_part(&rows, vt_names, false, part), totals);
    for (_, d) in &mut pages {
        if let Some(m) = d.as_object_mut() {
            m.remove("awards");
        }
    }
    pages
}

/// The players of the turns `turns` (sorted, once each): the players of a
/// leaderboard file (`meta.public_file`).
pub fn players_of(turns: &[Option<Vec<lb::Named>>]) -> Vec<Uuid> {
    let mut p: Vec<Uuid> = turns.iter().flatten().flatten().map(|n| n.row.player).collect();
    p.sort();
    p.dedup();
    p
}

/// W880 addendum 6: write the pages of a leaderboard below `dir`, every page
/// atomically. The first page is written last, so its presence means the
/// file set is complete (whether a file is written at all is decided by the
/// caller: once, or again by [`Files::stale`]). Pages beyond the new count
/// are removed (fewer pilots after a hidden player was left out; review
/// N5/N6, W880 addendum 7: in every case).
pub fn write_pages(dir: &Path, pages: &[(String, Value)]) -> Result<bool, Box<dyn std::error::Error>> {
    let Some((first, _)) = pages.first() else { return Ok(false) };
    let rendered: Vec<Vec<u8>> = pages.iter().map(|(_, d)| render(d)).collect::<Result<_, _>>()?;
    for ((p, _), b) in pages.iter().zip(&rendered).skip(1) {
        public::write_atomic(&dir.join(p), b)?;
    }
    public::write_atomic(&dir.join(first), &rendered[0])?;
    remove_pages(dir, first.strip_suffix(".json").unwrap_or(first), pages.len() + 1)?;
    Ok(true)
}

/// Remove the live round and turn lists (no running turn, or writing them
/// failed).
fn remove_live(dir: &Path, stats: &mut ExportStats) {
    for (part, level) in lb::Part::ALL.into_iter().flat_map(|p| [(p, "round"), (p, "turn")]) {
        if let Err(e) = remove_pages(dir, &part.stem(&lb::live_stem(level)), 1) {
            eprintln!("public export: live leaderboard {level} not removed: {e}");
            stats.leaderboard_errors += 1;
        }
    }
}

/// Remove the pages `from`, `from + 1`, ... of `stem` below `dir` (up to the
/// first that does not exist).
pub fn remove_pages(dir: &Path, stem: &str, from: usize) -> std::io::Result<usize> {
    let mut k = from.max(1);
    loop {
        let path = dir.join(lb::page_name(stem, k));
        match std::fs::remove_file(&path) {
            Ok(()) => k += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(k - from.max(1)),
            Err(e) => return Err(e),
        }
    }
}

/// W880 addendum 7 (review of addenda 5/6): the bookkeeping of the written
/// files (`meta.public_file`, `sql/fork/base_0100.sql`). The
/// leaderboard and archive files are immutable with two bounded exceptions
/// (docs/SCHEMA2.md "Rewritten files"): a file is written again when one of
/// its players is hidden now, or when one of its turns was computed again
/// after an annulment (`meta.turn.pilots_rev`, [`lb::refresh_annulled`]).
pub struct Files {
    recs: HashMap<String, FileRec>,
    hidden: HashSet<Uuid>,
    /// Per turn: the revision of the part vs. players (`pilots_rev`) and,
    /// W983, of the part vs. bots (`bots_rev`, the files below `vs-bots/`).
    revs: HashMap<DateTime<Utc>, (i32, i32)>,
}

/// One row of `meta.public_file`.
#[derive(Debug, Clone)]
pub struct FileRec {
    pub players: Vec<Uuid>,
    pub turns: Vec<DateTime<Utc>>,
    pub revs: Vec<i32>,
}

impl Files {
    /// The records, the hidden players and the revisions of the turns now
    /// (read before the rows of any file: a revision that changes meanwhile
    /// makes the file stale once more, never the other way round).
    pub async fn load(pool: &PgPool) -> Result<Self, sqlx::Error> {
        let rows: Vec<(String, Vec<Uuid>, Vec<DateTime<Utc>>, Vec<i32>)> =
            sqlx::query_as("SELECT path, players, turns, revs FROM meta.public_file").fetch_all(pool).await?;
        let hidden: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT h.xuid FROM {} AS h(xuid)", public::HIDDEN)))
            .fetch_all(pool)
            .await?;
        let revs: Vec<(DateTime<Utc>, i32, i32)> =
            sqlx::query_as("SELECT turn_end, pilots_rev, bots_rev FROM meta.turn").fetch_all(pool).await?;
        Ok(Self {
            recs: rows.into_iter().map(|(p, players, turns, revs)| (p, FileRec { players, turns, revs })).collect(),
            hidden: hidden.into_iter().collect(),
            revs: revs.into_iter().map(|(t, p, b)| (t, (p, b))).collect(),
        })
    }

    /// The revision of turn `t` that the file at `path` depends on (W983:
    /// a file below `vs-bots/` on the part vs. bots, every other one on the
    /// part vs. players).
    fn rev(&self, path: &str, t: &DateTime<Utc>) -> i32 {
        let (players, bots) = self.revs.get(t).copied().unwrap_or((0, 0));
        if lb::Part::of_path(path) == lb::Part::Bots { bots } else { players }
    }

    pub fn get(&self, path: &str) -> Option<&FileRec> {
        self.recs.get(path)
    }

    /// One of `players` is hidden now.
    pub fn any_hidden<'a>(&self, players: impl IntoIterator<Item = &'a Uuid>) -> bool {
        players.into_iter().any(|p| self.hidden.contains(p))
    }

    /// The file at `path` (relative to `war/`, it exists) must be written
    /// again: no record (written before addendum 7), a hidden player, or a
    /// turn with another revision.
    pub fn stale(&self, path: &str) -> bool {
        let Some(r) = self.recs.get(path) else { return true };
        self.any_hidden(&r.players) || r.turns.iter().zip(&r.revs).any(|(t, rev)| self.rev(path, t) != *rev)
    }

    /// Store that `path` was written now with `players`, covering `turns`
    /// (their revisions as loaded).
    pub async fn record(&mut self, pool: &PgPool, path: &str, players: Vec<Uuid>, turns: Vec<DateTime<Utc>>) -> Result<(), sqlx::Error> {
        let revs: Vec<i32> = turns.iter().map(|t| self.rev(path, t)).collect();
        sqlx::query(
            "INSERT INTO meta.public_file (path, players, turns, revs, written_at) VALUES ($1, $2, $3, $4, now())
             ON CONFLICT (path) DO UPDATE SET players = EXCLUDED.players, turns = EXCLUDED.turns, revs = EXCLUDED.revs,
                 written_at = EXCLUDED.written_at",
        )
        .bind(path)
        .bind(&players)
        .bind(&turns)
        .bind(&revs)
        .execute(pool)
        .await?;
        self.recs.insert(path.to_string(), FileRec { players, turns, revs });
        Ok(())
    }
}

/// A round archive whose campaign data is gone (an earlier season) and that
/// names a pilot hidden since: its pilot parts are withdrawn (`leaderboards`
/// null, `matches` empty, `turns[].pilot` null, `pilots_withdrawn` true); the
/// board, the sectors and the totals stay.
pub fn withdraw_pilots(doc: &mut Value) {
    doc["leaderboards"] = Value::Null;
    doc["matches"] = json!([]);
    for t in doc["turns"].as_array_mut().into_iter().flatten() {
        t["pilot"] = Value::Null;
    }
    doc["pilots_withdrawn"] = true.into();
}

/// End of a decided war: the end of the running turn plus `left` turns of
/// `turn_secs` each. None when that does not fit (absurd admin values; review
/// 13.12., W880) instead of an overflow panic.
pub fn decided_ends_at(turn_end: DateTime<Utc>, turn_secs: i64, left: i16) -> Option<DateTime<Utc>> {
    let secs = turn_secs.checked_mul(i64::from(left))?;
    turn_end.checked_add_signed(chrono::TimeDelta::try_seconds(secs)?)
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

/// Render `war.json`; when it is too large the details of the oldest round
/// sections (`rounds[].turns` and `rounds[].orders`, both also in the round
/// archives) give way first (`null`), then the oldest entries of
/// `chronicle[]` (review 13.12., W880; their number in `chronicle_omitted`,
/// the weeks stay in the round archives).
pub fn render_war(doc: &mut Value) -> Result<Vec<u8>, String> {
    loop {
        let out = render(doc);
        let excess = match &out {
            Ok(_) => return out,
            Err(_) => serde_json::to_vec(doc).map_or(0, |b| (b.len() + 1).saturating_sub(MAX_BYTES)),
        };
        if excess == 0 {
            return out;
        }
        if let Some(sec) = doc["rounds"].as_array_mut().and_then(|v| v.iter_mut().find(|s| !s["turns"].is_null())) {
            sec["turns"] = Value::Null;
            sec["orders"] = Value::Null;
            continue;
        }
        // Drop the oldest chronicle entries that cover the excess (plus the hint).
        let Some(ch) = doc["chronicle"].as_array_mut().filter(|c| !c.is_empty()) else {
            return out;
        };
        let need = excess + 32;
        let (mut n, mut freed) = (0usize, 0usize);
        while n < ch.len() && freed < need {
            freed += serde_json::to_vec(&ch[n]).map_or(1, |b| b.len() + 1);
            n += 1;
        }
        ch.drain(..n);
        let before = doc["chronicle_omitted"].as_u64().unwrap_or(0);
        doc["chronicle_omitted"] = json!(before + n as u64);
    }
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
#[cfg(test)]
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
    /// Wars whose `war.json` could not be written (logged; review 13.12., W880).
    pub war_errors: usize,
    /// W880 addendum 6: turn and round leaderboards written now.
    pub leaderboards_written: usize,
    /// W880 addendum 6: leaderboards that could not be written (logged).
    pub leaderboard_errors: usize,
    /// W880 addendum 7: immutable files written again (a hidden player, an
    /// annulment; [`Files::stale`]).
    pub rewritten: usize,
    /// W880 addendum 7: round archives that could not be written (logged).
    pub archive_errors: usize,
}

/// The players a round archive written before addendum 7 (no record) may
/// name: the pilots of its wars and its stored turns, hidden ones included.
async fn unrecorded_archive_players(pool: &PgPool, turns: &[(DecidedTurn, Board, Board)]) -> Result<Vec<Uuid>, sqlx::Error> {
    let wars: Vec<i32> = turns.iter().map(|(t, _, _)| t.war).collect();
    let ends: Vec<DateTime<Utc>> = turns.iter().map(|(t, _, _)| t.turn_end).collect();
    sqlx::query_scalar(
        "SELECT player FROM meta.war_pilot WHERE war = ANY($1)
         UNION SELECT player FROM meta.turn_pilot WHERE turn_end = ANY($2) ORDER BY 1",
    )
    .bind(&wars)
    .bind(&ends)
    .fetch_all(pool)
    .await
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
    let h = Header {
        campaign: &cfg.campaign,
        name: &cfg.name,
        side_names: &cfg.side_names,
        now,
        // Review 13.12. (W880): an absurd turn length gives no end time, never a wrap.
        turn_secs: i64::try_from(cfg.turn_length.as_secs()).ok(),
    };
    let dir = war_dir(cfg);
    let live = meta_store::live_turn(pool, period, cfg.map_base).await?;
    let vt_names = meta_store::vt_names(pool).await?;
    let all = meta_store::all_turns(pool).await?;
    let mut ops = Operations::from_turns(all.iter().map(|t| (t.season, t.round)));
    if let Some(l) = &live {
        ops = ops.with_running(l.season, l.round);
    }

    // The board before and after every decided turn (per war, from its start).
    let mut before_after: Vec<(Board, Board)> = Vec::with_capacity(all.len());
    let mut board_by_war: std::collections::HashMap<i32, Board> = Default::default();
    for t in &all {
        let b = board_by_war.entry(t.war).or_insert_with(|| Board::start(map));
        let before = b.clone();
        for tk in &t.takes {
            b.apply(tk);
        }
        before_after.push((before, b.clone()));
    }
    // W880 addendum 7: the bookkeeping of the written files, before any of them is read.
    let mut files = Files::load(pool).await?;
    // Archives of finished rounds that have none yet; an existing one is
    // touched only when it is stale (a hidden player, an annulment).
    let current_season = all.last().map(|t| t.season);
    for (season, round) in finished_rounds(&all) {
        let rel = format!("rounds/{}", round_file_name(season, round));
        let path = dir.join(&rel);
        let turns: Vec<(DecidedTurn, Board, Board)> = all
            .iter()
            .zip(&before_after)
            .filter(|(t, _)| (t.season, t.round) == (season, round))
            .map(|(t, (b, a))| (t.clone(), b.clone(), a.clone()))
            .collect();
        let ends: Vec<DateTime<Utc>> = turns.iter().map(|(t, _, _)| t.turn_end).collect();
        let exists = path.try_exists()?;
        // The campaign data of the round exists only in the season it was played in.
        let current = Some(season) == current_season;
        if exists && !files.stale(&rel) {
            continue;
        }
        let done: Result<bool, Box<dyn std::error::Error>> = async {
            if exists && !current {
                // An earlier season: nothing to build it from again. Without a
                // record (written before addendum 7) the pilots it may name are
                // those of its wars and turns.
                let players = match files.get(&rel) {
                    Some(r) => r.players.clone(),
                    None => unrecorded_archive_players(pool, &turns).await?,
                };
                if !files.any_hidden(&players) {
                    files.record(pool, &rel, players, ends).await?;
                    return Ok(false);
                }
                let mut doc: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
                withdraw_pilots(&mut doc);
                public::write_atomic(&path, &render_round(&mut doc)?)?;
                files.record(pool, &rel, Vec::new(), ends).await?;
                return Ok(true);
            }
            let (doc, vts, players) = if current {
                let mut snap = public::collect(pool, cfg, Some(round)).await?;
                // The whole round is over: every turn closed.
                snap.period.round = round;
                snap.period.turn = TURNS_PER_ROUND + 1;
                let doc = public::build_for_archive(cfg, &snap, names);
                let vts: Vec<(String, String, i64)> =
                    snap.side_vts.iter().map(|(f, t, n)| (f.clone(), public::vt_display_name(&snap.vt_names, *t), *n)).collect();
                (doc, vts, public::archive_players(&snap))
            } else {
                (Value::Null, Vec::new(), Vec::new())
            };
            let mut doc = build_round(&h, map, season, round, &turns, &doc, &vts, &ops);
            let bytes = render_round(&mut doc)?;
            public::write_atomic(&path, &bytes)?;
            files.record(pool, &rel, players, ends).await?;
            Ok(true)
        }
        .await;
        match done {
            Ok(true) if exists => stats.rewritten += 1,
            Ok(true) => stats.archives_written += 1,
            Ok(false) => {}
            Err(e) => {
                eprintln!("public export: archive of season {season} round {round} not written: {e}");
                stats.archive_errors += 1;
            }
        }
    }

    // W880 addendum 6: the leaderboard of every decided turn whose pilots are
    // stored, and of every finished round whose decided turns all have them;
    // written once (addendum 7: again when stale). A failure is logged and
    // counted, the rest goes on.
    // W983: the same files of the part vs. bots below `vs-bots/` (turns with
    // that part stored, `meta.turn.bots`).
    let stored = lb::stored_turns(pool).await?;
    let stored_bots = lb::stored_turns_of(pool, lb::Part::Bots).await?;
    let stored_of = |part: lb::Part| if part == lb::Part::Bots { &stored_bots } else { &stored };
    let ops_ref = &ops;
    let turn_scope = |t: &DecidedTurn| {
        json!({"war": t.war, "week": t.week, "season": t.season, "round": t.round, "turn": t.turn,
               "operation": operation(ops_ref, t.season, t.round), "decided_at": ts(t.decided_at)})
    };
    for part in lb::Part::ALL {
        for t in all.iter().filter(|t| stored_of(part).contains(&t.turn_end)) {
            let stem = lb::turn_stem(t.season, t.round, t.turn);
            let rel = lb::page_name(&part.stem(&stem), 1);
            let exists = dir.join(&rel).try_exists()?;
            if exists && !files.stale(&rel) {
                continue;
            }
            let done: Result<bool, Box<dyn std::error::Error>> = async {
                let rows: Vec<Option<Vec<lb::Named>>> =
                    lb::stored_part(pool, part, &[t.turn_end]).await?.into_iter().map(Some).collect();
                let head = leaderboard_head(&h, "turn", turn_scope(t));
                let w = write_pages(&dir, &leaderboard_pages_part(&head, &stem, &rows, names, &vt_names, true, part))?;
                files.record(pool, &rel, players_of(&rows), vec![t.turn_end]).await?;
                Ok(w)
            }
            .await;
            match done {
                Ok(w) if exists => stats.rewritten += usize::from(w),
                Ok(w) => stats.leaderboards_written += usize::from(w),
                Err(e) => {
                    eprintln!("public export: leaderboard {}of round {} turn {} not written: {e}", part.label(), t.round, t.turn);
                    stats.leaderboard_errors += 1;
                }
            }
        }
        for (season, round) in finished_rounds(&all) {
            let stem = lb::round_stem(season, round);
            let rel = lb::page_name(&part.stem(&stem), 1);
            let turns: Vec<&DecidedTurn> = all.iter().filter(|t| (t.season, t.round) == (season, round)).collect();
            let exists = dir.join(&rel).try_exists()?;
            if !turns.iter().all(|t| stored_of(part).contains(&t.turn_end)) || (exists && !files.stale(&rel)) {
                continue;
            }
            let done: Result<bool, Box<dyn std::error::Error>> = async {
                let ends: Vec<DateTime<Utc>> = turns.iter().map(|t| t.turn_end).collect();
                let rows: Vec<Option<Vec<lb::Named>>> = lb::stored_part(pool, part, &ends).await?.into_iter().map(Some).collect();
                let mut wars: Vec<i32> = turns.iter().map(|t| t.war).collect();
                wars.dedup();
                let scope = json!({"wars": wars, "season": season, "round": round, "operation": operation(&ops, season, round),
                    "number": ops.number(season, round), "turns": turns.iter().map(|t| t.turn).collect::<Vec<_>>()});
                let head = leaderboard_head(&h, "round", scope);
                let w = write_pages(&dir, &leaderboard_pages_part(&head, &stem, &rows, names, &vt_names, false, part))?;
                files.record(pool, &rel, players_of(&rows), ends).await?;
                Ok(w)
            }
            .await;
            match done {
                Ok(w) if exists => stats.rewritten += usize::from(w),
                Ok(w) => stats.leaderboards_written += usize::from(w),
                Err(e) => {
                    eprintln!("public export: leaderboard {}of season {season} round {round} not written: {e}", part.label());
                    stats.leaderboard_errors += 1;
                }
            }
        }
    }

    let mut listed = Vec::new();
    for w in &wars {
        let turns: Vec<DecidedTurn> = all.iter().filter(|t| t.war == w.war).cloned().collect();
        let ends: Vec<DateTime<Utc>> = turns.iter().map(|t| t.turn_end).collect();
        let war_rel = format!("{}/war.json", w.war);
        let path = dir.join(&war_rel);
        let ended_file = || {
            std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| {
                let omitted = v["chronicle_omitted"].as_u64().unwrap_or(0) as usize;
                v["war"]["status"] == "ended"
                    && v["chronicle"].as_array().map(|c| c.len() + omitted) == Some(turns.len())
            })
        };
        let ended_written = w.winner.is_some() && ended_file();
        let war_stale = ended_written && files.stale(&war_rel);
        let final_written = ended_written && !war_stale;
        // W880 addendum 6: the full war leaderboard, rewritten with `war.json`
        // (an ended war's once more when it has none yet or it is stale), before it.
        for part in lb::Part::ALL {
            let lb_stem = lb::war_stem(w.war);
            let lb_rel = lb::page_name(&part.stem(&lb_stem), 1);
            let lb_exists = dir.join(&lb_rel).try_exists()?;
            // vs. players: with `war.json`; vs. bots (W983): an ended war's list
            // only when it is missing or stale itself (its pilots are its own).
            let settled = if part == lb::Part::Players { final_written } else { ended_written };
            if settled && lb_exists && !files.stale(&lb_rel) {
                continue;
            }
            let done: Result<bool, Box<dyn std::error::Error>> = async {
                // Every turn of the war in order; one without stored pilots breaks the win streaks.
                let have: Vec<DateTime<Utc>> = ends.iter().copied().filter(|e| stored_of(part).contains(e)).collect();
                let mut by_end: HashMap<DateTime<Utc>, Vec<lb::Named>> =
                    have.iter().copied().zip(lb::stored_part(pool, part, &have).await?).collect();
                let rows: Vec<Option<Vec<lb::Named>>> = ends.iter().map(|e| by_end.remove(e)).collect();
                let scope = json!({"war": w.war, "status": if w.winner.is_some() { "ended" } else { "running" },
                    "weeks": turns.len(), "pilot_weeks": have.len()});
                let head = leaderboard_head(&h, "war", scope);
                let wr = write_pages(&dir, &leaderboard_pages_part(&head, &lb_stem, &rows, names, &vt_names, false, part))?;
                files.record(pool, &lb_rel, players_of(&rows), ends.clone()).await?;
                Ok(wr)
            }
            .await;
            match done {
                Ok(true) if ended_written && lb_exists => stats.rewritten += 1,
                Ok(_) => {}
                Err(e) => {
                    eprintln!("public export: leaderboard {}of war {} not written: {e}", part.label(), w.war);
                    stats.leaderboard_errors += 1;
                }
            }
        }
        if !final_written {
            // An ended war is written one last time, then it does not change any
            // more (addendum 7: again when stale).
            // Review 13.12. (W880): a failure of one war is logged and counted;
            // the other wars and `index.json` are still written.
            let written: Result<usize, Box<dyn std::error::Error>> = async {
                let st = meta_store::war_stats(pool, w.war, &vt_names).await?;
                let mut doc = build_war(&h, map, w, &turns, live.as_ref(), &st, names, cfg.leaderboard_size, &ops);
                let bytes = render_war(&mut doc)?;
                public::write_atomic(&path, &bytes)?;
                let mut players: Vec<Uuid> = st.pilots.iter().map(|p| p.player).collect();
                players.sort();
                files.record(pool, &war_rel, players, ends.clone()).await?;
                Ok(bytes.len())
            }
            .await;
            match written {
                Ok(n) => {
                    stats.war_bytes = stats.war_bytes.max(n);
                    stats.rewritten += usize::from(war_stale);
                }
                Err(e) => {
                    eprintln!("public export: war.json of war {} not written: {e}", w.war);
                    stats.war_errors += 1;
                }
            }
        }
        listed.push((w.clone(), turns));
    }
    stats.wars = listed.len();
    // W880 addendum 6: the running round and turn in the same format,
    // rewritten on every export (the turn file is the same list the turn will
    // keep once it is decided, if nothing changes until then). Addendum 7:
    // without a running turn they are removed.
    match &live {
        Some(l) => {
            let done: Result<(), Box<dyn std::error::Error>> = async {
                let (players, bots) = lb::live_parts(pool, l.round, l.turn).await?;
                let round_scope = json!({"live": true, "wars": [l.war], "season": l.season, "round": l.round,
                    "operation": operation(&ops, l.season, l.round), "number": ops.number(l.season, l.round),
                    "turns": (1..=l.turn).collect::<Vec<_>>()});
                let turn_scope = json!({"live": true, "war": l.war, "week": l.week, "season": l.season, "round": l.round,
                    "turn": l.turn, "operation": operation(&ops, l.season, l.round), "ends_at": ts(l.ends_at)});
                // W983: both parts (vs. bots below `vs-bots/live/`).
                for (part, lists) in [(lb::Part::Players, players), (lb::Part::Bots, bots)] {
                    let turns: Vec<Option<Vec<lb::Named>>> = lists.into_iter().map(Some).collect();
                    let head = leaderboard_head(&h, "round", round_scope.clone());
                    write_pages(&dir, &leaderboard_pages_part(&head, &lb::live_stem("round"), &turns, names, &vt_names, false, part))?;
                    let head = leaderboard_head(&h, "turn", turn_scope.clone());
                    let last = turns.len().saturating_sub(1);
                    write_pages(&dir, &leaderboard_pages_part(&head, &lb::live_stem("turn"), &turns[last..], names, &vt_names, true, part))?;
                }
                Ok(())
            }
            .await;
            if let Err(e) = done {
                eprintln!("public export: live leaderboards not written: {e}");
                stats.leaderboard_errors += 1;
                // Review N7 (W880 addendum 8): no stale live list stays (a
                // pilot hidden since would remain in it).
                remove_live(&dir, &mut stats);
            }
        }
        None => remove_live(&dir, &mut stats),
    }
    let mut index = build_index(&h, &listed, &ops);
    add_leaderboard_links(&mut index, &all, &ops, &|p: &str| dir.join(p).is_file());
    if let Some(m) = index.as_object_mut() {
        let link = |level: &str| {
            let p = lb::page_name(&lb::live_stem(level), 1);
            if live.is_some() && dir.join(&p).is_file() { Value::from(p) } else { Value::Null }
        };
        let link_bots = |level: &str| {
            let p = lb::page_name(&lb::Part::Bots.stem(&lb::live_stem(level)), 1);
            if live.is_some() && dir.join(&p).is_file() { Value::from(p) } else { Value::Null }
        };
        // W983: the live lists vs. bots next to them (`round_vs_bots`, `turn_vs_bots`).
        m.insert("live".into(), json!({"round": link("round"), "turn": link("turn"),
            "round_vs_bots": link_bots("round"), "turn_vs_bots": link_bots("turn")}));
    }
    let bytes = render(&index)?;
    public::write_atomic(&dir.join("index.json"), &bytes)?;
    Ok(stats)
}
