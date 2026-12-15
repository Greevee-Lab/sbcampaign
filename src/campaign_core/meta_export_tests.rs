// SPDX-License-Identifier: AGPL-3.0-only
//! W822 (K20/K21), W880: meta campaign (open war on a board of fields, rule
//! b) in the database and the schema 2 export.
//!
//! - The examples in `testdata/schema2/` (`index.json`, `war-1.json` ended,
//!   `war.json` running with the live turn, `season-1-round-1.json`) are built
//!   by the export functions from a scripted campaign that runs through the
//!   real rules. Regenerate with `W822_WRITE_EXAMPLE=1 cargo test meta_export_example`.
//!   W880: `war-decided.json` is war 1 of the same campaign in the week after
//!   its decision (frozen board, ends with the round).
//! - The meta tables are global (the newest war, the newest turn), so every
//!   database test empties schema `meta` first and holds [`META_DB`]; the
//!   campaign rounds they use are fresh, so other tests on the same database
//!   do not matter. They never touch `settings` (the export gets the
//!   campaign period as an argument).

use super::meta_export::*;
use super::meta_map::*;
use super::meta_store::{self, DecidedTurn, Decision, LiveTurn, MetaError, WarRow};
use super::operation::Operations;
use super::public::{Placeholders, PublicConfig};
use super::public_tests::{KEYS, assert_no_ids, cfg, fresh, player, result, snapshot};
use super::tests::test_pool;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf};
use uuid::Uuid;

const HSD: usize = 0;
const PRF: usize = 1;
const RB: usize = 2;

/// The database tests share the global meta tables: one at a time. W835:
/// turn-change tests with the server hooks (the war step) hold it too, after
/// `W821_DB` (always in this order), and empty schema meta in their own
/// transaction ([`isolate_meta`]).
pub(super) static META_DB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// W835: empty schema meta inside the caller's transaction (rolled back with
/// it); hold [`META_DB`].
pub(super) async fn isolate_meta(c: &mut sqlx::PgConnection) {
    sqlx::query("TRUNCATE meta.war, meta.region, meta.turn, meta.turn_take, meta.turn_sector, meta.turn_pilot, meta.turn_pilot_vt, meta.turn_annulled, meta.public_file, meta.war_pilot, meta.war_pilot_legacy, meta.war_vt").execute(c).await.unwrap();
}

/// The operations of decided turns and a live turn (as `export` builds them).
pub(super) fn ops(turns: &[DecidedTurn], live: Option<&LiveTurn>) -> Operations {
    let o = Operations::from_turns(turns.iter().map(|t| (t.season, t.round)));
    match live {
        Some(l) => o.with_running(l.season, l.round),
        None => o,
    }
}

fn names() -> Placeholders {
    Placeholders::new(&[7u8; 32], "test")
}

fn header(now: DateTime<Utc>) -> (String, String, [String; 3], DateTime<Utc>) {
    ("steelcore".into(), "Steelcore Campaign".into(), ["HSD".into(), "PRF".into(), "RB".into()], now)
}

/// One turn of a script: (round, turn, sector wins, war points).
type Step = (i16, i16, [i16; 3], [i64; 3]);

/// A scripted campaign through the real rules, as the turn-end hook does it
/// (wars, weeks, fields, rule b: decided, frozen, the next war with the next
/// round). Turn k ends at `start` + k weeks.
fn play(start: DateTime<Utc>, script: &[Step]) -> (Vec<WarRow>, Vec<DecidedTurn>, Board) {
    let map = MetaMap::hai_shi_dao();
    let mut wars = vec![WarRow::new(1, start)];
    let mut turns: Vec<DecidedTurn> = Vec::new();
    let mut board = Board::start(map);
    for (i, &(round, turn, won, points)) in script.iter().enumerate() {
        let turn_end = start + Duration::weeks(i as i64 + 1);
        let war = wars.last().unwrap().war;
        let week = turns.iter().filter(|t| t.war == war).count() as i32 + 1;
        let score = TurnScore::new(turn, won, points).unwrap();
        let decided = wars.last().unwrap().decided.map(|d| d.side);
        let war_turns: Vec<DecidedTurn> = turns.iter().filter(|t| t.war == war).cloned().collect();
        let ords = meta_store::round_orders(map, &war_turns, &board, 1, round);
        let out = play_turn(map, &board, decided, turn, &score, &ords);
        turns.push(DecidedTurn {
            turn_end,
            war,
            week,
            season: 1,
            round,
            turn,
            score,
            rank: out.rank.clone(),
            change: None,
            k: out.k,
            takes: out.takes.clone(),
            war_won: out.decided.is_some(),
            frozen: out.frozen,
            war_ended: out.ends_war,
            battles: i32::from(won.iter().sum::<i16>()) * 2,
            decided_at: turn_end + Duration::minutes(1),
        });
        board = out.board_after;
        let last = wars.last_mut().unwrap();
        if let Some(w) = out.decided {
            last.decided = Some(Decision { side: w, turn_end, week, season: 1, round, turn });
        }
        if out.ends_war {
            last.ended_at = Some(turn_end);
            last.winner = last.decided.map(|d| d.side);
            wars.push(WarRow::new(war + 1, turn_end));
            board = Board::start(map);
        }
    }
    (wars, turns, board)
}

/// A deterministic script: 3 sectors per turn, HSD the strongest side, now
/// and then a sector nobody won. Rounds from `first_round`, turn 1 on.
fn script(first_round: i16, n: usize, seed: u64) -> Vec<Step> {
    let mut x = seed;
    let mut next = move || {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) % 100
    };
    (0..n)
        .map(|i| {
            let round = first_round + (i / 8) as i16;
            let turn = (i % 8) as i16 + 1;
            let mut won = [0i16; 3];
            let mut points = [0i64; 3];
            for _ in 0..3 {
                let r = next();
                let w = if turn < RB_START_TURN {
                    if r < 55 { Some(HSD) } else if r < 95 { Some(PRF) } else { None }
                } else if r < 45 {
                    Some(HSD)
                } else if r < 72 {
                    Some(PRF)
                } else if r < 96 {
                    Some(RB)
                } else {
                    None
                };
                if let Some(w) = w {
                    won[w] += 1;
                    points[w] += 100 + next() as i64;
                }
            }
            (round, turn, won, points)
        })
        .collect()
}

/// Every key anywhere in a document.
fn keys(v: &Value, out: &mut HashSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                out.insert(k.clone());
                keys(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| keys(x, out)),
        _ => {}
    }
}

/// Schema 2 keys (plus the schema 1 keys the archive takes over, plus region ids).
const KEYS2: &[&str] = &[
    "schema", "kind", "generated_at", "campaign", "id", "name", "war", "number", "status", "started_at", "ended_at",
    "winner", "weeks", "first", "season", "round", "turn", "current", "week", "sides", "regions", "hq", "in_war",
    "out_week", "turn_wins", "order", "map", "start", "neighbours", "missions", "lore", "owners", "live", "ends_at",
    "placement", "won", "possible", "points", "change", "region", "from", "to", "war_won", "options", "rounds",
    // W880: fields, rule b, operation names, zones of the strategic board.
    "model", "decided", "ends_with", "turns_left", "operation", "fields", "neutral", "takes", "zone", "owner_change",
    "k", "frozen", "war_ended", "decides", "ends_war", "decides_with", "last_week", "board", "fields_per_zone",
    "zones", "fields_before", "fields_after",
    // W880 addenda: orders, stakes, moves (KRIEG_UND_KAMPAGNE.md 8.7), operation numbers.
    "orders", "kind", "from_turn", "until_turn", "stakes", "sector", "attacker", "defender", "moves", "n", "number",
    "season",
    "first_week", "last_week", "archive", "chronicle", "chronicle_omitted", "event", "leaderboards", "overall", "hsd", "prf", "rb",
    "rank", "pilot", "side", "kills", "deaths", "wins", "sorties", "vt_mix", "vt", "battles", "totals", "pilots",
    "wars", "path", "turns", "sector_wins", "war_points", "meta", "decided_at", "owners_before", "owners_after",
    "sectors", "matches",
    // W880 addendum 5: what separates two neighbouring places of the live turn (a tie is visible).
    "separated_by",
    // W880 addendum 6: leaderboards of turns, rounds and wars (links in the index, the files).
    "leaderboard", "scope", "page", "pages", "next", "pilots_total", "page_size", "side_rank", "hits", "shots",
    "base_captures", "capture_count", "tippings", "best_streak", "top_vt", "awards", "award_firsts", "award_places",
    "categories", "per_turn", "pilot_weeks",
];

fn assert_keys(doc: &Value) {
    let mut seen = HashSet::new();
    keys(doc, &mut seen);
    let map = MetaMap::hai_shi_dao();
    for k in seen {
        let ok = KEYS2.contains(&k.as_str()) || KEYS.contains(&k.as_str()) || map.index(&k).is_some();
        assert!(ok, "unexpected key {k:?} in a schema 2 document");
    }
}

fn pilot(n: u128, name: Option<&str>, side: &str, points: i64, kills: i64) -> WarPilot {
    WarPilot {
        player: Uuid::from_u128(0x5342_4c01_0000_0000_0000_0000_0000_0000 | n),
        name: name.map(str::to_owned),
        side: Some(side.to_owned()),
        points,
        kills,
        deaths: kills / 2,
        wins: kills / 3,
        sorties: kills / 2 + 3,
    }
}

fn example_stats() -> WarStats {
    WarStats {
        pilots: vec![
            pilot(1, Some("Kestrel"), "hsd", 18_400, 61),
            pilot(2, Some("Mako"), "prf", 15_900, 55),
            pilot(3, Some("Ironside"), "rb", 17_250, 49),
            pilot(4, None, "hsd", 9_800, 30),
            pilot(5, Some("Vantage"), "rb", 12_100, 41),
            pilot(6, Some("Halberd"), "prf", 8_700, 26),
        ],
        vts: vec![
            ("hsd".into(), "Vitzh".into(), 140),
            ("hsd".into(), "Scare Face".into(), 96),
            ("prf".into(), "Decider".into(), 121),
            ("prf".into(), "Falchion".into(), 88),
            ("rb".into(), "Vitzh".into(), 64),
            ("rb".into(), "Decider".into(), 57),
        ],
        battles: 1_284,
    }
}

/// The example campaign: war 1 to its end, war 2 running, its next turn live.
struct Example {
    wars: Vec<WarRow>,
    turns: Vec<DecidedTurn>,
    live: LiveTurn,
    now: DateTime<Utc>,
}

/// The schema 1 document of the synthetic snapshot of `public_tests.rs`
/// (round 1 of the example, every turn closed).
fn example_doc1() -> (Value, Vec<(String, String, i64)>) {
    let mut snap = snapshot();
    snap.period.turn = 9;
    let (doc1, _) = super::public::build_all(&cfg(), &snap, &mut names());
    let vts = snap
        .side_vts
        .iter()
        .map(|(f, t, k)| (f.clone(), super::public::vt_display_name(&snap.vt_names, *t), *k))
        .collect();
    (doc1, vts)
}

/// Round 1 of the example from the sectors of that snapshot (strict leaders and
/// war points), as the hook counts them from `wartide`.
fn snapshot_round() -> Vec<Step> {
    let (doc1, _) = example_doc1();
    (1..=8i16)
        .map(|turn| {
            let mut won = [0i16; 3];
            let mut points = [0i64; 3];
            for sec in doc1["sectors"].as_array().unwrap().iter().filter(|x| x["turn"] == turn) {
                for (i, side) in SIDES.iter().enumerate() {
                    if in_war(i, turn) {
                        points[i] += sec["points"][side].as_i64().unwrap_or(0);
                        won[i] += i16::from(sec["leader"] == *side);
                    }
                }
            }
            (1, turn, won, points)
        })
        .collect()
}

fn example() -> Example {
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    // Round 1 from the snapshot, then the script; played until war 2 has 13 turns behind it.
    let mut all = snapshot_round();
    all.extend(script(2, 200, 822));
    let mut n = 1;
    loop {
        let (wars, turns, _) = play(start, &all[..n]);
        if wars.len() == 2 && turns.iter().filter(|t| t.war == 2).count() == 13 {
            break;
        }
        n += 1;
    }
    let (wars, turns, _) = play(start, &all[..n]);
    let (round, turn, won, points) = all[n];
    let ends_at = start + Duration::weeks(n as i64 + 1);
    // The live turn after a few days: one sector decided so far.
    let mut w = [0i16; 3];
    let lead = (0..3).max_by_key(|&s| (won[s], -(s as i16))).unwrap();
    w[lead] = won[lead].min(1);
    let p = points.map(|x| x / 2);
    let live = LiveTurn { war: 2, week: 14, season: 1, round, turn, ends_at, score: TurnScore::new(turn, w, p).unwrap() };
    Example { wars, turns, live, now: ends_at - Duration::days(3) }
}

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata").join("schema2").join(name)
}

/// Compare with the file in testdata (written first with W822_WRITE_EXAMPLE=1).
fn check_testdata(name: &str, doc: &Value) {
    let path = testdata(name);
    if std::env::var("W822_WRITE_EXAMPLE").is_ok_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = serde_json::to_string_pretty(doc).unwrap();
        text.push('\n');
        std::fs::write(&path, text).unwrap();
    }
    let want: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("testdata/schema2/{name}"))).unwrap();
    assert_eq!(doc, &want, "testdata/schema2/{name} is out of date (W822_WRITE_EXAMPLE=1)");
}

fn example_docs() -> (Value, Value, Value) {
    let map = MetaMap::hai_shi_dao();
    let ex = example();
    let (c, n, s, now) = header(ex.now);
    let h = Header { campaign: &c, name: &n, side_names: &s, now, turn_secs: Some(7 * 86_400) };
    let mut nm = names();
    let t1: Vec<DecidedTurn> = ex.turns.iter().filter(|t| t.war == 1).cloned().collect();
    let t2: Vec<DecidedTurn> = ex.turns.iter().filter(|t| t.war == 2).cloned().collect();
    let o = ops(&ex.turns, Some(&ex.live));
    let war1 = build_war(&h, map, &ex.wars[0], &t1, None, &example_stats(), &mut nm, 10, &o);
    let war2 = build_war(&h, map, &ex.wars[1], &t2, Some(&ex.live), &example_stats(), &mut nm, 10, &o);
    let index = build_index(&h, &[(ex.wars[0].clone(), t1), (ex.wars[1].clone(), t2)], &o);
    (index, war1, war2)
}

/// W880: war 1 of the example in the week after its decision: decided,
/// frozen, the live turn shows nothing moving; it ends with the round.
fn example_decided() -> Value {
    let map = MetaMap::hai_shi_dao();
    let ex = example();
    let t1: Vec<DecidedTurn> = ex.turns.iter().filter(|t| t.war == 1).cloned().collect();
    let at = t1.iter().position(|t| t.war_won).expect("war 1 decided");
    let n = if t1[at].turn < 8 { at + 2 } else { at + 1 };
    let turns = &t1[..n];
    let last = turns.last().unwrap();
    let mut war = ex.wars[0].clone();
    (war.ended_at, war.winner) = (None, None);
    let (round, turn) = next_turn(last.round, last.turn);
    let ends_at = last.turn_end + Duration::weeks(1);
    let live = LiveTurn {
        war: 1,
        week: last.week + 1,
        season: 1,
        round,
        turn,
        ends_at,
        score: TurnScore::new(turn, [1, 1, 0], [120, 80, 0]).unwrap(),
    };
    let (c, nm, s, now) = header(ends_at - Duration::days(4));
    let h = Header { campaign: &c, name: &nm, side_names: &s, now, turn_secs: Some(7 * 86_400) };
    build_war(&h, map, &war, turns, Some(&live), &example_stats(), &mut names(), 10, &ops(turns, Some(&live)))
}

#[test]
fn meta_export_example_matches_testdata() {
    let (index, war1, war2) = example_docs();
    let decided = example_decided();
    for d in [&index, &war1, &war2, &decided] {
        assert_keys(d);
        assert!(render(d).unwrap().len() < MAX_BYTES);
    }
    check_testdata("index.json", &index);
    check_testdata("war-1.json", &war1);
    check_testdata("war.json", &war2);
    check_testdata("war-decided.json", &decided);
}

