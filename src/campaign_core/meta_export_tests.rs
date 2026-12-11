// SPDX-License-Identifier: AGPL-3.0-only
//! W822 (K20/K21): meta campaign (open war) in the database and the schema 2 export.
//!
//! - The examples in `testdata/schema2/` (`index.json`, `war-1.json` ended,
//!   `war.json` running with the live turn, `season-1-round-1.json`) are built
//!   by the export functions from a scripted campaign that runs through the
//!   real rules. Regenerate with `W822_WRITE_EXAMPLE=1 cargo test meta_export_example`.
//! - The meta tables are global (the newest war, the newest turn), so every
//!   database test empties schema `meta` first and holds [`META_DB`]; the
//!   campaign rounds they use are fresh, so other tests on the same database
//!   do not matter. They never touch `settings` (the export gets the
//!   campaign period as an argument).

use super::meta_export::*;
use super::meta_map::*;
use super::meta_store::{self, DecidedTurn, LiveTurn, MetaError, WarRow, alive_of};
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
    sqlx::query("TRUNCATE meta.war, meta.region, meta.turn, meta.war_pilot, meta.war_vt").execute(c).await.unwrap();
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
/// (wars, weeks, sides out, the next war after a won one). Turn k ends at
/// `start` + k weeks.
fn play(start: DateTime<Utc>, script: &[Step]) -> (Vec<WarRow>, Vec<DecidedTurn>, Vec<Owner>) {
    let map = MetaMap::hai_shi_dao();
    let mut wars = vec![WarRow { war: 1, started_at: start, ended_at: None, winner: None }];
    let mut turns: Vec<DecidedTurn> = Vec::new();
    let mut owners = map.start_owners();
    for (i, &(round, turn, won, points)) in script.iter().enumerate() {
        let turn_end = start + Duration::weeks(i as i64 + 1);
        let war = wars.last().unwrap().war;
        let mine: Vec<DecidedTurn> = turns.iter().filter(|t| t.war == war).cloned().collect();
        let score = TurnScore::new(turn, won, points).unwrap();
        let out = play_turn(map, &owners, alive_of(&mine), &score);
        turns.push(DecidedTurn {
            turn_end,
            war,
            week: mine.len() as i32 + 1,
            season: 1,
            round,
            turn,
            score,
            rank: out.rank,
            change: out.change,
            war_won: out.war_won.is_some(),
            battles: i32::from(won.iter().sum::<i16>()) * 2,
            decided_at: turn_end + Duration::minutes(1),
        });
        owners = out.owners_after;
        if let Some(w) = out.war_won {
            let last = wars.last_mut().unwrap();
            last.ended_at = Some(turn_end);
            last.winner = Some(w);
            wars.push(WarRow { war: war + 1, started_at: turn_end, ended_at: None, winner: None });
            owners = map.start_owners();
        }
    }
    (wars, turns, owners)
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
    "first_week", "last_week", "archive", "chronicle", "event", "leaderboards", "overall", "hsd", "prf", "rb",
    "rank", "pilot", "side", "kills", "deaths", "wins", "sorties", "vt_mix", "vt", "battles", "totals", "pilots",
    "wars", "path", "turns", "sector_wins", "war_points", "meta", "decided_at", "owners_before", "owners_after",
    "sectors", "matches",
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
    let live = LiveTurn { war: 2, week: 14, round, turn, ends_at, score: TurnScore::new(turn, w, p).unwrap() };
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
    let h = Header { campaign: &c, name: &n, side_names: &s, now };
    let mut nm = names();
    let t1: Vec<DecidedTurn> = ex.turns.iter().filter(|t| t.war == 1).cloned().collect();
    let t2: Vec<DecidedTurn> = ex.turns.iter().filter(|t| t.war == 2).cloned().collect();
    let war1 = build_war(&h, map, &ex.wars[0], &t1, None, &example_stats(), &mut nm, 10);
    let war2 = build_war(&h, map, &ex.wars[1], &t2, Some(&ex.live), &example_stats(), &mut nm, 10);
    let index = build_index(&h, &[(ex.wars[0].clone(), t1), (ex.wars[1].clone(), t2)]);
    (index, war1, war2)
}

#[test]
fn meta_export_example_matches_testdata() {
    let (index, war1, war2) = example_docs();
    for d in [&index, &war1, &war2] {
        assert_keys(d);
        assert!(render(d).unwrap().len() < MAX_BYTES);
    }
    check_testdata("index.json", &index);
    check_testdata("war-1.json", &war1);
    check_testdata("war.json", &war2);
}

