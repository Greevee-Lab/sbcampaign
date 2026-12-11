// SPDX-License-Identifier: AGPL-3.0-only
//! W822 (K20): table cases of the meta map rules (`meta_map.rs`).
//!
//! The simulation cases replay `orchestra/kampagne/werkzeuge/meta_karte_sim.py`
//! (variant "HQ fällt nur im Finale", 20 000 seasons, `random.Random(5)`) with a
//! port of CPython's Mersenne Twister, so every season sees exactly the numbers
//! of the tool. The expected counts were printed by the tool's own functions:
//!
//! ```python
//! rng = random.Random(5)
//! for _ in range(N): o, fell = season_rank(START_333, s, rng, False, "final")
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

fn q(won: i16, possible: i16) -> Quota {
    Quota::new(won, possible).unwrap()
}

/// Full-round quotas from sector wins (24 / 24 / 18 possible).
fn full(h: i16, p: i16, b: i16) -> [Quota; 3] {
    [q(h, 24), q(p, 24), q(b, 18)]
}

/// One letter per region in map order (H, P, R, N), like the tool's ORDER.
fn letters(owners: &[Owner]) -> String {
    owners.iter().map(|o| match o { Some(0) => 'H', Some(1) => 'P', Some(2) => 'R', _ => 'N' }).collect()
}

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

// ---- Quotas and placement ---------------------------------------------------------

#[test]
fn meta_map_possible_sectors() {
    assert_eq!([possible(HSD, 8), possible(PRF, 8), possible(RB, 8)], [24, 24, 18]);
    // Live: RB has nothing possible in turns 1 and 2.
    assert_eq!([possible(HSD, 2), possible(RB, 2)], [6, 0]);
    assert_eq!([possible(HSD, 5), possible(RB, 5)], [15, 9]);
    assert_eq!([possible(HSD, 0), possible(RB, 0)], [0, 0]);
    assert_eq!(possible(RB, 99), 18);
    assert!(Quota::new(25, 24).is_err() && Quota::new(1, 0).is_err() && Quota::new(1, 20).is_err());
    assert_eq!(q(0, 0).units(), 0);
    assert_eq!(q(8, 18).units(), 1120);
    assert_eq!(q(9, 24).units(), 945);
}

#[test]
fn meta_map_quota_beats_count() {
    // Concept 11.4 rule 3: RB 8/18 = 44 % ahead of HSD 9/24 = 38 %.
    assert_eq!(rank_quotas(&full(9, 7, 8)), [RB, HSD, PRF]);
    assert!((q(8, 18).ratio() - 0.4444).abs() < 1e-3 && (q(9, 24).ratio() - 0.375).abs() < 1e-9);
}

#[test]
fn meta_map_equal_quotas_keep_the_order_of_the_sides() {
    // 8/24 = 6/18 exactly: HSD before RB, like the tool's stable sort.
    assert_eq!(rank_quotas(&full(8, 2, 6)), [HSD, RB, PRF]);
    assert_eq!(rank_quotas(&full(8, 8, 6)), [HSD, PRF, RB]);
    assert_eq!(rank_quotas(&full(5, 9, 3)), [PRF, HSD, RB]);
    assert_eq!(rank_quotas(&full(0, 0, 0)), [HSD, PRF, RB]);
}

// ---- The take rule ------------------------------------------------------------------

#[test]
fn meta_map_mockup_season() {
    // The example data of season_meta_mockup.html (R5 live after turn 5), checked
    // against the tool's take(): R1 PRF takes Tisho Rin from RB, R2 HSD the
    // neutral Zhong Huan Plains (no border to PRF), R3 RB Ji Feng Basin, R4 RB
    // Tisho Rin, R5 RB Sha Wan Hills (PRF still holds two regions: no HQ).
    let m = map();
    let rounds = [
        (full(9, 12, 3), [PRF, HSD, RB], "tisho-rin", Some(RB)),
        (full(11, 7, 6), [HSD, RB, PRF], "zhong-huan-plains", None),
        (full(9, 7, 8), [RB, HSD, PRF], "ji-feng-basin", Some(PRF)),
        (full(10, 5, 9), [RB, HSD, PRF], "tisho-rin", Some(PRF)),
        ([q(7, 15), q(3, 15), q(5, 9)], [RB, HSD, PRF], "sha-wan-hills", Some(PRF)),
    ];
    let mut owners = m.start_owners();
    let mut all = Vec::new();
    for (n, (quotas, rank, region, from)) in rounds.iter().enumerate() {
        let out = play_round(m, &owners, quotas, n == 4);
        assert_eq!(out.rank, *rank, "round {}", n + 1);
        let c = out.change.expect("a change");
        assert_eq!((m.regions[c.region].id.as_str(), c.from, c.to, c.hq), (*region, *from, rank[0], false), "round {}", n + 1);
        owners = out.owners_after;
        all.push(*quotas);
    }
    let s = season_standing(&owners, &all);
    assert_eq!(s.regions, [4, 1, 5]);
    assert_eq!((s.order[0], s.decided_by), (RB, DecidedBy::Regions));
}