#[test]
fn meta_export_example_decided_war() {
    let doc = example_decided();
    let d = &doc["war"]["decided"];
    let side = d["side"].as_str().unwrap();
    assert_eq!(doc["war"]["status"], "running");
    assert_eq!(doc["war"]["model"], "fields");
    assert_eq!(d["ends_with"]["turn"], 8);
    assert_eq!(d["ends_with"]["round"], d["round"]);
    assert_eq!(d["operation"], json!(super::operation::code_word(d["round"].as_i64().unwrap() as i32)));
    // The side holds all 33 fields; the live turn moves nothing.
    let sides = doc["sides"].as_array().unwrap();
    assert_eq!(sides.iter().find(|s| s["id"] == side).unwrap()["fields"], 33);
    let live = &doc["live"];
    assert_eq!((live["frozen"].as_bool(), live["k"].as_i64()), (Some(true), Some(0)));
    assert_eq!(live["takes"], json!([]));
    assert_eq!(live["options"], json!([]));
    assert_eq!(live["fields"], doc["fields"]);
    // Turns left in the round and the end of the round (one turn = one week).
    let left = 8 - live["turn"].as_i64().unwrap();
    assert_eq!(d["turns_left"], left);
    let ends: DateTime<Utc> = live["ends_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(d["ends_at"].as_str().unwrap(), (ends + Duration::weeks(left)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    // The chronicle: decided once, then frozen.
    let ch = doc["chronicle"].as_array().unwrap();
    let at = ch.iter().position(|e| e["event"] == "war_decided").unwrap();
    assert_eq!(ch[at]["week"], d["week"]);
    let all: Vec<i64> = SIDES.iter().map(|s| if *s == side { 33 } else { 0 }).collect();
    assert_eq!(ch[at]["fields"], json!(all));
    for e in &ch[at + 1..] {
        assert_eq!((e["event"].as_str(), e["k"].as_i64()), (Some("frozen"), Some(0)));
    }
}

#[test]
fn meta_export_example_content() {
    let (index, war1, war2) = example_docs();
    let ex = example();
    // War 1: ended with a round (turn 8), the winner holds all 11 zones and 33 fields, two sides fell.
    assert_eq!(war1["war"]["status"], "ended");
    let winner = war1["war"]["winner"].as_str().unwrap();
    assert_eq!(war1["war"]["decided"]["side"], winner);
    assert_eq!(war1["owners"].as_object().unwrap().values().filter(|v| *v == winner).count(), 11);
    assert_eq!(war1["sides"].as_array().unwrap().iter().find(|s| s["id"] == winner).unwrap()["fields"], 33);
    let chronicle = war1["chronicle"].as_array().unwrap();
    assert_eq!(chronicle.len() as u64, war1["war"]["weeks"].as_u64().unwrap());
    let last = chronicle.last().unwrap();
    assert_eq!((last["turn"].as_i64(), last["war_ended"].as_bool()), (Some(8), Some(true)));
    assert_eq!(chronicle.iter().filter(|e| e["event"] == "war_decided").count(), 1);
    let fallen = chronicle.iter().filter(|e| e["event"] == "hq_fallen").count();
    assert!((1..=2).contains(&fallen), "one or two sides out before the decision: {fallen}");
    assert_eq!(war1["live"], Value::Null);
    // A week takes 1 to 3 fields (3 sectors per turn: 1:1 -> 1, 2:1 -> 2, x:0 -> 3); every k occurs.
    let mut ks = HashSet::new();
    for e in chronicle {
        let n = e["takes"].as_array().unwrap().len() as i64;
        let k = e["k"].as_i64().unwrap();
        assert!(n <= k && (0..=3).contains(&k), "{e}");
        ks.insert(k);
    }
    assert!(ks.contains(&2) && ks.contains(&3), "{ks:?}");
    for sec in war1["rounds"].as_array().unwrap() {
        assert_eq!(sec["operation"], json!(super::operation::code_word(sec["round"].as_i64().unwrap() as i32)));
    }
    assert_eq!(war1["sides"].as_array().unwrap().iter().filter(|s| s["in_war"] == false).count(), 2);
    // Weeks count on, rounds are sections of the chronicle.
    for (i, e) in chronicle.iter().enumerate() {
        assert_eq!(e["week"].as_u64(), Some(i as u64 + 1));
    }
    let sections = war1["rounds"].as_array().unwrap();
    assert_eq!(sections[0]["first_week"], 1);
    assert_eq!(sections[0]["archive"], "rounds/season-1-round-1.json");
    // RB is not compared in turns 1 and 2.
    for e in chronicle.iter().filter(|e| e["turn"].as_i64().unwrap() < 3) {
        assert!(!e["placement"].as_array().unwrap().contains(&json!("rb")), "{e}");
        assert_eq!(e["possible"], json!([3, 3, 0]));
    }
    // The chronicle replays to the fields: start + takes.
    let map = MetaMap::hai_shi_dao();
    let mut f: Value = json!({});
    for r in &map.regions {
        f[&r.id] = json!({"hsd": 0, "prf": 0, "rb": 0, "neutral": 0});
        f[&r.id][r.start.map_or("neutral", |s| SIDES[s])] = json!(3);
    }
    for e in chronicle {
        for t in e["takes"].as_array().unwrap() {
            let z = t[0].as_str().unwrap();
            let from = t[1].as_str().unwrap_or("neutral");
            f[z][from] = json!(f[z][from].as_i64().unwrap() - 1);
            let to = t[2].as_str().unwrap();
            f[z][to] = json!(f[z][to].as_i64().unwrap() + 1);
        }
    }
    assert_eq!(f, war1["fields"]);
    // The board: the zones with names from meta_board.json, in map order.
    assert_eq!(war1["board"]["zones"].as_array().unwrap().len(), 11);
    assert_eq!(war1["board"]["zones"][0]["kind"], "hq");
    // War 2: running, 13 weeks, the live turn with every placement it can still end with.
    assert_eq!((war2["war"]["status"].as_str(), war2["war"]["weeks"].as_u64()), (Some("running"), Some(13)));
    assert_eq!(war2["war"]["current"]["week"], 14);
    let live = &war2["live"];
    assert_eq!(live["week"], 14);
    let compared = war2["sides"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["in_war"] == true && (s["id"] != "rb" || ex.live.turn >= RB_START_TURN))
        .count();
    assert_eq!(live["options"].as_array().unwrap().len(), [0, 1, 2, 6][compared]);
    assert_eq!(live["placement"].as_array().unwrap().len(), compared);
    for o in live["options"].as_array().unwrap() {
        assert!(o["takes"].as_array().unwrap().len() <= 3);
    }
    assert_eq!(live["operation"], json!(super::operation::code_word(i32::from(ex.live.round))));
    // Index: war 2 is current.
    assert_eq!(index["current"], 2);
    assert_eq!(index["wars"][0]["model"], "fields");
    assert_eq!(index["wars"][0]["path"], "1/war.json");
    assert_eq!(index["wars"][0]["winner"], winner);
    // Placeholders and names as in schema 1; no ids.
    let text = serde_json::to_string(&war2).unwrap();
    assert!(text.contains("Kestrel"));
    assert_no_ids(&text, &example_stats().pilots.iter().map(|p| p.player).collect::<Vec<_>>());
    assert_eq!(war2["leaderboards"]["overall"][0]["pilot"], "Kestrel");
    assert_eq!(war2["leaderboards"]["rb"].as_array().unwrap().len(), 2);
}

/// Round 1 of the example as an archive, with the synthetic schema 1 snapshot
/// of `public_tests.rs` as the round's campaign data.
fn example_round_doc() -> Value {
    let map = MetaMap::hai_shi_dao();
    let ex = example();
    let (doc1, vts) = example_doc1();
    let mut b = Board::start(map);
    let turns: Vec<(DecidedTurn, Board, Board)> = ex
        .turns
        .iter()
        .filter(|t| t.round == 1)
        .map(|t| {
            let before = b.clone();
            for tk in &t.takes {
                b.apply(tk);
            }
            (t.clone(), before, b.clone())
        })
        .collect();
    let (c, nm, s, now) = header(turns.last().unwrap().0.decided_at + Duration::minutes(5));
    let h = Header { campaign: &c, name: &nm, side_names: &s, now, turn_secs: None };
    let mut doc = build_round(&h, map, 1, 1, &turns, &doc1, &vts, &Operations::from_turns([(1, 1)]));
    render_round(&mut doc).unwrap();
    doc
}

#[test]
fn meta_export_round_example_matches_testdata() {
    let doc = example_round_doc();
    assert_keys(&doc);
    check_testdata("season-1-round-1.json", &doc);
    let turns = doc["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 8);
    for (i, t) in turns.iter().enumerate() {
        assert_eq!(t["meta"]["week"].as_u64(), Some(i as u64 + 1));
        assert_eq!(t["meta"]["war"], 1);
    }
    assert_eq!(turns[0]["meta"]["owners_before"]["com-dang"], "rb");
    assert_eq!(turns[0]["meta"]["owners_after"], turns[1]["meta"]["owners_before"]);
    assert_eq!(turns[0]["meta"]["fields_before"]["com-dang"], json!({"hsd": 0, "prf": 0, "rb": 3, "neutral": 0}));
    assert_eq!(turns[0]["meta"]["fields_after"], turns[1]["meta"]["fields_before"]);
    assert_eq!(doc["operation"], "Ashfall");
    assert_eq!(doc["number"], 1);
    assert_eq!(doc["wars"], json!([1]));
    // The meta part counts the same sectors as the archive shows.
    for t in turns {
        assert_eq!(t["meta"]["won"], t["sector_wins"], "{t}");
    }
}

#[test]
fn meta_export_round_decided_with_empty_placement() {
    // Review 13.12. (W880): a decided turn without placement and without a
    // holder on the board must not panic (no index into `rank`).
    let map = MetaMap::hai_shi_dao();
    let ex = example();
    let mut t = ex.turns[0].clone();
    t.rank = Vec::new();
    t.war_won = true;
    t.change = None;
    let (c, n, s, now) = header(ex.now);
    let h = Header { campaign: &c, name: &n, side_names: &s, now, turn_secs: None };
    let doc = build_round(&h, map, 1, 1, &[(t, Board::start(map), Board::start(map))], &Value::Null, &[], &Operations::from_turns([(1, 1)]));
    assert_keys(&doc);
    assert_eq!(doc["turns"][0]["meta"]["decided"], true);
}

#[test]
fn meta_export_round_archive_without_campaign_data() {
    // After a season reset the round's campaign data is gone: the archive keeps the meta part.
    let map = MetaMap::hai_shi_dao();
    let ex = example();
    let t = ex.turns[0].clone();
    let (c, n, s, now) = header(ex.now);
    let h = Header { campaign: &c, name: &n, side_names: &s, now, turn_secs: None };
    let doc = build_round(&h, map, 1, 1, &[(t, Board::start(map), Board::start(map))], &Value::Null, &[], &Operations::from_turns([(1, 1)]));
    assert_keys(&doc);
    assert_eq!(doc["turns"][0]["meta"]["week"], 1);
    assert_eq!(doc["turns"][1]["meta"], Value::Null);
    assert_eq!(doc["sectors"], json!([]));
    assert_eq!(doc["totals"], json!({"battles": 0, "pilots": 0}));
}

#[test]
fn meta_export_long_war_stays_under_the_limit() {
    // A war of 15 years (780 turns) with full boards and 3 fields every week: the chronicle stays compact.
    let map = MetaMap::hai_shi_dao();
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    let mut turns = Vec::new();
    for i in 0..780 {
        // Ping-pong over Wei Gu Pass between HSD and RB, all 3 fields: never an end.
        let (to, from) = if i % 2 == 0 { (RB, HSD) } else { (HSD, RB) };
        let region = map.index("wei-gu-pass").unwrap();
        turns.push(DecidedTurn {
            turn_end: start + Duration::weeks(i + 1),
            war: 1,
            week: i as i32 + 1,
            season: 1 + (i / 40) as i16,
            round: 1 + ((i / 8) % 5) as i16,
            turn: (i % 8) as i16 + 1,
            score: TurnScore::new(3, [1, 0, 2], [100, 50, 200]).unwrap(),
            rank: vec![to, PRF, from],
            change: None,
            k: 3,
            takes: vec![Take { region, from: Some(from), to }; 3],
            war_won: false,
            frozen: false,
            war_ended: false,
            battles: 40,
            decided_at: start,
        });
    }
    let stats = WarStats {
        pilots: (0..400).map(|n| pilot(n, Some(&format!("Pilot Number {n:04}")), SIDES[n as usize % 3], 1_000_000, 900)).collect(),
        vts: (0..40).map(|n| (SIDES[n % 3].to_string(), format!("Vehicle Name {n:02}"), 999_999)).collect(),
        battles: 999_999,
    };
    let live = LiveTurn { war: 1, week: 781, season: 1, round: 2, turn: 4, ends_at: start, score: TurnScore::new(4, [1, 1, 1], [1, 2, 3]).unwrap() };
    let (c, n, s, now) = header(start);
    let h = Header { campaign: &c, name: &n, side_names: &s, now, turn_secs: Some(7 * 86_400) };
    let war = WarRow::new(1, start);
    let mut doc = build_war(&h, map, &war, &turns, Some(&live), &stats, &mut names(), 25, &ops(&turns, Some(&live)));
    assert!(render(&doc).is_err(), "the per-turn details of 98 rounds alone are too much");
    let bytes = render_war(&mut doc).unwrap();
    eprintln!("war.json of 780 weeks: {} bytes", bytes.len());
    assert!(bytes.len() <= MAX_BYTES, "{} bytes", bytes.len());
    let rounds = doc["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 98);
    // The oldest rounds gave way first; the newest keep their turns (stakes, moves) and orders.
    assert!(rounds[0]["turns"].is_null() && rounds[0]["orders"].is_null());
    let last = rounds.last().unwrap();
    assert_eq!(last["turns"].as_array().unwrap().len(), 4);
    assert_eq!(last["turns"][0]["moves"], json!([{"zone": "wei-gu-pass", "from": "hsd", "to": "rb", "n": 3}]));
    let kept = rounds.iter().filter(|r| !r["turns"].is_null()).count();
    // 780 weeks with 400 pilots and 40 VTs is the extreme: the newest rounds keep their details.
    assert!(kept >= 4, "{kept} rounds keep their turns");
    // The chronicle stays whole.
    assert_eq!(doc["chronicle"].as_array().unwrap().len(), 780);
    assert_eq!(doc["fields"]["wei-gu-pass"], json!({"hsd": 3, "prf": 0, "rb": 0, "neutral": 0}));
}

#[test]
fn meta_export_war_chronicle_gives_way_when_too_long() {
    // Review 13.12. (W880): a war of 120 years (6240 weeks) exceeds the limit with
    // the chronicle alone; its oldest entries give way, the newest stay.
    let map = MetaMap::hai_shi_dao();
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    let region = map.index("wei-gu-pass").unwrap();
    let n = 6240usize;
    let turns: Vec<DecidedTurn> = (0..n as i64)
        .map(|i| {
            let (to, from) = if i % 2 == 0 { (RB, HSD) } else { (HSD, RB) };
            DecidedTurn {
                turn_end: start + Duration::weeks(i + 1),
                war: 1,
                week: i as i32 + 1,
                season: 1 + (i / 40) as i16,
                round: 1 + ((i / 8) % 5) as i16,
                turn: (i % 8) as i16 + 1,
                score: TurnScore::new(3, [1, 0, 2], [100, 50, 200]).unwrap(),
                rank: vec![to, PRF, from],
                change: None,
                k: 3,
                takes: vec![Take { region, from: Some(from), to }; 3],
                war_won: false,
                frozen: false,
                war_ended: false,
                battles: 40,
                decided_at: start,
            }
        })
        .collect();
    let stats = WarStats::default();
    let (c, nm, s, now) = header(start);
    let h = Header { campaign: &c, name: &nm, side_names: &s, now, turn_secs: Some(7 * 86_400) };
    let war = WarRow::new(1, start);
    let mut doc = build_war(&h, map, &war, &turns, None, &stats, &mut names(), 25, &ops(&turns, None));
    let newest = doc["chronicle"].as_array().unwrap().last().cloned().unwrap();
    assert!(render(&doc).is_err());
    let bytes = render_war(&mut doc).unwrap();
    assert!(bytes.len() <= MAX_BYTES, "{} bytes", bytes.len());
    assert_keys(&doc);
    let kept = doc["chronicle"].as_array().unwrap();
    let omitted = doc["chronicle_omitted"].as_u64().unwrap() as usize;
    assert!(omitted > 0 && !kept.is_empty());
    assert_eq!(kept.len() + omitted, n, "every week is either kept or counted");
    assert_eq!(kept.last().unwrap(), &newest, "the newest week stays");
    assert!(doc["rounds"].as_array().unwrap().iter().all(|r| r["turns"].is_null()), "round details went first");
    // A document that fits has no hint.
    let mut small = json!({"rounds": [], "chronicle": [[1]]});
    render_war(&mut small).unwrap();
    assert!(small.get("chronicle_omitted").is_none());
}

#[test]
fn meta_export_decided_end_time_never_overflows() {
    // Review 13.12. (W880): absurd turn lengths give no end time instead of a panic.
    let e = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    assert_eq!(decided_ends_at(e, 7 * 86_400, 2), Some(e + Duration::weeks(2)));
    assert_eq!(decided_ends_at(e, 7 * 86_400, 0), Some(e));
    assert_eq!(decided_ends_at(e, i64::MAX, 7), None);
    assert_eq!(decided_ends_at(e, i64::MAX / 8, 7), None);
    assert_eq!(decided_ends_at(e, 100_000 * 365 * 86_400, 7), None, "far beyond the chrono range");
}

#[test]
fn meta_export_size_limit_and_write_once() {
    let big = json!({"x": "a".repeat(MAX_BYTES)});
    assert!(render(&big).unwrap_err().contains("too large"));
    // Round archives: matches give way until it fits.
    let m = json!({"pad": "b".repeat(2000)});
    let mut doc = json!({"kind": "round", "matches": vec![m; 200]});
    let bytes = render_round(&mut doc).unwrap();
    assert!(bytes.len() <= MAX_BYTES);
    assert!(doc["matches"].as_array().unwrap().len() < 200);

    let dir = std::env::temp_dir().join(format!("w822-once-{}", fresh()));
    let p = dir.join("round-1.json");
    assert!(write_once(&p, b"first\n").unwrap());
    assert!(!write_once(&p, b"second\n").unwrap());
    assert_eq!(std::fs::read(&p).unwrap(), b"first\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---- Database ----------------------------------------------------------------

/// Empty schema meta (the database tests own it while they hold [`META_DB`]).
async fn reset_meta(pool: &sqlx::PgPool) {
    sqlx::query("TRUNCATE meta.war, meta.region, meta.turn, meta.turn_take, meta.turn_sector, meta.turn_pilot, meta.turn_pilot_vt, meta.turn_annulled, meta.public_file, meta.war_pilot, meta.war_pilot_legacy, meta.war_vt").execute(pool).await.unwrap();
}

/// Sector `sector` (0..24) of `round` goes to `winner` with 100 points.
async fn tide(pool: &sqlx::PgPool, round: i16, sector: i16, winner: usize, points: i32) {
    let mut pts = [0i32; 3];
    pts[winner] = points;
    sqlx::query(
        "INSERT INTO wartide (round, \"map\", hsd, prf, rb) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (round, \"map\") DO UPDATE SET hsd = wartide.hsd + excluded.hsd,
             prf = wartide.prf + excluded.prf, rb = wartide.rb + excluded.rb",
    )
    .bind(round)
    .bind(sector)
    .bind(pts[0])
    .bind(pts[1])
    .bind(pts[2])
    .execute(pool)
    .await
    .unwrap();
}

/// Write the sector wins `won` of (round, turn) as war tide (the first sectors of the turn).
async fn tides(pool: &sqlx::PgPool, round: i16, turn: i16, won: [i16; 3], points: [i64; 3]) {
    let mut sector = (turn - 1) * 3;
    for s in 0..3 {
        for k in 0..won[s] {
            // The points of a side spread over its sectors (at least 1 each).
            let p = (points[s] / i64::from(won[s])).max(1) + i64::from(k == 0) * (points[s] % i64::from(won[s]));
            tide(pool, round, sector, s, p as i32).await;
            sector += 1;
        }
    }
}

/// A block of campaign rounds nobody else uses.
fn fresh_rounds() -> i16 {
    10_000 + (fresh() % 20_000) as i16
}

fn at(base: DateTime<Utc>, week: i64) -> DateTime<Utc> {
    base + Duration::weeks(week)
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 7, 6, 0, 0).unwrap() + Duration::seconds((fresh() % 1_000_000) as i64)
}

async fn conn(pool: &sqlx::PgPool) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
    pool.acquire().await.unwrap()
}

#[tokio::test]
async fn db_meta_turn_end_rules() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    let map = MetaMap::hai_shi_dao();
    // No war yet: the first decided turn opens war 1.
    assert_eq!(meta_store::live_turn(&pool, (base, 1, at(t, 1)), 0).await.unwrap(), None);
    // Turn 1: HSD 3, PRF 0 and RB tide that does not count (RB is not in the war yet).
    tides(&pool, base, 1, [3, 0, 0], [300, 0, 0]).await;
    tide(&pool, base, 2, RB, 500).await;
    let d1 = meta_store::turn_end(&mut *conn(&pool).await, base, 1, at(t, 1), 0).await.unwrap();
    assert_eq!((d1.war, d1.week, d1.season), (1, 1, 1));
    assert_eq!(d1.score.quotas.map(|q| (q.won, q.possible)), [(3, 3), (0, 3), (0, 0)]);
    assert_eq!(d1.rank, [HSD, PRF]);
    // 3/3 against 0/3: k = 3. HSD and PRF do not border: HSD takes 3 neutral fields of Zhong Huan
    // Plains (HSD's order is Com D'Ang of RB, which holds no neutral field).
    assert_eq!(d1.k, 3);
    let zhp = map.index("zhong-huan-plains").unwrap();
    assert_eq!(d1.takes, vec![Take { region: zhp, from: None, to: HSD }; 3]);
    assert_eq!(meta_store::board(&mut *conn(&pool).await, 1).await.unwrap().fields[zhp], Fields::all(Some(HSD), 3));
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn_take WHERE turn_end = $1").bind(at(t, 1)).fetch_one(&pool).await.unwrap();
    assert_eq!(n, 3);
    let (owner, since): (Option<String>, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT owner, since_turn_end FROM meta.region WHERE war = 1 AND region = 'zhong-huan-plains'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((owner.as_deref(), since), (Some("hsd"), Some(at(t, 1))));
    // Idempotent: the same turn again (restart) returns the same and changes nothing.
    tide(&pool, base, 0, PRF, 900).await;
    assert_eq!(meta_store::turn_end(&mut *conn(&pool).await, base, 1, at(t, 1), 0).await.unwrap(), d1);
    // Refused: another turn with the same end, an older end, a bad turn.
    for (r, tn, e) in [(base, 2, at(t, 1)), (base, 2, at(t, 0)), (base, 9, at(t, 3)), (0, 1, at(t, 3))] {
        let res = meta_store::turn_end(&mut *conn(&pool).await, r, tn, e, 0).await;
        assert!(matches!(res, Err(MetaError::Rule(_))), "{r} {tn} {e}: {res:?}");
    }
    // The live state of turn 2 as it stands, then decided: no live state any more.
    tides(&pool, base, 2, [0, 2, 0], [0, 300, 0]).await;
    let live = meta_store::live_turn(&pool, (base, 2, at(t, 2)), 0).await.unwrap().unwrap();
    assert_eq!((live.war, live.week, live.score.quotas[PRF].won), (1, 2, 2));
    let d2 = meta_store::turn_end(&mut *conn(&pool).await, base, 2, at(t, 2), 0).await.unwrap();
    assert_eq!(d2.week, 2);
    assert_eq!(meta_store::live_turn(&pool, (base, 2, at(t, 2)), 0).await.unwrap(), None);
    // Turn 3 without any sector win: nothing changes.
    let d3 = meta_store::turn_end(&mut *conn(&pool).await, base, 3, at(t, 3), 0).await.unwrap();
    assert_eq!((d3.rank.len(), d3.k, d3.takes.len(), d3.change), (3, 0, 0, None));
    // Concurrent hooks for the same turn: one decides, both see the same.
    tides(&pool, base, 4, [0, 0, 3], [0, 0, 300]).await;
    let (mut c1, mut c2) = (conn(&pool).await, conn(&pool).await);
    let (a, b) = tokio::join!(
        meta_store::turn_end(&mut c1, base, 4, at(t, 4), 0),
        meta_store::turn_end(&mut c2, base, 4, at(t, 4), 0)
    );
    assert_eq!(a.unwrap(), b.unwrap());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn").fetch_one(&pool).await.unwrap();
    assert_eq!(n, 4);
    // The round counter starts over (season reset): a new season of the meta map, same war.
    let low = base - 5_000;
    let d5 = meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 5), 0).await.unwrap();
    assert_eq!((d5.war, d5.week, d5.season, d5.round), (1, 5, 2, low));
}

#[tokio::test]
async fn db_meta_hook_in_the_job_transaction() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    tides(&pool, base, 1, [1, 2, 0], [100, 200, 0]).await;
    let count = |pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM meta.turn").fetch_one(&pool).await.unwrap()
    };
    // W821 runs the hook inside the step's transaction: a rollback leaves nothing behind.
    let mut c = conn(&pool).await;
    let mut tx = sqlx::Connection::begin(&mut *c).await.unwrap();
    meta_store::turn_hook(&mut tx, base, 1, at(t, 1), 0).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(count(pool.clone()).await, 0);
    let wars: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.war").fetch_one(&pool).await.unwrap();
    assert_eq!(wars, 0, "the war opened inside the rolled back step is gone too");
    // open_war at the campaign start: war 1, idempotent.
    let w = meta_store::open_war(&mut c, t).await.unwrap();
    assert_eq!((w.war, w.started_at), (1, t));
    assert_eq!(meta_store::open_war(&mut c, t + Duration::days(3)).await.unwrap(), w);
    // Committed: decided once; the step again (restart) changes nothing.
    let mut tx = sqlx::Connection::begin(&mut *c).await.unwrap();
    meta_store::turn_hook(&mut tx, base, 1, at(t, 1), 0).await.unwrap();
    tx.commit().await.unwrap();
    meta_store::turn_hook(&mut c, base, 1, at(t, 1), 0).await.unwrap();
    assert_eq!(count(pool.clone()).await, 1);
    // A rule violation is an error of the step (InvalidArgument), not a panic.
    let e = meta_store::turn_hook(&mut c, base, 2, at(t, 0), 0).await.unwrap_err();
    assert!(matches!(e, sqlx::Error::InvalidArgument(_)), "{e:?}");
}

