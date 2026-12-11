// SPDX-License-Identifier: AGPL-3.0-only
//! W822 (K20/K21): meta campaign in the database and the schema 2 export.
//!
//! - The example `testdata/schema2/season.json` is built by `build_season`
//!   from the data of `season_meta_mockup.html` (the simulation's example
//!   season). Regenerate with `W822_WRITE_EXAMPLE=1 cargo test meta_export_example`.
//! - Database tests use season numbers and campaign rounds of their own, so
//!   other tests on the same database do not matter; they never touch
//!   `settings` (the export gets the campaign period as an argument).

use super::meta_export::*;
use super::meta_map::*;
use super::meta_store::{self, DecidedRound, LiveRound, MetaError, SeasonRow};
use super::public::{Placeholders, PublicConfig};
use super::public_tests::{KEYS, assert_no_ids, cfg, fresh, player, result, snapshot};
use super::tests::test_pool;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::Value;
use std::{collections::HashSet, path::PathBuf};
use uuid::Uuid;

const HSD: usize = 0;
const PRF: usize = 1;
const RB: usize = 2;

fn q(won: i16, possible: i16) -> Quota {
    Quota::new(won, possible).unwrap()
}

fn full(h: i16, p: i16, b: i16) -> [Quota; 3] {
    [q(h, 24), q(p, 24), q(b, 18)]
}

fn names() -> Placeholders {
    Placeholders::new(&[7u8; 32], "test")
}

fn header(now: DateTime<Utc>) -> (String, String, [String; 3], DateTime<Utc>) {
    ("steelcore".into(), "Steelcore Campaign".into(), ["HSD".into(), "PRF".into(), "RB".into()], now)
}

/// Decided rounds from quotas, through the real rules (as the hook does it).
fn decide(map: &MetaMap, start: DateTime<Utc>, first_round: i16, quotas: &[[Quota; 3]]) -> Vec<DecidedRound> {
    let mut owners = map.start_owners();
    quotas
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let round = i as i16 + 1;
            let out = play_round(map, &owners, q, round == ROUNDS_PER_SEASON);
            owners = out.owners_after.clone();
            DecidedRound {
                round,
                campaign_round: first_round + i as i16,
                decided_at: start + Duration::weeks(8 * i64::from(round)),
                quotas: *q,
                rank: out.rank,
                change: out.change,
            }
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
    "schema", "kind", "generated_at", "campaign", "id", "name", "season", "number", "rounds", "status",
    "current_round", "first_campaign_round", "started_at", "ended_at", "sides", "map", "regions", "hq", "start",
    "neighbours", "missions", "lore", "owners", "round", "campaign_round", "decided_at", "placement", "quotas",
    "hsd", "prf", "rb", "won", "possible", "ratio", "change", "region", "from", "to", "archive", "live", "final",
    "turn", "after_turn", "options", "winner", "standing", "order", "decided_by", "quota_sum", "round_wins",
    "result", "hq_fallen", "side", "by", "ended_round", "chronicle", "event", "leaderboards", "overall", "rank",
    "pilot", "points", "kills", "deaths", "wins", "sorties", "vt_mix", "vt", "battles", "totals", "pilots",
    "owners_before", "owners_after", "turns", "sector_wins", "war_points", "sectors", "matches", "current", "path",
    "seasons",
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

fn example_doc() -> Value {
    let map = MetaMap::hai_shi_dao();
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    // season_meta_mockup.html: four decided rounds, the final live after turn 5.
    let rounds = decide(map, start, 21, &[full(9, 12, 3), full(11, 7, 6), full(9, 7, 8), full(10, 5, 9)]);
    let live = LiveRound { season: 1, round: 5, campaign_round: 25, turn: 6, after_turn: 5, quotas: [q(7, 15), q(3, 15), q(5, 9)] };
    let season = SeasonRow { season: 1, first_round: 21, started_at: start, ended_at: None };
    let pilot = |n: u128, name: Option<&str>, side: &str, points: i64, kills: i64| SeasonPilot {
        player: Uuid::from_u128(0x5342_4c01_0000_0000_0000_0000_0000_0000 | n),
        name: name.map(str::to_owned),
        side: Some(side.to_owned()),
        points,
        kills,
        deaths: kills / 2,
        wins: kills / 3,
        sorties: kills / 2 + 3,
    };
    let stats = SeasonStats {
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
            ("hsd".into(), "Juggernaut".into(), 2),
            ("prf".into(), "Decider".into(), 121),
            ("prf".into(), "Falchion".into(), 88),
            ("rb".into(), "Vitzh".into(), 64),
            ("rb".into(), "Decider".into(), 57),
        ],
        battles: 1_284,
    };
    let (c, n, s, now) = header(start + Duration::weeks(37) + Duration::minutes(5));
    let h = Header { campaign: &c, name: &n, side_names: &s, now };
    build_season(&h, map, &season, &rounds, Some(&live), &stats, &mut names(), 25)
}

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata").join("schema2").join(name)
}

