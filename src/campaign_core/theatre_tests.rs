// SPDX-License-Identifier: AGPL-3.0-only
//! W880 addendum 5: theatre map from the game's allocation tables. Only
//! synthetic tables here (the game's tables never enter the repository).

use super::public::{Placeholders, build};
use super::public_tests::{cfg, snapshot_with_turns};
use super::theatre::*;
use std::sync::Arc;

const HSD: usize = 0;
const PRF: usize = 1;
const RB: usize = 2;

/// A synthetic block: HSD picks 0, 1, 2, ...; PRF 99, 98, ...; RB 40, 41, ...;
/// swaps from `swaps` (HSD %, PRF %, a, b), the rest of the swap area points
/// at field 102 with percentages no side reaches (255).
fn block(swaps: &[[u8; 4]]) -> Vec<u8> {
    let mut b = vec![0u8; BLOCK_LEN];
    for i in 0..PRIO_LEN {
        b[i] = i as u8;
        b[100 + i] = (99 - i) as u8;
        b[200 + i] = ((40 + i) % PRIO_LEN) as u8;
    }
    for i in 0..SWAPS {
        let w = swaps.get(i).copied().unwrap_or([255, 255, 102, 102]);
        b[0x130 + 4 * i..0x130 + 4 * i + 4].copy_from_slice(&w);
    }
    b
}

fn tables(swaps: &[[u8; 4]]) -> Tables {
    Tables::parse(&block(swaps)).unwrap()
}

fn count(own: &[Option<usize>], side: usize) -> usize {
    own.iter().filter(|&&o| o == Some(side)).count()
}

#[test]
fn theatre_block_checks() {
    let b = block(&[]);
    assert!(Tables::parse(&b[..BLOCK_LEN - 1]).is_err());
    let mut big = b.clone();
    big.push(0);
    assert!(Tables::parse(&big).is_err());
    let mut bad = b.clone();
    bad[150] = CELLS as u8; // a priority entry outside the map
    assert!(Tables::parse(&bad).is_err());
    let mut bad = b.clone();
    bad[0x130 + 2] = 200; // a swap field outside the map
    assert!(Tables::parse(&bad).is_err());
    // A synthetic block is not the game's: refused by the SHA-256 check.
    assert!(Tables::from_game_block(&b).unwrap_err().contains("SHA-256"));
    // No table contents in debug output.
    assert_eq!(format!("{:?}", tables(&[])), "Tables { .. }");
}

