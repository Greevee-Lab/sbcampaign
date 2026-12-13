// SPDX-License-Identifier: AGPL-3.0-only
//! Operation names of the rounds (W880; KRIEG_UND_KAMPAGNE.md 2.2 and 7.1).
//!
//! Every round is an operation: "Operation" + a code word, in alphabetical
//! order over the rounds of the campaign (round 1 Ashfall, round 2 Basalt,
//! ...). The name follows from the round counter alone, so it needs no input
//! and no storage, and the test campaign gets the same list.
//!
//! After Z the list starts over with a Roman numeral: round 27 is "Operation
//! Ashfall II", round 53 "Operation Ashfall III". Why: the first letter still
//! shows the order within a pass, the numeral tells two operations of the
//! same name apart (archives, Hall of Fame), and no second word list has to
//! be checked against real operations. A second list can replace the
//! numerals later without changing the first 26 names.

/// The code words, A to Z ("Ullage" instead of "Umber", a bot call sign).
pub const CODE_WORDS: [&str; 26] = [
    "Ashfall", "Basalt", "Cobalt", "Drumfire", "Emberline", "Foxglove", "Graphite", "Halyard", "Ironbark",
    "Jadeite", "Kestrel", "Lodestone", "Meridian", "Nightjar", "Obsidian", "Pumice", "Quarry", "Rimfrost",
    "Saltmarsh", "Tamarack", "Ullage", "Verdigris", "Wolfram", "Xenolith", "Yarrow", "Zephyr",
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

/// The code word of round `round` (1, 2, ...): "Ashfall", ..., "Zephyr",
/// "Ashfall II", ... None for a round below 1.
pub fn code_word(round: i16) -> Option<String> {
    if round < 1 {
        return None;
    }
    let i = (round - 1) as u32;
    let word = CODE_WORDS[(i % 26) as usize];
    let pass = i / 26 + 1;
    Some(if pass == 1 { word.to_string() } else { format!("{word} {}", roman(pass)) })
}

/// "Operation <code word>" of round `round`; None for a round below 1.
pub fn operation_name(round: i16) -> Option<String> {
    code_word(round).map(|w| format!("Operation {w}"))
}