/// Set the board of war `war`: 4 digits per region (hsd prf rb neutral) and
/// one owner letter per region, both in map order.
async fn set_board(pool: &sqlx::PgPool, war: i32, fields: &str, letters: &str) {
    let map = MetaMap::hai_shi_dao();
    let d: Vec<i16> = fields.bytes().map(|b| i16::from(b - b'0')).collect();
    for ((r, ch), f) in map.regions.iter().zip(letters.chars()).zip(d.chunks(4)) {
        let o = match ch { 'H' => Some("hsd"), 'P' => Some("prf"), 'R' => Some("rb"), _ => None };
        sqlx::query("UPDATE meta.region SET owner = $3, hsd = $4, prf = $5, rb = $6, neutral = $7 WHERE war = $1 AND region = $2")
            .bind(war)
            .bind(&r.id)
            .bind(o)
            .bind(f[0])
            .bind(f[1])
            .bind(f[2])
            .bind(f[3])
            .execute(pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn db_meta_side_out_decided_frozen_ends_with_the_round() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    let map = MetaMap::hai_shi_dao();
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    // RB holds only its HQ (Er Ting, 3 fields), HSD borders it: RB last with 0 in turn 3 -> k = 3, RB is out.
    set_board(&pool, 1, "30003000300030003000300000303000030003000300", "HHHHHHRHPPP").await;
    tides(&pool, base, 3, [2, 1, 0], [200, 100, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 3, at(t, 1), 0).await.unwrap();
    let hoch = map.index("er-ting-highlands").unwrap();
    assert_eq!((d.k, d.takes.clone()), (3, vec![Take { region: hoch, from: Some(RB), to: HSD }; 3]));
    assert!(!d.war_won);
    // RB wins every sector of turn 4, but is out: only HSD and PRF are compared.
    tides(&pool, base, 4, [0, 1, 2], [0, 100, 200]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 4, at(t, 2), 0).await.unwrap();
    assert_eq!(d.rank, [PRF, HSD]);
    // PRF holds only Lo Gui; HSD 3/3 against 0/3: the last 3 fields fall, HSD holds all 33 -> decided in turn 5.
    set_board(&pool, 1, "30003000300030003000300030003000300030000300", "HHHHHHHHHHP").await;
    tides(&pool, base, 5, [3, 0, 0], [300, 0, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 5, at(t, 3), 0).await.unwrap();
    assert_eq!(d.takes.len(), 3);
    assert!(d.war_won && !d.war_ended && !d.frozen);
    let w = &meta_store::wars(&pool).await.unwrap()[0];
    assert_eq!((w.ended_at, w.winner), (None, None), "rule b: decided, not ended");
    assert_eq!(w.decided, Some(Decision { side: HSD, turn_end: at(t, 3), week: 3, season: 1, round: base, turn: 5 }));
    // Frozen until the end of the round: PRF and RB are out, nothing moves; the live state shows it.
    let live = meta_store::live_turn(&pool, (base, 6, at(t, 4)), 0).await.unwrap().unwrap();
    assert_eq!((live.war, live.week), (1, 4));
    for (k, turn) in [(4, 6), (5, 7)] {
        tides(&pool, base, turn, [0, 3, 0], [0, 300, 0]).await;
        let d = meta_store::turn_end(&mut *conn(&pool).await, base, turn, at(t, k), 0).await.unwrap();
        assert!(d.frozen && d.takes.is_empty() && !d.war_won && !d.war_ended, "turn {turn}");
    }
    assert_eq!(meta_store::wars(&pool).await.unwrap().len(), 1);
    // Turn 8: the round ends, and with it the war; war 2 starts on the start board.
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 8, at(t, 6), 0).await.unwrap();
    assert!(d.frozen && d.war_ended);
    let wars = meta_store::wars(&pool).await.unwrap();
    assert_eq!(wars.len(), 2);
    assert_eq!((wars[0].winner, wars[0].ended_at), (Some(HSD), Some(at(t, 6))));
    assert_eq!((wars[1].war, wars[1].started_at, wars[1].winner, wars[1].decided), (2, at(t, 6), None, None));
    assert_eq!(meta_store::board(&mut *conn(&pool).await, 2).await.unwrap(), Board::start(map));
    // The next round is week 1 of war 2: PRF 3/3 against HSD 0/3, they do not border -> 3 fields of Zhong Huan Plains.
    let live = meta_store::live_turn(&pool, (base + 1, 1, at(t, 7)), 0).await.unwrap().unwrap();
    assert_eq!((live.war, live.week), (2, 1));
    tides(&pool, base + 1, 1, [0, 3, 0], [0, 300, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base + 1, 1, at(t, 7), 0).await.unwrap();
    assert_eq!((d.war, d.week, d.rank.clone()), (2, 1, vec![PRF, HSD]));
    let zhp = map.index("zhong-huan-plains").unwrap();
    assert_eq!(d.takes, vec![Take { region: zhp, from: None, to: PRF }; 3]);
}

#[tokio::test]
async fn db_meta_rule_b_round_counter_starts_over() {
    // Decided in turn 5; the round counter starts over before its turn 8 (season reset):
    // the war ends at its last decided turn and the new turn is week 1 of the next war.
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    set_board(&pool, 1, "30003000300030003000300030003000300030000300", "HHHHHHHHHHP").await;
    tides(&pool, base, 5, [3, 0, 0], [300, 0, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 5, at(t, 1), 0).await.unwrap();
    assert!(d.war_won);
    let low = base - 5_000;
    tides(&pool, low, 1, [2, 1, 0], [200, 100, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 2), 0).await.unwrap();
    assert_eq!((d.war, d.week, d.season, d.frozen), (2, 1, 2, false));
    let wars = meta_store::wars(&pool).await.unwrap();
    assert_eq!((wars[0].winner, wars[0].ended_at), (Some(HSD), Some(at(t, 1))));
    assert_eq!(wars[1].started_at, at(t, 1));
}

/// W880 addenda: the played sectors of every decided turn are stored
/// (island memory), turns of the running season without them are filled in
/// from `wartide`, earlier seasons are not; operation numbers count over the
/// season reset.
#[tokio::test]
async fn db_meta_w880_sectors_island_and_operations() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    let sectors = |end: DateTime<Utc>| {
        let pool = pool.clone();
        async move {
            let v: Vec<(i16, Option<String>)> =
                sqlx::query_as("SELECT sector, winner FROM meta.turn_sector WHERE turn_end = $1 ORDER BY sector")
                    .bind(end)
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            v
        }
    };
    // Turn 1: sector 0 HSD, sector 1 PRF, sector 2 only RB points (RB is not in the war yet: no leader).
    tide(&pool, base, 0, HSD, 100).await;
    tide(&pool, base, 1, PRF, 100).await;
    tide(&pool, base, 2, RB, 500).await;
    meta_store::turn_end(&mut *conn(&pool).await, base, 1, at(t, 1), 0).await.unwrap();
    let want1 = vec![(0, Some("hsd".to_owned())), (1, Some("prf".to_owned())), (2, None)];
    assert_eq!(sectors(at(t, 1)).await, want1);
    // A turn decided before W880 (no sectors stored): the next turn change fills it in.
    sqlx::query("DELETE FROM meta.turn_sector WHERE turn_end = $1").bind(at(t, 1)).execute(&pool).await.unwrap();
    sqlx::query("UPDATE meta.turn SET sectors = false WHERE turn_end = $1").bind(at(t, 1)).execute(&pool).await.unwrap();
    tides(&pool, base, 2, [0, 2, 0], [0, 200, 0]).await;
    meta_store::turn_end(&mut *conn(&pool).await, base, 2, at(t, 2), 0).await.unwrap();
    assert_eq!(sectors(at(t, 1)).await, want1);
    assert_eq!(sectors(at(t, 2)).await, vec![(3, Some("prf".to_owned())), (4, Some("prf".to_owned()))]);
    let island = meta_store::island(&mut *conn(&pool).await).await.unwrap();
    assert_eq!((island[0].fought, island[0].wins, island[0].last), (1, [1, 0, 0], Some(HSD)));
    assert_eq!((island[2].fought, island[2].last, island[2].streak), (1, None, 0));
    assert_eq!(island[5].fought, 0, "sector 5 was not played");
    // Season reset: the round counter starts over. Sector 0 goes to HSD again (memory over
    // seasons); turn 2 of season 1 marked unknown again stays unknown (its season is over).
    sqlx::query("DELETE FROM meta.turn_sector WHERE turn_end = $1").bind(at(t, 2)).execute(&pool).await.unwrap();
    sqlx::query("UPDATE meta.turn SET sectors = false WHERE turn_end = $1").bind(at(t, 2)).execute(&pool).await.unwrap();
    let low = base - 5_000;
    tide(&pool, low, 0, HSD, 100).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 3), 0).await.unwrap();
    assert_eq!(d.season, 2);
    assert!(sectors(at(t, 2)).await.is_empty());
    let island = meta_store::island(&mut *conn(&pool).await).await.unwrap();
    assert_eq!((island[0].fought, island[0].wins, island[0].streak), (2, [2, 0, 0], 2));
    // Operations: (1, base) and (2, low) so far; the next round is the third (Cobalt).
    let (ops, season) = meta_store::operations(&mut *conn(&pool).await, low, 2).await.unwrap();
    assert_eq!((season, ops.number(1, base), ops.number(2, low), ops.count()), (2, Some(1), Some(2), 2));
    let (ops, season) = meta_store::operations(&mut *conn(&pool).await, low + 1, 1).await.unwrap();
    assert_eq!((season, ops.number(2, low + 1), ops.word(2, low + 1).as_deref()), (2, Some(3), Some("Cobalt")));
    // The live turn knows its season.
    let live = meta_store::live_turn(&pool, (low, 2, at(t, 4)), 0).await.unwrap().unwrap();
    assert_eq!((live.season, live.round, live.week), (2, low, 4));
}

/// W880 migration (`sql/fork/w880_war_fields.sql`) on a database of W822:
/// inside a transaction (rolled back) the W880 objects are taken away again,
/// a running and an ended war of the region model are written, then the
/// migration runs twice.
#[tokio::test]
async fn db_meta_w880_migration_of_a_region_war() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    let map = MetaMap::hai_shi_dao();
    let mut c = conn(&pool).await;
    let mut tx = sqlx::Connection::begin(&mut *c).await.unwrap();
    isolate_meta(&mut tx).await;
    sqlx::raw_sql(
        "DROP TABLE meta.turn_take;
         DROP TABLE meta.turn_sector;
         ALTER TABLE meta.turn DROP COLUMN sectors;
         ALTER TABLE meta.region DROP COLUMN hsd, DROP COLUMN prf, DROP COLUMN rb, DROP COLUMN neutral;
         ALTER TABLE meta.war DROP COLUMN model, DROP COLUMN decided_side, DROP COLUMN decided_turn_end,
             DROP COLUMN decided_week, DROP COLUMN decided_season, DROP COLUMN decided_round, DROP COLUMN decided_turn;
         ALTER TABLE meta.turn DROP COLUMN fields_due, DROP COLUMN frozen, DROP COLUMN war_ended,
             DROP CONSTRAINT turn_change_complete,
             ADD CHECK (change_region IS NOT NULL OR (change_from IS NULL AND NOT change_hq AND NOT war_won));",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    // W822 data: war 1 ended (HSD), war 2 running with two region changes.
    let t = Utc.with_ymd_and_hms(2029, 3, 5, 6, 0, 0).unwrap();
    sqlx::query("INSERT INTO meta.war (war, started_at, ended_at, winner) VALUES (1, $1, $2, 'hsd'), (2, $2, NULL, NULL)")
        .bind(t)
        .bind(at(t, 1))
        .execute(&mut *tx)
        .await
        .unwrap();
    for r in &map.regions {
        sqlx::query("INSERT INTO meta.region (war, region, owner) VALUES (1, $1, 'hsd')").bind(&r.id).execute(&mut *tx).await.unwrap();
        let owner = match r.id.as_str() {
            "zhong-huan-plains" => Some("hsd"),
            "com-dang" => Some("hsd"),
            _ => r.start.map(|s| SIDES[s]),
        };
        sqlx::query("INSERT INTO meta.region (war, region, owner) VALUES (2, $1, $2)").bind(&r.id).bind(owner).execute(&mut *tx).await.unwrap();
    }
    let turn = |end: DateTime<Utc>, war: i32, week: i32, turn: i16, region: &'static str, from: Option<&'static str>, won: bool| {
        (end, war, week, turn, region, from, won)
    };
    for (end, war, week, tn, region, from, won) in [
        turn(at(t, 1), 1, 1, 1, "lo-gui", Some("prf"), true),
        turn(at(t, 2), 2, 1, 2, "zhong-huan-plains", None, false),
        turn(at(t, 3), 2, 2, 3, "com-dang", Some("rb"), false),
    ] {
        sqlx::query(
            "INSERT INTO meta.turn (turn_end, war, week, season, round, turn, hsd_won, hsd_possible, prf_won, prf_possible,
                 rb_won, rb_possible, hsd_points, prf_points, rb_points, placement, change_region, change_from, change_to,
                 change_hq, war_won)
             VALUES ($1, $2, $3, 1, 1, $4, 2, 3, 1, 3, 0, $5, 0, 0, 0, '{hsd,prf}', $6, $7, 'hsd', $8, $8)",
        )
        .bind(end)
        .bind(war)
        .bind(week)
        .bind(tn)
        .bind(if tn >= 3 { 3i16 } else { 0 })
        .bind(region)
        .bind(from)
        .bind(won)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    let sql = include_str!("../../sql/fork/w880_war_fields.sql");
    sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
    let snapshot = |rows: Vec<(String, String)>| rows;
    let dump = "SELECT 'war', (SELECT string_agg(concat_ws(',', war, model, decided_side, ended_at, winner), ';' ORDER BY war) FROM meta.war)
                UNION ALL SELECT 'region', (SELECT string_agg(concat_ws(',', war, region, owner, hsd, prf, rb, neutral), ';' ORDER BY war, region) FROM meta.region)
                UNION ALL SELECT 'turn', (SELECT string_agg(concat_ws(',', turn_end, war_won, war_ended, frozen, fields_due), ';' ORDER BY turn_end) FROM meta.turn)";
    let first = snapshot(sqlx::query_as(dump).fetch_all(&mut *tx).await.unwrap());
    // Idempotent: the statements again change nothing.
    sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
    assert_eq!(snapshot(sqlx::query_as(dump).fetch_all(&mut *tx).await.unwrap()), first);
    // War 1 stays a war of the region model, war 2 goes on with fields: 3 fields of each owner.
    let wars: Vec<(i32, String)> = sqlx::query_as("SELECT war, model FROM meta.war ORDER BY war").fetch_all(&mut *tx).await.unwrap();
    assert_eq!(wars, [(1, "regions".to_owned()), (2, "fields".to_owned())]);
    let b = meta_store::board(&mut tx, 2).await.unwrap();
    let mut want = map.start_owners();
    want[map.index("zhong-huan-plains").unwrap()] = Some(HSD);
    want[map.index("com-dang").unwrap()] = Some(HSD);
    assert_eq!(b, Board::from_owners(&want));
    // The old turns replay to the migrated board; the ended war's turn ended it.
    let turns = meta_store::turns_of(&mut tx, 2).await.unwrap();
    assert_eq!(meta_store::boards_after(map, &turns).last().unwrap(), &b);
    let t1 = meta_store::turns_of(&mut tx, 1).await.unwrap();
    assert!(t1[0].war_won && t1[0].war_ended && t1[0].change.is_some() && t1[0].takes.is_empty());
    // The running war decides its next turn in the field model.
    let base = fresh_rounds();
    sqlx::query("INSERT INTO wartide (round, \"map\", hsd, prf, rb) VALUES ($1, 9, 0, 0, 50), ($1, 10, 0, 0, 50), ($1, 11, 0, 9, 0)")
        .bind(base)
        .execute(&mut *tx)
        .await
        .unwrap();
    let d = meta_store::turn_end(&mut tx, base, 4, at(t, 4), 0).await.unwrap();
    assert_eq!((d.war, d.week, d.rank.clone(), d.k), (2, 3, vec![RB, PRF, HSD], 3));
    assert!(d.takes.iter().all(|x| x.to == RB && x.from == Some(HSD)), "{:?}", d.takes);
    // Island memory after the migration: the new turn's sectors are stored; the migrated turns of
    // the running season were looked up in wartide too (marked, nothing played in their rounds).
    let s: Vec<(i16, Option<String>)> = sqlx::query_as("SELECT sector, winner FROM meta.turn_sector WHERE turn_end = $1 ORDER BY sector")
        .bind(at(t, 4))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    assert_eq!(s, [(9, Some("rb".to_owned())), (10, Some("rb".to_owned())), (11, Some("prf".to_owned()))]);
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn WHERE NOT sectors AND war = 2").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(open, 0);
    tx.rollback().await.unwrap();
}

/// Five rounds in time lapse against the test database: the hook at every
/// turn end, the export during every turn, a war that ends and the next one,
/// then a season reset (the round counter starts over) in the middle of war 2.
#[tokio::test]
async fn db_meta_extras_failure_leaves_operation_and_island_empty() {
    // Review 13.12. (W880): a failure of the meta level must not fail the
    // schema 1 snapshot: operation/island stay empty, the transaction goes on.
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    let mut tx = pool.begin().await.unwrap();
    let (op, _) = super::public::meta_extras(&mut tx, 1, 1).await;
    assert!(op.is_some(), "a readable meta level always numbers the running round");
    // Break the island query inside this transaction only (rolled back below).
    sqlx::query("ALTER TABLE meta.turn_sector RENAME TO turn_sector_w880_broken").execute(&mut *tx).await.unwrap();
    let (op, island) = super::public::meta_extras(&mut tx, 1, 1).await;
    assert_eq!((op, island.len()), (None, 0));
    let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(one, 1, "the snapshot transaction is still usable");
    tx.rollback().await.unwrap();
    let mut c = conn(&pool).await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn_sector").fetch_one(&mut *c).await.unwrap();
    assert!(n >= 0);
}

#[tokio::test]
async fn db_meta_time_lapse() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    let out = std::env::temp_dir().join(format!("w822-lapse-{tag}"));
    let c = PublicConfig { out_dir: out.clone(), leaderboard_size: 10, battles: 20, ..cfg() };
    let dir = war_dir(&c);
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();

    // Pilots: one per side with a name, one without, one banned (never shown).
    let ace = format!("Lapse Ace {tag}");
    let banned = format!("Lapse Ban {tag}");
    let pilots = [
        (player(&pool, "hsd", Some(&ace), false, false).await, "hsd", 7i16),
        (player(&pool, "prf", Some(&format!("Lapse Pro {tag}")), false, false).await, "prf", 7),
        (player(&pool, "rb", Some(&format!("Lapse Reb {tag}")), false, false).await, "rb", 0),
        (player(&pool, "prf", None, false, false).await, "prf", 7),
        (player(&pool, "hsd", Some(&banned), true, false).await, "hsd", 0),
    ];
    // The same script as in memory: the database must decide exactly the same.
    let plan = script(base, 40, 822);
    let (want_wars, want_turns, _) = play(t, &plan);
    assert!(want_wars.len() >= 2, "the script ends war 1 within 40 turns");
    let mut names = Placeholders::new(&[9u8; 32], "lapse");
    let mut archives: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for (k, &(round, turn, won, points)) in plan.iter().enumerate() {
        let end = at(t, k as i64 + 1);
        tides(&pool, round, turn, won, points).await;
        // A battle per pilot in turn 3 of every round (with a VT): boards and the VT mix have data.
        if turn == 3 {
            for (who, side, vt) in &pilots {
                result(&pool, *who, round, turn, 1, side, [10, 20, 2, 300, 1, 1, 1, 0, 0, 0], 0, false).await;
                sqlx::query(
                    "INSERT INTO battle_vt (identity_id, player_id, faction, vt_type, vt_types, result_id)
                     SELECT $1, $2, $3::faction, $4, ARRAY[$4], max(result_id) FROM gateway_result
                     WHERE player_id = $2 AND kind = 'user_points'",
                )
                .bind(who.1)
                .bind(who.0)
                .bind(*side)
                .bind(*vt)
                .execute(&pool)
                .await
                .unwrap();
            }
        }
        // The export during the turn shows it live.
        let st = export(&pool, &c, &mut names, Utc::now(), (round, turn, end)).await.unwrap();
        let war_now = want_turns[k].war;
        assert_eq!(st.wars, war_now as usize);
        let doc: Value = serde_json::from_slice(&std::fs::read(dir.join(war_now.to_string()).join("war.json")).unwrap()).unwrap();
        assert_keys(&doc);
        let live = &doc["live"];
        assert_eq!((live["round"].as_i64(), live["turn"].as_i64()), (Some(round.into()), Some(turn.into())), "turn {k}");
        assert_eq!(live["week"].as_i64(), Some(want_turns[k].week.into()));
        assert_eq!(live["won"], json!(won), "turn {k}");
        assert_eq!(live["placement"], json!(want_turns[k].rank.iter().map(|&s| SIDES[s]).collect::<Vec<_>>()), "turn {k}");
        // Monday 06:00: the turn-change job calls the hook; the same decision as the rules in memory.
        let d = meta_store::turn_end(&mut *conn(&pool).await, round, turn, end, c.map_base).await.unwrap();
        let w = &want_turns[k];
        assert_eq!(
            (d.war, d.week, &d.rank, d.k, &d.takes, d.war_won, d.frozen, d.war_ended),
            (w.war, w.week, &w.rank, w.k, &w.takes, w.war_won, w.frozen, w.war_ended),
            "turn {k}"
        );
        let (nr, nt) = next_turn(round, turn);
        let st = export(&pool, &c, &mut names, Utc::now(), (nr, nt, at(t, k as i64 + 2))).await.unwrap();
        if turn == 8 {
            assert_eq!(st.archives_written, 1, "round {round}: exactly its archive");
            let path = dir.join("rounds").join(round_file_name(1, round));
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.len() < MAX_BYTES, "round {round}: {} bytes", bytes.len());
            let doc: Value = serde_json::from_slice(&bytes).unwrap();
            assert_keys(&doc);
            assert_eq!((doc["schema"].as_u64(), doc["kind"].as_str(), doc["round"].as_i64()), (Some(2), Some("round"), Some(round.into())));
            for (i, td) in doc["turns"].as_array().unwrap().iter().enumerate() {
                let w = &want_turns[k + 1 - 8 + i];
                assert_eq!(td["meta"]["week"].as_i64(), Some(w.week.into()));
                assert_eq!(td["sector_wins"], json!(w.score.quotas.map(|q| q.won)), "round {round} turn {}", i + 1);
            }
            let text = String::from_utf8(bytes.clone()).unwrap();
            assert!(text.contains(&ace) && !text.contains(&banned), "round {round}: names");
            assert_no_ids(&text, &pilots.iter().flat_map(|(w, _, _)| [w.0, w.1]).collect::<Vec<_>>());
            archives.push((path, bytes));
            // Immutable: the round's data changes, the archive does not.
            tide(&pool, round, 23, HSD, 50).await;
            let st = export(&pool, &c, &mut names, Utc::now(), (nr, nt, at(t, k as i64 + 2))).await.unwrap();
            assert_eq!(st.archives_written, 0);
            for (p, a) in &archives {
                assert_eq!(&std::fs::read(p).unwrap(), a, "{} changed", p.display());
            }
        } else {
            assert_eq!(st.archives_written, 0, "turn {k}");
        }
    }
    // War 1 ended: its file is final, the index lists both wars.
    let w1 = dir.join("1").join("war.json");
    let bytes = std::fs::read(&w1).unwrap();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    let ended = &want_wars[0];
    assert_eq!(doc["war"]["status"], "ended");
    assert_eq!(doc["war"]["winner"], SIDES[ended.winner.unwrap()]);
    assert_eq!(doc["live"], Value::Null);
    assert_eq!(doc["chronicle"].as_array().unwrap().len(), want_turns.iter().filter(|t| t.war == 1).count());
    let board = doc["leaderboards"]["overall"].as_array().unwrap();
    assert_eq!(board.len(), 4, "the banned pilot is left out: {board:?}");
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.contains(&ace) && !text.contains(&banned));
    let idx: Value = serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    assert_keys(&idx);
    assert_eq!(idx["wars"][0]["status"], "ended");
    assert_eq!(idx["current"], want_wars.last().unwrap().war);

    // Season reset in the middle of the war: the round counter starts at a lower
    // number again (wartide of the old rounds is gone); the war goes on.
    let low = base - 5_000;
    let weeks_before = want_turns.iter().filter(|t| t.war == want_wars.last().unwrap().war).count() as i32;
    tides(&pool, low, 1, [1, 0, 0], [10, 0, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 41), 0).await.unwrap();
    assert_eq!((d.season, d.round, d.week), (2, low, weeks_before + 1));
    for turn in 2..=8 {
        meta_store::turn_end(&mut *conn(&pool).await, low, turn, at(t, 40 + i64::from(turn)), 0).await.unwrap();
    }
    let st = export(&pool, &c, &mut names, Utc::now(), (low + 1, 1, at(t, 49))).await.unwrap();
    assert_eq!(st.archives_written, 1);
    let doc: Value = serde_json::from_slice(&std::fs::read(dir.join("rounds").join(round_file_name(2, low))).unwrap()).unwrap();
    assert_eq!((doc["season"].as_i64(), doc["round"].as_i64()), (Some(2), Some(low.into())));
    // The archives of season 1 are untouched.
    for (p, a) in &archives {
        assert_eq!(&std::fs::read(p).unwrap(), a);
    }
    // The ended war's file no longer changes.
    export(&pool, &c, &mut names, Utc::now() + Duration::hours(1), (low + 1, 2, at(t, 50))).await.unwrap();
    assert_eq!(std::fs::read(&w1).unwrap(), bytes);

    // Review 13.12. (W880): a war whose war.json cannot be written (here a
    // directory in its place) is logged and counted; index.json is still written.
    let cur = dir.join(want_wars.last().unwrap().war.to_string()).join("war.json");
    std::fs::remove_file(&cur).unwrap();
    std::fs::create_dir(&cur).unwrap();
    std::fs::remove_file(dir.join("index.json")).unwrap();
    let st = export(&pool, &c, &mut names, Utc::now() + Duration::hours(2), (low + 1, 2, at(t, 50))).await.unwrap();
    assert_eq!(st.war_errors, 1);
    let idx: Value = serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    assert_eq!(idx["current"], want_wars.last().unwrap().war);
    assert_eq!(std::fs::read(&w1).unwrap(), bytes);
    std::fs::remove_dir_all(&out).unwrap();
}

