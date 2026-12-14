// SPDX-License-Identifier: AGPL-3.0-only
//! W822 (K20), W880: table cases of the meta map rules (`meta_map.rs`, open
//! war on a board of fields, rule b) and the operation names.
//!
//! - Region codes and the tie order are the tool's ORDER
//!   (`orchestra/kampagne/werkzeuge/meta_karte_hex_sim.py`); boards as 4
//!   digits per region (hsd prf rb neutral) and one owner letter per region.
//! - Cross-check against the tool: the trace of 16 campaigns through the
//!   server rules (`testdata/w880/hex_trace.json`, from the tool's `trace`)
//!   and the tool's war statistics (`war(..., mid=True)`, 3000 wars with
//!   `random.Random(13)`), replayed with a port of CPython's Mersenne Twister.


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


// ---- Fields: k, front, HQ, owner (W880) ----------------------------------------------------

fn q(won: i16, possible: i16) -> Quota {
    Quota::new(won, possible).unwrap()
}

#[test]
fn meta_map_k_steps_exactly_at_150_and_250_percent() {
    // Equal quotas: 1.
    assert_eq!(k_of(q(2, 3), q(2, 3)), 1);
    // 3/4 against 1/2: exactly 1.5 -> 2; 17/24 against 1/2: 1.4166... -> 1; 11/15 against 1/2: 1.466... -> 1.
    assert_eq!(k_of(q(9, 12), q(1, 2 * 3)), 3); // 0.75 / 0.1666 = 4.5
    assert_eq!(k_of(q(9, 12), q(6, 12)), 2);
    assert_eq!(k_of(q(17, 24), q(12, 24)), 1);
    assert_eq!(k_of(q(11, 15), q(6, 12)), 1);
    // 5/6 against 1/3: exactly 2.5 -> 3; 19/24 against 1/3: 2.375 -> 2; 20/24 against 8/24 (= 2.5) -> 3.
    assert_eq!(k_of(q(5, 6), q(1, 3)), 3);
    assert_eq!(k_of(q(19, 24), q(8, 24)), 2);
    assert_eq!(k_of(q(20, 24), q(8, 24)), 3);
    // Last place with quota 0: 3 (the ratio is unbounded); both 0: 1 (no change is due anyway).
    assert_eq!(k_of(q(1, 3), q(0, 3)), 3);
    assert_eq!(k_of(q(0, 3), q(0, 3)), 1);
    // A turn has 3 sectors: k takes all three values (1:1 -> 1, 2:1 -> 2, x:0 -> 3).
    let mut seen = std::collections::BTreeSet::new();
    for a in 0..=3 {
        for b in 0..=a {
            if a + b <= 3 {
                seen.insert(k_of(q(a, 3), q(b, 3)));
            }
        }
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(k_of(q(2, 3), q(1, 3)), 2);
    assert_eq!(k_of(q(1, 3), q(1, 3)), 1);
}

/// A board from 4 digits per region (hsd prf rb neutral) and one owner letter
/// per region, both in map order (the tool's trace format).
fn board(fields: &str, owners_s: &str) -> Board {
    let d: Vec<i16> = fields.bytes().map(|b| i16::from(b - b'0')).collect();
    assert_eq!(d.len(), 44);
    Board {
        fields: d.chunks(4).map(|c| Fields { sides: [c[0], c[1], c[2]], neutral: c[3] }).collect(),
        owners: owners(owners_s),
    }
}

fn digits(b: &Board) -> String {
    b.fields.iter().map(|f| format!("{}{}{}{}", f.sides[0], f.sides[1], f.sides[2], f.neutral)).collect()
}

#[test]
fn meta_map_start_board_three_fields_per_region() {
    let b = Board::start(map());
    assert_eq!(digits(&b), "30003000300000300003000300300030030003000300");
    assert_eq!(b.totals(), [9, 9, 9]);
    assert_eq!(b.alive(), [true; 3]);
    assert_eq!(b.holder(), None);
    assert_eq!(b, Board::from_owners(&map().start_owners()));
}

#[test]
fn meta_map_owner_most_fields_tie_keeps_the_old_owner() {
    let f = |h, p, r, n| Fields { sides: [h, p, r], neutral: n };
    assert_eq!(f(2, 1, 0, 0).owner(Some(PRF)), Some(HSD));
    assert_eq!(f(1, 1, 1, 0).owner(Some(PRF)), Some(PRF));
    assert_eq!(f(1, 1, 1, 0).owner(None), Some(HSD), "old owner not among the most: first of HSD, PRF, RB, neutral");
    assert_eq!(f(0, 1, 1, 1).owner(None), None);
    assert_eq!(f(0, 0, 1, 2).owner(Some(RB)), None);
}

#[test]
fn meta_map_front_takes_where_the_winner_stands_or_borders() {
    let m = map();
    // Start: HSD does not border PRF, so it takes neutral fields; NARR (Zhong Huan Plains) borders HSD twice.
    let mut b = Board::start(m);
    let mut t = Vec::new();
    assert_eq!(b.take(m, HSD, Some(PRF), 3, None, &mut t), 0);
    assert_eq!(b.take(m, HSD, None, 3, None, &mut t), 3);
    assert!(t.iter().all(|x| x.region == r("zhong-huan-plains") && x.from.is_none() && x.to == HSD));
    assert_eq!(b.owners[r("zhong-huan-plains")], Some(HSD));
    // A started region first: HSD has 1 field in NARR, so the next neutral field is NARR again, not VALE.
    let mut b = Board::start(m);
    let mut t = Vec::new();
    b.take(m, HSD, None, 1, None, &mut t);
    b.take(m, HSD, None, 1, None, &mut t);
    assert_eq!([t[0].region, t[1].region], [r("zhong-huan-plains"); 2]);
    // PRF against RB: NGTE (Tisho Rin) borders two PRF regions, ASHF one; RB's HQ is protected.
    let mut b = Board::start(m);
    let mut t = Vec::new();
    b.take(m, PRF, Some(RB), 1, None, &mut t);
    assert_eq!(t[0].region, r("tisho-rin"));
}

#[test]
fn meta_map_hq_fields_protected_while_the_side_has_other_fields() {
    let m = map();
    // RB: 1 field left in Com D'Ang (ASHF) besides its HQ (HOCH); HSD holds everything around.
    let mut b = board("30003000300020103000300000303000300030003000", "HHHHHHRHHHH");
    let mut t = Vec::new();
    // First the field outside the HQ, then the HQ (3 fields) once nothing else is left.
    assert_eq!(b.take(m, HSD, Some(RB), 3, None, &mut t), 3);
    assert_eq!(t[0].region, r("com-dang"));
    assert_eq!([t[1].region, t[2].region], [r("er-ting-highlands"); 2]);
    assert_eq!(b.total(RB), 1);
    let out = apply_rank(m, &b, vec![HSD, RB], 1);
    assert_eq!(out.out, vec![RB], "the last field falls: RB is out of the war");
    assert_eq!(out.decided, Some(HSD));
    assert!(!out.board_after.alive()[RB]);
}

#[test]
fn meta_map_fallback_neutral_then_place_2() {
    let m = map();
    // HSD first, PRF second, RB last. RB: its HQ plus 1 field in Lo Gui (OSTF), which HSD neither
    // stands in nor borders; no neutral field left.
    let b = board("30003000300030003000300000300300030003000210", "HHHHHHRPPPP");
    // RB's HQ is protected (RB has a field in OSTF), OSTF does not border HSD: place 2 (PRF) gives the fields.
    let out = apply_rank(m, &b, vec![HSD, PRF, RB], 3);
    assert_eq!(out.takes.len(), 3);
    assert!(out.takes.iter().all(|t| t.from == Some(PRF) && t.to == HSD), "{:?}", out.takes);
    // With only two compared sides there is no place 2: nothing to take.
    let out = apply_rank(m, &b, vec![HSD, RB], 3);
    assert!(out.takes.is_empty());
}

#[test]
fn meta_map_single_side_takes_one_neutral_field() {
    let m = map();
    let b = board("30003000300030000003000330003000300030003000", "HHHHNNHHHHH");
    let out = play_turn(m, &b, None, 5, &score(5, [3, 0, 0], [0; 3]), &[]);
    assert_eq!(out.rank, vec![HSD]);
    assert_eq!((out.k, out.takes.len()), (1, 1));
    assert_eq!(out.takes[0].from, None);
}

#[test]
fn meta_map_no_sector_won_no_change() {
    let m = map();
    let b = Board::start(m);
    let out = play_turn(m, &b, None, 4, &score(4, [0, 0, 0], [10, 0, 0]), &[]);
    assert_eq!((out.k, out.takes.len(), out.decided), (0, 0, None));
    assert_eq!(out.board_after, b);
}

/// A board where HSD needs one field: everything HSD but 1 PRF field in Lo Gui (PRF's HQ).
fn one_field_left() -> Board {
    board("30003000300030003000300030003000300030002100", "HHHHHHHHHHH")
}

#[test]
fn meta_map_rule_b_decided_in_any_turn_ends_with_the_round() {
    let m = map();
    for turn in 1..=8i16 {
        let b = one_field_left();
        let won = [1, 0, 0];
        let out = play_turn(m, &b, None, turn, &score(turn, won, [0; 3]), &[]);
        assert_eq!(out.decided, Some(HSD), "turn {turn}");
        assert_eq!(out.board_after.holder(), Some(HSD));
        assert!(!out.frozen);
        assert_eq!(out.ends_war, turn == 8, "decided in turn {turn}: the war ends with turn 8 only");
        // Frozen afterwards: the following turns of the round move nothing, the last one ends the war.
        let mut board = out.board_after.clone();
        for later in turn + 1..=8 {
            let o = play_turn(m, &board, Some(HSD), later, &score(later, [0, 3, 0], [0; 3]), &[]);
            assert!(o.frozen && o.takes.is_empty() && o.k == 0 && o.decided.is_none(), "turn {later}");
            assert_eq!(o.ends_war, later == 8);
            board = o.board_after;
        }
    }
}

#[test]
fn meta_map_balanced_war_has_no_end() {
    // The sides take turns at winning (the tool's step() with orders and the same input ends at
    // 11/9/9 fields after 50 rounds, k 2 in 100 and 3 in 300 turns): no side ever holds
    // everything, the war does not end.
    let m = map();
    let mut b = Board::start(m);
    let mut decided = None;
    let mut ks = [0; 4];
    for round in 1..=50i16 {
        let ords = orders(m, &b);
        for turn in 1..=8i16 {
            let won = if turn >= 3 {
                [[2, 1, 0], [0, 2, 1], [1, 0, 2]][((round * 8 + turn) % 3) as usize]
            } else if turn == 1 {
                [1, 2, 0]
            } else {
                [2, 1, 0]
            };
            let o = play_turn(m, &b, decided, turn, &score(turn, won, [0; 3]), &ords);
            assert!(!o.ends_war, "round {round} turn {turn}");
            ks[o.k as usize] += 1;
            decided = decided.or(o.decided);
            b = o.board_after;
        }
    }
    assert_eq!(decided, None);
    assert_eq!(b.totals(), [11, 9, 9]);
    assert_eq!(ks, [0, 0, 100, 300]);
}

#[test]
fn meta_map_turn_options_list_k_max_and_the_deciding_k() {
    let m = map();
    let opts = turn_options(m, &one_field_left(), &[HSD, PRF], 4, &[]);
    assert_eq!(opts.len(), 2);
    let hsd_first = opts.iter().find(|o| o.rank == [HSD, PRF]).unwrap();
    assert_eq!(hsd_first.decides_with, Some(1));
    assert_eq!(hsd_first.takes.len(), 1);
    let prf_first = opts.iter().find(|o| o.rank == [PRF, HSD]).unwrap();
    assert_eq!(prf_first.decides_with, None);
    assert_eq!(prf_first.takes.len(), 3);
    // Takes with k fields are the first k of the K_MAX list.
    for k in 1..=K_MAX {
        let o = apply_rank(m, &Board::start(m), vec![HSD, PRF, RB], k);
        let all = apply_rank(m, &Board::start(m), vec![HSD, PRF, RB], K_MAX);
        assert_eq!(o.takes[..], all.takes[..k as usize]);
    }
    assert_eq!(turn_options(m, &Board::start(m), &[HSD, PRF, RB], 4, &[]).len(), 6);
}

#[test]
fn meta_map_legacy_change_moves_the_whole_region() {
    let mut b = Board::start(map());
    b.apply_change(&Change { region: r("zhong-huan-plains"), from: None, to: PRF, hq: false });
    assert_eq!(b.fields[r("zhong-huan-plains")], Fields::all(Some(PRF), FIELDS_PER_REGION));
    assert_eq!(b.owners[r("zhong-huan-plains")], Some(PRF));
}

#[test]
fn meta_board_zones_cover_the_map() {
    let m = map();
    let zb = MetaBoard::get();
    assert_eq!(zb.zones.len(), m.regions.len());
    for (g, z) in m.regions.iter().zip(&zb.zones) {
        if g.hq.is_some() {
            assert_eq!(z.kind, "hq", "{}", g.id);
        }
        assert!(!z.lore.is_empty());
    }
    // Flat format (W881: region id -> zone) and refusals.
    let flat: serde_json::Value = serde_json::from_str(include_str!("meta_board.json")).unwrap();
    let flat = flat["zones"].to_string();
    assert_eq!(MetaBoard::parse(&flat, m).unwrap().zones, zb.zones);
    let missing = flat.replacen("\"lo-gui\"", "\"atlantis\"", 1);
    assert!(MetaBoard::parse(&missing, m).unwrap_err().contains("unknown region"));
    let v: serde_json::Value = serde_json::from_str(&flat).unwrap();
    let mut o = v.as_object().unwrap().clone();
    o.remove("lo-gui");
    assert!(MetaBoard::parse(&serde_json::Value::Object(o).to_string(), m).unwrap_err().contains("no zone"));
}

// ---- Operation names ---------------------------------------------------------------------

#[test]
fn operation_names_alphabetical_with_ullage_and_a_second_pass() {
    use super::operation::{CODE_WORDS, operation_name};
    assert_eq!(operation_name(1).as_deref(), Some("Operation Ashfall"));
    assert_eq!(operation_name(3).as_deref(), Some("Operation Cobalt"));
    assert_eq!(operation_name(21).as_deref(), Some("Operation Ullage"));
    assert_eq!(operation_name(26).as_deref(), Some("Operation Zephyr"));
    assert_eq!(operation_name(27).as_deref(), Some("Operation Ashfall II"));
    assert_eq!(operation_name(52).as_deref(), Some("Operation Zephyr II"));
    assert_eq!(operation_name(53).as_deref(), Some("Operation Ashfall III"));
    assert_eq!(operation_name(26 * 8 + 1).as_deref(), Some("Operation Ashfall IX"));
    assert_eq!(operation_name(0), None);
    assert_eq!(operation_name(-3), None);
    assert!(!CODE_WORDS.contains(&"Umber"));
    // Addendum 1: the bot call signs Kestrel and Yarrow are replaced.
    assert!(!CODE_WORDS.contains(&"Kestrel") && !CODE_WORDS.contains(&"Yarrow"));
    assert_eq!((CODE_WORDS[10], CODE_WORDS[24]), ("Kittiwake", "Yardarm"));
    assert_eq!(super::operation::code_word(3).as_deref(), Some("Cobalt"));
    for n in 1..=26 * 40 {
        let w = super::operation::code_word(n).unwrap();
        assert!((1..=24).contains(&w.len()), "{w}");
    }
    for (i, w) in CODE_WORDS.iter().enumerate() {
        assert_eq!(w.as_bytes()[0], b'A' + i as u8, "{w}");
    }
    // Deterministic and unique within a pass.
    let names: std::collections::HashSet<String> = (1..=78).map(|r| operation_name(r).unwrap()).collect();
    assert_eq!(names.len(), 78);
}

// ---- Cross-check against the tool (meta_karte_hex_sim.py) -----------------------------------

/// The tool's `trace` (server rules: whole-number quotas, RB from turn 3,
/// rule b, place 2 as fallback, steps 3/2 and 5/2, orders of every round
/// and the fields in place 1's order zone first) for 16 campaigns of 10 rounds:
/// `python -I meta_karte_hex_sim.py trace testdata/w880/hex_trace.json`.
/// Every turn is played through [`play_turn`]; placement, k, the fields
/// taken, the board, decision, frozen turns and the end of each war must be
/// the tool's.
#[test]
fn meta_map_matches_the_tool_trace() {
    let m = map();
    let doc: serde_json::Value = serde_json::from_str(include_str!("../../testdata/w880/hex_trace.json")).unwrap();
    let side = |s: &serde_json::Value| s.as_str().map(|x| SIDES.iter().position(|y| *y == x).unwrap());
    let mut turns_checked = 0;
    let mut orders_checked = 0;
    let mut wars_ended = 0;
    for case in doc["cases"].as_array().unwrap() {
        let mut b = Board::start(m);
        let mut decided: Option<usize> = None;
        let mut ords: Vec<Order> = Vec::new();
        for t in case["turns"].as_array().unwrap() {
            let turn = t["turn"].as_i64().unwrap() as i16;
            let ctx = format!("seed {} war {} week {}", case["seed"], t["war"], t["week"]);
            if turn == 1 {
                // Orders from the board at the start of the round (a round never starts decided).
                assert_eq!(decided, None, "{ctx}");
                ords = orders(m, &b);
                let want: Vec<Order> = SIDES
                    .iter()
                    .enumerate()
                    .filter_map(|(s, id)| {
                        let o = &t["orders"][*id];
                        o.as_array().map(|o| Order {
                            side: s,
                            region: tool(o[0].as_str().unwrap()),
                            from_turn: o[1].as_i64().unwrap() as i16,
                        })
                    })
                    .collect();
                assert_eq!(ords, want, "{ctx}");
                orders_checked += 1;
            }
            // Stakes of the 3 sectors (attacking side of each), nothing while decided.
            let st: Vec<usize> =
                if decided.is_some() { Vec::new() } else { stakes(&ords, &b, turn).iter().map(|x| x.attacker).collect() };
            let want_st: Vec<usize> = t["stakes"].as_array().unwrap().iter().map(|x| side(x).unwrap()).collect();
            assert_eq!(st, want_st, "{ctx}");
            let won: Vec<i16> = t["won"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap() as i16).collect();
            let out = play_turn(m, &b, decided, turn, &score(turn, [won[0], won[1], won[2]], [0; 3]), &ords);
            let rank: Vec<usize> = t["rank"].as_array().unwrap().iter().map(|x| side(x).unwrap()).collect();
            assert_eq!(out.rank, rank, "{ctx}");
            assert_eq!(out.k, t["k"].as_i64().unwrap() as i16, "{ctx}");
            let takes: Vec<Take> = t["takes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| Take { region: tool(x[0].as_str().unwrap()), from: side(&x[1]), to: side(&x[2]).unwrap() })
                .collect();
            assert_eq!(out.takes, takes, "{ctx}");
            assert_eq!(digits(&out.board_after), t["fields"].as_str().unwrap(), "{ctx}");
            assert_eq!(letters(&out.board_after.owners), t["owners"].as_str().unwrap(), "{ctx}");
            assert_eq!(out.decided, side(&t["decided"]), "{ctx}");
            assert_eq!(out.frozen, t["frozen"].as_bool().unwrap(), "{ctx}");
            assert_eq!(out.ends_war, t["ended"].as_bool().unwrap(), "{ctx}");
            decided = decided.or(out.decided);
            b = out.board_after;
            if out.ends_war {
                b = Board::start(m);
                decided = None;
                wars_ended += 1;
            }
            turns_checked += 1;
        }
    }
    assert_eq!(turns_checked, 16 * 10 * 8);
    assert_eq!(orders_checked, 16 * 10);
    assert!(wars_ended >= 16, "{wars_ended} wars ended");
}

struct HexSim {
    turns: Vec<u32>,
    wins: [u32; 3],
    first: Vec<(u32, usize)>,
}

/// The tool's `war(strength, random.Random(13), 3, (1.15, 1.35), False, 2000,
/// False, mid=True)`, 3000 times: real-valued quotas (the tool's k from the
/// ratio of floats), all sides compared every turn, place 1 takes k fields.
fn simulate_hex(strength: [f64; 3]) -> HexSim {
    let m = map();
    let mut rng = PyRandom::new(13);
    let mut res = HexSim { turns: Vec::new(), wins: [0; 3], first: Vec::new() };
    for _ in 0..3000 {
        let mut b = Board::start(m);
        let mut alive = [true; 3];
        for n in 1..=2000u32 {
            let mut qf = [f64::NEG_INFINITY; 3];
            for s in 0..3 {
                if alive[s] {
                    qf[s] = strength[s] * rng.uniform(0.7, 1.3);
                }
            }
            let compared: Vec<usize> = (0..3).filter(|&s| alive[s]).collect();
            let rank = rank_by(&compared, &qf, |a, b| a.partial_cmp(b).unwrap());
            let k = if rank.len() > 1 {
                let ratio = qf[rank[0]] / qf[rank[rank.len() - 1]];
                1 + [1.15, 1.35].iter().filter(|&&x| ratio >= x).count() as i16
            } else {
                1
            };
            let out = apply_rank(m, &b, rank, k);
            b = out.board_after;
            alive = b.alive();
            if let Some(w) = b.holder() {
                res.turns.push(n);
                res.wins[w] += 1;
                if res.first.len() < 5 {
                    res.first.push((n, w));
                }
                break;
            }
        }
    }
    res
}

#[test]
fn meta_map_tool_hex_war_statistics() {
    // python: meta_karte_hex_sim.war(..., mid=True); "gleich Median 73, 90 % 163, Sieger hsd 37 % prf 32 % rb 31 %".
    let s = simulate_hex([1.0, 1.0, 1.0]);
    assert_eq!(s.turns.len(), 3000, "no soft end: every war is decided");
    assert_eq!(median_p90(&s.turns), (73, 163));
    assert_eq!(s.turns.iter().sum::<u32>(), 263_715);
    assert_eq!(s.wins, [1_116, 955, 929]);
    assert_eq!(s.first, [(118, HSD), (98, HSD), (72, HSD), (56, RB), (87, HSD)]);
    // "einseitig Median 22, 90 % 37, Sieger hsd 100 %".
    let s = simulate_hex([1.12, 1.0, 0.9]);
    assert_eq!(median_p90(&s.turns), (22, 37));
    assert_eq!(s.turns.iter().sum::<u32>(), 71_989);
    assert_eq!(s.wins, [2_996, 4, 0]);
    // "stark einseitig Median 14, 90 % 19".
    let s = simulate_hex([1.25, 1.0, 0.85]);
    assert_eq!(median_p90(&s.turns), (14, 19));
    assert_eq!(s.turns.iter().sum::<u32>(), 42_959);
    assert_eq!(s.wins, [3_000, 0, 0]);
}

// ---- Orders, stakes, order zone (W880 addendum 2, KRIEG_UND_KAMPAGNE.md 8.2/8.3) -------------

#[test]
fn meta_map_orders_from_the_start_board() {
    let m = map();
    let b = Board::start(m);
    let o = orders(m, &b);
    // Start: HSD 9, PRF 9, RB 9 fields. HSD: leading opponent PRF (equal: order of the sides) has
    // no field at HSD's front -> RB (Com D'Ang borders Wei Gu Pass) -> attack Com D'Ang.
    // PRF: HSD has no field at its front, RB: Tisho Rin (borders Lo Gui and Ji Feng Basin).
    // RB: HSD first -> Wei Gu Pass (borders Com D'Ang), from turn 3.
    assert_eq!(
        o,
        [
            Order { side: HSD, region: r("com-dang"), from_turn: 1 },
            Order { side: PRF, region: r("tisho-rin"), from_turn: 1 },
            Order { side: RB, region: r("wei-gu-pass"), from_turn: 3 },
        ]
    );
    // The tool's orders on the same board (trace, first round of every case).
    assert_eq!(o[0].region, tool("ASHF"));
    // Deterministic.
    assert_eq!(orders(m, &b), o);
}

#[test]
fn meta_map_order_target_prefers_the_leading_side_then_neutral() {
    let m = map();
    // PRF leads (Zhong Huan Plains is PRF: 12 fields): HSD attacks PRF where it can (Zhong Huan
    // Plains borders Wei Gu Pass and Jian Da), not RB's Com D'Ang.
    let b = Board::from_owners(&owners("HHHRPNRRPPP"));
    assert_eq!(b.totals(), [9, 12, 9]);
    assert_eq!(order_target(m, &b, HSD), Some(r("zhong-huan-plains")));
    // Without fields of an opponent at the front: neutral (Zhong Huan Plains borders two HSD zones).
    let b = Board::from_owners(&owners("HHHNNNRRPPP"));
    assert_eq!(order_target(m, &b, HSD), Some(r("zhong-huan-plains")));
    // A started zone first: HSD already stands in Tisho Rin (1 of 3 fields; PRF has nothing at
    // HSD's front) -> Tisho Rin, not Com D'Ang.
    let mut b = Board::from_owners(&owners("HHHRNNRRPPP"));
    b.fields[r("tisho-rin")] = Fields { sides: [1, 0, 2], neutral: 0 };
    assert_eq!(order_target(m, &b, HSD), Some(r("tisho-rin")));
    // HQ: RB holds only its HQ, so it is a target; PRF without fields gets no order.
    let b = Board::from_owners(&owners("HHHHHHRHHHH"));
    assert_eq!(order_target(m, &b, HSD), Some(r("er-ting-highlands")));
    let o = orders(m, &b);
    assert_eq!(o.iter().map(|x| x.side).collect::<Vec<_>>(), [HSD, RB]);
    // RB: neighbours of its HQ, equal keys -> the first in map order.
    assert_eq!(o[1], Order { side: RB, region: r("com-dang"), from_turn: 3 });
    // HQ protected while the side has fields elsewhere: the start board never targets an HQ.
    for o in orders(m, &Board::start(m)) {
        assert!(m.regions[o.region].hq.is_none());
    }
}

#[test]
fn meta_map_fields_fall_in_the_order_zone_of_place_1_first() {
    let m = map();
    // Turn 4, HSD first, RB last without a sector: k = 3. RB has one field in Zhong Huan Plains;
    // by the front rule HSD takes it first (two HSD neighbours), then Com D'Ang.
    let mut b = Board::start(m);
    b.fields[r("zhong-huan-plains")] = Fields { sides: [0, 0, 1], neutral: 2 };
    let sc = score(4, [2, 1, 0], [0; 3]);
    let without = play_turn(m, &b, None, 4, &sc, &[]);
    assert_eq!(without.k, 3);
    assert_eq!(
        without.takes.iter().map(|t| t.region).collect::<Vec<_>>(),
        [r("zhong-huan-plains"), r("com-dang"), r("com-dang")]
    );
    // HSD's order on Com D'Ang: all three fields there.
    let ords = [Order { side: HSD, region: r("com-dang"), from_turn: 1 }];
    let with = play_turn(m, &b, None, 4, &sc, &ords);
    assert_eq!(with.takes, vec![Take { region: r("com-dang"), from: Some(RB), to: HSD }; 3]);
    // The order of another side (not place 1) changes nothing.
    let other = [Order { side: PRF, region: r("com-dang"), from_turn: 1 }, Order { side: RB, region: r("wei-gu-pass"), from_turn: 3 }];
    assert_eq!(play_turn(m, &b, None, 4, &sc, &other).takes, without.takes);
    // An order that does not count yet (from turn 3, turn 2) changes nothing.
    let late = [Order { side: HSD, region: r("com-dang"), from_turn: 3 }];
    let sc2 = score(2, [2, 1, 0], [0; 3]);
    assert_eq!(play_turn(m, &b, None, 2, &sc2, &late).takes, play_turn(m, &b, None, 2, &sc2, &[]).takes);
    // When the order zone runs out of the source's fields, the front rule goes on: one RB field
    // left in Com D'Ang -> 1 there, then Zhong Huan Plains, then Com D'Ang is empty of RB ...
    let mut b3 = b.clone();
    b3.fields[r("com-dang")] = Fields { sides: [2, 0, 1], neutral: 0 };
    let o = play_turn(m, &b3, None, 4, &sc, &ords);
    assert_eq!(o.takes[0].region, r("com-dang"));
    assert_eq!(o.takes[1].region, r("zhong-huan-plains"));
    // Neutral fields (the last place has none at the front): in the order zone first.
    let b = Board::start(m);
    let sc1 = score(1, [3, 0, 0], [0; 3]);
    assert!(play_turn(m, &b, None, 1, &sc1, &[]).takes.iter().all(|t| t.region == r("zhong-huan-plains")));
    let ords = [Order { side: HSD, region: r("hong-shan"), from_turn: 1 }];
    let o = play_turn(m, &b, None, 1, &sc1, &ords);
    assert_eq!(o.takes, vec![Take { region: r("hong-shan"), from: None, to: HSD }; 3]);
}

#[test]
fn meta_map_stakes_rotate_over_the_active_orders() {
    let m = map();
    let b = Board::start(m);
    let ords = orders(m, &b);
    // Turns 1 and 2: HSD and PRF (n = 2): sector j -> order (j + turn) mod 2.
    let att = |turn: i16| stakes(&ords, &b, turn).iter().map(|s| s.attacker).collect::<Vec<_>>();
    assert_eq!(att(1), [PRF, HSD, PRF]);
    assert_eq!(att(2), [HSD, PRF, HSD]);
    // From turn 3 RB too (n = 3).
    assert_eq!(att(3), [HSD, PRF, RB]);
    assert_eq!(att(4), [PRF, RB, HSD]);
    assert_eq!(att(5), [RB, HSD, PRF]);
    let st = stakes(&ords, &b, 3);
    assert_eq!(st.iter().map(|s| s.slot).collect::<Vec<_>>(), [0, 1, 2]);
    // Defender: the other side with the most fields in the zone.
    assert_eq!(st[0], Stake { slot: 0, region: r("com-dang"), attacker: HSD, defender: Some(RB) });
    // A side out of the war has no active order.
    let mut b2 = b.clone();
    for f in &mut b2.fields {
        f.sides[PRF] = 0;
        f.neutral = FIELDS_PER_REGION - f.sides[HSD] - f.sides[RB];
    }
    assert_eq!(stakes(&ords, &b2, 3).iter().map(|s| s.attacker).collect::<Vec<_>>(), [RB, HSD, RB]);
    // Neutral zone: no defender.
    let ords = [Order { side: HSD, region: r("zhong-huan-plains"), from_turn: 1 }];
    assert_eq!(stakes(&ords, &b, 1)[0].defender, None);
    assert!(stakes(&[], &b, 1).is_empty());
}

#[test]
fn operation_numbers_count_over_seasons() {
    use super::operation::{Operations, running_season};
    // Season 1 rounds 1-3, then a season reset: season 2 rounds 1-2.
    let keys = [(1, 1), (1, 1), (1, 2), (1, 3), (1, 3), (2, 1), (2, 2)];
    let ops = Operations::from_turns(keys);
    assert_eq!(ops.count(), 5);
    assert_eq!(ops.number(1, 3), Some(3));
    assert_eq!(ops.number(2, 1), Some(4));
    assert_eq!(ops.word(2, 2).as_deref(), Some("Emberline"));
    assert_eq!(ops.number(3, 1), None);
    // The running round: the same season while the counter goes on, the next after a reset.
    assert_eq!(running_season(Some((2, 2, 8)), 3, 1), 2);
    assert_eq!(running_season(Some((2, 2, 5)), 2, 6), 2);
    assert_eq!(running_season(Some((2, 2, 8)), 1, 1), 3);
    assert_eq!(running_season(None, 4, 2), 1);
    // Addendum 8 (review N7): with the start of the running campaign season.
    // A reset after exactly one decided turn: R1T1 again is the new season.
    use super::operation::running_season_at;
    let t = |h: i64| chrono::DateTime::from_timestamp(1_900_000_000 + h * 3600, 0).unwrap();
    assert_eq!(running_season(Some((1, 1, 1)), 1, 1), 1, "the counter alone cannot tell");
    assert_eq!(running_season_at(Some((1, 1, 1, t(0))), Some(t(1)), 1, 1), 2);
    assert_eq!(running_season_at(Some((1, 1, 1, t(2))), Some(t(1)), 1, 1), 1, "decided in the running season");
    assert_eq!(running_season_at(Some((1, 1, 1, t(1))), Some(t(1)), 1, 2), 2, "ended at the start: before it");
    assert_eq!(running_season_at(Some((2, 2, 8, t(0))), None, 1, 1), 3, "no season row: the counter rule");
    assert_eq!(running_season_at(None, Some(t(1)), 3, 4), 1);
    // Addendum 9 (review W898, 3): a new season when either rule says so. A
    // reset whose start lies less than a turn before the end of the last old
    // turn (the start is turn 1's end minus a turn length): the time rule
    // alone would keep the old season, the counter started over.
    assert_eq!(running_season_at(Some((1, 5, 8, t(2))), Some(t(1)), 1, 1), 2, "counter over, time not");
    assert_eq!(running_season_at(Some((1, 5, 7, t(2))), Some(t(1)), 5, 8), 1, "both go on");
    assert_eq!(running_season_at(Some((1, 5, 8, t(2))), Some(t(1)), 5, 8), 1, "the decided turn is the running period");
    // The turn to decide (decide_turn): the same rules, the counter strictly after.
    use super::operation::season_of_turn;
    assert_eq!(season_of_turn(None, Some(t(1)), 1, 1), 1);
    assert_eq!(season_of_turn(Some((1, 5, 7, t(2))), Some(t(1)), 5, 8), 1);
    assert_eq!(season_of_turn(Some((1, 5, 8, t(2))), Some(t(1)), 1, 1), 2, "counter over");
    assert_eq!(season_of_turn(Some((1, 1, 1, t(0))), Some(t(1)), 1, 1), 2, "time over (R1T1 again)");
    assert_eq!(season_of_turn(Some((1, 1, 1, t(0))), None, 1, 1), 2, "the same (round, turn) again");
    assert_eq!(season_of_turn(Some((1, 1, 1, t(0))), None, 1, 2), 1, "no season row: the counter rule");
    let ops = ops.with_running(2, 3);
    assert_eq!((ops.number(2, 3), ops.count()), (Some(6), 6));
    // Already there: unchanged.
    assert_eq!(ops.clone().with_running(2, 3), ops);
}

#[test]
fn island_memory_over_operations() {
    use super::meta_store::island_memory;
    // Sector 4: HSD, HSD, draw, PRF, PRF, PRF; sector 0: RB; sector 23 never played.
    let rows = [(4, Some(HSD)), (0, Some(RB)), (4, Some(HSD)), (4, None), (4, Some(PRF)), (4, Some(PRF)), (4, Some(PRF))];
    let mem = island_memory(&rows);
    assert_eq!(mem.len(), 24);
    assert_eq!((mem[4].fought, mem[4].wins, mem[4].last, mem[4].streak), (6, [2, 3, 0], Some(PRF), 3));
    assert_eq!((mem[0].fought, mem[0].wins, mem[0].last, mem[0].streak), (1, [0, 0, 1], Some(RB), 1));
    assert_eq!((mem[23].fought, mem[23].last, mem[23].streak), (0, None, 0));
    // A draw ends a streak.
    let mem = island_memory(&[(1, Some(HSD)), (1, None)]);
    assert_eq!((mem[1].last, mem[1].streak), (None, 0));
    // Out-of-range sectors are ignored.
    assert_eq!(island_memory(&[(24, Some(HSD)), (-1, Some(HSD))]).iter().map(|m| m.fought).sum::<i64>(), 0);
}

#[test]
fn w880_separated_by_shows_ties() {
    let score = TurnScore::new(3, [2, 2, 1], [100, 100, 900]).unwrap();
    let rank = rank_turn(&score, [true; 3]);
    assert_eq!(rank, [0, 1, 2]);
    assert_eq!(separated_by(&score, &rank), ["order", "quota"]);
    let score = TurnScore::new(3, [1, 1, 1], [100, 200, 300]).unwrap();
    let rank = rank_turn(&score, [true; 3]);
    assert_eq!((rank.clone(), separated_by(&score, &rank)), (vec![2, 1, 0], vec!["points", "points"]));
    assert!(separated_by(&score, &[1]).is_empty());
}