#[test]
fn meta_export_example_matches_testdata() {
    let doc = example_doc();
    let path = testdata("season.json");
    if std::env::var("W822_WRITE_EXAMPLE").is_ok_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = serde_json::to_string_pretty(&doc).unwrap();
        text.push('\n');
        std::fs::write(&path, text).unwrap();
    }
    let want: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("testdata/schema2/season.json")).unwrap();
    assert_eq!(doc, want, "testdata/schema2/season.json is out of date (W822_WRITE_EXAMPLE=1)");
}

/// Round 1 of the example season as an archive, from the synthetic schema 1
/// snapshot of `public_tests.rs` (`testdata/schema2/round-1.json`).
fn example_round_doc() -> Value {
    let map = MetaMap::hai_shi_dao();
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    let mut snap = snapshot();
    snap.period.turn = 9;
    let mut n = names();
    let (doc1, _) = super::public::build_all(&cfg(), &snap, &mut n);
    // The round's quotas from the same sectors (strict leaders), as the hook counts them.
    let won = |side: &str| doc1["sectors"].as_array().unwrap().iter().filter(|s| s["leader"] == side).count() as i16;
    let rounds = decide(map, start, 21, &[full(won("hsd"), won("prf"), won("rb"))]);
    let vts: Vec<(String, String, i64)> = snap
        .side_vts
        .iter()
        .map(|(f, t, k)| (f.clone(), super::public::vt_display_name(&snap.vt_names, *t), *k))
        .collect();
    let after = owners_after_rounds(map, &rounds);
    let (c, nm, s, now) = header(rounds[0].decided_at + Duration::minutes(5));
    let h = Header { campaign: &c, name: &nm, side_names: &s, now };
    let mut doc = build_round(&h, map, 1, &rounds[0], &map.start_owners(), &after[0], &doc1, &vts);
    render_round(&mut doc).unwrap();
    doc
}

#[test]
fn meta_export_round_example_matches_testdata() {
    let doc = example_round_doc();
    assert_keys(&doc);
    let path = testdata("round-1.json");
    if std::env::var("W822_WRITE_EXAMPLE").is_ok_and(|v| v == "1") {
        let mut text = serde_json::to_string_pretty(&doc).unwrap();
        text.push('\n');
        std::fs::write(&path, text).unwrap();
    }
    let want: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("testdata/schema2/round-1.json")).unwrap();
    assert_eq!(doc, want, "testdata/schema2/round-1.json is out of date (W822_WRITE_EXAMPLE=1)");
    let turns = doc["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 8);
    for side in SIDES {
        let sum: i64 = turns.iter().map(|t| t["sector_wins"][side].as_i64().unwrap()).sum();
        assert_eq!(doc["quotas"][side]["won"].as_i64(), Some(sum), "{side}");
        let poss: i64 = turns.iter().map(|t| t["possible"][side].as_i64().unwrap()).sum();
        assert_eq!(doc["quotas"][side]["possible"].as_i64(), Some(poss), "{side}");
    }
}