#[test]
fn meta_map_place_one_takes_from_place_three_on_the_border() {
    let m = map();
    let start = m.start_owners();
    // HSD first, RB third: RB borders HSD with Com D'Ang (Wei Gu Pass). The HQ
    // Er Ting is never a target outside the final.
    let c = take(m, &start, [HSD, PRF, RB], false).unwrap();
    assert_eq!((c.region, c.from, c.to), (r("com-dang"), Some(RB), HSD));
    // PRF first, HSD third: no common border at the start -> a neutral region;
    // Zhong Huan (one PRF neighbour each: Ji Feng and Sha Wan = 2) beats Hong Shan (1).
    let c = take(m, &start, [PRF, RB, HSD], false).unwrap();
    assert_eq!((c.region, c.from), (r("zhong-huan-plains"), None));
}

#[test]
fn meta_map_tie_on_border_takes_the_first_in_map_order() {
    let m = map();
    let mut o = m.start_owners();
    // RB first, HSD third, HSD regions next to RB: Wei Gu Pass (1 RB neighbour,
    // Com D'Ang). Give RB Zhong Huan too: Wei Gu 2, Jian Da 1.
    o[r("zhong-huan-plains")] = Some(RB);
    let c = take(m, &o, [RB, PRF, HSD], false).unwrap();
    assert_eq!(c.region, r("wei-gu-pass"));
    // Two candidates with the same border: Jian Da and Wei Gu both border only
    // Zhong Huan (RB); Com D'Ang neutral. Jian Da comes first in the map order.
    o[r("com-dang")] = None;
    assert_eq!(m.border(&o, r("wei-gu-pass"), RB), m.border(&o, r("jian-da"), RB));
    assert_eq!(take(m, &o, [RB, PRF, HSD], false).unwrap().region, r("jian-da"));
}

#[test]
fn meta_map_no_border_no_neutral_takes_from_place_two() {
    let m = map();
    let mut o = m.start_owners();
    // No neutral region left; PRF first, HSD third without a common border.
    o[r("zhong-huan-plains")] = Some(RB);
    o[r("hong-shan")] = Some(RB);
    let c = take(m, &o, [PRF, RB, HSD], false).unwrap();
    assert_eq!(c.from, Some(RB));
    // Ji Feng borders Com D'Ang, Er Ting, Tisho Rin, Zhong Huan; Sha Wan borders
    // Zhong Huan and Hong Shan; candidates of RB without HQ: Com D'Ang (1),
    // Tisho Rin (2 PRF neighbours), Zhong Huan (2), Hong Shan (1) -> the first
    // with 2 in the map order: Zhong Huan.
    assert_eq!(c.region, r("zhong-huan-plains"));
}

#[test]
fn meta_map_from_place_two_and_nothing_to_take() {
    let m = map();
    // HSD holds everything but the PRF and RB HQs. PRF first, RB last: RB has
    // nothing but its HQ, no neutral region -> a region of HSD (place 2) on the
    // PRF border; Tisho Rin, Ji Feng and Sha Wan border Lo Gui once each ->
    // Tisho Rin, the first in the map order.
    let mut o: Vec<Owner> = vec![Some(HSD); 11];
    o[r("lo-gui")] = Some(PRF);
    o[r("er-ting-highlands")] = Some(RB);
    let c = take(m, &o, [PRF, HSD, RB], false).unwrap();
    assert_eq!((c.region, c.from), (r("tisho-rin"), Some(HSD)));
    // HSD first: RB and PRF hold only their HQs, nothing neutral -> nothing to take.
    assert_eq!(take(m, &o, [HSD, PRF, RB], false), None);
    assert_eq!(play_round(m, &o, &full(20, 10, 5), false).owners_after, o);
    // The same in the final: RB last with only its HQ, HSD borders it -> it falls.
    let c = take(m, &o, [HSD, PRF, RB], true).unwrap();
    assert_eq!((c.region, c.hq), (r("er-ting-highlands"), true));

    // PRF holds everything but the two other HQs; RB first, HSD last: HSD has
    // only its HQ, no neutral -> PRF (place 2) on the RB border: Com D'Ang,
    // Tisho Rin and Ji Feng border Er Ting once -> Com D'Ang.
    let mut o: Vec<Owner> = vec![Some(PRF); 11];
    o[r("er-ting-highlands")] = Some(RB);
    o[r("xin-feng-tian")] = Some(HSD);
    let c = take(m, &o, [RB, PRF, HSD], false).unwrap();
    assert_eq!((c.region, c.from), (r("com-dang"), Some(PRF)));
    // HSD first, RB last: PRF regions on the HSD border, Jian Da before Wei Gu Pass.
    let c = take(m, &o, [HSD, PRF, RB], false).unwrap();
    assert_eq!((c.region, c.from), (r("jian-da"), Some(PRF)));

    // Only the HQs are held: the winner takes a neutral neighbour of its HQ.
    let o: Vec<Owner> = m.regions.iter().map(|g| g.hq).collect();
    let c = take(m, &o, [PRF, HSD, RB], false).unwrap();
    assert_eq!((c.region, c.from), (r("tisho-rin"), None));
}

