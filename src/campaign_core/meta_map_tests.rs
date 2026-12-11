// SPDX-License-Identifier: AGPL-3.0-only
//! W822 (K20): table cases of the meta map rules (`meta_map.rs`, open war).
//!
//! - The take rule cases were printed by the tool's own `take_open`
//!   (`orchestra/kampagne/werkzeuge/meta_karte_sim.py`) for the same owners
//!   and placements; owners as one letter per region in the tool's ORDER.
//! - The war cases replay the tool's `war_open(START_333, strength,
//!   random.Random(7))`, 4000 wars each (as `python meta_karte_sim.py open`),
//!   with a port of CPython's Mersenne Twister: every turn sees exactly the
//!   numbers of the tool. Expected values from the tool:
//!
//! ```python
//! rng = random.Random(7)
//! res = [war_open(START_333, st, rng) for _ in range(4000)]
//! ```

use super::meta_map::*;

const HSD: usize = 0;
const PRF: usize = 1;
const RB: usize = 2;

fn map() -> &'static MetaMap {
    MetaMap::hai_shi_dao()
}

fn r(id: &str) -> usize {
    map().index(id).unwrap_or_else(|| panic!("region {id}"))
}

/// The tool's region codes in its ORDER (= the map order).
const TOOL: [&str; 11] = ["WEST", "CIND", "IRON", "ASHF", "NARR", "VALE", "HOCH", "NGTE", "KEST", "SALT", "OSTF"];

fn tool(code: &str) -> usize {
    TOOL.iter().position(|c| *c == code).unwrap_or_else(|| panic!("code {code}"))
}

/// One letter per region in map order (H, P, R, N), like the tool's ORDER.
fn letters(owners: &[Owner]) -> String {
    owners.iter().map(|o| match o { Some(0) => 'H', Some(1) => 'P', Some(2) => 'R', _ => 'N' }).collect()
}

fn owners(s: &str) -> Vec<Owner> {
    s.chars().map(|c| match c { 'H' => Some(HSD), 'P' => Some(PRF), 'R' => Some(RB), _ => None }).collect()
}

fn sides(s: &str) -> Vec<usize> {
    s.split_whitespace().map(|x| SIDES.iter().position(|y| *y == x).unwrap()).collect()
}

fn score(turn: i16, won: [i16; 3], points: [i64; 3]) -> TurnScore {
    TurnScore::new(turn, won, points).unwrap()
}

// ---- Map data ---------------------------------------------------------------
// ---- Map data ---------------------------------------------------------------

#[test]
fn meta_map_hai_shi_dao_data() {
    let m = map();
    assert_eq!(m.regions.len(), 11);
    let start = m.start_owners();
    // Start 3/3/3 plus 2 neutral; Com D'Ang belongs to RB (lore, M09).
    assert_eq!([count(&start, Some(HSD)), count(&start, Some(PRF)), count(&start, Some(RB)), count(&start, None)], [3, 3, 3, 2]);
    assert_eq!(start[r("com-dang")], Some(RB));
    assert_eq!(m.hq_of(HSD), r("xin-feng-tian"));
    assert_eq!(m.hq_of(PRF), r("lo-gui"));
    assert_eq!(m.hq_of(RB), r("er-ting-highlands"));
    // The tool's order (WEST CIND IRON ASHF NARR VALE HOCH NGTE KEST SALT OSTF) is the tie order.
    assert_eq!(letters(&start), "HHHRNNRRPPP");
    // Neighbourhoods of the tool (ADJ), e.g. NARR and KEST with six neighbours.
    assert_eq!(m.regions[r("zhong-huan-plains")].neighbours.len(), 6);
    assert_eq!(m.regions[r("ji-feng-basin")].neighbours.len(), 6);
    assert_eq!(m.regions[r("xin-feng-tian")].neighbours.len(), 2);
    let edges: usize = m.regions.iter().map(|g| g.neighbours.len()).sum();
    assert_eq!(edges, 2 * 21);
    for g in &m.regions {
        assert!(!g.lore.is_empty() && !g.missions.is_empty(), "{}", g.id);
    }
}

