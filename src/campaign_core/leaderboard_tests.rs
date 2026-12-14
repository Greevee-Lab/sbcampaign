// SPDX-License-Identifier: AGPL-3.0-only
//! W880 addendum 6: leaderboards of turns, rounds and wars (pure parts; the
//! database test is `meta_export_tests::db_leaderboards_turn_round_war`).

use super::leaderboard::*;
use super::public::{self, Placeholders};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use uuid::Uuid;

fn who(n: u64) -> Uuid {
    Uuid::from_u64_pair(0, n)
}

fn named(name: Option<&str>, row: PilotTurn) -> Named {
    Named { name: name.map(str::to_owned), row }
}

/// Every turn stored (no gap).
fn all(turns: &[Vec<Named>]) -> Vec<Option<Vec<Named>>> {
    turns.iter().cloned().map(Some).collect()
}

fn turn_row(player: u64, turn: i16, side: Option<usize>, kp: i64, kills: i64, wins: &[bool], vts: &[(i16, i64)]) -> PilotTurn {
    PilotTurn {
        player: who(player),
        turn,
        side,
        stats: [10, 20, kills, kp, 1, wins.iter().filter(|w| **w).count() as i64, wins.len() as i64, 0, 0, 0],
        war_points: 10 * kp,
        streak: Streak::of(wins.iter().copied()),
        vts: vts.to_vec(),
        war: None,
    }
}

#[test]
fn streak_of_counts_runs() {
    let s = Streak::of([true, true, false, true, true, true, false, true]);
    assert_eq!(s, Streak { battles: 8, best: 3, head: 2, tail: 1, cut: false });
    assert_eq!(Streak::of([]), Streak::default());
    assert_eq!(Streak::of([true, true]), Streak { battles: 2, best: 2, head: 2, tail: 2, cut: false });
    assert_eq!(Streak::of([false]), Streak { battles: 1, best: 0, head: 0, tail: 0, cut: false });
}

#[test]
fn streak_then_equals_the_whole_sequence() {
    // Every sequence of up to 9 battles, split at every place (and into three parts).
    for len in 0..=9u32 {
        for bits in 0..(1u32 << len) {
            let seq: Vec<bool> = (0..len).map(|i| bits >> i & 1 == 1).collect();
            let whole = Streak::of(seq.iter().copied());
            for a in 0..=seq.len() {
                for b in a..=seq.len() {
                    let parts = Streak::of(seq[..a].iter().copied())
                        .then(Streak::of(seq[a..b].iter().copied()))
                        .then(Streak::of(seq[b..].iter().copied()));
                    assert_eq!(parts, whole, "{seq:?} split at {a}, {b}");
                }
            }
        }
    }
}

#[test]
fn won_needs_a_won_mission() {
    assert!(won(&[0, 0, 0, 0, 0, 1, 1, 0, 0, 0]));
    assert!(!won(&[0, 0, 0, 0, 0, 0, 1, 0, 0, 0]));
    assert!(!won(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0]));
    assert!(!won(&[1, 1]));
}