#[test]
fn meta_map_a_round_without_sector_wins_changes_nothing() {
    let m = map();
    let start = m.start_owners();
    let out = play_round(m, &start, &full(0, 0, 0), false);
    assert_eq!((out.rank, out.change), ([HSD, PRF, RB], None));
    assert_eq!(out.owners_after, start);
    // One won sector is enough for a change.
    let out = play_round(m, &start, &full(0, 0, 1), false);
    assert_eq!(out.rank[0], RB);
    assert!(out.change.is_some());
}

// ---- HQ and final -------------------------------------------------------------------

/// HSD holds only its HQ; PRF borders it via Jian Da.
fn hsd_only_hq() -> Vec<Owner> {
    let m = map();
    let mut o = m.start_owners();
    o[r("jian-da")] = Some(PRF);
    o[r("wei-gu-pass")] = Some(RB);
    o
}

#[test]
fn meta_map_hq_falls_only_in_the_final() {
    let m = map();
    let o = hsd_only_hq();
    assert_eq!(count(&o, Some(HSD)), 1);
    // Final, HSD last, PRF first and bordering Xin Feng Tian: the HQ falls.
    let quotas = full(3, 12, 6);
    let out = play_round(m, &o, &quotas, true);
    assert_eq!(out.rank, [PRF, RB, HSD]);
    let c = out.change.unwrap();
    assert_eq!((c.region, c.from, c.to, c.hq), (r("xin-feng-tian"), Some(HSD), PRF, true));
    assert_eq!(count(&out.owners_after, Some(HSD)), 0);
    // The same round before the final: the HQ is no target. HSD has nothing
    // else, so a neutral region: Zhong Huan (3 PRF neighbours) before Hong Shan (2).
    let out = play_round(m, &o, &quotas, false);
    let c = out.change.unwrap();
    assert_eq!((c.region, c.from, c.hq), (r("zhong-huan-plains"), None, false));
}

#[test]
fn meta_map_final_hq_needs_border_and_nothing_else_left() {
    let m = map();
    let o = hsd_only_hq();
    // RB first: borders Xin Feng Tian via Wei Gu Pass -> the HQ falls to RB.
    let c = take(m, &o, [RB, PRF, HSD], true).unwrap();
    assert_eq!((c.region, c.to, c.hq), (r("xin-feng-tian"), RB, true));
    // Winner without a border to the HQ: no HQ, the normal rule.
    let mut o2 = o.clone();
    o2[r("jian-da")] = None;
    o2[r("wei-gu-pass")] = None;
    let mut o3 = o2.clone();
    o3[r("jian-da")] = Some(HSD);
    // HSD holds HQ + Jian Da: two regions, the HQ is safe even in the final.
    let c = take(m, &o3, [PRF, RB, HSD], true).unwrap();
    assert!(!c.hq);
    // HSD holds only the HQ, the neighbours are neutral: PRF does not border the HQ.
    let c = take(m, &o2, [PRF, RB, HSD], true).unwrap();
    assert!(!c.hq && c.region != r("xin-feng-tian"));
}

#[test]
fn meta_map_season_standing_ties() {
    let m = map();
    let start = m.start_owners();
    // Regions 3/3/3 (+2 neutral): the quota sum decides.
    let rounds = [full(12, 6, 9), full(6, 12, 9)];
    let s = season_standing(&start, &rounds);
    assert_eq!(s.regions, [3, 3, 3]);
    // HSD 18/24 = 0.75, PRF 0.75, RB 18/18 = 1.0.
    assert_eq!((s.order, s.decided_by), ([RB, HSD, PRF], DecidedBy::QuotaSum));
    assert_eq!(s.quota_sum, [1890, 1890, 2520]);
    // Everything equal: the order of the sides.
    let s = season_standing(&start, &[full(8, 8, 6)]);
    assert_eq!((s.order, s.decided_by), ([HSD, PRF, RB], DecidedBy::Order));
    // Regions first, even with a smaller quota sum.
    let mut o = start.clone();
    o[r("hong-shan")] = Some(PRF);
    let s = season_standing(&o, &[full(20, 2, 18)]);
    assert_eq!((s.order[0], s.decided_by), (PRF, DecidedBy::Regions));
}