#[test]
fn theatre_file_missing_or_wrong_is_no_crash() {
    let dir = std::env::temp_dir().join(format!("w880-theatre-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("missing.bin");
    assert!(Tables::load(&missing).is_err());
    assert!(load_for_export(&missing).is_none());
    let wrong = dir.join("wrong.bin");
    std::fs::write(&wrong, block(&[])).unwrap();
    assert!(Tables::load(&wrong).unwrap_err().contains("SHA-256"));
    std::fs::write(&wrong, [1u8; 10]).unwrap();
    assert!(Tables::load(&wrong).unwrap_err().contains("expected"));
    assert!(load_for_export(&wrong).is_none());
    // Addendum 8: not a regular file (a directory here; a FIFO or device the
    // same way) is refused before it is opened.
    assert!(Tables::load(&dir).unwrap_err().contains("not a regular file"));
    #[cfg(unix)]
    {
        let link = dir.join("link.bin");
        std::os::unix::fs::symlink(&wrong, &link).unwrap();
        assert!(Tables::load(&link).unwrap_err().contains("not a regular file"));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn theatre_turns_picks_swaps_proxy_and_bases() {
    let t = tables(&[[2, 1, 0, 99]]);
    // Turn 1: HSD 2 %, PRF 1 %, RB not in the war. HSD 0, PRF 99, HSD 1; swap (2, 1): 0 <-> 99.
    let own = owners(&t, [2, 1, 0], [true, true, false]);
    assert_eq!((own[0], own[99], own[1]), (Some(PRF), Some(HSD), Some(HSD)));
    // RB stand-in: field 8 shows field 2 (free); the bases of the sides in the war.
    assert_eq!((own[RB_PROXY.0], own[BASES[HSD]], own[BASES[PRF]]), (None, Some(HSD), Some(PRF)));
    assert_eq!((count(&own, HSD), count(&own, PRF), count(&own, RB)), (3, 2, 0));
    // The same without the swap pair: no swap.
    let own = owners(&t, [3, 1, 0], [true, true, false]);
    assert_eq!((own[0], own[1], own[2], own[99]), (Some(HSD), Some(HSD), Some(HSD), Some(PRF)));
    assert_eq!(own[RB_PROXY.0], Some(HSD), "field 8 shows field 2 before RB joins");
    // RB in the war: its base, no stand-in.
    let own = owners(&t, [1, 1, 1], [true, true, true]);
    assert_eq!((own[0], own[99], own[40], own[BASES[RB]]), (Some(HSD), Some(PRF), Some(RB), Some(RB)));
}

#[test]
fn theatre_taken_fields_are_skipped_and_lists_run_out() {
    // Counted without the two base fields 51 (HSD) and 63 (PRF), which every side in the war holds.
    let picked = |own: &[Option<usize>], side: usize| {
        (0..100).filter(|&i| i != BASES[HSD] && i != BASES[PRF] && own[i] == Some(side)).count()
    };
    // 50/50: HSD 0..49, PRF 99..50 - they meet in the middle without a double pick.
    let t = tables(&[]);
    let own = owners(&t, [50, 50, 0], [true, true, false]);
    assert!((0..50).all(|i| own[i] == Some(HSD)));
    assert!((50..100).all(|i| i == BASES[HSD] || own[i] == Some(PRF)));
    // 100 % each (clamped, the sum over 100 comes off HSD): HSD none, PRF 100.
    let own = owners(&t, [100, 100, 0], [true, true, false]);
    assert_eq!((picked(&own, HSD), picked(&own, PRF)), (0, 98));
    // HSD 70 and PRF 60: HSD gets 40 (sum 130 -> HSD - 30); PRF takes its 60.
    let own = owners(&t, [70, 60, 0], [true, true, false]);
    assert_eq!((picked(&own, HSD), picked(&own, PRF)), (40, 58));
    // Influence out of range and a side not in the war count as 0; PRF runs out of fields.
    let own = owners(&t, [-5, 300, 40], [true, true, false]);
    assert_eq!((picked(&own, HSD), picked(&own, PRF), count(&own, RB)), (0, 98, 0));
}

#[test]
fn theatre_in_the_public_document() {
    let snap = snapshot_with_turns();
    let mut c = cfg();
    // Without the tables: null (the web page and launcher fall back).
    let doc = build(&c, &snap, &mut Placeholders::new(&[1u8; 32], ""));
    assert!(doc["theatre"].is_null());
    assert!(doc["turns"].as_array().unwrap().iter().all(|t| t["theatre"].is_null()));
    c.theatre = Some(Arc::new(tables(&[])));
    let doc = build(&c, &snap, &mut Placeholders::new(&[1u8; 32], ""));
    let own = doc["theatre"]["owners"].as_array().unwrap();
    assert_eq!(own.len(), CELLS);
    // The fields follow the influence of the sides (one field per percent, plus the bases).
    let turn = doc["period"]["turn"].as_i64().unwrap() as i16;
    let inf: Vec<i64> = (0..3).map(|i| doc["sides"][i]["influence"].as_i64().unwrap()).collect();
    let want = owners(c.theatre.as_deref().unwrap(), [inf[0], inf[1], inf[2]], [true, true, turn >= 3]);
    let want: Vec<serde_json::Value> =
        want.iter().map(|o| o.map_or(serde_json::Value::Null, |s| ["hsd", "prf", "rb"][s].into())).collect();
    assert_eq!(own, &want);
    // Every turn entry has its own map from its influence; the running turn equals the document's.
    let turns = doc["turns"].as_array().unwrap();
    assert!(turns.iter().all(|t| t["theatre"]["owners"].as_array().unwrap().len() == CELLS));
    assert_eq!(turns.last().unwrap()["theatre"], doc["theatre"]);
    // Turn 1 (RB not in the war): no RB field.
    assert!(turns[0]["theatre"]["owners"].as_array().unwrap().iter().all(|o| o != "rb"));
}