#[test]
fn meta_export_example_content() {
    let (index, war1, war2) = example_docs();
    let ex = example();
    // War 1: ended, the winner holds all 11 regions, two HQs fell.
    assert_eq!(war1["war"]["status"], "ended");
    let winner = war1["war"]["winner"].as_str().unwrap();
    assert_eq!(war1["owners"].as_object().unwrap().values().filter(|v| *v == winner).count(), 11);
    let chronicle = war1["chronicle"].as_array().unwrap();
    assert_eq!(chronicle.len() as u64, war1["war"]["weeks"].as_u64().unwrap());
    assert_eq!(chronicle.last().unwrap()["event"], "war_won");
    assert_eq!(chronicle.iter().filter(|e| e["change"]["hq"] == true).count(), 2);
    assert_eq!(war1["live"], Value::Null);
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
    // The chronicle replays to the owners: start + changes.
    let map = MetaMap::hai_shi_dao();
    let mut o: Value = json!({});
    for r in &map.regions {
        o[&r.id] = r.start.map_or(Value::Null, |s| json!(SIDES[s]));
    }
    for e in chronicle {
        if e["change"].is_object() {
            o[e["change"]["region"].as_str().unwrap()] = e["change"]["to"].clone();
        }
    }
    assert_eq!(o, war1["owners"]);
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
    // Index: war 2 is current.
    assert_eq!(index["current"], 2);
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
    let mut o = map.start_owners();
    let turns: Vec<(DecidedTurn, Vec<Owner>, Vec<Owner>)> = ex
        .turns
        .iter()
        .filter(|t| t.round == 1)
        .map(|t| {
            let before = o.clone();
            if let Some(c) = t.change {
                o[c.region] = Some(c.to);
            }
            (t.clone(), before, o.clone())
        })
        .collect();
    let (c, nm, s, now) = header(turns.last().unwrap().0.decided_at + Duration::minutes(5));
    let h = Header { campaign: &c, name: &nm, side_names: &s, now };
    let mut doc = build_round(&h, map, 1, 1, &turns, &doc1, &vts);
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
    assert_eq!(doc["wars"], json!([1]));
    // The meta part counts the same sectors as the archive shows.
    for t in turns {
        assert_eq!(t["meta"]["won"], t["sector_wins"], "{t}");
    }
}

#[test]
fn meta_export_round_archive_without_campaign_data() {
    // After a season reset the round's campaign data is gone: the archive keeps the meta part.
    let map = MetaMap::hai_shi_dao();
    let ex = example();
    let t = ex.turns[0].clone();
    let (c, n, s, now) = header(ex.now);
    let h = Header { campaign: &c, name: &n, side_names: &s, now };
    let doc = build_round(&h, map, 1, 1, &[(t, map.start_owners(), map.start_owners())], &Value::Null, &[]);
    assert_keys(&doc);
    assert_eq!(doc["turns"][0]["meta"]["week"], 1);
    assert_eq!(doc["turns"][1]["meta"], Value::Null);
    assert_eq!(doc["sectors"], json!([]));
    assert_eq!(doc["totals"], json!({"battles": 0, "pilots": 0}));
}