#[test]
fn aggregate_sums_turns_in_order() {
    let mut names = Placeholders::new(&[3u8; 32], "lb");
    let turns = vec![
        vec![
            named(Some("Ace"), turn_row(1, 1, Some(0), 700, 5, &[true, true, false], &[(7, 2), (9, 1)])),
            named(Some("Bee"), turn_row(2, 1, Some(1), 650, 5, &[false, true, true], &[(4, 3)])),
        ],
        vec![
            // Ace switched to PRF in turn 2: the side of the latest turn.
            named(Some("Ace"), turn_row(1, 2, Some(1), 100, 1, &[true], &[(9, 1)])),
            named(Some("Bee"), turn_row(2, 2, Some(1), 300, 2, &[true, true], &[])),
            named(None, turn_row(3, 2, None, 0, 0, &[false], &[])),
        ],
    ];
    let rows = aggregate(&all(&turns), &mut names, false);
    let order: Vec<&str> = rows.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(order[..2], ["Bee", "Ace"]);
    assert!(order[2].starts_with("Pilot #"), "placeholder for a pilot without a name: {}", order[2]);
    let (bee, ace) = (&rows[0], &rows[1]);
    assert_eq!(bee.stats[3], 950);
    assert_eq!(bee.war_points, 9500);
    // L W W | W W: the streak spans the turns.
    assert_eq!(bee.streak, Streak { battles: 5, best: 4, head: 0, tail: 4, cut: false });
    assert_eq!(ace.streak.best, 2);
    assert_eq!(ace.side, Some(1));
    assert_eq!(ace.vts, vec![(7, 2), (9, 2)]);
    // Equal battles: the lower type.
    assert_eq!(ace.top_vt(), Some(7));
    assert_eq!(rows[2].top_vt(), None);
    assert_eq!(rows[2].side, None);
    // Kill points: Ace first in turn 1, Bee in turn 2; accuracy (60 shots needed) nobody.
    assert_eq!(ace.awards[1], 2);
    assert_eq!(ace.award_firsts[1], 1);
    assert_eq!(bee.award_firsts[1], 1);
    assert_eq!(ace.awards[0], 0);
    // Places only when the caller asks (the file of one turn).
    assert_eq!(ace.places, [None; 4]);
    assert_eq!(aggregate(&all(&turns[..1]), &mut names, false)[0].places, [None; 4]);
    let one = aggregate(&all(&turns[..1]), &mut names, true);
    assert_eq!(one[0].name, "Ace");
    assert_eq!(one[0].places[1], Some(1));
    assert_eq!(one[1].places[1], Some(2));
}

#[test]
fn awards_match_schema_1() {
    // The places of a turn are those of public::turn_award_places on the same rows.
    let mut names = Placeholders::new(&[3u8; 32], "lb");
    let list: Vec<Named> = (0..14u64)
        .map(|i| {
            let mut r = turn_row(100 + i, 1, Some((i % 3) as usize), 100 * (i as i64 % 5), i as i64, &[true], &[]);
            r.stats[0] = 7 * i as i64;
            r.stats[1] = 60 + i as i64;
            r.stats[7] = (i % 4) as i64;
            named(Some(&format!("P{i:02}")), r)
        })
        .collect();
    let stats: Vec<[i64; 10]> = list.iter().map(|n| n.row.stats).collect();
    let nm: Vec<String> = list.iter().map(|n| n.name.clone().unwrap()).collect();
    let refs: Vec<&str> = nm.iter().map(String::as_str).collect();
    let want = public::turn_award_places(&stats, &refs);
    let rows = aggregate(&[Some(list)], &mut names, true);
    for (cat, places) in want.iter().enumerate() {
        for (place, &i) in places.iter().enumerate() {
            let a = rows.iter().find(|a| a.name == nm[i]).unwrap();
            assert_eq!(a.places[cat], Some(place + 1), "{} category {cat}", nm[i]);
        }
        let with = rows.iter().filter(|a| a.places[cat].is_some()).count();
        assert_eq!(with, places.len());
    }
}

#[test]
fn rows_json_has_the_same_columns_on_every_level() {
    let mut names = Placeholders::new(&[3u8; 32], "lb");
    let turns = vec![vec![
        named(Some("Ace"), turn_row(1, 1, Some(0), 700, 5, &[true], &[(7, 1)])),
        named(Some("Bee"), turn_row(2, 1, Some(1), 650, 5, &[true], &[])),
        named(Some("Cee"), turn_row(3, 1, Some(0), 600, 5, &[false], &[])),
        named(Some("Dee"), turn_row(4, 1, None, 500, 5, &[], &[])),
    ]];
    let vt_names: HashMap<i16, String> = [(7, "Vitzh".to_owned())].into();
    let rows = aggregate(&all(&turns), &mut names, true);
    let turn = rows_json(&rows, &vt_names, true);
    let war = rows_json(&rows, &vt_names, false);
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let mut want: Vec<String> = [
        "rank", "side_rank", "pilot", "side", "points", "kills", "deaths", "sorties", "wins", "hits", "shots",
        "base_captures", "capture_count", "tippings", "war_points", "battles", "best_streak", "top_vt", "awards",
        "award_firsts",
    ]
    .map(String::from)
    .to_vec();
    let mut w = keys(&war[0]);
    w.sort();
    want.sort();
    assert_eq!(w, want);
    assert_eq!(keys(&turn[0]).len(), want.len() + 1, "turn files add award_places");
    assert_eq!(turn[0]["top_vt"], "Vitzh");
    assert_eq!(turn[1]["top_vt"], Value::Null);
    let ranks: Vec<(i64, Value)> = war.iter().map(|r| (r["rank"].as_i64().unwrap(), r["side_rank"].clone())).collect();
    assert_eq!(ranks, vec![(1, json!(1)), (2, json!(1)), (3, json!(2)), (4, Value::Null)]);
    assert_eq!(war[0]["battles"], 1);
    assert_eq!(war[0]["war_points"], 7000);
}