#[test]
fn meta_export_example_content() {
    let doc = example_doc();
    assert_keys(&doc);
    let bytes = render(&doc).unwrap();
    assert!(bytes.len() < MAX_BYTES / 4, "{} bytes", bytes.len());
    assert_eq!((doc["schema"].as_u64(), doc["kind"].as_str()), (Some(2), Some("season")));
    assert_eq!(doc["season"]["status"], "running");
    assert_eq!(doc["season"]["current_round"], 5);
    assert_eq!(doc["map"]["regions"].as_array().unwrap().len(), 11);
    let rounds = doc["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 4);
    // R1: PRF first, takes Tisho Rin from RB. R2: HSD takes the neutral Zhong Huan.
    assert_eq!(rounds[0]["placement"], serde_json::json!(["prf", "hsd", "rb"]));
    assert_eq!(rounds[0]["change"], serde_json::json!({"region": "tisho-rin", "from": "rb", "to": "prf", "hq": false}));
    assert_eq!(rounds[1]["change"]["from"], Value::Null);
    assert_eq!(rounds[2]["quotas"]["rb"], serde_json::json!({"won": 8, "possible": 18, "ratio": 0.4444}));
    assert_eq!(rounds[3]["owners"]["tisho-rin"], "rb");
    assert_eq!(rounds[0]["archive"], "round-1.json");
    // Live final after turn 5: RB 5/9 first, would take Sha Wan Hills; six options.
    let live = &doc["live"];
    assert_eq!((live["final"].as_bool(), live["after_turn"].as_i64(), live["turn"].as_i64()), (Some(true), Some(5), Some(6)));
    assert_eq!(live["change"]["region"], "sha-wan-hills");
    assert_eq!(live["options"].as_array().unwrap().len(), 6);
    assert_eq!(doc["standing"]["order"][0], "rb");
    assert_eq!(doc["standing"]["sides"]["rb"]["regions"], 5);
    assert_eq!(doc["standing"]["sides"]["rb"]["round_wins"], 2);
    assert_eq!(doc["result"], Value::Null);
    let chron = doc["chronicle"].as_array().unwrap();
    assert_eq!(chron.len(), 4);
    assert_eq!(chron[1]["event"], "neutral_taken");
    // Privacy: the pilot without a display name has a placeholder.
    let overall = doc["leaderboards"]["overall"].as_array().unwrap();
    assert_eq!(overall[0]["pilot"], "Kestrel");
    assert!(overall.iter().any(|r| r["pilot"].as_str().unwrap().starts_with("Pilot #")));
    assert_eq!(doc["leaderboards"]["rb"].as_array().unwrap().len(), 2);
    let text = String::from_utf8(bytes).unwrap();
    assert_no_ids(&text, &(1..=6).map(|n| Uuid::from_u128(0x5342_4c01_0000_0000_0000_0000_0000_0000 | n)).collect::<Vec<_>>());
    // VT mix: most driven first.
    assert_eq!(doc["vt_mix"]["hsd"][0], serde_json::json!({"vt": "Vitzh", "battles": 140}));
}

#[test]
fn meta_export_ended_season_with_fallen_hq() {
    let map = MetaMap::hai_shi_dao();
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    // HSD loses round after round, PRF wins: HSD ends with its HQ only, the final takes it.
    let quotas = [full(1, 20, 10), full(1, 20, 10), full(1, 20, 10), full(1, 4, 18), full(1, 20, 10)];
    let rounds = decide(map, start, 3, &quotas);
    let season = SeasonRow { season: 2, first_round: 3, started_at: start, ended_at: Some(start + Duration::weeks(40)) };
    let (c, n, s, now) = header(start + Duration::weeks(40));
    let h = Header { campaign: &c, name: &n, side_names: &s, now };
    let live = LiveRound { season: 2, round: 5, campaign_round: 7, turn: 1, after_turn: 0, quotas: [q(0, 0); 3] };
    let doc = build_season(&h, map, &season, &rounds, Some(&live), &SeasonStats::default(), &mut names(), 10);
    assert_keys(&doc);
    assert_eq!(doc["season"]["status"], "ended");
    assert_eq!(doc["live"], Value::Null, "an ended season has no live round");
    let last = &doc["rounds"][4];
    let fell = last["change"]["hq"].as_bool().unwrap();
    let result = &doc["result"];
    assert_eq!(result["ended_round"], 5);
    let chron = doc["chronicle"].as_array().unwrap();
    assert_eq!(chron.last().unwrap()["event"], "season_won");
    if fell {
        assert_eq!(result["hq_fallen"]["side"], "hsd");
        assert_eq!(chron[4]["event"], "hq_fallen");
        assert_eq!(doc["standing"]["sides"]["hsd"]["hq"], false);
        assert_eq!(doc["standing"]["sides"]["hsd"]["regions"], 0);
    }
    assert!(fell, "the scripted season ends with the HSD HQ: {last}");
    let idx = build_index(&h, &[(season.clone(), rounds.clone())], None);
    assert_eq!(idx["seasons"][0]["status"], "ended");
    assert_eq!(idx["seasons"][0]["hq_fallen"], true);
    assert_eq!(idx["seasons"][0]["winner"], result["winner"]);
    assert_eq!(idx["current"], 2);
}

#[test]
fn meta_export_round_archive_from_schema1() {
    let map = MetaMap::hai_shi_dao();
    let start = Utc.with_ymd_and_hms(2027, 1, 4, 6, 0, 0).unwrap();
    let rounds = decide(map, start, 21, &[full(2, 1, 1)]);
    // A minimal schema 1 document of the round: three sector leaders, one turn entry.
    let doc1 = serde_json::json!({
        "sectors": [
            {"index": 0, "turn": 1, "slot": 1, "name": "Sector 1-A", "played": true, "points": {"hsd": 5, "prf": 1, "rb": 0},
             "share": {"hsd": 50, "prf": 50, "rb": 0}, "leader": "hsd", "battles": 2, "state": "closed"},
            {"index": 1, "turn": 1, "slot": 2, "name": "Sector 1-B", "played": true, "points": {"hsd": 1, "prf": 5, "rb": 0},
             "share": {"hsd": 50, "prf": 50, "rb": 0}, "leader": "prf", "battles": 1, "state": "closed"},
            {"index": 3, "turn": 2, "slot": 1, "name": "Sector 2-A", "played": true, "points": {"hsd": 5, "prf": 0, "rb": 0},
             "share": {"hsd": 50, "prf": 50, "rb": 0}, "leader": "hsd", "battles": 1, "state": "closed"},
            {"index": 6, "turn": 3, "slot": 1, "name": "Sector 3-A", "played": true, "points": {"hsd": 0, "prf": 0, "rb": 9},
             "share": {"hsd": 30, "prf": 30, "rb": 40}, "leader": "rb", "battles": 1, "state": "closed"}
        ],
        "turns": [{"turn": 1, "battles": 3, "war_points": {"hsd": 6, "prf": 6, "rb": 0},
                   "pilot": {"pilot": "Kestrel", "side": "hsd", "points": 400, "kills": 3, "slug": "kestrel"}, "md": "x"}],
        "leaderboards": {"overall": [], "hsd": [], "prf": [], "rb": []},
        "matches": [],
        "totals": {"battles_round": 5, "ranked_pilots": 4}
    });
    let (c, n, s, now) = header(start + Duration::weeks(8));
    let h = Header { campaign: &c, name: &n, side_names: &s, now };
    let r = &rounds[0];
    let after = owners_after_rounds(map, &rounds);
    let doc = build_round(&h, map, 1, r, &map.start_owners(), &after[0], &doc1, &[("rb".into(), "Vitzh".into(), 3)]);
    assert_keys(&doc);
    assert_eq!((doc["kind"].as_str(), doc["round"].as_i64(), doc["final"].as_bool()), (Some("round"), Some(1), Some(false)));
    let turns = doc["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 8);
    assert_eq!(turns[0]["sector_wins"], serde_json::json!({"hsd": 1, "prf": 1, "rb": 0}));
    assert_eq!(turns[0]["possible"], serde_json::json!({"hsd": 3, "prf": 3, "rb": 0}));
    assert_eq!(turns[2]["possible"], serde_json::json!({"hsd": 3, "prf": 3, "rb": 3}));
    assert_eq!(turns[2]["sector_wins"]["rb"], 1);
    // The turn's best pilot without the slug (archives do not link pilot files).
    assert_eq!(turns[0]["pilot"], serde_json::json!({"pilot": "Kestrel", "side": "hsd", "points": 400, "kills": 3}));
    assert_eq!(turns[1]["pilot"], Value::Null);
    assert!(doc["sectors"][0].get("state").is_none());
    assert_eq!(doc["totals"], serde_json::json!({"battles": 5, "pilots": 4}));
    assert_eq!(doc["owners_before"]["com-dang"], "rb");
    assert_eq!(doc["vt_mix"]["rb"][0]["vt"], "Vitzh");
}

#[test]
fn meta_export_size_limit_and_write_once() {
    let big = serde_json::json!({"x": "a".repeat(MAX_BYTES)});
    assert!(render(&big).unwrap_err().contains("too large"));
    // Round archives: matches give way until it fits.
    let m = serde_json::json!({"pad": "b".repeat(2000)});
    let mut doc = serde_json::json!({"kind": "round", "matches": vec![m; 200]});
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

/// Sector winners of a round: RB first in turns 3.., then HSD, then PRF.
fn script(h: usize, p: usize, b: usize) -> Vec<Option<usize>> {
    assert!(h + p + b <= 24 && b <= 18);
    let mut w = vec![None; 24];
    for s in w.iter_mut().skip(6).take(b) {
        *s = Some(RB);
    }
    let mut free = (0..24).filter(|&i| w[i].is_none()).collect::<Vec<_>>().into_iter();
    for _ in 0..h {
        w[free.next().unwrap()] = Some(HSD);
    }
    for _ in 0..p {
        w[free.next().unwrap()] = Some(PRF);
    }
    w
}

async fn tide(pool: &sqlx::PgPool, round: i16, sector: usize, winner: usize) {
    let mut pts = [0i32; 3];
    pts[winner] = 100;
    sqlx::query(
        "INSERT INTO wartide (round, \"map\", hsd, prf, rb) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (round, \"map\") DO UPDATE SET hsd = wartide.hsd + excluded.hsd,
             prf = wartide.prf + excluded.prf, rb = wartide.rb + excluded.rb",
    )
    .bind(round)
    .bind(sector as i16)
    .bind(pts[0])
    .bind(pts[1])
    .bind(pts[2])
    .execute(pool)
    .await
    .unwrap();
}

/// A season number and a block of campaign rounds nobody else uses.
fn fresh_season() -> (i32, i16) {
    let n = fresh();
    (100_000 + (n % 1_000_000_000) as i32, 5_000 + ((n >> 8) % 20_000) as i16)
}

#[tokio::test]
async fn db_meta_round_end_rules() {
    let Some(pool) = test_pool().await else { return };
    let (season, base) = fresh_season();
    // Round 2 before the season exists / before round 1: refused.
    assert!(matches!(meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 2, base + 1, 0).await, Err(MetaError::Rule(_))));
    meta_store::open_season(&mut *pool.acquire().await.unwrap(), season, base).await.unwrap();
    meta_store::open_season(&mut *pool.acquire().await.unwrap(), season, base).await.unwrap();
    assert!(meta_store::open_season(&mut *pool.acquire().await.unwrap(), season, base + 3).await.is_err(), "another first round");
    assert!(matches!(meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 2, base + 1, 0).await, Err(MetaError::Rule(_))));
    assert!(matches!(meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 1, base + 7, 0).await, Err(MetaError::Rule(_))));
    assert!(matches!(meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 6, base + 5, 0).await, Err(MetaError::Rule(_))));
    // RB 8/18 ahead of HSD 9/24 (concept example): RB takes Ji Feng? No: RB
    // first, PRF third -> a PRF region on the RB border.
    for (i, w) in script(9, 7, 8).into_iter().enumerate() {
        if let Some(w) = w {
            tide(&pool, base, i, w).await;
        }
    }
    let r1 = meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 1, base, 0).await.unwrap();
    assert_eq!(r1.quotas, full(9, 7, 8));
    assert_eq!(r1.rank, [RB, HSD, PRF]);
    let map = MetaMap::hai_shi_dao();
    let c = r1.change.unwrap();
    assert_eq!((map.regions[c.region].id.as_str(), c.from, c.to), ("ji-feng-basin", Some(PRF), RB));
    // Idempotent: a restart in the middle of the change returns the same and changes nothing.
    tide(&pool, base, 0, PRF).await;
    let again = meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 1, base, 0).await.unwrap();
    assert_eq!(again, r1);
    let owners = meta_store::owners(&mut *pool.acquire().await.unwrap(), season).await.unwrap();
    assert_eq!(owners[map.index("ji-feng-basin").unwrap()], Some(RB));
    let since: i16 = sqlx::query_scalar("SELECT since_round FROM meta_region WHERE season = $1 AND region = 'ji-feng-basin'")
        .bind(season)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(since, 1);
    // A round without any sector win: nothing changes.
    let r2 = meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 2, base + 1, 0).await.unwrap();
    assert_eq!((r2.quotas, r2.change), (full(0, 0, 0), None));
    // Concurrent hooks for the same round: one decides, both see the same.
    let (mut c1, mut c2) = (pool.acquire().await.unwrap(), pool.acquire().await.unwrap());
    let (a, b) = tokio::join!(
        meta_store::round_end(&mut c1, season, 3, base + 2, 0),
        meta_store::round_end(&mut c2, season, 3, base + 2, 0)
    );
    assert_eq!(a.unwrap(), b.unwrap());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM meta_round WHERE season = $1").bind(season).fetch_one(&pool).await.unwrap();
    assert_eq!(n, 3);
}

