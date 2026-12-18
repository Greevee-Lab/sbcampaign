-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W937 Block 3 (review W945 K3): the structures the base schema kept only so
-- that it equals the schema of the old migrations go. Nothing reads or
-- writes them since the campaign restart with 0.10.0 (new database):
--
--   meta.war.model           region model of the wars before W880 (with its
--                            CHECK model IN ('regions', 'fields')); every war
--                            is a field war, the public export writes
--                            "model": "fields" as a constant (format unchanged)
--   meta.turn.change_*       the region change of a turn in the region model
--                            (with the CHECKs turn_check, turn_check2 and
--                            turn_change_complete); the export writes
--                            "change": null as before (format unchanged)
--   meta.war_pilot_legacy    the legacy base of the war sums before W880
--                            addendum 8 (always empty)
--   core.split_report        the report of the core split of 2026 (always
--                            empty)
--
-- The first `once` file after the base (FORK.md "Base schema (W937)").

ALTER TABLE meta.war DROP COLUMN model;

ALTER TABLE meta.turn
    DROP CONSTRAINT turn_check,
    DROP CONSTRAINT turn_check2,
    DROP CONSTRAINT turn_change_complete,
    DROP COLUMN change_region,
    DROP COLUMN change_from,
    DROP COLUMN change_to,
    DROP COLUMN change_hq;

DROP TABLE meta.war_pilot_legacy;
DROP TABLE core.split_report;