/// W880 addendum 5: `war.json` of war 1 as the export builds it (with the live turn when one runs).
async fn war_doc(pool: &sqlx::PgPool, live: Option<&LiveTurn>, now: DateTime<Utc>) -> Value {
    let map = MetaMap::hai_shi_dao();
    let war = meta_store::wars(pool).await.unwrap().into_iter().find(|w| w.war == 1).unwrap();
    let turns = meta_store::decided_turns(pool, 1).await.unwrap();
    let (c, n, s, now) = header(now);
    let h = Header { campaign: &c, name: &n, side_names: &s, now, turn_secs: Some(7 * 86_400) };
    build_war(&h, map, &war, &turns, live, &WarStats::default(), &mut names(), 10, &ops(&turns, live))
}

#[tokio::test]
async fn db_meta_forecast_equals_the_turn_end() {
    // "If the turn ended now" (`live`): with no more results until the end of the turn, the decided week
    // equals the forecast - placement, k, fields, owners, the decision.
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    // (turn, won, points, separated_by, k): quota 2:1 -> k 2; equal quota, points decide; all equal, the
    // order of the sides decides; nobody wins; a clean sweep (k 3).
    let cases: [(i16, [i16; 3], [i64; 3], &[&str], i64); 5] = [
        (1, [2, 1, 0], [200, 100, 0], &["quota"], 2),
        (2, [1, 1, 0], [100, 300, 0], &["points"], 1),
        (3, [1, 1, 1], [100, 100, 100], &["order", "order"], 1),
        (4, [0, 0, 0], [0, 0, 0], &["order", "order"], 0),
        (5, [3, 0, 0], [300, 0, 0], &["quota", "order"], 3),
    ];
    for (i, (turn, won, points, sep, k)) in cases.into_iter().enumerate() {
        let end = at(t, i as i64 + 1);
        tides(&pool, base, turn, won, points).await;
        let live = meta_store::live_turn(&pool, (base, turn, end), 0).await.unwrap().unwrap();
        let before = war_doc(&pool, Some(&live), end - Duration::hours(1)).await;
        let f = &before["live"];
        assert_eq!(f["separated_by"], json!(sep), "turn {turn}");
        assert_eq!(f["k"], k, "turn {turn}");
        let d = meta_store::turn_end(&mut *conn(&pool).await, base, turn, end, 0).await.unwrap();
        let after = war_doc(&pool, None, end).await;
        let w = &after["last_week"];
        assert_eq!(f["placement"], json!(d.rank.iter().map(|&s| SIDES[s]).collect::<Vec<_>>()), "turn {turn}");
        assert_eq!((&f["k"], &f["takes"]), (&w["k"], &w["takes"]), "turn {turn}");
        assert_eq!((&f["owners"], &f["fields"]), (&after["owners"], &after["fields"]), "turn {turn}");
        assert_eq!(f["decides"].is_string(), d.war_won, "turn {turn}");
    }
}

/// W880 addendum 6: a booked battle with its VT (the latest result of `who`).
async fn battle_with_vt(pool: &sqlx::PgPool, who: (Uuid, Uuid), round: i16, turn: i16, map: i16, side: &str, win: bool, vt: Option<i16>) {
    let stats = if win { [10, 20, 2, 300, 1, 1, 1, 0, 0, 0] } else { [5, 20, 1, 50, 1, 0, 1, 0, 0, 0] };
    result(pool, who, round, turn, map, side, stats, 50, false).await;
    if let Some(vt) = vt {
        sqlx::query(
            "INSERT INTO battle_vt (identity_id, player_id, faction, vt_type, vt_types, result_id)
             SELECT $1, $2, $3::faction, $4, ARRAY[$4], max(result_id) FROM gateway_result
             WHERE player_id = $2 AND kind = 'user_points'",
        )
        .bind(who.1)
        .bind(who.0)
        .bind(side)
        .bind(vt)
        .execute(pool)
        .await
        .unwrap();
    }
}

fn read_json(path: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn row_of<'a>(doc: &'a Value, pilot: &str) -> &'a Value {
    doc["pilots"].as_array().unwrap().iter().find(|r| r["pilot"] == pilot).unwrap_or_else(|| panic!("{pilot} missing"))
}