#[tokio::test]
async fn db_meta_map_hook_in_the_job_transaction() {
    let Some(pool) = test_pool().await else { return };
    let (season, base) = fresh_season();
    for (i, w) in script(9, 12, 3).into_iter().enumerate() {
        if let Some(w) = w {
            tide(&pool, base, i, w).await;
        }
    }
    let decided = |pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM meta_round WHERE season = $1").bind(season).fetch_one(&pool).await.unwrap()
    };
    // W821 runs the hook inside the step's transaction: a rollback leaves nothing behind.
    let mut c = pool.acquire().await.unwrap();
    let mut tx = sqlx::Connection::begin(&mut *c).await.unwrap();
    meta_store::meta_map_hook(&mut tx, season, base, 1, 0).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(decided(pool.clone()).await, 0);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM meta_season WHERE season = $1").bind(season).fetch_one(&pool).await.unwrap();
    assert_eq!(n, 0, "the season opened inside the rolled back step is gone too");
    // Committed: decided once; the step again (restart) changes nothing.
    let mut tx = sqlx::Connection::begin(&mut *c).await.unwrap();
    meta_store::meta_map_hook(&mut tx, season, base, 1, 0).await.unwrap();
    tx.commit().await.unwrap();
    meta_store::meta_map_hook(&mut c, season, base, 1, 0).await.unwrap();
    assert_eq!(decided(pool.clone()).await, 1);
    // A rule violation is an error of the step (InvalidArgument), not a panic.
    let e = meta_store::meta_map_hook(&mut c, season, base + 2, 3, 0).await.unwrap_err();
    assert!(matches!(e, sqlx::Error::InvalidArgument(_)), "{e:?}");
}