#[test]
fn meta_map_parse_refuses_bad_maps() {
    let ok = include_str!("meta_hai_shi_dao.json");
    assert!(MetaMap::parse(ok).is_ok());
    // Not symmetric.
    let bad = ok.replacen(r#""neighbours": ["wei-gu-pass", "jian-da"]"#, r#""neighbours": ["wei-gu-pass", "jian-da", "lo-gui"]"#, 1);
    assert!(MetaMap::parse(&bad).unwrap_err().contains("not symmetric"));
    // Unknown region, unknown side, HQ not owned by its side.
    let bad = ok.replacen(r#"["wei-gu-pass", "jian-da"]"#, r#"["wei-gu-pass", "atlantis"]"#, 1);
    assert!(MetaMap::parse(&bad).unwrap_err().contains("unknown region"));
    let bad = ok.replacen(r#""hq": "hsd", "start": "hsd""#, r#""hq": "hsd", "start": "jar""#, 1);
    assert!(MetaMap::parse(&bad).unwrap_err().contains("unknown side"));
    let bad = ok.replacen(r#""hq": "hsd", "start": "hsd""#, r#""hq": "hsd", "start": "prf""#, 1);
    assert!(MetaMap::parse(&bad).unwrap_err().contains("must start with its side"));
    let bad = ok.replacen(r#""hq": "prf", "start": "prf""#, r#""hq": null, "start": "prf""#, 1);
    assert!(MetaMap::parse(&bad).unwrap_err().contains("exactly one HQ"));
}

#[test]
fn meta_map_region_order_is_the_tools_order() {
    let ids: Vec<&str> = map().regions.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(
        ids,
        ["xin-feng-tian", "jian-da", "wei-gu-pass", "com-dang", "zhong-huan-plains", "hong-shan", "er-ting-highlands",
         "tisho-rin", "ji-feng-basin", "sha-wan-hills", "lo-gui"]
    );
    assert_eq!(tool("OSTF"), r("lo-gui"));
}

// ---- Quotas and placement of a turn ---------------------------------------------------

#[test]
fn meta_map_turn_score_rb_only_from_turn_3() {
    assert_eq!([possible_in_turn(HSD, 1), possible_in_turn(PRF, 2), possible_in_turn(RB, 2)], [3, 3, 0]);
    assert_eq!([possible_in_turn(RB, 3), possible_in_turn(RB, 8)], [3, 3]);
    // RB cannot win a sector in turns 1 and 2; its points do not count there.
    assert!(TurnScore::new(2, [1, 1, 1], [0; 3]).is_err());
    assert!(TurnScore::new(3, [4, 0, 0], [0; 3]).is_err());
    let s = score(1, [2, 1, 0], [50, 40, 99]);
    assert_eq!(s.points, [50, 40, 0]);
    assert_eq!(s.quotas[RB], Quota { won: 0, possible: 0 });
    // Before turn 3 only HSD and PRF are compared.
    assert_eq!(rank_turn(&s, [true; 3]), [HSD, PRF]);
    assert_eq!(rank_turn(&score(3, [0, 1, 2], [0; 3]), [true; 3]), [RB, PRF, HSD]);
}

#[test]
fn meta_map_equal_quotas_war_points_then_order_of_the_sides() {
    // 1/1/1: the war points of the turn decide.
    assert_eq!(rank_turn(&score(4, [1, 1, 1], [10, 30, 20]), [true; 3]), [PRF, RB, HSD]);
    // Quota first: 2 sectors beat more points.
    assert_eq!(rank_turn(&score(4, [2, 1, 0], [10, 300, 20]), [true; 3]), [HSD, PRF, RB]);
    // Everything equal: the order of the sides (stable, like the tool).
    assert_eq!(rank_turn(&score(4, [1, 1, 1], [5, 5, 5]), [true; 3]), [HSD, PRF, RB]);
    assert_eq!(rank_turn(&score(4, [0, 1, 1], [0, 7, 7]), [true; 3]), [PRF, RB, HSD]);
}

#[test]
fn meta_map_sides_out_of_the_war_are_not_compared() {
    let s = score(5, [0, 3, 0], [0, 90, 0]);
    assert_eq!(rank_turn(&s, [true, false, true]), [HSD, RB]);
    assert_eq!(rank_turn(&s, [false, true, false]), [PRF]);
    // RB alone before turn 3: nobody is compared.
    assert!(rank_turn(&score(1, [0, 0, 0], [0; 3]), [false, false, true]).is_empty());
}

// ---- The take rule (tool: take_open) ------------------------------------------------------

/// (owners, placement, region the tool's `take_open` returns).
const TAKE_CASES: &[(&str, &str, Option<&str>)] = &[
    ("HHHRNNRRPPP", "hsd prf rb", Some("ASHF")),
    ("HHHRNNRRPPP", "prf hsd rb", Some("NGTE")),
    ("HHHRNNRRPPP", "rb prf hsd", Some("IRON")),
    ("HHHRNNRRPPP", "hsd rb prf", Some("NARR")),
    ("HHHRNNRRPPP", "prf rb hsd", Some("NARR")),
    ("HHHRNNRRPPP", "rb hsd prf", Some("KEST")),
    ("HHHRRRRRPPP", "prf rb hsd", Some("NARR")),
    ("HPRRNNRRPPP", "prf rb hsd", Some("WEST")),
    ("HPRRNNRRPPP", "rb prf hsd", Some("WEST")),
    ("HPRRNNRRPPP", "prf hsd rb", Some("NGTE")),
    ("HRRRNNRRPPP", "prf rb hsd", Some("NARR")),
    ("HRRRNNRRPPP", "rb prf hsd", Some("WEST")),
    ("HHHHHHPPPPP", "hsd prf", Some("KEST")),
    ("HHHHHHPPPPP", "prf hsd", Some("ASHF")),
    ("HHHHNNRRHHH", "hsd rb", Some("NGTE")),
    ("HHHHNNHHHHH", "hsd", Some("NARR")),
    ("HHHHHHHHHHH", "hsd", None),
    ("PPPPPPRRPPP", "rb prf", Some("KEST")),
    ("PPPPPPRPPPP", "prf rb", Some("HOCH")),
    ("HHHRNNRRPPP", "", None),
    ("HHHPHHPPPPP", "hsd prf", Some("ASHF")),
    ("HHHHHHPHHHP", "hsd prf", Some("HOCH")),
    ("HHHHHHHHHHP", "hsd prf", Some("OSTF")),
    ("HHHHHHHHHHP", "prf hsd", Some("NGTE")),
];

#[test]
fn meta_map_take_open_matches_the_tool() {
    for &(o, rank, want) in TAKE_CASES {
        let ow = owners(o);
        let got = take_open(map(), &ow, &sides(rank));
        assert_eq!(got.map(|c| TOOL[c.region]), want, "{o} {rank}");
        if let Some(c) = got {
            assert_eq!(c.from, ow[c.region], "{o} {rank}");
            assert_eq!(c.to, sides(rank)[0]);
            // hq = the region is the HQ of the side that held it.
            assert_eq!(c.hq, map().regions[c.region].hq.is_some() && map().regions[c.region].hq == c.from, "{o} {rank}");
        }
    }
}

#[test]
fn meta_map_hq_falls_only_when_nothing_else_is_left() {
    // HSD holds only its HQ, is last, PRF borders it via Jian Da: the HQ falls, HSD is out.
    let o = owners("HPRRNNRRPPP");
    let out = apply_rank(map(), &o, vec![PRF, RB, HSD]);
    assert_eq!(out.change, Some(Change { region: r("xin-feng-tian"), from: Some(HSD), to: PRF, hq: true }));
    assert_eq!(out.out, Some(HSD));
    assert_eq!(out.war_won, None);
    // Not last: no HQ falls.
    let out = apply_rank(map(), &o, vec![PRF, HSD, RB]);
    assert!(!out.change.unwrap().hq);
    assert_eq!(out.out, None);
    // Last, but the winner does not border the HQ: PRF takes a neutral region instead.
    let o = owners("HRRRNNRRPPP");
    let out = apply_rank(map(), &o, vec![PRF, RB, HSD]);
    assert_eq!(out.change.map(|c| (c.region, c.from, c.hq)), Some((r("zhong-huan-plains"), None, false)));
    // More than the HQ left: never the HQ, even when it borders the winner.
    let o = owners("HHRRNNRRPPP");
    let out = apply_rank(map(), &o, vec![RB, PRF, HSD]);
    assert_eq!(out.change.map(|c| c.region), Some(r("jian-da")));
}

#[test]
fn meta_map_two_sides_one_side_and_the_end_of_the_war() {
    // RB is out: HSD against PRF only.
    let o = owners("HHHHHHPPPPP");
    assert_eq!(apply_rank(map(), &o, vec![HSD, PRF]).change.map(|c| c.region), Some(r("ji-feng-basin")));
    // A captured HQ is an ordinary region for its holder.
    let o = owners("HHHHHHPHHHP");
    let out = apply_rank(map(), &o, vec![HSD, PRF]);
    assert_eq!(out.change, Some(Change { region: r("er-ting-highlands"), from: Some(PRF), to: HSD, hq: false }));
    // PRF holds only its HQ: it falls and HSD holds all 11 regions -> the war is won.
    let o = owners("HHHHHHHHHHP");
    let out = apply_rank(map(), &o, vec![HSD, PRF]);
    assert_eq!(out.change.map(|c| (c.region, c.hq)), Some((r("lo-gui"), true)));
    assert_eq!((out.out, out.war_won), (Some(PRF), Some(HSD)));
    assert_eq!(letters(&out.owners_after), "HHHHHHHHHHH");
    // One side left: it takes adjacent neutral regions, nothing else.
    let o = owners("HHHHNNHHHHH");
    let out = apply_rank(map(), &o, vec![HSD]);
    assert_eq!(out.change.map(|c| (c.region, c.from)), Some((r("zhong-huan-plains"), None)));
    assert_eq!(out.war_won, None);
    let o = owners("HHHHHNHHHHH");
    let out = apply_rank(map(), &o, vec![HSD]);
    assert_eq!(out.war_won, Some(HSD));
    assert_eq!(apply_rank(map(), &owners("HHHHHHHHHHH"), vec![HSD]).change, None);
    assert_eq!(apply_rank(map(), &owners("HHHRNNRRPPP"), vec![]).change, None);
}

#[test]
fn meta_map_a_turn_without_sector_wins_changes_nothing() {
    let start = map().start_owners();
    let out = play_turn(map(), &start, [true; 3], &score(4, [0, 0, 0], [12, 0, 3]));
    assert_eq!(out.rank, [HSD, RB, PRF]);
    assert_eq!(out.change, None);
    assert_eq!(out.owners_after, start);
    // One sector is enough.
    let out = play_turn(map(), &start, [true; 3], &score(4, [0, 0, 1], [0, 0, 1]));
    assert_eq!(out.change.map(|c| (c.region, c.to)), Some((r("ji-feng-basin"), RB)));
    // Turn 1: RB is not compared, PRF (first) takes from HSD (last); no border -> neutral.
    let out = play_turn(map(), &start, [true; 3], &score(1, [1, 2, 0], [0; 3]));
    assert_eq!(out.rank, [PRF, HSD]);
    assert_eq!(out.change.map(|c| (c.region, c.from)), Some((r("zhong-huan-plains"), None)));
}

#[test]
fn meta_map_turn_options_cover_every_placement() {
    let start = map().start_owners();
    let all = turn_options(map(), &start, &[HSD, PRF, RB]);
    assert_eq!(all.len(), 6);
    for (p, c) in &all {
        assert_eq!(*c, take_open(map(), &start, p));
    }
    assert_eq!(turn_options(map(), &start, &[PRF, HSD]).iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(), [vec![HSD, PRF], vec![PRF, HSD]]);
    assert_eq!(turn_options(map(), &start, &[RB]).len(), 1);
    assert!(turn_options(map(), &start, &[]).is_empty());
}

#[test]
fn meta_map_next_turn() {
    assert_eq!(next_turn(3, 7), (3, 8));
    assert_eq!(next_turn(3, 8), (4, 1));
}

// ---- The tool, war for war ------------------------------------------------------------------
// ---- The tool, season for season ---------------------------------------------------

/// CPython's `random.Random` (MT19937, `init_by_array`, 53-bit `random()`).
struct PyRandom {
    mt: [u32; 624],
    idx: usize,
}

impl PyRandom {
    fn new(seed: u32) -> Self {
        let mut r = Self { mt: [0; 624], idx: 624 };
        r.mt[0] = 19_650_218;
        for i in 1..624 {
            r.mt[i] = 1_812_433_253u32.wrapping_mul(r.mt[i - 1] ^ (r.mt[i - 1] >> 30)).wrapping_add(i as u32);
        }
        let key = [seed];
        let (mut i, mut j) = (1usize, 0usize);
        for _ in 0..624.max(key.len()) {
            r.mt[i] = (r.mt[i] ^ (r.mt[i - 1] ^ (r.mt[i - 1] >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                r.mt[0] = r.mt[623];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..623 {
            r.mt[i] = (r.mt[i] ^ (r.mt[i - 1] ^ (r.mt[i - 1] >> 30)).wrapping_mul(1_566_083_941)).wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                r.mt[0] = r.mt[623];
                i = 1;
            }
        }
        r.mt[0] = 0x8000_0000;
        r
    }

    fn next_u32(&mut self) -> u32 {
        if self.idx >= 624 {
            for k in 0..624 {
                let y = (self.mt[k] & 0x8000_0000) | (self.mt[(k + 1) % 624] & 0x7fff_ffff);
                self.mt[k] = self.mt[(k + 397) % 624] ^ (y >> 1) ^ if y & 1 == 1 { 0x9908_b0df } else { 0 };
            }
            self.idx = 0;
        }
        let mut y = self.mt[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    fn random(&mut self) -> f64 {
        let a = f64::from(self.next_u32() >> 5);
        let b = f64::from(self.next_u32() >> 6);
        (a * 67_108_864.0 + b) * (1.0 / 9_007_199_254_740_992.0)
    }

    fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.random()
    }
}


struct WarSim {
    /// Turns until one side holds everything, per war.
    turns: Vec<u32>,
    wins: [u32; 3],
    hq_falls: u32,
    /// The tool's rolling hash over "turn,region,FT;..." + winner + "|" of every war.
    hash: u64,
    histories: Vec<String>,
}

/// `war_open(START_333, strength, random.Random(7))`, 4000 times.
fn simulate_open(strength: [f64; 3]) -> WarSim {
    let m = map();
    let mut rng = PyRandom::new(7);
    let mut res = WarSim { turns: Vec::new(), wins: [0; 3], hq_falls: 0, hash: 0, histories: Vec::new() };
    let letter = |o: Owner| match o { Some(0) => 'H', Some(1) => 'P', Some(2) => 'R', _ => 'N' };
    for _ in 0..4000 {
        let mut o = m.start_owners();
        let mut alive = [true; 3];
        let mut hist = String::new();
        let mut winner = None;
        for n in 1..=2000u32 {
            // The tool draws one number per side still in the war, in the order of the sides.
            let mut q = [f64::NEG_INFINITY; 3];
            for s in 0..3 {
                if alive[s] {
                    q[s] = strength[s] * rng.uniform(0.7, 1.3);
                }
            }
            let compared: Vec<usize> = (0..3).filter(|&s| alive[s]).collect();
            let rank = rank_by(&compared, &q, |a, b| a.partial_cmp(b).unwrap());
            let out = apply_rank(m, &o, rank);
            if let Some(c) = out.change {
                hist.push_str(&format!("{n},{},{}{};", c.region, letter(c.from), letter(Some(c.to))));
                res.hq_falls += u32::from(c.hq);
            }
            if let Some(s) = out.out {
                alive[s] = false;
            }
            o = out.owners_after;
            if let Some(w) = out.war_won {
                res.turns.push(n);
                res.wins[w] += 1;
                winner = Some(w);
                break;
            }
        }
        let w = winner.expect("every war of the tool ends");
        hist.push(letter(Some(w)));
        hist.push('|');
        for b in hist.bytes() {
            res.hash = res.hash.wrapping_mul(31).wrapping_add(u64::from(b));
        }
        res.histories.push(hist);
    }
    res
}

fn median_p90(t: &[u32]) -> (u32, u32) {
    let mut t = t.to_vec();
    t.sort_unstable();
    ((t[t.len() / 2 - 1] + t[t.len() / 2]) / 2, t[9 * t.len() / 10])
}

#[test]
fn meta_map_python_random_matches_cpython() {
    // random.Random(5).random() in CPython 3.
    let mut r = PyRandom::new(5);
    assert_eq!(r.random(), 0.6229016948897019);
    assert_eq!(r.random(), 0.7417869892607294);
}

#[test]
fn meta_map_tool_open_war_equal_strength() {
    // Tool: "offener Krieg, gleich stark: Turns Median 35, 90 % 77; Sieger hsd 39 %, prf 33 %, rb 29 %".
    let s = simulate_open([1.0, 1.0, 1.0]);
    assert_eq!(median_p90(&s.turns), (35, 77));
    assert_eq!(s.turns.iter().sum::<u32>(), 165_614);
    assert_eq!(s.wins, [1_543, 1_307, 1_150]);
    // Two HQs fall in every war.
    assert_eq!(s.hq_falls, 8_000);
    assert_eq!(
        s.histories[2],
        "1,2,HR;2,1,HR;3,1,RH;4,4,NP;5,3,RP;6,1,HP;7,1,PH;8,2,RH;9,7,RP;10,6,RP;11,2,HP;12,2,PH;13,4,PH;14,3,PH;\
         15,3,HP;16,3,PH;17,8,PH;18,6,PH;19,7,PH;20,8,HP;21,8,PH;22,9,PH;23,10,PH;24,5,NH;H|"
    );
    assert_eq!(s.hash, 10_448_997_886_242_648_252);
}

#[test]
fn meta_map_tool_open_war_skewed_strength() {
    // Tool: "offener Krieg, HSD +12 %, RB -10 %: Turns Median 15, 90 % 29; Sieger hsd 98 %".
    let s = simulate_open([1.12, 1.0, 0.9]);
    assert_eq!(median_p90(&s.turns), (15, 29));
    assert_eq!(s.turns.iter().sum::<u32>(), 71_464);
    assert_eq!(s.wins, [3_926, 73, 1]);
    assert_eq!(s.hq_falls, 8_000);
    assert_eq!(s.histories[1], "1,7,RP;2,3,RH;3,3,HP;4,4,NH;5,3,PH;6,6,RH;7,8,PH;8,7,PH;9,9,PH;10,10,PH;11,5,NH;H|");
    assert_eq!(
        s.histories[2],
        "1,7,RP;2,8,PR;3,3,RH;4,7,PR;5,8,RH;6,9,PH;7,7,RH;8,10,PH;9,6,RH;10,4,NH;11,5,NH;H|"
    );
    assert_eq!(s.hash, 18_430_307_574_543_540_687);
}