#[tokio::test]
async fn db_leaderboards_turn_round_war() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    let out = std::env::temp_dir().join(format!("w880-lb-{tag}"));
    let c = PublicConfig { out_dir: out.clone(), leaderboard_size: 10, battles: 20, ..cfg() };
    let dir = war_dir(&c);
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let (ace, bee, ban) = (format!("LB Ace {tag}"), format!("LB Bee {tag}"), format!("LB Ban {tag}"));
    let a = player(&pool, "hsd", Some(&ace), false, false).await;
    let b = player(&pool, "prf", Some(&bee), false, false).await;
    let n = player(&pool, "rb", None, false, false).await;
    let x = player(&pool, "hsd", Some(&ban), true, false).await;
    // Turn 1: Ace W W L (VTs 7, 7, 9), Bee L W W, the banned pilot W.
    for (map, win, vt) in [(0, true, Some(7)), (1, true, Some(7)), (2, false, Some(9))] {
        battle_with_vt(&pool, a, base, 1, map, "hsd", win, vt).await;
    }
    for (map, win) in [(0, false), (1, true), (2, true)] {
        battle_with_vt(&pool, b, base, 1, map, "prf", win, None).await;
    }
    battle_with_vt(&pool, x, base, 1, 0, "hsd", true, None).await;
    meta_store::turn_end(&mut *conn(&pool).await, base, 1, at(t, 1), 0).await.unwrap();
    // Turn 2: Bee W W (the streak goes on), Ace W, the pilot without a name L.
    for map in 0..2 {
        battle_with_vt(&pool, b, base, 2, map, "prf", true, Some(4)).await;
    }
    battle_with_vt(&pool, a, base, 2, 0, "hsd", true, None).await;
    battle_with_vt(&pool, n, base, 2, 0, "rb", false, None).await;
    // The running turn and round live, in the same format.
    let mut names = Placeholders::new(&[9u8; 32], "lb");
    export(&pool, &c, &mut names, Utc::now(), (base, 2, at(t, 2))).await.unwrap();
    let live_turn = read_json(&dir.join("live").join("turn.json"));
    let live_round = read_json(&dir.join("live").join("round.json"));
    assert_keys(&live_turn);
    assert_eq!((live_turn["scope"].as_str(), live_turn["live"].as_bool(), live_turn["turn"].as_i64()), (Some("turn"), Some(true), Some(2)));
    assert_eq!((live_round["scope"].as_str(), live_round["turns"].clone()), (Some("round"), json!([1, 2])));
    assert_eq!(row_of(&live_round, &bee)["best_streak"], 4);
    assert_eq!(live_turn["pilots_total"], 3, "the hidden pilot played turn 1 only, the others are listed");
    let idx = read_json(&dir.join("index.json"));
    assert_eq!(idx["live"], json!({"round": "live/round.json", "turn": "live/turn.json"}));
    meta_store::turn_end(&mut *conn(&pool).await, base, 2, at(t, 2), 0).await.unwrap();

    // Stored per turn: every pilot with a value, hidden ones too (left out when reading).
    let stored: Vec<(i16, i64, i32, i32, i32, i32)> = sqlx::query_as(
        "SELECT t.turn, p.war_points, p.battles, p.streak_best, p.streak_head, p.streak_tail
         FROM meta.turn_pilot p JOIN meta.turn t USING (turn_end) WHERE p.player = $1 ORDER BY t.turn",
    )
    .bind(a.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored, vec![(1, 150, 3, 2, 2, 0), (2, 50, 1, 1, 1, 1)]);
    let hidden: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn_pilot WHERE player = $1").bind(x.0).fetch_one(&pool).await.unwrap();
    assert_eq!(hidden, 1);
    let vts: Vec<(i16, i32)> = sqlx::query_as("SELECT vt_type, battles FROM meta.turn_pilot_vt WHERE player = $1 ORDER BY vt_type")
        .bind(a.0)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(vts, vec![(7, 2), (9, 1)]);

    // Turns 3..8 without battles: the round is finished.
    for turn in 3..=8 {
        meta_store::turn_end(&mut *conn(&pool).await, base, turn, at(t, turn.into()), 0).await.unwrap();
    }
    let st = export(&pool, &c, &mut names, Utc::now(), (base + 1, 1, at(t, 9))).await.unwrap();
    assert_eq!((st.leaderboards_written, st.leaderboard_errors), (8, 0), "turns 2..8 and the round (turn 1 during turn 2)");
    // The decided turn keeps the list the live turn showed (nothing changed since).
    let t2 = read_json(&dir.join("rounds").join(format!("season-1-round-{base}")).join("turn-2.json"));
    assert_eq!(t2["pilots"], live_turn["pilots"]);
    for f in ["turn-1.json", "leaderboard.json"] {
        assert_keys(&read_json(&dir.join("rounds").join(format!("season-1-round-{base}")).join(f)));
    }
    assert_keys(&read_json(&dir.join("1").join("leaderboard.json")));
    assert_keys(&read_json(&dir.join("index.json")));
    let vt_names = meta_store::vt_names(&pool).await.unwrap();
    let round_dir = dir.join("rounds").join(format!("season-1-round-{base}"));

    // The turn file: every pilot of the turn, the hidden one left out.
    let t1_path = round_dir.join("turn-1.json");
    let t1 = read_json(&t1_path);
    assert_eq!((t1["kind"].as_str(), t1["scope"].as_str()), (Some("leaderboard"), Some("turn")));
    assert_eq!((t1["war"].as_i64(), t1["week"].as_i64(), t1["turn"].as_i64(), t1["round"].as_i64()), (Some(1), Some(1), Some(1), Some(base.into())));
    assert_eq!(t1["operation"], "Ashfall");
    assert_eq!(t1["pilots_total"], 2);
    let ra = row_of(&t1, &ace);
    assert_eq!((ra["rank"].as_i64(), ra["side_rank"].as_i64(), ra["side"].as_str()), (Some(1), Some(1), Some("hsd")));
    assert_eq!((ra["points"].as_i64(), ra["battles"].as_i64(), ra["best_streak"].as_i64(), ra["war_points"].as_i64()), (Some(650), Some(3), Some(2), Some(150)));
    assert_eq!(ra["top_vt"], super::public::vt_display_name(&vt_names, 7));
    assert_eq!(ra["award_places"][1], 1, "first in kill points");
    // Equal kill points and kills (650, 5): the same rank (review N5/N6, W880 addendum 7).
    assert_eq!(row_of(&t1, &bee)["rank"], 1);
    let text = std::fs::read_to_string(&t1_path).unwrap();
    assert!(!text.contains(&ban));
    assert_no_ids(&text, &[a.0, b.0, n.0, x.0]);
    // An empty turn has an empty list.
    assert_eq!(read_json(&round_dir.join("turn-5.json"))["pilots"], json!([]));

    // The round: the streak spans the turns (Bee L W W | W W).
    let rd = read_json(&round_dir.join("leaderboard.json"));
    assert_eq!((rd["scope"].as_str(), rd["turns"].as_array().map(Vec::len)), (Some("round"), Some(8)));
    let rb = row_of(&rd, &bee);
    assert_eq!((rb["battles"].as_i64(), rb["best_streak"].as_i64()), (Some(5), Some(4)));
    assert_eq!(rb["top_vt"], super::public::vt_display_name(&vt_names, 4));
    assert_eq!(rb["awards"][1], 2, "a kill-point place in turns 1 and 2");
    assert!(rd["pilots"].as_array().unwrap().iter().any(|r| r["pilot"].as_str().is_some_and(|p| p.starts_with("Pilot #"))));
    assert_eq!(rd["pilots_total"], 3);
    assert!(rd.get("award_places").is_none() && rb.get("award_places").is_none());

    // The war: every pilot (here the same as the round), weeks with pilots.
    let wd = read_json(&dir.join("1").join("leaderboard.json"));
    assert_eq!((wd["scope"].as_str(), wd["weeks"].as_i64(), wd["pilot_weeks"].as_i64()), (Some("war"), Some(8), Some(8)));
    assert_eq!(wd["pilots"], rd["pilots"]);
    // Index links.
    let idx = read_json(&dir.join("index.json"));
    assert_eq!(idx["wars"][0]["leaderboard"], "1/leaderboard.json");
    let r0 = &idx["rounds"][0];
    assert_eq!((r0["season"].as_i64(), r0["round"].as_i64(), r0["operation"].as_str()), (Some(1), Some(base.into()), Some("Ashfall")));
    assert_eq!(r0["leaderboard"], format!("rounds/season-1-round-{base}/leaderboard.json"));
    assert_eq!(r0["archive"], format!("rounds/season-1-round-{base}.json"));
    assert_eq!(r0["turns"][0], json!({"turn": 1, "week": 1, "war": 1, "leaderboard": format!("rounds/season-1-round-{base}/turn-1.json")}));

    // Immutable: a new name changes the war leaderboard, not the turn file.
    let before = std::fs::read(&t1_path).unwrap();
    let renamed = format!("LB Neo {tag}");
    sqlx::query("UPDATE core.display_name SET name = $2, name_key = lower($2), skeleton = lower($2) WHERE player_id = $1")
        .bind(a.0)
        .bind(&renamed)
        .execute(&pool)
        .await
        .unwrap();
    let st = export(&pool, &c, &mut names, Utc::now(), (base + 1, 1, at(t, 9))).await.unwrap();
    assert_eq!(st.leaderboards_written, 0);
    assert_eq!(std::fs::read(&t1_path).unwrap(), before);
    row_of(&read_json(&dir.join("1").join("leaderboard.json")), &renamed);

    // Migration: a turn decided before addendum 6 has no pilots; no file and
    // no link until the next turn change of the same season fills it in.
    sqlx::query("DELETE FROM meta.turn_pilot WHERE turn_end = $1").bind(at(t, 1)).execute(&pool).await.unwrap();
    sqlx::query("UPDATE meta.turn SET pilots = false WHERE turn_end = $1").bind(at(t, 1)).execute(&pool).await.unwrap();
    std::fs::remove_file(&t1_path).unwrap();
    export(&pool, &c, &mut names, Utc::now(), (base + 1, 1, at(t, 9))).await.unwrap();
    assert!(!t1_path.exists());
    assert_eq!(read_json(&dir.join("index.json"))["rounds"][0]["turns"][0]["leaderboard"], Value::Null);
    // Another season's turn change does not touch it.
    super::leaderboard::record(&mut *conn(&pool).await, 2, None).await.unwrap();
    let filled: bool = sqlx::query_scalar("SELECT pilots FROM meta.turn WHERE turn_end = $1").bind(at(t, 1)).fetch_one(&pool).await.unwrap();
    assert!(!filled);
    meta_store::turn_end(&mut *conn(&pool).await, base + 1, 1, at(t, 9), 0).await.unwrap();
    export(&pool, &c, &mut names, Utc::now(), (base + 1, 2, at(t, 10))).await.unwrap();
    let again = read_json(&t1_path);
    let ra = row_of(&again, &renamed);
    assert_eq!((ra["battles"].as_i64(), ra["best_streak"].as_i64(), ra["war_points"].as_i64()), (Some(3), Some(2), Some(150)));
    assert_eq!(read_json(&dir.join("index.json"))["rounds"][1]["turns"][0]["leaderboard"], format!("rounds/season-1-round-{}/turn-1.json", base + 1));
    std::fs::remove_dir_all(&out).unwrap();
}

/// W880 addendum 6: example leaderboard files (`testdata/schema2/leaderboard-turn.json`,
/// `leaderboard-war.json`) from synthetic pilots of two turns.
#[test]
fn meta_export_example_leaderboards() {
    use super::leaderboard::{Named, PilotTurn, Streak};
    let (c, n, s, now) = header(Utc.with_ymd_and_hms(2030, 3, 4, 6, 0, 0).unwrap());
    let h = Header { campaign: &c, name: &n, side_names: &s, now, turn_secs: Some(7 * 86_400) };
    let row = |name: Option<&str>, p: u128, turn: i16, side: Option<usize>, st: [i64; 10], wp: i64, wins: &[bool], vts: &[(i16, i64)]| Named {
        name: name.map(str::to_owned),
        row: PilotTurn {
            player: Uuid::from_u128(0x5342_4c01_0000_0000_0000_0000_0000_0000 | p),
            turn,
            side,
            stats: st,
            war_points: wp,
            streak: Streak::of(wins.iter().copied()),
            vts: vts.to_vec(),
            war: None,
        },
    };
    let turns = vec![
        vec![
            row(Some("Ash Wolf"), 1, 1, Some(HSD), [41, 70, 6, 1250, 2, 3, 4, 1, 0, 0], 380, &[true, true, false, true], &[(3, 3), (8, 1)]),
            row(Some("Kite"), 2, 1, Some(PRF), [30, 66, 5, 1100, 3, 2, 3, 0, 1, 1], 300, &[false, true, true], &[(12, 3)]),
            row(None, 3, 1, Some(PRF), [12, 40, 1, 300, 2, 0, 2, 0, 0, 0], 60, &[false, false], &[]),
        ],
        vec![
            row(Some("Ash Wolf"), 1, 2, Some(HSD), [20, 35, 3, 650, 1, 2, 2, 0, 0, 0], 210, &[true, true], &[(3, 2)]),
            row(Some("Kite"), 2, 2, Some(PRF), [25, 50, 4, 900, 1, 3, 3, 1, 0, 0], 290, &[true, true, true], &[(12, 3)]),
            row(Some("Marrow"), 4, 2, Some(RB), [35, 60, 5, 1000, 0, 3, 3, 2, 0, 0], 330, &[true, true, true], &[(20, 3)]),
        ],
    ];
    let vt_names: std::collections::HashMap<i16, String> =
        [(3, "Vitzh"), (8, "Prominence M3"), (12, "Jaralaccs"), (20, "Decider")].map(|(t, n)| (t, n.to_owned())).into();
    let mut nm = names();
    let turn_head = leaderboard_head(&h, "turn", json!({"war": 2, "week": 18, "season": 1, "round": 3, "turn": 2,
        "operation": "Cobalt", "decided_at": "2030-03-04T06:00:00Z"}));
    let all: Vec<Option<Vec<Named>>> = turns.iter().cloned().map(Some).collect();
    let turn = leaderboard_pages(&turn_head, &super::leaderboard::turn_stem(1, 3, 2), &all[1..], &mut nm, &vt_names, true);
    assert_eq!(turn.len(), 1);
    assert_eq!(turn[0].0, "rounds/season-1-round-3/turn-2.json");
    assert_keys(&turn[0].1);
    check_testdata("leaderboard-turn.json", &turn[0].1);
    let war_head = leaderboard_head(&h, "war", json!({"war": 2, "status": "running", "weeks": 18, "pilot_weeks": 18}));
    let war = leaderboard_pages(&war_head, &super::leaderboard::war_stem(2), &all, &mut nm, &vt_names, false);
    assert_keys(&war[0].1);
    assert_eq!(war[0].1["pilots"][0]["pilot"], "Kite");
    assert_eq!(war[0].1["pilots"][0]["best_streak"], 5, "T T over the turn boundary, then T T T");
    check_testdata("leaderboard-war.json", &war[0].1);
}

/// Every file below `dir` (path relative to it, bytes).
fn files_below(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                todo.push(p);
            } else {
                let rel = p.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// Review N5/N6 (W880 addendum 7), findings 1-3: a pilot hidden after the
/// turn change leaves every file (turn and round leaderboards, the archive
/// of an earlier season, the leaderboard and `war.json` of an ended war),
/// every other file stays byte for byte; a result annulled after the turn
/// change leaves the stored turn, the war sums and the turn file; without a
/// running turn the live files go.
#[tokio::test]
async fn db_hidden_pilot_and_annulment_rewrite_files() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let low = base - 5_000;
    let t = t0();
    let tag = fresh() % 100_000;
    let out = std::env::temp_dir().join(format!("w880-n7-{tag}"));
    let c = PublicConfig { out_dir: out.clone(), leaderboard_size: 10, battles: 20, ..cfg() };
    let dir = war_dir(&c);
    let mut names = Placeholders::new(&[9u8; 32], "n7");
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let (ace, bee, ban, ann) = (format!("N7 Ace {tag}"), format!("N7 Bee {tag}"), format!("N7 Ban {tag}"), format!("N7 Ann {tag}"));
    let a = player(&pool, "hsd", Some(&ace), false, false).await;
    let b = player(&pool, "prf", Some(&bee), false, false).await;
    let x = player(&pool, "hsd", Some(&ban), false, false).await;
    let y = player(&pool, "rb", Some(&ann), false, false).await;

    // Season 1, round `base`: HSD decides the war in turn 5, it ends with turn 8.
    set_board(&pool, 1, "30003000300030003000300030003000300030000300", "HHHHHHHHHHP").await;
    battle_with_vt(&pool, a, base, 5, 0, "hsd", true, Some(7)).await;
    battle_with_vt(&pool, b, base, 5, 1, "prf", false, None).await;
    battle_with_vt(&pool, x, base, 5, 2, "hsd", true, Some(9)).await;
    tides(&pool, base, 5, [3, 0, 0], [300, 0, 0]).await;
    for (k, turn) in [(1, 5), (2, 6), (3, 7), (4, 8)] {
        meta_store::turn_end(&mut *conn(&pool).await, base, turn, at(t, k), 0).await.unwrap();
    }
    let st = export(&pool, &c, &mut names, Utc::now(), (base + 1, 1, at(t, 5))).await.unwrap();
    assert_eq!((st.archives_written, st.leaderboard_errors, st.archive_errors, st.rewritten), (1, 0, 0, 0));
    // Season 2 (the round counter starts over): war 2, the annulled pilot plays turn 1.
    battle_with_vt(&pool, y, low, 1, 0, "rb", true, Some(4)).await;
    battle_with_vt(&pool, a, low, 1, 1, "hsd", true, None).await;
    tides(&pool, low, 1, [1, 0, 2], [100, 0, 200]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 5), 0).await.unwrap();
    assert_eq!((d.war, d.season), (2, 2));
    let now = (low, 2, at(t, 6));
    export(&pool, &c, &mut names, Utc::now(), now).await.unwrap();

    let r1 = format!("rounds/season-1-round-{base}");
    let archive = format!("{r1}.json");
    let turn5 = format!("{r1}/turn-5.json");
    let round_lb = format!("{r1}/leaderboard.json");
    let low_t1 = format!("rounds/season-2-round-{low}/turn-1.json");
    // Rewritten on every export anyway (running war, index, live).
    let always = ["index.json", "2/war.json", "2/leaderboard.json", "live/round.json", "live/turn.json"];
    let before = files_below(&dir);
    for f in [&archive, &turn5, &round_lb, &"1/leaderboard.json".to_owned(), &"1/war.json".to_owned()] {
        assert!(String::from_utf8_lossy(&before[f.as_str()]).contains(&ban), "{f} names the pilot before");
    }
    assert!(!String::from_utf8_lossy(&before[&format!("{r1}/turn-6.json")]).contains(&ban));

    // 1. The pilot is banned after the turn change.
    sqlx::query("UPDATE accounts SET banned = true WHERE xuid = $1").bind(x.0).execute(&pool).await.unwrap();
    let st = export(&pool, &c, &mut names, Utc::now(), now).await.unwrap();
    assert_eq!((st.rewritten, st.leaderboard_errors, st.archive_errors, st.war_errors), (5, 0, 0, 0));
    let after = files_below(&dir);
    assert_eq!(before.keys().collect::<Vec<_>>(), after.keys().collect::<Vec<_>>());
    let changed = [&archive, &turn5, &round_lb, &"1/leaderboard.json".to_owned(), &"1/war.json".to_owned()];
    for (f, bytes) in &after {
        assert!(!String::from_utf8_lossy(bytes).contains(&ban), "{f} still names the hidden pilot");
        if always.contains(&f.as_str()) {
            continue;
        }
        let should_change = changed.iter().any(|c| c.as_str() == f);
        assert_eq!(&before[f] != bytes, should_change, "{f}");
    }
    // The archive of the earlier season: nothing to build it from again, its pilot parts are withdrawn.
    let arch = read_json(&dir.join(&archive));
    assert_eq!((arch["pilots_withdrawn"].as_bool(), arch["leaderboards"].is_null(), arch["matches"].clone()), (Some(true), true, json!([])));
    assert!(arch["turns"].as_array().unwrap().iter().all(|t| t["pilot"].is_null()));
    assert_eq!(arch["turns"][4]["meta"]["decided"], true, "the board stays");
    let t5 = read_json(&dir.join(&turn5));
    assert_eq!((t5["pilots_total"].as_i64(), row_of(&t5, &ace)["rank"].as_i64()), (Some(2), Some(1)));
    // Stable: the next export writes nothing again.
    let st = export(&pool, &c, &mut names, Utc::now(), now).await.unwrap();
    assert_eq!(st.rewritten, 0);
    let again = files_below(&dir);
    for (f, bytes) in &again {
        if !always.contains(&f.as_str()) {
            assert_eq!(&after[f], bytes, "{f}");
        }
    }

    // 3. The result of the other pilot is annulled after its turn change.
    let war_pts = |p: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT points FROM meta.war_pilot WHERE war = 2 AND player = $1")
                .bind(p)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(war_pts(y.0).await, 300);
    let ace_war = war_pts(a.0).await;
    assert!(String::from_utf8_lossy(&again[&low_t1]).contains(&ann));
    let ext: String = sqlx::query_scalar("SELECT external_id FROM core.identity WHERE identity_id = $1").bind(y.1).fetch_one(&pool).await.unwrap();
    sqlx::query("SELECT * FROM annul_identity_results('steelbound', $1, false, false, 'w880-test')").bind(&ext).execute(&pool).await.unwrap();
    let revised = super::leaderboard::refresh_annulled(&mut *conn(&pool).await, low, 2).await.unwrap();
    assert_eq!(revised, vec![at(t, 5)]);
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn_pilot WHERE player = $1").bind(y.0).fetch_one(&pool).await.unwrap();
    assert_eq!(stored, 0, "the annulled pilot had nothing else in the turn");
    // Addendum 8: the war sums are set again from the stored turns; a pilot with nothing left has no row.
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 2, y.0).await, None, "only the annulled stats leave the war sums");
    assert_eq!(war_pts(a.0).await, ace_war);
    assert!(super::leaderboard::refresh_annulled(&mut *conn(&pool).await, low, 2).await.unwrap().is_empty(), "idempotent");
    let st = export(&pool, &c, &mut names, Utc::now(), now).await.unwrap();
    assert_eq!(st.rewritten, 1, "the turn file");
    let fin = files_below(&dir);
    assert!(!String::from_utf8_lossy(&fin[&low_t1]).contains(&ann));
    assert!(!String::from_utf8_lossy(&fin["2/leaderboard.json"]).contains(&ann));
    row_of(&read_json(&dir.join(&low_t1)), &ace);
    for (f, bytes) in &fin {
        if !always.contains(&f.as_str()) && f != &low_t1 {
            assert_eq!(&again[f], bytes, "{f}");
        }
    }
    // An annulment before the turn change is reflected by the turn itself: nothing to compute again.
    battle_with_vt(&pool, b, low, 2, 0, "prf", true, None).await;
    let ext_b: String = sqlx::query_scalar("SELECT external_id FROM core.identity WHERE identity_id = $1").bind(b.1).fetch_one(&pool).await.unwrap();
    sqlx::query("SELECT * FROM annul_identity_results('steelbound', $1, false, false, 'w880-test')").bind(&ext_b).execute(&pool).await.unwrap();
    meta_store::turn_end(&mut *conn(&pool).await, low, 2, at(t, 6), 0).await.unwrap();
    assert!(super::leaderboard::refresh_annulled(&mut *conn(&pool).await, low, 3).await.unwrap().is_empty());

    // Files written before addendum 7 (no record): written once again, then recorded.
    sqlx::query("DELETE FROM meta.public_file").execute(&pool).await.unwrap();
    let st = export(&pool, &c, &mut names, Utc::now(), (low, 3, at(t, 7))).await.unwrap();
    assert!(st.rewritten > 0 && st.leaderboard_errors + st.archive_errors + st.war_errors == 0, "{st:?}");
    assert!(read_json(&dir.join(&archive))["pilots_withdrawn"] == true);
    let st = export(&pool, &c, &mut names, Utc::now(), (low, 3, at(t, 7))).await.unwrap();
    assert_eq!(st.rewritten, 0);

    // 2. Without a running turn (the period's turn is decided) the live files go.
    assert!(dir.join("live").join("turn.json").exists());
    export(&pool, &c, &mut names, Utc::now(), (low, 2, at(t, 6))).await.unwrap();
    assert!(!dir.join("live").join("turn.json").exists() && !dir.join("live").join("round.json").exists());
    assert_eq!(read_json(&dir.join("index.json"))["live"], json!({"round": null, "turn": null}));
    std::fs::remove_dir_all(&out).unwrap();
}

