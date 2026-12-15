// SPDX-License-Identifier: AGPL-3.0-only
//! Operation names of the rounds (W880; KRIEG_UND_KAMPAGNE.md 2.2 and 7.1).
//!
//! Every round is an operation: "Operation" + a code word, in alphabetical
//! order over **all rounds of the campaign instance**, across seasons (the
//! first operation Ashfall, the second Basalt, ...). The number of an
//! operation is its place among the rounds the war has seen
//! ([`Operations`]: the distinct (season, round) of `meta.turn` in order,
//! plus the running round), so it needs no input and no storage of its own,
//! rounds played before W880 count, and a season reset does not start the
//! list over. The test campaign gets the same list. The number is also the
//! landing counter of the island memory ("the 9th landing on Hai Shi Dao").
//!
//! After Z the list starts over with a Roman numeral: operation 27 is
//! "Operation Ashfall II", 53 "Operation Ashfall III". Why: the first letter still
//! shows the order within a pass, the numeral tells two operations of the
//! same name apart (archives, Hall of Fame), and no second word list has to
//! be checked against real operations. A second list can replace the
//! numerals later without changing the first 26 names.

/// The code words, A to Z (KRIEG_UND_KAMPAGNE.md 2.2: "Ullage" instead of
/// "Umber", "Kittiwake" instead of "Kestrel" and "Yardarm" instead of
/// "Yarrow"; the replaced words are bot call signs).
pub const CODE_WORDS: [&str; 26] = [
    "Ashfall", "Basalt", "Cobalt", "Drumfire", "Emberline", "Foxglove", "Graphite", "Halyard", "Ironbark",
    "Jadeite", "Kittiwake", "Lodestone", "Meridian", "Nightjar", "Obsidian", "Pumice", "Quarry", "Rimfrost",
    "Saltmarsh", "Tamarack", "Ullage", "Verdigris", "Wolfram", "Xenolith", "Yardarm", "Zephyr",
];

/// Roman numeral of a pass (2 -> "II"); passes beyond 3999 do not occur.
fn roman(mut n: u32) -> String {
    const TABLE: [(u32, &str); 13] = [
        (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"), (40, "XL"),
        (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
    ];
    let mut s = String::new();
    for (v, r) in TABLE {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

/// The code word of operation `n` (1, 2, ...): "Ashfall", ..., "Zephyr",
/// "Ashfall II", ... (at most 24 characters). None below 1.
pub fn code_word(n: i32) -> Option<String> {
    if n < 1 {
        return None;
    }
    let i = (n - 1) as u32;
    let word = CODE_WORDS[(i % 26) as usize];
    let pass = i / 26 + 1;
    Some(if pass == 1 { word.to_string() } else { format!("{word} {}", roman(pass)) })
}

/// "Operation <code word>" of operation `n`; None below 1.
pub fn operation_name(n: i32) -> Option<String> {
    code_word(n).map(|w| format!("Operation {w}"))
}

/// The operations of the campaign instance: (season, round) in the order
/// they were fought. Operation n is `keys[n - 1]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Operations {
    keys: Vec<(i16, i16)>,
}

impl Operations {
    /// From the (season, round) of every decided turn in order (`meta.turn`
    /// by `turn_end`); the turns of a round are contiguous.
    pub fn from_turns(keys: impl IntoIterator<Item = (i16, i16)>) -> Self {
        let mut v: Vec<(i16, i16)> = Vec::new();
        for k in keys {
            if v.last() != Some(&k) && !v.contains(&k) {
                v.push(k);
            }
        }
        Self { keys: v }
    }

    /// Add the running round when it has no decided turn yet.
    pub fn with_running(mut self, season: i16, round: i16) -> Self {
        if !self.keys.contains(&(season, round)) {
            self.keys.push((season, round));
        }
        self
    }

    /// Number of operation (season, round), 1, 2, ...
    pub fn number(&self, season: i16, round: i16) -> Option<i32> {
        self.keys.iter().position(|&k| k == (season, round)).map(|i| i as i32 + 1)
    }

    /// Code word of operation (season, round).
    pub fn word(&self, season: i16, round: i16) -> Option<String> {
        self.number(season, round).and_then(code_word)
    }

    /// Operations so far (the landing counter once the running round is in).
    pub fn count(&self) -> i32 {
        self.keys.len() as i32
    }
}

/// Season of the running period (round, turn) after the last decided turn
/// (season, round, turn): the same season while the counter goes on, the next
/// one when it started over (season reset). The rule of `meta_store::decide_turn`.
pub fn running_season(last: Option<(i16, i16, i16)>, round: i16, turn: i16) -> i16 {
    match last {
        None => 1,
        Some((s, r, t)) if (round, turn) >= (r, t) => s,
        Some((s, _, _)) => s + 1,
    }
}

/// [`running_season`] with the start of the running campaign season
/// (`public.season.started_at`, W880 addendum 8): the running season is the
/// season of the last decided turn (season, round, turn, turn_end) only when
/// both rules say so (W880 addendum 9, review W898): the counter goes on
/// ([`running_season`]) and the turn ended after the start. Else it is the
/// next one. Without a start (or without a decided turn) the counter rule
/// alone.
pub fn running_season_at(
    last: Option<(i16, i16, i16, chrono::DateTime<chrono::Utc>)>,
    start: Option<chrono::DateTime<chrono::Utc>>,
    round: i16,
    turn: i16,
) -> i16 {
    let counter = running_season(last.map(|(s, r, t, _)| (s, r, t)), round, turn);
    match (last, start) {
        (Some((s, _, _, end)), Some(start)) if end <= start => s + 1,
        _ => counter,
    }
}

/// The season of turn (round, turn) about to be decided after the last
/// decided turn (season, round, turn, turn_end) (`meta_store::decide_turn`):
/// a new season when the round counter did not go on (the turn is not after
/// the last one) or the last turn ended before the running campaign season
/// started (`start`); the same rules as [`running_season_at`], with the
/// counter strictly after (the same (round, turn) again is a new season).
pub fn season_of_turn(
    last: Option<(i16, i16, i16, chrono::DateTime<chrono::Utc>)>,
    start: Option<chrono::DateTime<chrono::Utc>>,
    round: i16,
    turn: i16,
) -> i16 {
    match last {
        None => 1,
        Some((s, r, t, end)) => {
            if (round, turn) > (r, t) && start.is_none_or(|start| end > start) {
                s
            } else {
                s + 1
            }
        }
    }
}
