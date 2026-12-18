// SPDX-License-Identifier: AGPL-3.0-only
//! Advisory lock keys of the campaign database (W937: one list instead of
//! numbers spread over the queries). All are transaction locks
//! (`pg_advisory_xact_lock`), released at commit or rollback.
//!
//! Two-key locks `(class, key)`: the class says what is locked, the key which
//! one. The class numbers are the work items that introduced them and must
//! stay unique within this list. One-key locks (`bigint`) live in a space of
//! their own in PostgreSQL (they never meet a two-key lock): [`NAME`],
//! [`RATING`] and the lobby key claim of a pilot
//! (`hashtextextended('lobby_key_claim:' || player, 0)`, `ext::record_lobby_key`).

/// The battle assignment of one sector (key: `round * 1000 + turn * 10 +
/// map`, [`super::battle::assign`]): one battle per sector at a time.
pub const BATTLE_SECTOR: i32 = 820;

/// Hangar and account changes of one pilot (key: `hashtext(player)`,
/// [`super::hangar::lock_pilot`]); several pilots always in sorted order
/// ([`super::hangar::lock_pilots`]).
pub const PILOT: i32 = 830;

/// The open bot plans of one host (key: `hashtext(host)`,
/// `bot_plan::only_open_plan`): one open plan per host and turn.
pub const HOST_PLANS: i32 = 835;

/// The settlement of one host's bot-only battles (key: `hashtext(host)`,
/// `battle::settle_one`): two settlements never both see the same count.
pub const HOST_SETTLEMENT: i32 = 8351;

/// The war tide of one turn (key: `battle::turn_lock_key`): exclusive for the
/// war step of the turn change, shared for a settlement, so a battle counts
/// before the decision or not at all (W862).
pub const TURN_WAR: i32 = 862;

/// Display name changes of the instance, one at a time (`profile.rs`).
pub const NAME: i64 = 0x5374_6c43_6f72_654e; // "StlCoreN"

/// Rating writes of the instance, one at a time: the order of the updates
/// matters for Elo (`rating.rs`).
pub const RATING: i64 = 0x5342_454C_4F00_0001; // "SBELO" + 1