// ---------------------------------------------------------------------------
// W880 addendum 8 (review N7): the numbers after annulments.

/// Annul every open result of identity `identity` (as `deploy/server/annul.sh`).
async fn annul(pool: &sqlx::PgPool, identity: Uuid) {
    let ext: String =
        sqlx::query_scalar("SELECT external_id FROM core.identity WHERE identity_id = $1").bind(identity).fetch_one(pool).await.unwrap();
    sqlx::query("SELECT * FROM annul_identity_results('steelbound', $1, false, false, 'w880-n8')").bind(&ext).execute(pool).await.unwrap();
}

/// The war sums of `player` in war `war`: (side, points, kills, deaths, wins, sorties), None without a row.
async fn war_sums_of(c: &mut sqlx::PgConnection, war: i32, player: Uuid) -> Option<(String, i64, i64, i64, i64, i64)> {
    sqlx::query_as("SELECT side, points, kills, deaths, wins, sorties FROM meta.war_pilot WHERE war = $1 AND player = $2")
        .bind(war)
        .bind(player)
        .fetch_optional(c)
        .await
        .unwrap()
}

/// A won mission with `kp` kill points: 2 kills, 1 death, 1 victory, 1 mission.
fn won_kp(kp: i64) -> [i64; 10] {
    [10, 20, 2, kp, 1, 1, 1, 0, 0, 0]
}

fn sums(side: &str, kp: i64, missions: i64) -> Option<(String, i64, i64, i64, i64, i64)> {
    Some((side.to_owned(), kp, 2 * missions, missions, missions, missions))
}

/// Review N7, 1a/1b/3: an annulment in any window of the turn change or of
/// the refresh (between claiming and reading, between reading and the war
/// sums) ends in the right numbers; two refreshes at once count nothing twice.
#[tokio::test]
async fn db_n8_annulment_in_every_window() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let low = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("N8 A {tag}")), false, false).await;
    let y = player(&pool, "rb", Some(&format!("N8 Y {tag}")), false, false).await;
    let z = player(&pool, "prf", Some(&format!("N8 Z {tag}")), false, false).await;
    let u = player(&pool, "rb", Some(&format!("N8 U {tag}")), false, false).await;
    let w = player(&pool, "prf", Some(&format!("N8 W {tag}")), false, false).await;
    let v = player(&pool, "rb", Some(&format!("N8 V {tag}")), false, false).await;
    let decide = |turn: i16, end: DateTime<Utc>| {
        let pool = pool.clone();
        tokio::spawn(async move { meta_store::turn_end(&mut *conn(&pool).await, low, turn, end, 0).await.unwrap() })
    };

    // 1a, window claim -> read: y is annulled after the turn change claimed
    // the annulled rows of turn 1 and before it reads the results.
    result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, y, low, 1, 1, "rb", won_kp(200), 50, false).await;
    tides(&pool, low, 1, [1, 0, 1], [100, 0, 100]).await;
    let (reached, go) = super::leaderboard::pause::arm("record_read", at(t, 1)).await;
    let job = decide(1, at(t, 1));
    reached.await.unwrap();
    annul(&pool, y.1).await;
    go.send(()).unwrap();
    job.await.unwrap();
    // 1a, window read -> war sums: z is annulled after turn 2 was read.
    result(&pool, a, low, 2, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, z, low, 2, 1, "prf", won_kp(100), 50, false).await;
    tides(&pool, low, 2, [1, 1, 0], [100, 100, 0]).await;
    let (reached, go) = super::leaderboard::pause::arm("record_after_read", at(t, 2)).await;
    let job = decide(2, at(t, 2));
    reached.await.unwrap();
    annul(&pool, z.1).await;
    go.send(()).unwrap();
    job.await.unwrap();
    let mut c = conn(&pool).await;
    assert_eq!(war_sums_of(&mut c, 1, y.0).await, None, "read after the annulment");
    assert_eq!(war_sums_of(&mut c, 1, z.0).await, sums("prf", 100, 1), "read before the annulment, not claimed");
    // The turn job sets both turns again; the annulled rows were not claimed by the turn change.
    let revised = super::leaderboard::refresh_annulled(&mut c, low, 3).await.unwrap();
    assert_eq!(revised, vec![at(t, 1), at(t, 2)]);
    assert_eq!(war_sums_of(&mut c, 1, y.0).await, None);
    assert_eq!(war_sums_of(&mut c, 1, z.0).await, None);
    assert_eq!(war_sums_of(&mut c, 1, a.0).await, sums("hsd", 600, 2));
    assert!(super::leaderboard::refresh_annulled(&mut c, low, 3).await.unwrap().is_empty(), "idempotent");
    let share: (Option<String>, Vec<i64>) =
        sqlx::query_as("SELECT war_side, war_sums FROM meta.turn_pilot WHERE turn_end = $1 AND player = $2")
            .bind(at(t, 2))
            .bind(a.0)
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(share, (Some("hsd".to_owned()), vec![300, 2, 1, 1, 1]));
    drop(c);

    // 1b: the refresh claimed u's annulment of turn 3; w is annulled before it reads the turn.
    result(&pool, a, low, 3, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, u, low, 3, 1, "rb", won_kp(200), 50, false).await;
    result(&pool, w, low, 3, 2, "prf", won_kp(100), 50, false).await;
    tides(&pool, low, 3, [1, 1, 1], [100, 100, 100]).await;
    decide(3, at(t, 3)).await.unwrap();
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 1, w.0).await, sums("prf", 100, 1));
    annul(&pool, u.1).await;
    let (reached, go) = super::leaderboard::pause::arm("refresh_read", at(t, 3)).await;
    let job = {
        let pool = pool.clone();
        tokio::spawn(async move { super::leaderboard::refresh_annulled(&mut *conn(&pool).await, low, 4).await.unwrap() })
    };
    reached.await.unwrap();
    annul(&pool, w.1).await;
    go.send(()).unwrap();
    assert_eq!(job.await.unwrap(), vec![at(t, 3)]);
    let mut c = conn(&pool).await;
    assert_eq!(war_sums_of(&mut c, 1, u.0).await, None);
    assert_eq!(war_sums_of(&mut c, 1, w.0).await, None, "nothing subtracted: set again from the turn as read");
    assert_eq!(war_sums_of(&mut c, 1, a.0).await, sums("hsd", 900, 3));
    // w's rows were not claimed: the next run claims them and changes nothing more.
    assert_eq!(super::leaderboard::refresh_annulled(&mut c, low, 4).await.unwrap(), vec![at(t, 3)]);
    assert_eq!((war_sums_of(&mut c, 1, w.0).await, war_sums_of(&mut c, 1, a.0).await), (None, sums("hsd", 900, 3)));
    assert!(super::leaderboard::refresh_annulled(&mut c, low, 4).await.unwrap().is_empty());
    let rev: i32 = sqlx::query_scalar("SELECT pilots_rev FROM meta.turn WHERE turn_end = $1").bind(at(t, 3)).fetch_one(&mut *c).await.unwrap();
    assert_eq!(rev, 1, "addendum 9: the second computation changed nothing, the files stay");
    drop(c);

    // 3: two refreshes at once: one sets the turn again, the other finds nothing.
    result(&pool, a, low, 4, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, v, low, 4, 1, "rb", won_kp(200), 50, false).await;
    tides(&pool, low, 4, [1, 0, 1], [100, 0, 100]).await;
    decide(4, at(t, 4)).await.unwrap();
    annul(&pool, v.1).await;
    let (mut c1, mut c2) = (conn(&pool).await, conn(&pool).await);
    let (r1, r2) = tokio::join!(
        super::leaderboard::refresh_annulled(&mut c1, low, 5),
        super::leaderboard::refresh_annulled(&mut c2, low, 5)
    );
    let (mut r1, mut r2) = (r1.unwrap(), r2.unwrap());
    if r1.is_empty() {
        std::mem::swap(&mut r1, &mut r2);
    }
    assert_eq!((r1, r2), (vec![at(t, 4)], vec![]));
    assert_eq!(war_sums_of(&mut c1, 1, v.0).await, None);
    assert_eq!(war_sums_of(&mut c1, 1, a.0).await, sums("hsd", 1200, 4));
}

/// Review N7, 2: a result of turn T booked late (during T+1, turn grace)
/// was never in the war sums; annulled, the sums stay exactly as they were.
#[tokio::test]
async fn db_n8_late_result_annulled() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let low = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("N8 L {tag}")), false, false).await;
    // A second identity of the same pilot books the late result.
    let late: Uuid = sqlx::query_scalar(
        "INSERT INTO core.identity (provider_id, external_id, player_id, verified_by, suspended)
         VALUES ('steelbound', $1, $2, 'ticket', false) RETURNING identity_id",
    )
    .bind(((fresh() % 4_000_000_000) as u32 | 1).to_string())
    .bind(a.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, low, 1, [1, 0, 0], [100, 0, 0]).await;
    meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 1), 0).await.unwrap();
    result(&pool, a, low, 2, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, low, 2, [1, 0, 0], [100, 0, 0]).await;
    // During turn 2: a late result of turn 1 (another map).
    result(&pool, (a.0, late), low, 1, 2, "hsd", won_kp(500), 50, false).await;
    meta_store::turn_end(&mut *conn(&pool).await, low, 2, at(t, 2), 0).await.unwrap();
    let mut c = conn(&pool).await;
    assert_eq!(war_sums_of(&mut c, 1, a.0).await, sums("hsd", 600, 2), "the late result is not in the war sums");
    annul(&pool, late).await;
    assert_eq!(super::leaderboard::refresh_annulled(&mut c, low, 3).await.unwrap(), vec![at(t, 1)]);
    assert_eq!(war_sums_of(&mut c, 1, a.0).await, sums("hsd", 600, 2), "nothing taken off that was never in");
    let stats: Vec<i64> = sqlx::query_scalar("SELECT stats FROM meta.turn_pilot WHERE turn_end = $1 AND player = $2")
        .bind(at(t, 1))
        .bind(a.0)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(stats[3], 300);
}

/// Review N7, 4: a season reset after exactly one decided turn. The new
/// season's R1T1 has the same numbers as the old one; its annulled results
/// do not touch the old turn, and the running season is the new one.
#[tokio::test]
async fn db_n8_season_reset_after_one_decided_turn() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
    let c: &mut sqlx::PgConnection = &mut tx;
    isolate_meta(c).await;
    let r = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(c, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("N8 S {tag}")), false, false).await;
    let b = player(&pool, "rb", Some(&format!("N8 R {tag}")), false, false).await;
    // Season 1: (r, 1) decided. (Results written outside the transaction: the helpers take the pool.)
    result(&pool, a, r, 1, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, r, 1, [1, 0, 0], [100, 0, 0]).await;
    meta_store::turn_end(c, r, 1, at(t, 1), 0).await.unwrap();
    let old: Vec<(Uuid, Vec<i64>)> = sqlx::query_as("SELECT player, stats FROM meta.turn_pilot WHERE turn_end = $1")
        .bind(at(t, 1))
        .fetch_all(&mut *c)
        .await
        .unwrap();
    // The reset: a new campaign season starts after that turn; the round counter starts over at (r, 1).
    sqlx::query("UPDATE season SET status = 'done', ended_at = now() WHERE status = 'running'").execute(&mut *c).await.unwrap();
    sqlx::query("INSERT INTO season (number, started_at) SELECT coalesce(max(number), 0) + 1, $1 FROM season")
        .bind(at(t, 1) + Duration::hours(1))
        .execute(&mut *c)
        .await
        .unwrap();
    let (season, start) = meta_store::running_season_of(c, r, 1).await.unwrap();
    assert_eq!((season, start), (2, Some(at(t, 1) + Duration::hours(1))));
    assert_eq!(super::operation::running_season(Some((1, r, 1)), r, 1), 1, "the counter rule alone would say season 1");
    // A result of the new season's (r, 1), annulled while it runs: not the old turn's.
    result(&pool, b, r, 1, 1, "rb", won_kp(200), 50, false).await;
    annul(&pool, b.1).await;
    assert!(super::leaderboard::refresh_annulled(c, r, 1).await.unwrap().is_empty());
    let after: Vec<(Uuid, Vec<i64>)> = sqlx::query_as("SELECT player, stats FROM meta.turn_pilot WHERE turn_end = $1")
        .bind(at(t, 1))
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(after, old, "the old turn stays");
    let (rev, marked): (i32, i64) = sqlx::query_as(
        "SELECT pilots_rev, (SELECT count(*) FROM meta.turn_annulled WHERE turn_end = $1) FROM meta.turn WHERE turn_end = $1",
    )
    .bind(at(t, 1))
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!((rev, marked), (0, 0));
    let (ops, s) = meta_store::operations(c, r, 1).await.unwrap();
    assert_eq!((s, ops.number(2, r)), (2, Some(2)), "operation 2, not the old one");
    // The new season's turn: season 2; afterwards the running season is still 2.
    let d = meta_store::turn_end(c, r, 1, at(t, 2), 0).await.unwrap();
    assert_eq!(d.season, 2);
    assert_eq!(meta_store::running_season_of(c, r, 2).await.unwrap().0, 2);
    tx.rollback().await.unwrap();
}

/// Review N7, 5: the migration sets the war sums of the running season again
/// from the leaderboard (wrong sums of the subtraction before are gone), a
/// war of an earlier season stays, and a second run changes nothing.
#[tokio::test]
async fn db_n8_migration_sets_war_sums_again() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let low = base - 5_000;
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("N8 M {tag}")), false, false).await;
    let y = player(&pool, "rb", Some(&format!("N8 N {tag}")), false, false).await;
    // Season 1: HSD decides war 1 in turn 5, it ends with turn 8.
    set_board(&pool, 1, "30003000300030003000300030003000300030000300", "HHHHHHHHHHP").await;
    result(&pool, a, base, 5, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, base, 5, [3, 0, 0], [300, 0, 0]).await;
    for (k, turn) in [(1, 5), (2, 6), (3, 7), (4, 8)] {
        meta_store::turn_end(&mut *conn(&pool).await, base, turn, at(t, k), 0).await.unwrap();
    }
    // Season 2: war 2.
    result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, y, low, 1, 1, "rb", won_kp(200), 50, false).await;
    tides(&pool, low, 1, [1, 0, 1], [100, 0, 100]).await;
    meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 5), 0).await.unwrap();
    // The state before addendum 8: war sums added up and corrected by
    // subtraction (here: y annulled and wrongly kept), no war shares stored.
    annul(&pool, y.1).await;
    sqlx::query("UPDATE meta.war_pilot SET points = 999 WHERE war = 2").execute(&pool).await.unwrap();
    sqlx::query("UPDATE meta.turn_pilot SET war_side = NULL, war_sums = '{0,0,0,0,0}'").execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM meta.turn_annulled").execute(&pool).await.unwrap();
    let war1_before = war_sums_of(&mut *conn(&pool).await, 1, a.0).await;
    let sql = include_str!("../../sql/fork/w880_public_files.sql");
    // Addendum 9: the data part runs only when meta.war_pilot_legacy does not
    // exist yet (the first run). In a transaction (rolled back at the end):
    // without the table, as before the migration.
    let mut cx = conn(&pool).await;
    let mut tx = sqlx::Connection::begin(&mut *cx).await.unwrap();
    let c: &mut sqlx::PgConnection = &mut tx;
    sqlx::query("DROP TABLE meta.war_pilot_legacy").execute(&mut *c).await.unwrap();
    let dump = "SELECT 'war_pilot', (SELECT string_agg(concat_ws(',', war, player, side, points, kills, deaths, wins, sorties), ';' ORDER BY war, player) FROM meta.war_pilot)
                UNION ALL SELECT 'legacy', (SELECT string_agg(concat_ws(',', war, player, points), ';' ORDER BY war, player) FROM meta.war_pilot_legacy)
                UNION ALL SELECT 'share', (SELECT string_agg(concat_ws(',', turn_end, player, war_side, war_sums::text), ';' ORDER BY turn_end, player) FROM meta.turn_pilot)
                UNION ALL SELECT 'annulled', (SELECT count(*)::text FROM meta.turn_annulled)";
    sqlx::raw_sql(sql).execute(&mut *c).await.unwrap();
    let first: Vec<(String, Option<String>)> = sqlx::query_as(dump).fetch_all(&mut *c).await.unwrap();
    sqlx::raw_sql(sql).execute(&mut *c).await.unwrap();
    assert_eq!(sqlx::query_as::<_, (String, Option<String>)>(dump).fetch_all(&mut *c).await.unwrap(), first, "a second run changes nothing");
    assert_eq!(war_sums_of(c, 2, a.0).await, sums("hsd", 300, 1));
    assert_eq!(war_sums_of(c, 2, y.0).await, None, "annulled before the migration");
    assert_eq!(war_sums_of(c, 1, a.0).await, war1_before, "the ended war of season 1 stays");
    assert_eq!(first[1].1, None, "no legacy base: war 2 lies in the running season");
    let share: (Option<String>, Vec<i64>) =
        sqlx::query_as("SELECT war_side, war_sums FROM meta.turn_pilot WHERE turn_end = $1 AND player = $2")
            .bind(at(t, 5))
            .bind(a.0)
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(share, (Some("hsd".to_owned()), vec![300, 2, 1, 1, 1]));
    assert_eq!(first[3].1.as_deref(), Some("0"), "nothing marked by the migration");
    // The stored turn still holds y: the turn job computes it again (not
    // marked), the sums stay.
    assert_eq!(super::leaderboard::refresh_annulled(c, low, 2).await.unwrap(), vec![at(t, 5)]);
    assert_eq!((war_sums_of(c, 2, a.0).await, war_sums_of(c, 2, y.0).await), (sums("hsd", 300, 1), None));
    let y_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn_pilot WHERE player = $1").bind(y.0).fetch_one(&mut *c).await.unwrap();
    assert_eq!(y_rows, 0);
    assert!(super::leaderboard::refresh_annulled(c, low, 2).await.unwrap().is_empty());
    tx.rollback().await.unwrap();
}