#[test]
fn meta_export_long_war_stays_under_the_limit() {
    // A war of 15 years (780 turns) with full boards: the chronicle stays compact.
    let map = MetaMap::hai_shi_dao();
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    let mut turns = Vec::new();
    let mut o = map.start_owners();
    for i in 0..780 {
        // Ping-pong over Wei Gu Pass between HSD and RB: never an end.
        let (to, from) = if i % 2 == 0 { (RB, HSD) } else { (HSD, RB) };
        let region = map.index("wei-gu-pass").unwrap();
        o[region] = Some(to);
        turns.push(DecidedTurn {
            turn_end: start + Duration::weeks(i + 1),
            war: 1,
            week: i as i32 + 1,
            season: 1 + (i / 40) as i16,
            round: 1 + ((i / 8) % 5) as i16,
            turn: (i % 8) as i16 + 1,
            score: TurnScore::new(3, [1, 0, 2], [100, 50, 200]).unwrap(),
            rank: vec![to, PRF, from],
            change: Some(Change { region, from: Some(from), to, hq: false }),
            war_won: false,
            battles: 40,
            decided_at: start,
        });
    }
    let stats = WarStats {
        pilots: (0..400).map(|n| pilot(n, Some(&format!("Pilot Number {n:04}")), SIDES[n as usize % 3], 1_000_000, 900)).collect(),
        vts: (0..40).map(|n| (SIDES[n % 3].to_string(), format!("Vehicle Name {n:02}"), 999_999)).collect(),
        battles: 999_999,
    };
    let live = LiveTurn { war: 1, week: 781, round: 2, turn: 4, ends_at: start, score: TurnScore::new(4, [1, 1, 1], [1, 2, 3]).unwrap() };
    let (c, n, s, now) = header(start);
    let h = Header { campaign: &c, name: &n, side_names: &s, now };
    let war = WarRow { war: 1, started_at: start, ended_at: None, winner: None };
    let doc = build_war(&h, map, &war, &turns, Some(&live), &stats, &mut names(), 25);
    let bytes = render(&doc).unwrap();
    assert!(bytes.len() < MAX_BYTES, "{} bytes", bytes.len());
    assert_eq!(doc["rounds"].as_array().unwrap().len(), 98);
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
    sqlx::query("TRUNCATE meta.war, meta.region, meta.turn, meta.war_pilot, meta.war_vt").execute(pool).await.unwrap();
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
    // Turn 1: HSD 2, PRF 1 and RB tide that does not count (RB is not in the war yet).
    tides(&pool, base, 1, [2, 1, 0], [200, 100, 0]).await;
    tide(&pool, base, 2, RB, 500).await;
    let d1 = meta_store::turn_end(&mut *conn(&pool).await, base, 1, at(t, 1), 0).await.unwrap();
    assert_eq!((d1.war, d1.week, d1.season), (1, 1, 1));
    assert_eq!(d1.score.quotas.map(|q| (q.won, q.possible)), [(2, 3), (1, 3), (0, 0)]);
    assert_eq!(d1.rank, [HSD, PRF]);
    // HSD and PRF do not border: HSD takes Zhong Huan Plains (neutral).
    let c = d1.change.unwrap();
    assert_eq!((map.regions[c.region].id.as_str(), c.from, c.to), ("zhong-huan-plains", None, HSD));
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
    assert_eq!((d3.rank.len(), d3.change), (3, None));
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

/// Set the owners of war `war` (one letter per region in map order).
async fn set_owners(pool: &sqlx::PgPool, war: i32, letters: &str) {
    let map = MetaMap::hai_shi_dao();
    for (r, ch) in map.regions.iter().zip(letters.chars()) {
        let o = match ch { 'H' => Some("hsd"), 'P' => Some("prf"), 'R' => Some("rb"), _ => None };
        sqlx::query("UPDATE meta.region SET owner = $3 WHERE war = $1 AND region = $2")
            .bind(war)
            .bind(&r.id)
            .bind(o)
            .execute(pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn db_meta_hq_falls_side_out_war_ends_next_war() {
    let Some(pool) = test_pool().await else { return };
    let _g = META_DB.lock().await;
    reset_meta(&pool).await;
    let base = fresh_rounds();
    let t = t0();
    let map = MetaMap::hai_shi_dao();
    meta_store::open_war(&mut *conn(&pool).await, t).await.unwrap();
    // RB holds only its HQ, HSD borders it: RB last in turn 3 -> Er Ting falls, RB is out.
    set_owners(&pool, 1, "HHHHHHRHPPP").await;
    tides(&pool, base, 3, [2, 1, 0], [200, 100, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 3, at(t, 1), 0).await.unwrap();
    let c = d.change.unwrap();
    assert_eq!((map.regions[c.region].id.as_str(), c.from, c.to, c.hq), ("er-ting-highlands", Some(RB), HSD, true));
    assert!(!d.war_won);
    // RB wins every sector of turn 4, but is out: only HSD and PRF are compared.
    tides(&pool, base, 4, [0, 1, 2], [0, 100, 200]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 4, at(t, 2), 0).await.unwrap();
    assert_eq!(d.rank, [PRF, HSD]);
    // PRF holds only Lo Gui; HSD first: the HQ falls and HSD holds all 11 regions.
    set_owners(&pool, 1, "HHHHHHHHHHP").await;
    tides(&pool, base, 5, [3, 0, 0], [300, 0, 0]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 5, at(t, 3), 0).await.unwrap();
    assert_eq!(d.change.map(|c| (map.regions[c.region].id.as_str(), c.hq)), Some(("lo-gui", true)));
    assert!(d.war_won);
    let wars = meta_store::wars(&pool).await.unwrap();
    assert_eq!(wars.len(), 2);
    assert_eq!((wars[0].winner, wars[0].ended_at), (Some(HSD), Some(at(t, 3))));
    assert_eq!((wars[1].war, wars[1].started_at, wars[1].winner), (2, at(t, 3), None));
    // War 2 starts on the start map with the next turn.
    assert_eq!(meta_store::owners(&mut *conn(&pool).await, 2).await.unwrap(), map.start_owners());
    let live = meta_store::live_turn(&pool, (base, 6, at(t, 4)), 0).await.unwrap().unwrap();
    assert_eq!((live.war, live.week), (2, 1));
    tides(&pool, base, 6, [0, 0, 1], [0, 0, 10]).await;
    let d = meta_store::turn_end(&mut *conn(&pool).await, base, 6, at(t, 4), 0).await.unwrap();
    assert_eq!((d.war, d.week, d.rank.clone()), (2, 1, vec![RB, HSD, PRF]));
    assert_eq!(d.change.map(|c| map.regions[c.region].id.as_str()), Some("ji-feng-basin"));
}

/// Five rounds in time lapse against the test database: the hook at every
/// turn end, the export during every turn, a war that ends and the next one,
/// then a season reset (the round counter starts over) in the middle of war 2.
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
        assert_eq!((d.war, d.week, &d.rank, d.change, d.war_won), (w.war, w.week, &w.rank, w.change, w.war_won), "turn {k}");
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
    std::fs::remove_dir_all(&out).unwrap();
}