#[test]
fn pages_split_without_cutting() {
    let head: Map<String, Value> = [("scope".to_owned(), json!("war"))].into_iter().collect();
    let empty = page_docs(&head, "1/leaderboard", Vec::new(), json!({}));
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].0, "1/leaderboard.json");
    assert_eq!(empty[0].1["pages"], 1);
    assert_eq!(empty[0].1["pilots"], json!([]));
    let rows: Vec<Value> = (0..2 * PAGE_PILOTS + 1).map(|i| json!({"rank": i + 1})).collect();
    let pages = page_docs(&head, "1/leaderboard", rows, json!({"pilots": 2 * PAGE_PILOTS + 1}));
    let paths: Vec<&str> = pages.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths, ["1/leaderboard.json", "1/leaderboard-2.json", "1/leaderboard-3.json"]);
    assert_eq!(pages[0].1["next"], "1/leaderboard-2.json");
    assert_eq!(pages[2].1["next"], Value::Null);
    let all: Vec<i64> = pages.iter().flat_map(|(_, d)| d["pilots"].as_array().unwrap().iter().map(|r| r["rank"].as_i64().unwrap())).collect();
    assert_eq!(all, (1..=(2 * PAGE_PILOTS as i64 + 1)).collect::<Vec<_>>());
    assert!(pages.iter().all(|(_, d)| d["pilots_total"] == 2 * PAGE_PILOTS + 1 && d["scope"] == "war"));
}

#[test]
fn leaderboard_page_stays_under_the_limit() {
    // A full page of the largest rows: 16-character names, long VT names, 12-digit sums, every award.
    let mut names = Placeholders::new(&[3u8; 32], "lb");
    let big = 999_999_999_999i64;
    let list: Vec<Named> = (0..PAGE_PILOTS as u64)
        .map(|i| {
            let mut r = turn_row(i, 1, Some((i % 3) as usize), big, big, &[true; 3], &[(i as i16, 9)]);
            r.stats = [big; 10];
            r.war_points = big;
            named(Some(&format!("Pilot Name {i:05}")), r)
        })
        .collect();
    let vt_names: HashMap<i16, String> = (0..PAGE_PILOTS as i16).map(|t| (t, format!("Very Long VT Name {t:04}"))).collect();
    let mut rows = aggregate(&[Some(list)], &mut names, true);
    for a in &mut rows {
        a.awards = [i64::from(i32::MAX); 4];
        a.award_firsts = [i64::from(i32::MAX); 4];
        a.places = [Some(10); 4];
    }
    let head: Map<String, Value> = [("scope".to_owned(), json!("turn"))].into_iter().collect();
    let pages = page_docs(&head, "rounds/season-1-round-1/turn-1", rows_json(&rows, &vt_names, true), json!({}));
    assert_eq!(pages.len(), 1);
    let bytes = super::meta_export::render(&pages[0].1).expect("a full page fits");
    assert!(bytes.len() < public::MAX_BYTES * 3 / 4, "{} bytes", bytes.len());
}