#[tokio::test]
async fn db_meta_final_hq_falls() {
    let Some(pool) = test_pool().await else { return };
    let (season, base) = fresh_season();
    let map = MetaMap::hai_shi_dao();
    // Rounds 1-4 without sector wins (nothing changes), then HSD holds only its HQ.
    for k in 1..=4 {
        meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, k, base + k - 1, 0).await.unwrap();
    }
    for (region, owner) in [("jian-da", "prf"), ("wei-gu-pass", "rb")] {
        sqlx::query("UPDATE meta_region SET owner = $3 WHERE season = $1 AND region = $2")
            .bind(season)
            .bind(region)
            .bind(owner)
            .execute(&pool)
            .await
            .unwrap();
    }
    // Final: PRF 12/24 first, RB 6/18, HSD 3/24 last -> PRF takes Xin Feng Tian.
    for (i, w) in script(3, 12, 6).into_iter().enumerate() {
        if let Some(w) = w {
            tide(&pool, base + 4, i, w).await;
        }
    }
    let r5 = meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 5, base + 4, 0).await.unwrap();
    let c = r5.change.unwrap();
    assert_eq!((map.regions[c.region].id.as_str(), c.to, c.hq), ("xin-feng-tian", PRF, true));
    let (winner, by, ended): (String, String, i16) =
        sqlx::query_as("SELECT winner, decided_by, ended_round FROM meta_season WHERE season = $1")
            .bind(season)
            .fetch_one(&pool)
            .await
            .unwrap();
    // PRF 5 (Ji Feng, Sha Wan, Lo Gui, Jian Da, Xin Feng Tian), RB 4, HSD 0.
    assert_eq!((winner.as_str(), by.as_str(), ended), ("prf", "regions", 5));
    // The season is over: no further round, the hook stays idempotent.
    assert_eq!(meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, 5, base + 4, 0).await.unwrap(), r5);
    let live = meta_store::live_round(&pool, (base + 4, 3), 0, Some(season)).await.unwrap();
    assert_eq!(live, None, "an ended season has no live round");
}