#[test]
fn meta_map_finale_options_cover_six_placements() {
    let m = map();
    let o = hsd_only_hq();
    let opts = finale_options(m, &o, &[full(10, 12, 3)]);
    assert_eq!(opts.len(), 6);
    // HSD last with a bordering winner -> HQ falls in [PRF,RB,HSD] and [RB,PRF,HSD].
    let falls: Vec<[usize; 3]> = opts.iter().filter(|(_, c, _)| c.is_some_and(|c| c.hq)).map(|(p, _, _)| *p).collect();
    assert_eq!(falls, vec![[PRF, RB, HSD], [RB, PRF, HSD]]);
    // PRF takes the HQ: PRF 5 regions, RB 4, HSD 0 -> PRF wins the season.
    let (_, _, st) = &opts[2];
    assert_eq!(opts[2].0, [PRF, HSD, RB]);
    let (_, _, st3) = &opts[3];
    assert_eq!((st3.regions, st3.order[0]), ([0, 5, 4], PRF));
    assert_eq!(st.regions[HSD], 1);
}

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

struct SimResult {
    /// Season wins x 6 (the tool splits a tie on regions).
    wins6: [u32; 3],
    hq_fell: u32,
    only_hq: [u32; 3],
    first: Vec<String>,
}

/// `season_rank(START_333, strength, rng, retreat=False, hqmode="final")`, 20 000 times.
fn simulate(strength: [f64; 3]) -> SimResult {
    let m = map();
    let mut rng = PyRandom::new(5);
    let mut res = SimResult { wins6: [0; 3], hq_fell: 0, only_hq: [0; 3], first: Vec::new() };
    for season in 0..20_000 {
        let mut o = m.start_owners();
        let mut fell = false;
        for n in 0..ROUNDS_PER_SEASON {
            let quotas = strength.map(|s| s * rng.uniform(0.7, 1.3));
            let rank = rank_by(&quotas, |a, b| a.partial_cmp(b).unwrap());
            if let Some(c) = take(m, &o, rank, n == ROUNDS_PER_SEASON - 1) {
                o[c.region] = Some(rank[0]);
                if c.hq {
                    fell = true;
                    break;
                }
            }
        }
        res.hq_fell += u32::from(fell);
        let regions = [0, 1, 2].map(|s| count(&o, Some(s)));
        let top = *regions.iter().max().unwrap();
        let winners = regions.iter().filter(|&&c| c == top).count() as u32;
        for s in 0..3 {
            if regions[s] == top {
                res.wins6[s] += 6 / winners;
            }
            res.only_hq[s] += u32::from(regions[s] <= 1);
        }
        if season < 3 {
            res.first.push(letters(&o) + if fell { "!" } else { "" });
        }
    }
    res
}

#[test]
fn meta_map_python_random_matches_cpython() {
    // random.Random(5).random() in CPython 3.
    let mut r = PyRandom::new(5);
    assert_eq!(r.random(), 0.6229016948897019);
    assert_eq!(r.random(), 0.7417869892607294);
}

#[test]
fn meta_map_tool_equal_strength() {
    // Tool: "HQ fällt nur im Finale  gleich stark  Season-Sieg HSD 36% PRF 34% RB 30% | HQ fällt 7.3%".
    let s = simulate([1.0, 1.0, 1.0]);
    assert_eq!(s.wins6, [42_753, 41_373, 35_874]);
    assert_eq!(s.hq_fell, 1_457);
    assert_eq!(s.only_hq, [2_048, 2_103, 2_890]);
    assert_eq!(s.first, ["HHRRPNRRRPP", "HHHPHHRRPPP", "HHHHHHRRPPP"]);
}

#[test]
fn meta_map_tool_skewed_strength() {
    // Tool: "HSD +12 %, RB -10 %  Season-Sieg HSD 77% PRF 20% RB 3% | HQ fällt 23.3%".
    let s = simulate([1.12, 1.0, 0.9]);
    assert_eq!(s.wins6, [92_597, 24_329, 3_074]);
    assert_eq!(s.hq_fell, 4_666);
    assert_eq!(s.only_hq, [70, 2_270, 10_769]);
    assert_eq!(s.first, ["HHHRHNRPHPP", "HHHPHHRRPPP", "HHHHHHRRPPP"]);
}