// ---------------------------------------------------------------------------
// W880 addendum 9 (review W898 of N8).

/// Whether the turn ending at `end` is final (computed once more after its turn grace).
async fn finalized(c: &mut sqlx::PgConnection, end: DateTime<Utc>) -> bool {
    sqlx::query_scalar("SELECT finalized FROM meta.turn WHERE turn_end = $1").bind(end).fetch_one(c).await.unwrap()
}

async fn pilots_rev(c: &mut sqlx::PgConnection, end: DateTime<Utc>) -> i32 {
    sqlx::query_scalar("SELECT pilots_rev FROM meta.turn WHERE turn_end = $1").bind(end).fetch_one(c).await.unwrap()
}

/// Review W898, 1: a late result of turn T (booked during T+1, turn grace)
/// counts once the grace of T is over (the turn change of T+2 makes T final),
/// whether or not another result of T was annulled in between: both runs end
/// with the same sums, the same stored turn and one new revision of it.
#[tokio::test]
async fn db_n9_late_results_count_when_grace_over() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    let mut seen = Vec::new();
    for annul_other in [false, true] {
        reset_meta(&pool).await;
        let low = fresh_rounds();
        let t = t0();
        let tag = fresh() % 100_000;
        meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
        let a = player(&pool, "hsd", Some(&format!("N9 A {tag}")), false, false).await;
        let b = player(&pool, "prf", Some(&format!("N9 B {tag}")), false, false).await;
        let y = player(&pool, "rb", Some(&format!("N9 Y {tag}")), false, false).await;
        let decide = |turn: i16| {
            let pool = pool.clone();
            async move { meta_store::turn_end(&mut *conn(&pool).await, low, turn, at(t, turn.into()), 0).await.unwrap() }
        };
        result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
        result(&pool, y, low, 1, 1, "rb", won_kp(200), 50, false).await;
        tides(&pool, low, 1, [1, 0, 1], [100, 0, 100]).await;
        let season = decide(1).await.season;
        // During turn 2: b's late result of turn 1.
        result(&pool, b, low, 1, 2, "prf", won_kp(500), 50, false).await;
        let mut c = conn(&pool).await;
        if annul_other {
            annul(&pool, y.1).await;
            // The turn job computes turn 1 again; b's late result is in already.
            assert_eq!(super::leaderboard::refresh_annulled(&mut c, low, 2).await.unwrap(), vec![at(t, 1)]);
            assert_eq!(war_sums_of(&mut c, 1, b.0).await, sums("prf", 500, 1));
        } else {
            assert_eq!(war_sums_of(&mut c, 1, b.0).await, None, "booked after the decision, grace not over");
        }
        drop(c);
        result(&pool, a, low, 2, 0, "hsd", won_kp(300), 50, false).await;
        tides(&pool, low, 2, [1, 0, 0], [100, 0, 0]).await;
        decide(2).await;
        let mut c = conn(&pool).await;
        assert!(!finalized(&mut c, at(t, 1)).await, "the grace of turn 1 ends with turn 2");
        drop(c);
        decide(3).await;
        let mut c = conn(&pool).await;
        assert!(finalized(&mut c, at(t, 1)).await && !finalized(&mut c, at(t, 2)).await);
        let b_turn1: Vec<i64> = sqlx::query_scalar("SELECT stats FROM meta.turn_pilot WHERE turn_end = $1 AND player = $2")
            .bind(at(t, 1))
            .bind(b.0)
            .fetch_one(&mut *c)
            .await
            .unwrap();
        let y_sums = war_sums_of(&mut c, 1, y.0).await;
        assert_eq!(y_sums, if annul_other { None } else { sums("rb", 200, 1) });
        seen.push((war_sums_of(&mut c, 1, a.0).await, war_sums_of(&mut c, 1, b.0).await, pilots_rev(&mut c, at(t, 1)).await, b_turn1));
        drop(c);
        // Final: later turn changes do not compute turn 1 again.
        decide(4).await;
        let mut c = conn(&pool).await;
        assert_eq!(pilots_rev(&mut c, at(t, 1)).await, 1);
        assert!(finalized(&mut c, at(t, 2)).await);
        if !annul_other {
            // The rule itself (the war step passes [gateway_steelbound.limits] turn_grace):
            // grace 2 at turn 4: turn 3 not due; grace 0: due; a later round: every turn.
            use super::leaderboard::finalize;
            assert_eq!(finalize(&mut c, season, None, low, 4, 2).await.unwrap(), Vec::<DateTime<Utc>>::new());
            assert_eq!(finalize(&mut c, season, None, low, 4, 0).await.unwrap(), vec![at(t, 3)]);
            assert_eq!(finalize(&mut c, season, None, low + 1, 1, 7).await.unwrap(), vec![at(t, 4)]);
            assert!(finalize(&mut c, season, None, low + 1, 1, 7).await.unwrap().is_empty(), "once");
            assert!(finalize(&mut c, season + 1, None, low + 1, 1, 0).await.unwrap().is_empty(), "another season");
        }
    }
    assert_eq!(seen[0], seen[1], "the same with and without the annulment of another pilot");
    assert_eq!((seen[0].0.clone(), seen[0].1.clone(), seen[0].2), (sums("hsd", 600, 2), sums("prf", 500, 1), 1));
}

/// Review W898, 2: the migration with a war that reaches back over a season
/// reset. The legacy base is what the old war step added beyond the running
/// season's share: a result annulled after its turn was decided (y) leaves
/// the base, a late result (a, booked after the decision) does not shrink it.
/// A second run changes nothing; the turn changes afterwards keep the sums.
#[tokio::test]
async fn db_n9_migration_legacy_over_reset() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let low = base - 5_000;
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("N9 L {tag}")), false, false).await;
    let y = player(&pool, "rb", Some(&format!("N9 M {tag}")), false, false).await;
    // Season 1: a fights in (base, 7); war 1 goes on over the reset.
    result(&pool, a, base, 7, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, base, 7, [1, 0, 0], [100, 0, 0]).await;
    meta_store::turn_end(&mut *conn(&pool).await, base, 7, at(t, 1), 0).await.unwrap();
    meta_store::turn_end(&mut *conn(&pool).await, base, 8, at(t, 2), 0).await.unwrap();
    // Season 2, (low, 1): a and y; then, after the decision, a late result of a and y's annulment.
    result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, y, low, 1, 1, "rb", won_kp(200), 50, false).await;
    tides(&pool, low, 1, [1, 0, 1], [100, 0, 100]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 3), 0).await.unwrap();
    assert_eq!((d.war, d.season), (1, 2));
    result(&pool, a, low, 1, 2, "hsd", won_kp(500), 50, false).await;
    annul(&pool, y.1).await;
    // What the old war step left in meta.war_pilot: every turn as at its decision.
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 1, a.0).await, sums("hsd", 600, 2));
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 1, y.0).await, sums("rb", 200, 1));
    // The read-only check before the deploy (deploy/check_w880_legacy.sql) sees the case: counts only.
    let check = include_str!("../../deploy/check_w880_legacy.sql");
    let rows = sqlx::raw_sql(check).fetch_all(&mut *conn(&pool).await).await.unwrap();
    assert_eq!(rows.len(), 1);
    let n = |col: &str| sqlx::Row::get::<i64, _>(&rows[0], col);
    assert_eq!(
        [
            "running_season_turns",
            "wars_over_reset",
            "pilots_in_those_wars",
            "results_annulled_after_decision",
            "pilots_annulled_after_decision",
            "results_booked_late",
            "pilots_booked_late"
        ]
        .map(n),
        [1, 1, 2, 1, 1, 1, 1]
    );
    // The state before addenda 6-9: no stored pilots, nothing claimed.
    for q in [
        "DELETE FROM meta.turn_pilot",
        "DELETE FROM meta.turn_annulled",
        "UPDATE meta.turn SET pilots = false, pilots_rev = 0, finalized = false",
    ] {
        sqlx::query(q).execute(&pool).await.unwrap();
    }
    let sql = include_str!("../../sql/fork/w880_public_files.sql");
    let dump = "SELECT 'war_pilot', (SELECT string_agg(concat_ws(',', war, player, side, points, kills, deaths, wins, sorties), ';' ORDER BY war, player) FROM meta.war_pilot)
                UNION ALL SELECT 'legacy', (SELECT string_agg(concat_ws(',', war, player, side, points, kills, deaths, wins, sorties), ';' ORDER BY war, player) FROM meta.war_pilot_legacy)
                UNION ALL SELECT 'turn', (SELECT string_agg(concat_ws(',', turn_end, pilots, pilots_rev, finalized), ';' ORDER BY turn_end) FROM meta.turn)";
    let mut cx = conn(&pool).await;
    let mut tx = sqlx::Connection::begin(&mut *cx).await.unwrap();
    let c: &mut sqlx::PgConnection = &mut tx;
    sqlx::query("DROP TABLE meta.war_pilot_legacy").execute(&mut *c).await.unwrap();
    sqlx::raw_sql(sql).execute(&mut *c).await.unwrap();
    let first: Vec<(String, Option<String>)> = sqlx::query_as(dump).fetch_all(&mut *c).await.unwrap();
    sqlx::raw_sql(sql).execute(&mut *c).await.unwrap();
    assert_eq!(sqlx::query_as::<_, (String, Option<String>)>(dump).fetch_all(&mut *c).await.unwrap(), first, "a second run changes nothing");
    let legacy: Vec<(i32, Uuid, String, i64, i64, i64, i64, i64)> =
        sqlx::query_as("SELECT war, player, side, points, kills, deaths, wins, sorties FROM meta.war_pilot_legacy ORDER BY player")
            .fetch_all(&mut *c)
            .await
            .unwrap();
    // a: 600 - 800 (leaderboard now) + 500 (late) = 300, season 1 exactly (the old formula: max(600 - 800, 0) = 0).
    // y: 200 - 0 - 200 (annulled after the decision) = 0: no row.
    assert_eq!(legacy, vec![(1, a.0, "hsd".to_owned(), 300, 2, 1, 1, 1)]);
    // war_pilot = base + the running season's share as the leaderboard holds it (late result in, annulment out).
    assert_eq!(war_sums_of(c, 1, a.0).await, sums("hsd", 1100, 3));
    assert_eq!(war_sums_of(c, 1, y.0).await, None);
    // The next run of the turn job stores (low, 1) (claiming y's rows first): the sums stay.
    assert!(super::leaderboard::refresh_annulled(c, low, 2).await.unwrap().is_empty());
    assert_eq!(war_sums_of(c, 1, a.0).await, sums("hsd", 1100, 3));
    // The turn changes after the migration: (low, 1) becomes final with (low, 3), the sums stay.
    meta_store::turn_end(c, low, 2, at(t, 4), 0).await.unwrap();
    meta_store::turn_end(c, low, 3, at(t, 5), 0).await.unwrap();
    assert!(finalized(c, at(t, 3)).await);
    assert!(!finalized(c, at(t, 1)).await, "earlier seasons are never computed again");
    assert_eq!((war_sums_of(c, 1, a.0).await, war_sums_of(c, 1, y.0).await), (sums("hsd", 1100, 3), None));
    tx.rollback().await.unwrap();
}

/// Review W898, 3: a season reset whose start lies before the end of the
/// last old turn (the start is turn 1's end minus a turn length, as
/// `takt::ensure_round` sets it): the counter started over, so the running
/// period and the next decided turn belong to the new season.
#[tokio::test]
async fn db_n9_season_reset_start_before_last_old_turn() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
    let c: &mut sqlx::PgConnection = &mut tx;
    isolate_meta(c).await;
    let r = fresh_rounds();
    let t = t0();
    meta_store::open_war(c, t).await.unwrap();
    meta_store::turn_end(c, r, 4, at(t, 1), 0).await.unwrap();
    meta_store::turn_end(c, r, 5, at(t, 2), 0).await.unwrap();
    // The reset one day after the last old turn; the new turn 1 ends a week later, so the season "started" before it.
    let turn1_end = at(t, 2) + Duration::days(1) + Duration::weeks(1);
    sqlx::query("UPDATE season SET status = 'done', ended_at = now() WHERE status = 'running'").execute(&mut *c).await.unwrap();
    sqlx::query("INSERT INTO season (number, started_at) SELECT coalesce(max(number), 0) + 1, $1 FROM season")
        .bind(turn1_end - Duration::weeks(1) - Duration::days(2))
        .execute(&mut *c)
        .await
        .unwrap();
    assert_eq!(meta_store::running_season_of(c, r, 1).await.unwrap().0, 2, "the counter started over");
    assert_eq!(meta_store::turn_end(c, r, 1, turn1_end, 0).await.unwrap().season, 2);
    assert_eq!(meta_store::running_season_of(c, r, 2).await.unwrap().0, 2);
    tx.rollback().await.unwrap();
}

/// Review W898, 8: an annulment between reading the turn and setting the war
/// sums in the turn job (not claimed: the next run sets it), and a pilot who
/// changes sides within a war (summed over both, the side of the latest turn).
#[tokio::test]
async fn db_n9_refresh_window_and_side_change() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let low = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("N9 R {tag}")), false, false).await;
    let y = player(&pool, "rb", Some(&format!("N9 S {tag}")), false, false).await;
    let z = player(&pool, "prf", Some(&format!("N9 T {tag}")), false, false).await;
    result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, y, low, 1, 1, "rb", won_kp(200), 50, false).await;
    result(&pool, z, low, 1, 2, "prf", won_kp(100), 50, false).await;
    tides(&pool, low, 1, [1, 1, 1], [100, 100, 100]).await;
    meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 1), 0).await.unwrap();
    annul(&pool, y.1).await;
    let (reached, go) = super::leaderboard::pause::arm("refresh_after_read", at(t, 1)).await;
    let job = {
        let pool = pool.clone();
        tokio::spawn(async move { super::leaderboard::refresh_annulled(&mut *conn(&pool).await, low, 2).await.unwrap() })
    };
    reached.await.unwrap();
    annul(&pool, z.1).await;
    go.send(()).unwrap();
    assert_eq!(job.await.unwrap(), vec![at(t, 1)]);
    let mut c = conn(&pool).await;
    assert_eq!(war_sums_of(&mut c, 1, y.0).await, None);
    assert_eq!(war_sums_of(&mut c, 1, z.0).await, sums("prf", 100, 1), "read before z's annulment");
    assert_eq!(super::leaderboard::refresh_annulled(&mut c, low, 2).await.unwrap(), vec![at(t, 1)], "z's rows were not claimed");
    assert_eq!(war_sums_of(&mut c, 1, z.0).await, None);
    assert_eq!(war_sums_of(&mut c, 1, a.0).await, sums("hsd", 300, 1));
    drop(c);
    // a changes sides: RB in turn 2. One row, both turns summed, the latest side.
    result(&pool, a, low, 2, 1, "rb", won_kp(200), 50, false).await;
    tides(&pool, low, 2, [0, 0, 1], [0, 0, 100]).await;
    meta_store::turn_end(&mut *conn(&pool).await, low, 2, at(t, 2), 0).await.unwrap();
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 1, a.0).await, sums("rb", 500, 2));
}

// ---------------------------------------------------------------------------
// W902 (review of W880 addendum 9, before the deploy).

/// Whether the pilots of the turn ending at `end` are stored.
async fn stored_pilots(c: &mut sqlx::PgConnection, end: DateTime<Utc>) -> bool {
    sqlx::query_scalar("SELECT pilots FROM meta.turn WHERE turn_end = $1").bind(end).fetch_one(c).await.unwrap()
}

const LEGACY_CHECK: &str = include_str!("../../deploy/check_w880_legacy.sql");

/// The SQL of `check` without comments (`-- ...` to the end of the line and
/// `/* ... */`).
fn sql_without_comments(check: &str) -> String {
    let mut out = String::new();
    let mut rest = check;
    while !rest.is_empty() {
        let line = rest.find("--");
        let block = rest.find("/*");
        match (line, block) {
            (Some(l), b) if b.is_none_or(|b| l < b) => {
                out.push_str(&rest[..l]);
                rest = rest[l..].find('\n').map_or("", |n| &rest[l + n..]);
            }
            (_, Some(b)) => {
                out.push_str(&rest[..b]);
                rest = rest[b..].find("*/").map_or("", |e| &rest[b + e + 2..]);
            }
            _ => {
                out.push_str(rest);
                rest = "";
            }
        }
    }
    out
}

/// W902 R1, 2: the pre-deploy check is a read-only transaction that is
/// rolled back and writes nothing: it starts with `BEGIN TRANSACTION READ
/// ONLY;`, ends with `ROLLBACK;`, and outside comments no word (any case)
/// writes or moves a sequence.
fn assert_read_only_check(check: &str) {
    let sql = sql_without_comments(check);
    let sql = sql.trim();
    assert!(sql.starts_with("BEGIN TRANSACTION READ ONLY;"), "starts with the read-only transaction");
    assert!(sql.ends_with("ROLLBACK;"), "ends with the rollback");
    const WRITES: [&str; 11] =
        ["insert", "update", "delete", "create", "drop", "alter", "truncate", "copy", "setval", "nextval", "merge"];
    for word in sql.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
        let w = word.to_ascii_lowercase();
        assert!(!WRITES.contains(&w.as_str()), "writing word outside comments: {word}");
    }
}

#[test]
fn w902_r1_legacy_check_file_is_read_only() {
    assert_read_only_check(LEGACY_CHECK);
    // The check of the check: each rule catches what it is for.
    let ok = "-- insert, DROP in a comment\nBEGIN TRANSACTION READ ONLY;\n/* update */ SELECT 1 AS created_at;\nROLLBACK;\n";
    assert_read_only_check(ok);
    for bad in [
        "SELECT 1;\nBEGIN TRANSACTION READ ONLY;\nROLLBACK;\n",
        "BEGIN TRANSACTION READ ONLY;\nSELECT 1;\nCOMMIT;\n",
        "BEGIN TRANSACTION READ ONLY;\nSELECT 1;\nROLLBACK;\nSELECT 2;\n",
        "BEGIN TRANSACTION READ ONLY;\nInsert INTO x VALUES (1);\nROLLBACK;\n",
        "BEGIN TRANSACTION READ ONLY;\nSELECT setval('s', 1);\nROLLBACK;\n",
        "BEGIN TRANSACTION READ ONLY;\nSELECT 1; -- ok\nTRUNCATE x;\nROLLBACK;\n",
        "BEGIN TRANSACTION READ ONLY;\n/* a */ COPY x TO STDOUT;\nROLLBACK;\n",
    ] {
        assert!(std::panic::catch_unwind(|| assert_read_only_check(bad)).is_err(), "not caught: {bad}");
    }
}

/// The read-only check before the deploy (`deploy/check_w880_legacy.sql`):
/// its one row of counts, read on `c` (inside the caller's transaction: the
/// check's own BEGIN/ROLLBACK taken out).
async fn legacy_check(c: &mut sqlx::PgConnection) -> std::collections::BTreeMap<String, i64> {
    assert_read_only_check(LEGACY_CHECK);
    let check = LEGACY_CHECK
        .replace("BEGIN TRANSACTION READ ONLY;", "")
        .replace("ROLLBACK;", "");
    let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(check)).fetch_all(c).await.unwrap();
    assert_eq!(rows.len(), 1);
    use sqlx::{Column, Row};
    rows[0].columns().iter().map(|col| (col.name().to_owned(), rows[0].get::<i64, _>(col.ordinal()))).collect()
}

