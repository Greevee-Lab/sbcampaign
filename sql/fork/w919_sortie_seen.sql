-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W919 Nachtrag 3: the last sortie (VtSortie) the gateway saw of a pilot, also
-- one with VTs the server does not know in his garage (battle_vt keeps only
-- owned VTs, for the capture check). The game saves the pilot (0x5024) with
-- the pay before it reports the battle (0x5026); a save after such a sortie
-- waits for the settlement like one after a recorded sortie
-- (src/campaign_core/checks.rs, battle_pending). Example: a VT taken from the
-- pilot by a capture the server let through (capture observed) is still in
-- his game; his next battle with it was not recorded, so his honest save was
-- corrected by that battle's pay. Nachtrag 4: only the oldest sortie without
-- a result counts within the window (gateway.rs), so repeated sorties cannot
-- keep saves waiting beyond it.

ALTER TABLE sp_account
    -- Time of the last VtSortie of the pilot; NULL = none seen.
    ADD COLUMN IF NOT EXISTS sortie_at timestamptz;