/// Review N5/N6 (W880 addendum 7): a turn without stored pilots breaks every
/// win streak (whether the pilot fought there is unknown).
#[test]
fn streak_breaks_at_a_gap() {
    let won = Streak::of([true, true]);
    let gap = won.gap();
    assert_eq!((gap.battles, gap.best, gap.head, gap.tail, gap.cut), (2, 2, 2, 0, true));
    let s = gap.then(Streak::of([true, true, true]));
    assert_eq!((s.battles, s.best, s.head, s.tail), (5, 3, 2, 3));
    // Without the gap the same battles are one run.
    assert_eq!(won.then(Streak::of([true, true, true])).best, 5);
    // Wins after a gap never extend the leading run.
    let s = Streak::default().gap().then(Streak::of([true])).then(Streak::of([true]));
    assert_eq!((s.head, s.tail, s.best), (0, 2, 2));
    // A gap in the second part ends its trailing run there.
    let b = Streak::of([true]).gap().then(Streak::of([true]));
    let s = Streak::of([true]).then(b);
    assert_eq!((s.best, s.head, s.tail), (2, 2, 1));

    let mut names = Placeholders::new(&[3u8; 32], "lb");
    let t1 = vec![named(Some("Ace"), turn_row(1, 1, Some(0), 100, 1, &[true, true], &[]))];
    let t3 = vec![
        named(Some("Ace"), turn_row(1, 3, Some(0), 100, 1, &[true, true], &[])),
        named(Some("Bee"), turn_row(2, 3, Some(1), 50, 1, &[true], &[])),
    ];
    let with_gap = aggregate(&[Some(t1.clone()), None, Some(t3.clone())], &mut names, false);
    let ace = with_gap.iter().find(|a| a.name == "Ace").unwrap();
    assert_eq!((ace.streak.battles, ace.streak.best), (4, 2));
    let bee = with_gap.iter().find(|a| a.name == "Bee").unwrap();
    assert_eq!((bee.streak.head, bee.streak.best), (0, 1), "first seen after the gap");
    let no_gap = aggregate(&[Some(t1), Some(t3)], &mut names, false);
    assert_eq!(no_gap.iter().find(|a| a.name == "Ace").unwrap().streak.best, 4);
}

/// Review N5/N6 (W880 addendum 7): equal kill points and kills share the
/// rank (1, 1, 3), overall and per side; the UUID orders within it, a new
/// name never moves a row.
#[test]
fn equal_values_share_the_rank_and_names_do_not_order() {
    let vt_names: HashMap<i16, String> = HashMap::new();
    let list = |a: &str, b: &str| {
        vec![
            named(Some(a), turn_row(9, 1, Some(0), 500, 5, &[true], &[])),
            named(Some(b), turn_row(3, 1, Some(0), 500, 5, &[true], &[])),
            named(Some("Cee"), turn_row(5, 1, Some(1), 500, 4, &[true], &[])),
            named(Some("Dee"), turn_row(7, 1, Some(0), 400, 9, &[true], &[])),
            named(Some("Eve"), turn_row(1, 1, Some(1), 400, 9, &[true], &[])),
        ]
    };
    let mut names = Placeholders::new(&[3u8; 32], "lb");
    let rows = aggregate(&[Some(list("Zed", "Abe"))], &mut names, false);
    let json = rows_json(&rows, &vt_names, false);
    let got: Vec<(&str, i64, Value)> =
        json.iter().map(|r| (r["pilot"].as_str().unwrap(), r["rank"].as_i64().unwrap(), r["side_rank"].clone())).collect();
    assert_eq!(
        got,
        vec![("Abe", 1, json!(1)), ("Zed", 1, json!(1)), ("Cee", 3, json!(1)), ("Eve", 4, json!(2)), ("Dee", 4, json!(3))]
    );
    // Renamed: the same order and ranks (player 3 before player 9).
    let rows = aggregate(&[Some(list("Aaron", "Zoe"))], &mut names, false);
    let order: Vec<String> = rows.iter().map(|a| a.name.clone()).collect();
    assert_eq!(order, ["Zoe", "Aaron", "Cee", "Eve", "Dee"]);
    assert_eq!(ranks(&rows), vec![(1, Some(1)), (1, Some(1)), (3, Some(1)), (4, Some(2)), (4, Some(3))]);
}