/// W902, 1: `record` and `finalize` look only at the turns of the running
/// season that ended after `public.season.started_at` (the filter
/// `RUNNING_TURNS` of the turn job): an old turn with the same season number
/// that ended before the start is neither stored nor made final. The
/// read-only check counts it (`last_season_turns_before_start`).
#[tokio::test]
async fn db_w902_turn_before_season_start_not_computed() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
    let c: &mut sqlx::PgConnection = &mut tx;
    isolate_meta(c).await;
    let r = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(c, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("W902 S {tag}")), false, false).await;
    result(&pool, a, r, 1, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, r, 1, [1, 0, 0], [100, 0, 0]).await;
    result(&pool, a, r, 2, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, r, 2, [1, 0, 0], [100, 0, 0]).await;
    let d1 = meta_store::turn_end(c, r, 1, at(t, 1), 0).await.unwrap();
    let d2 = meta_store::turn_end(c, r, 2, at(t, 2), 0).await.unwrap();
    assert_eq!((d1.season, d2.season), (1, 1));
    assert!(!finalized(c, at(t, 1)).await && !finalized(c, at(t, 2)).await);
    assert_eq!(legacy_check(c).await["last_season_turns_before_start"], 0, "the normal case");
    // A running campaign season that started between the two turns; the meta season number stays 1.
    let start = at(t, 1) + Duration::hours(1);
    sqlx::query("UPDATE season SET status = 'done', ended_at = now() WHERE status = 'running'").execute(&mut *c).await.unwrap();
    sqlx::query("INSERT INTO season (number, started_at) SELECT coalesce(max(number), 0) + 1, $1 FROM season")
        .bind(start)
        .execute(&mut *c)
        .await
        .unwrap();
    assert_eq!(legacy_check(c).await["last_season_turns_before_start"], 1);
    use super::leaderboard::{finalize, record};
    // finalize: turn 2 is due, turn 1 (before the start) is not looked at.
    assert_eq!(finalize(c, 1, Some(start), r, 8, 1).await.unwrap(), vec![at(t, 2)]);
    assert!(!finalized(c, at(t, 1)).await);
    // record: turn 1 not stored (as before addendum 6) stays so.
    sqlx::query("DELETE FROM meta.turn_pilot WHERE turn_end = $1").bind(at(t, 1)).execute(&mut *c).await.unwrap();
    sqlx::query("UPDATE meta.turn SET pilots = false WHERE turn_end = $1").bind(at(t, 1)).execute(&mut *c).await.unwrap();
    record(c, 1, Some(start)).await.unwrap();
    assert!(!stored_pilots(c, at(t, 1)).await, "ended before the start: not stored");
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meta.turn_pilot WHERE turn_end = $1").bind(at(t, 1)).fetch_one(&mut *c).await.unwrap();
    assert_eq!(rows, 0);
    // Without the start (the filter alone kept it out): stored and made final.
    record(c, 1, None).await.unwrap();
    assert!(stored_pilots(c, at(t, 1)).await);
    assert_eq!(finalize(c, 1, None, r, 8, 1).await.unwrap(), vec![at(t, 1)]);
    tx.rollback().await.unwrap();
}

/// W902 R1, 1: a turn decided in the turn change that ended at or before the
/// start of the running campaign season (a reset whose start lies after the
/// turn) is left out by `record`; the turn change finds that
/// (`leaderboard::unrecorded_turn`) and warns in the server log. A stored
/// turn gives no warning.
#[tokio::test]
async fn db_w902_r1_turn_decided_before_season_start_warns() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
    let c: &mut sqlx::PgConnection = &mut tx;
    isolate_meta(c).await;
    let r = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(c, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("W902 R {tag}")), false, false).await;
    result(&pool, a, r, 1, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, r, 1, [1, 0, 0], [100, 0, 0]).await;
    result(&pool, a, r, 2, 0, "hsd", won_kp(300), 50, false).await;
    tides(&pool, r, 2, [1, 0, 0], [100, 0, 0]).await;
    use super::leaderboard::unrecorded_turn;
    // The normal case: stored, no warning.
    meta_store::turn_end(c, r, 1, at(t, 1), 0).await.unwrap();
    assert!(stored_pilots(c, at(t, 1)).await);
    let start0: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT started_at FROM season WHERE status = 'running'").fetch_optional(&mut *c).await.unwrap();
    assert_eq!(unrecorded_turn(c, at(t, 1), start0).await.unwrap(), None);
    // A reset whose start lies after turn 2, decided afterwards.
    let start = at(t, 2) + Duration::hours(1);
    sqlx::query("UPDATE season SET status = 'done', ended_at = now() WHERE status = 'running'").execute(&mut *c).await.unwrap();
    sqlx::query("INSERT INTO season (number, started_at) SELECT coalesce(max(number), 0) + 1, $1 FROM season")
        .bind(start)
        .execute(&mut *c)
        .await
        .unwrap();
    meta_store::turn_end(c, r, 2, at(t, 2), 0).await.unwrap();
    assert!(!stored_pilots(c, at(t, 2)).await, "ended before the start: not stored");
    let w = unrecorded_turn(c, at(t, 2), Some(start)).await.unwrap().expect("a warning");
    assert!(w.starts_with("war: pilots of the turn ending") && w.contains("not stored"), "{w}");
    assert!(w.contains(&at(t, 2).to_rfc3339()) && w.contains(&start.to_rfc3339()), "{w}");
    // The earlier turn stays stored, without a warning.
    assert_eq!(unrecorded_turn(c, at(t, 1), Some(start)).await.unwrap(), None);
    tx.rollback().await.unwrap();
}

/// W902, 5a: an annulment between claiming the annulled rows of a turn and
/// reading its results in `finalize` (the final computation of turn 1 in the
/// turn change of turn 3, grace 1): read after the annulment, so the pilot is
/// out of the turn and the war; the row was not claimed, so the next turn job
/// claims it and changes nothing more (same revision, the files stay).
#[tokio::test]
async fn db_w902_annulment_while_finalizing() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let low = fresh_rounds();
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("W902 A {tag}")), false, false).await;
    let y = player(&pool, "rb", Some(&format!("W902 Y {tag}")), false, false).await;
    result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, y, low, 1, 1, "rb", won_kp(200), 50, false).await;
    tides(&pool, low, 1, [1, 0, 1], [100, 0, 100]).await;
    meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 1), 0).await.unwrap();
    meta_store::turn_end(&mut *conn(&pool).await, low, 2, at(t, 2), 0).await.unwrap();
    let mut c = conn(&pool).await;
    assert!(!finalized(&mut c, at(t, 1)).await);
    assert_eq!(war_sums_of(&mut c, 1, y.0).await, sums("rb", 200, 1));
    drop(c);
    let (reached, go) = super::leaderboard::pause::arm("finalize_read", at(t, 1)).await;
    let job = {
        let pool = pool.clone();
        tokio::spawn(async move { meta_store::turn_end(&mut *conn(&pool).await, low, 3, at(t, 3), 0).await.unwrap() })
    };
    reached.await.unwrap();
    annul(&pool, y.1).await;
    go.send(()).unwrap();
    job.await.unwrap();
    let mut c = conn(&pool).await;
    assert!(finalized(&mut c, at(t, 1)).await && !finalized(&mut c, at(t, 2)).await);
    assert_eq!(war_sums_of(&mut c, 1, y.0).await, None, "read after the annulment");
    assert_eq!(war_sums_of(&mut c, 1, a.0).await, sums("hsd", 300, 1));
    let y_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM meta.turn_pilot WHERE player = $1").bind(y.0).fetch_one(&mut *c).await.unwrap();
    assert_eq!(y_rows, 0);
    assert_eq!(pilots_rev(&mut c, at(t, 1)).await, 1);
    let claimed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meta.turn_annulled WHERE turn_end = $1").bind(at(t, 1)).fetch_one(&mut *c).await.unwrap();
    assert_eq!(claimed, 0, "annulled after the claim");
    // The next turn job claims it; the numbers and the files stay.
    assert_eq!(super::leaderboard::refresh_annulled(&mut c, low, 4).await.unwrap(), vec![at(t, 1)]);
    assert_eq!((war_sums_of(&mut c, 1, y.0).await, war_sums_of(&mut c, 1, a.0).await), (None, sums("hsd", 300, 1)));
    assert_eq!(pilots_rev(&mut c, at(t, 1)).await, 1, "computed again, unchanged");
    assert!(super::leaderboard::refresh_annulled(&mut c, low, 4).await.unwrap().is_empty());
}

/// W902, 5b: the migration with a war over a season reset and, in the
/// running season, a result booked late and then annulled (p, a second
/// identity) and a result annulled before its turn was decided (q). Neither
/// was ever in the war sums of the old war step, so both drop out: p's base
/// is exactly its season-1 share, q has no row. The read-only check counts
/// neither as late nor as annulled after the decision, and nothing is cut at
/// zero. A second run changes nothing; later turn changes keep the sums.
#[tokio::test]
async fn db_w902_migration_late_then_annulled_and_annulled_before_decision() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let low = base - 5_000;
    let t = t0();
    let tag = fresh() % 100_000;
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    let a = player(&pool, "hsd", Some(&format!("W902 L {tag}")), false, false).await;
    let p = player(&pool, "prf", Some(&format!("W902 P {tag}")), false, false).await;
    let q = player(&pool, "rb", Some(&format!("W902 Q {tag}")), false, false).await;
    // Season 1: a and p fight in (base, 7); war 1 goes on over the reset.
    result(&pool, a, base, 7, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, p, base, 7, 1, "prf", won_kp(400), 50, false).await;
    tides(&pool, base, 7, [1, 1, 0], [100, 100, 0]).await;
    meta_store::turn_end(&mut *conn(&pool).await, base, 7, at(t, 1), 0).await.unwrap();
    meta_store::turn_end(&mut *conn(&pool).await, base, 8, at(t, 2), 0).await.unwrap();
    // Season 2, (low, 1): a fights; q's result is annulled before the decision.
    result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
    result(&pool, q, low, 1, 1, "rb", won_kp(200), 50, false).await;
    annul(&pool, q.1).await;
    tides(&pool, low, 1, [1, 0, 0], [100, 0, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 3), 0).await.unwrap();
    assert_eq!((d.war, d.season), (1, 2));
    // After the decision: p books a late result of (low, 1) with a second identity; it is annulled.
    let late: Uuid = sqlx::query_scalar(
        "INSERT INTO core.identity (provider_id, external_id, player_id, verified_by, suspended)
         VALUES ('steelbound', $1, $2, 'ticket', false) RETURNING identity_id",
    )
    .bind(((fresh() % 4_000_000_000) as u32 | 1).to_string())
    .bind(p.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    result(&pool, (p.0, late), low, 1, 2, "prf", won_kp(500), 50, false).await;
    annul(&pool, late).await;
    // What the old war step left in meta.war_pilot: neither result.
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 1, a.0).await, sums("hsd", 600, 2));
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 1, p.0).await, sums("prf", 400, 1));
    assert_eq!(war_sums_of(&mut *conn(&pool).await, 1, q.0).await, None);
    let n = legacy_check(&mut *conn(&pool).await).await;
    let counts: Vec<i64> = [
        "running_season_turns",
        "wars_over_reset",
        "pilots_in_those_wars",
        "results_annulled_after_decision",
        "results_booked_late",
        "last_season_turns_before_start",
        "pilots_legacy_cut_at_zero",
    ]
    .iter()
    .map(|k| n[*k])
    .collect();
    assert_eq!(counts, vec![1, 1, 2, 0, 0, 0, 0]);
    // A leaderboard write without a ledger row (as command::add_user_point): p's running-season share
    // exceeds what war_pilot holds, the base would be cut at zero; counted (rolled back).
    {
        let mut cx = conn(&pool).await;
        let mut tx = sqlx::Connection::begin(&mut *cx).await.unwrap();
        sqlx::query("INSERT INTO leaderboard (xuid, faction, round, turn, \"map\", stat4) VALUES ($1, 'prf', $2, 1, 9, 900)")
            .bind(p.0)
            .bind(low)
            .execute(&mut *tx)
            .await
            .unwrap();
        let n = legacy_check(&mut tx).await;
        assert_eq!((n["pilots_legacy_cut_at_zero"], n["results_booked_late"]), (1, 0));
        tx.rollback().await.unwrap();
    }
    // The state before addenda 6-9: no stored pilots, nothing claimed.
    for s in [
        "DELETE FROM meta.turn_pilot",
        "DELETE FROM meta.turn_annulled",
        "UPDATE meta.turn SET pilots = false, pilots_rev = 0, finalized = false",
    ] {
        sqlx::query(s).execute(&pool).await.unwrap();
    }
    let sql = include_str!("../../sql/fork/w880_public_files.sql");
    let dump = "SELECT 'war_pilot', (SELECT string_agg(concat_ws(',', war, player, side, points, kills, deaths, wins, sorties), ';' ORDER BY war, player) FROM meta.war_pilot)
                UNION ALL SELECT 'legacy', (SELECT string_agg(concat_ws(',', war, player, side, points, kills, deaths, wins, sorties), ';' ORDER BY war, player) FROM meta.war_pilot_legacy)
                UNION ALL SELECT 'turn', (SELECT string_agg(concat_ws(',', turn_end, pilots, pilots_rev, finalized), ';' ORDER BY turn_end) FROM meta.turn)";
    let mut cx = conn(&pool).await;
    let mut tx = sqlx::Connection::begin(&mut *cx).await.unwrap();
    let c: &mut sqlx::PgConnection = &mut tx;
    sqlx::query("DROP TABLE meta.war_pilot_legacy").execute(&mut *c).await.unwrap();
    sqlx::raw_sql(sql).execute(&mut *c).await.unwrap();
    let first: Vec<(String, Option<String>)> = sqlx::query_as(dump).fetch_all(&mut *c).await.unwrap();
    sqlx::raw_sql(sql).execute(&mut *c).await.unwrap();
    assert_eq!(sqlx::query_as::<_, (String, Option<String>)>(dump).fetch_all(&mut *c).await.unwrap(), first, "a second run changes nothing");
    let legacy: Vec<(i32, Uuid, String, i64, i64, i64, i64, i64)> =
        sqlx::query_as("SELECT war, player, side, points, kills, deaths, wins, sorties FROM meta.war_pilot_legacy ORDER BY player")
            .fetch_all(&mut *c)
            .await
            .unwrap();
    // a: 600 - 300 (leaderboard now) = 300; p: 400 - 0 = 400 (the late, annulled result is neither A nor L); q: none.
    let mut want = vec![(1, a.0, "hsd".to_owned(), 300, 2, 1, 1, 1), (1, p.0, "prf".to_owned(), 400, 2, 1, 1, 1)];
    want.sort_by_key(|w| w.1);
    assert_eq!(legacy, want);
    assert_eq!(war_sums_of(c, 1, a.0).await, sums("hsd", 600, 2));
    assert_eq!(war_sums_of(c, 1, p.0).await, sums("prf", 400, 1));
    assert_eq!(war_sums_of(c, 1, q.0).await, None);
    // The turn job stores (low, 1) and claims both annulled rows; then (low, 1) becomes final: the sums stay.
    assert!(super::leaderboard::refresh_annulled(c, low, 2).await.unwrap().is_empty());
    meta_store::turn_end(c, low, 2, at(t, 4), 0).await.unwrap();
    meta_store::turn_end(c, low, 3, at(t, 5), 0).await.unwrap();
    assert!(finalized(c, at(t, 3)).await);
    assert_eq!(
        (war_sums_of(c, 1, a.0).await, war_sums_of(c, 1, p.0).await, war_sums_of(c, 1, q.0).await),
        (sums("hsd", 600, 2), sums("prf", 400, 1), None)
    );
    tx.rollback().await.unwrap();
}

/// A configuration with `[gateway_steelbound.limits] turn_grace = grace`.
fn grace_config(grace: u16) -> toml::Table {
    let limits = toml::Table::from_iter([("turn_grace".to_owned(), toml::Value::Integer(grace.into()))]);
    let gateway = toml::Table::from_iter([("limits".to_owned(), toml::Value::Table(limits))]);
    toml::Table::from_iter([("gateway_steelbound".to_owned(), toml::Value::Table(gateway))])
}

/// W902, 5c: the turn grace of the configuration reaches the turn change.
/// The settings as `meta_store::init` reads them (`Settings::from_toml`,
/// the gateway's parser), for this task only (`TEST_SETTINGS`: the
/// process-wide value is set once and other tests run with the default);
/// grace 0 and 2 instead of the default 1. Turn 1 becomes final at the turn
/// change of turn 1 + grace + 1, and a late result of turn 1 counts exactly
/// from then on.
#[tokio::test]
async fn db_w902_turn_grace_from_the_configuration() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    for grace in [0i16, 2] {
        let s = meta_store::Settings::from_toml(&grace_config(grace as u16)).unwrap();
        assert_eq!((i16::try_from(s.turn_grace).unwrap(), s.grace_warning()), (grace, None));
        let pool = pool.clone();
        meta_store::TEST_SETTINGS
            .scope(s, async move {
                assert_eq!(i16::try_from(meta_store::turn_grace()).unwrap(), grace);
                reset_meta(&pool).await;
                let low = fresh_rounds();
                let t = t0();
                let tag = fresh() % 100_000;
                meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
                let a = player(&pool, "hsd", Some(&format!("W902 G {tag}")), false, false).await;
                let b = player(&pool, "prf", Some(&format!("W902 H {tag}")), false, false).await;
                result(&pool, a, low, 1, 0, "hsd", won_kp(300), 50, false).await;
                tides(&pool, low, 1, [1, 0, 0], [100, 0, 0]).await;
                meta_store::turn_end(&mut *conn(&pool).await, low, 1, at(t, 1), 0).await.unwrap();
                // During turn 2: b's late result of turn 1.
                result(&pool, b, low, 1, 1, "prf", won_kp(500), 50, false).await;
                for k in 2..=4i16 {
                    meta_store::turn_end(&mut *conn(&pool).await, low, k, at(t, k.into()), 0).await.unwrap();
                    let mut c = conn(&pool).await;
                    let fin = finalized(&mut c, at(t, 1)).await;
                    assert_eq!(fin, k - 1 > grace, "grace {grace}, turn change {k}");
                    assert_eq!(war_sums_of(&mut c, 1, b.0).await, if fin { sums("prf", 500, 1) } else { None }, "grace {grace}, turn change {k}");
                }
            })
            .await;
    }
}

/// W902, 4: a turn grace longer than a round is valid (the gateway takes
/// it), `init` warns about it at start.
#[test]
fn meta_store_turn_grace_longer_than_a_round_warns() {
    let s = meta_store::Settings::from_toml(&toml::Table::new()).unwrap();
    assert_eq!(s, meta_store::Settings { map_base: super::public::DEFAULT_MAP_BASE, turn_grace: 1 });
    assert_eq!(s.grace_warning(), None);
    for (grace, warns) in [(0u16, false), (7, false), (8, false), (9, true), (500, true)] {
        let s = meta_store::Settings::from_toml(&grace_config(grace)).unwrap();
        assert_eq!(s.turn_grace, grace, "valid");
        let w = s.grace_warning();
        assert_eq!(w.is_some(), warns, "grace {grace}");
        if let Some(w) = w {
            assert!(w.contains(&format!("turn_grace = {grace}")) && w.contains("8 turns"), "{w}");
        }
    }
}
