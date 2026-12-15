// SPDX-License-Identifier: AGPL-3.0-only
//! W880 (addendum 5): the theatre map of a campaign round ("War situation"
//! screen of the game): which of its 103 hex fields belongs to which side.
//!
//! The game hands out one field per percent of war influence: HSD, PRF and RB
//! take turns picking their next free field from a fixed priority list, then a
//! few cosmetic swaps apply for some pairs of percentages; a side that is not
//! in the war yet gives way to a stand-in field, and every side in the war
//! holds its base field. The same rule as `forceOwners` of the steelcore web
//! page and `lmi_owners` of the Steelbound client.
//!
//! The priority lists and swaps are the game's own tables. They are **not**
//! part of this repository: the server reads them from a data file outside
//! of it (`[public] theatre_tables`, made by `tools/theatre_tables.py` from
//! the operator's `loc.xbe`), the raw table block of the game, checked by
//! length and SHA-256. Without the file the export has no theatre result
//! (logged; nothing else changes).

use sha2::{Digest, Sha256};
use std::path::Path;

/// Hex fields of the theatre map.
pub const CELLS: usize = 103;
/// Entries of one priority list.
pub const PRIO_LEN: usize = 100;
/// Swap entries (HSD %, PRF %, field a, field b).
pub const SWAPS: usize = 214;
/// The table block: three priority lists (stride 100), then the swaps at 0x130.
pub const BLOCK_LEN: usize = 0x488;
const PRIO_STRIDE: usize = 100;
const SWAP_OFF: usize = 0x130;
/// SHA-256 of the block in the game (the same check as the client).
pub const BLOCK_SHA256: &str = "09e5acc69cd221a8c91d72bc026f2868f201b821a11cba065f0380e523bc2d82";
/// Base field of HSD, PRF, RB (map layout, not a game table).
pub const BASES: [usize; 3] = [51, 63, 8];
/// Before RB joins, field `RB_PROXY.0` shows the owner of field `RB_PROXY.1`.
pub const RB_PROXY: (usize, usize) = (8, 2);
/// Default path of the data file.
pub const DEFAULT_PATH: &str = "/var/lib/steelcore/theatre-tables.bin";

/// The game's allocation tables (checked: every field number is on the map).
#[derive(Clone, PartialEq, Eq)]
pub struct Tables {
    prio: [[u8; PRIO_LEN]; 3],
    swaps: Vec<[u8; 4]>,
}

impl std::fmt::Debug for Tables {
    // No table contents in logs or panics.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tables { .. }")
    }
}

impl Tables {
    /// Read a table block without the SHA-256 check (tests use synthetic
    /// blocks): length and every field number are checked.
    pub fn parse(block: &[u8]) -> Result<Self, String> {
        if block.len() != BLOCK_LEN {
            return Err(format!("table block has {} bytes, expected {BLOCK_LEN}", block.len()));
        }
        let mut prio = [[0u8; PRIO_LEN]; 3];
        for (s, list) in prio.iter_mut().enumerate() {
            list.copy_from_slice(&block[s * PRIO_STRIDE..s * PRIO_STRIDE + PRIO_LEN]);
            if list.iter().any(|&c| usize::from(c) >= CELLS) {
                return Err("priority list names a field outside the map".into());
            }
        }
        let swaps: Vec<[u8; 4]> =
            block[SWAP_OFF..].chunks_exact(4).map(|w| [w[0], w[1], w[2], w[3]]).collect();
        if swaps.len() != SWAPS || swaps.iter().any(|w| usize::from(w[2]) >= CELLS || usize::from(w[3]) >= CELLS) {
            return Err("swap names a field outside the map".into());
        }
        Ok(Self { prio, swaps })
    }

    /// The game's block: [`parse`](Self::parse) after the SHA-256 check.
    pub fn from_game_block(block: &[u8]) -> Result<Self, String> {
        if block.len() != BLOCK_LEN {
            return Err(format!("table block has {} bytes, expected {BLOCK_LEN}", block.len()));
        }
        let sha: String = Sha256::digest(block).iter().map(|b| format!("{b:02x}")).collect();
        if sha != BLOCK_SHA256 {
            return Err("table block does not match the game's tables (SHA-256)".into());
        }
        Self::parse(block)
    }

    /// Read the data file (see the module text).
    pub fn load(path: &Path) -> Result<Self, String> {
        use std::io::Read;
        let err = |e: std::io::Error| format!("{}: {e}", path.display());
        // Review N5/N6 (W880 addendum 7): checks on the open handle, never
        // more than one byte past the block read (no race between a check of
        // the path and the read, no unbounded read of a wrong file).
        // Addendum 8: before opening, the path itself must be a regular file
        // (not followed: a FIFO or device would block or never end the open).
        if !std::fs::symlink_metadata(path).map_err(err)?.is_file() {
            return Err(format!("{}: not a regular file", path.display()));
        }
        let file = std::fs::File::open(path).map_err(err)?;
        if !file.metadata().map_err(err)?.is_file() {
            return Err(format!("{}: not a regular file", path.display()));
        }
        let mut block = Vec::with_capacity(BLOCK_LEN + 1);
        file.take(BLOCK_LEN as u64 + 1).read_to_end(&mut block).map_err(err)?;
        if block.len() != BLOCK_LEN {
            return Err(format!("{}: {} bytes or more, expected {BLOCK_LEN}", path.display(), block.len()));
        }
        Self::from_game_block(&block).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// [`Tables::load`] for the export: `None` with one line on stderr when the
/// file is missing or wrong (the export then has no theatre result).
pub fn load_for_export(path: &Path) -> Option<std::sync::Arc<Tables>> {
    match Tables::load(path) {
        Ok(t) => Some(std::sync::Arc::new(t)),
        Err(e) => {
            eprintln!("public export: theatre tables not loaded ({e}); exporting without the theatre map");
            None
        }
    }
}

/// Owner (side index) of every field for the war influence `inf` (percent per
/// side) and the sides in the war; `None` = no side.
pub fn owners(t: &Tables, inf: [i64; 3], in_war: [bool; 3]) -> [Option<usize>; CELLS] {
    let mut own: [Option<usize>; CELLS] = [None; CELLS];
    let mut left = [0i64; 3];
    let mut ptr = [0usize; 3];
    for s in 0..3 {
        left[s] = if in_war[s] { inf[s].clamp(0, 100) } else { 0 };
    }
    let sum: i64 = left.iter().sum();
    if sum > 100 {
        left[0] = (left[0] - (sum - 100)).max(0);
    }
    let mut guard = 0;
    while left.iter().any(|&l| l != 0) && guard < 400 {
        guard += 1;
        for s in 0..3 {
            if left[s] == 0 {
                continue;
            }
            while ptr[s] < PRIO_LEN && own[usize::from(t.prio[s][ptr[s]])].is_some() {
                ptr[s] += 1;
            }
            if ptr[s] >= PRIO_LEN {
                left[s] = 0;
                continue;
            }
            own[usize::from(t.prio[s][ptr[s]])] = Some(s);
            ptr[s] += 1;
            left[s] -= 1;
        }
    }
    let (h, p) = (inf[0], inf[1]);
    for w in &t.swaps {
        if i64::from(w[0]) == h && i64::from(w[1]) == p {
            own.swap(usize::from(w[2]), usize::from(w[3]));
        }
    }
    if !in_war[2] {
        own[RB_PROXY.0] = own[RB_PROXY.1];
    }
    for s in 0..3 {
        if in_war[s] {
            own[BASES[s]] = Some(s);
        }
    }
    own
}