/// A whole season in time lapse against the test database: 5 rounds x 8
/// turns, the hook at every round end, the export after every turn.
#[tokio::test]
async fn db_meta_season_time_lapse() {
    let Some(pool) = test_pool().await else { return };
    let (season, base) = fresh_season();
    let tag = fresh() % 100_000;
    let out = std::env::temp_dir().join(format!("w822-lapse-{tag}"));
    let c = PublicConfig { out_dir: out.clone(), leaderboard_size: 10, battles: 20, ..cfg() };
    let map = MetaMap::hai_shi_dao();
    meta_store::open_season(&mut *pool.acquire().await.unwrap(), season, base).await.unwrap();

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
    // Sector wins per round: the mockup season, the final played out to the end.
    let plan = [(9, 12, 3), (11, 7, 6), (9, 7, 8), (10, 5, 9), (10, 5, 9)];
    let want = [
        ("tisho-rin", Some(RB), PRF),
        ("zhong-huan-plains", None, HSD),
        ("ji-feng-basin", Some(PRF), RB),
        ("tisho-rin", Some(PRF), RB),
        ("sha-wan-hills", Some(PRF), RB),
    ];
    let mut names = Placeholders::new(&[9u8; 32], "lapse");
    let sdir = seasons_dir(&c).join(season.to_string());
    let mut archives: Vec<Vec<u8>> = Vec::new();
    for (k, &(h, p, b)) in plan.iter().enumerate() {
        let round = k as i16 + 1;
        let cr = base + k as i16;
        let wins = script(h, p, b);
        for t in 1..=8i16 {
            for i in ((t - 1) * 3) as usize..(t * 3) as usize {
                if let Some(w) = wins[i] {
                    tide(&pool, cr, i, w).await;
                }
            }
            // A battle per pilot and turn 3 (with a VT), so boards and the VT mix have data.
            if t == 3 {
                for (who, side, vt) in &pilots {
                    result(&pool, *who, cr, t, 1, side, [10, 20, 2, 300 + i64::from(round), 1, 1, 1, 0, 0, 0], 0, false).await;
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
            if t < 8 {
                // The export during turn t + 1 shows the round after t turns.
                let now = Utc::now();
                let st = export(&pool, &c, &mut names, now, (cr, t + 1), Some(season)).await.unwrap();
                assert_eq!(st.seasons, 1);
                let doc: Value = serde_json::from_slice(&std::fs::read(sdir.join("season.json")).unwrap()).unwrap();
                let live = &doc["live"];
                assert_eq!((live["round"].as_i64(), live["after_turn"].as_i64()), (Some(round.into()), Some(t.into())));
                let upto = (t * 3) as usize;
                for (s, name) in SIDES.iter().enumerate() {
                    let won = wins[..upto].iter().filter(|w| **w == Some(s)).count() as i64;
                    assert_eq!(live["quotas"][name]["won"].as_i64(), Some(won), "round {round} turn {t} {name}");
                    assert_eq!(live["quotas"][name]["possible"].as_i64(), Some(possible(s, t).into()));
                }
                assert_eq!(live["final"].as_bool(), Some(round == 5));
                assert_eq!(live["options"].as_array().unwrap().len(), if round == 5 { 6 } else { 0 });
            }
        }
        // Sunday -> Monday: the turn-change job calls the hook, then the next export runs.
        let r = meta_store::round_end(&mut *pool.acquire().await.unwrap(), season, round, cr, c.map_base).await.unwrap();
        let ch = r.change.unwrap();
        assert_eq!((map.regions[ch.region].id.as_str(), ch.from, ch.to), want[k], "round {round}");
        let st = export(&pool, &c, &mut names, Utc::now(), (cr + 1, 1), Some(season)).await.unwrap();
        assert_eq!(st.archives_written, 1, "round {round}: exactly its archive");
        let path = sdir.join(round_file_name(round));
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() < MAX_BYTES, "round {round}: {} bytes", bytes.len());
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        assert_keys(&doc);
        assert_eq!((doc["schema"].as_u64(), doc["kind"].as_str(), doc["round"].as_i64()), (Some(2), Some("round"), Some(round.into())));
        assert_eq!(doc["quotas"]["hsd"]["won"].as_i64(), Some(h as i64));
        let tw: i64 = doc["turns"].as_array().unwrap().iter().map(|t| t["sector_wins"]["rb"].as_i64().unwrap()).sum();
        assert_eq!(tw, b as i64);
        assert_eq!(doc["owners_after"][want[k].0], SIDES[want[k].2]);
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains(&ace) && !text.contains(&banned), "round {round}: names");
        assert_no_ids(&text, &pilots.iter().flat_map(|(w, _, _)| [w.0, w.1]).collect::<Vec<_>>());
        archives.push(bytes);
        // Immutable: the round's data changes, the archive does not.
        tide(&pool, cr, 23, HSD).await;
        let st = export(&pool, &c, &mut names, Utc::now(), (cr + 1, 1), Some(season)).await.unwrap();
        assert_eq!(st.archives_written, 0);
        for (i, a) in archives.iter().enumerate() {
            assert_eq!(&std::fs::read(sdir.join(round_file_name(i as i16 + 1))).unwrap(), a, "archive {} changed", i + 1);
        }
        let doc: Value = serde_json::from_slice(&std::fs::read(sdir.join("season.json")).unwrap()).unwrap();
        assert_keys(&doc);
        assert_eq!(doc["rounds"].as_array().unwrap().len(), k + 1);
        if round < 5 {
            // The next round runs, nothing counted yet.
            assert_eq!((doc["live"]["round"].as_i64(), doc["live"]["after_turn"].as_i64()), (Some(i64::from(round) + 1), Some(0)));
            assert_eq!(doc["season"]["status"], "running");
        }
    }
    // Season end after round 5: RB 5 regions, HSD 4, PRF 1.
    let season_file = sdir.join("season.json");
    let bytes = std::fs::read(&season_file).unwrap();
    assert!(bytes.len() < MAX_BYTES);
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["season"]["status"], "ended");
    assert_eq!(doc["live"], Value::Null);
    assert_eq!(doc["result"]["winner"], "rb");
    assert_eq!(doc["result"]["decided_by"], "regions");
    assert_eq!(doc["result"]["regions"], serde_json::json!({"hsd": 4, "prf": 1, "rb": 5}));
    assert_eq!(doc["result"]["hq_fallen"], Value::Null);
    assert_eq!(doc["chronicle"].as_array().unwrap().len(), 6);
    let board = doc["leaderboards"]["overall"].as_array().unwrap();
    assert_eq!(board.len(), 4, "the banned pilot is left out: {board:?}");
    assert_eq!(board[0]["sorties"], 5);
    assert_eq!(doc["totals"]["battles"], 20);
    assert_eq!(doc["vt_mix"]["hsd"][0]["battles"], 5);
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.contains(&ace) && !text.contains(&banned));
    let (winner, ended): (String, i16) = sqlx::query_as("SELECT winner, ended_round FROM meta_season WHERE season = $1")
        .bind(season)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((winner.as_str(), ended), ("rb", 5));
    // The ended season no longer changes.
    export(&pool, &c, &mut names, Utc::now() + Duration::hours(1), (base + 6, 2), Some(season)).await.unwrap();
    assert_eq!(std::fs::read(&season_file).unwrap(), bytes);
    let idx: Value = serde_json::from_slice(&std::fs::read(seasons_dir(&c).join("index.json")).unwrap()).unwrap();
    assert_keys(&idx);
    assert_eq!(idx["seasons"][0]["status"], "ended");
    assert_eq!(idx["seasons"][0]["winner"], "rb");
    assert_eq!(idx["seasons"][0]["path"], format!("seasons/{season}/season.json"));
    std::fs::remove_dir_all(&out).unwrap();
}
