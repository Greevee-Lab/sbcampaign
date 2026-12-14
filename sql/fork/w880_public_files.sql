-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W880 addendum 7 (review of addenda 5/6): the two bounded exceptions to the
-- immutable leaderboard and archive files of the export (docs/SCHEMA2.md
-- "Rewritten files").
--
-- meta.public_file: per written file below war/ (path relative to war/) the
-- players it contains, the decided turns it covers with their revision
-- (meta.turn.pilots_rev) when it was written. The export (meta_export) writes
-- a file again when one of its players is hidden now (banned account or
-- suspended identity) or one of its turns was computed again after an
-- annulment since (another pilots_rev). It is the only table the export
-- writes.
--
-- meta.turn_annulled: the annulled ledger rows already reflected in a decided
-- turn (its stored pilots and the war sums of meta.war_pilot were read after
-- the annulment). A row annulled later is not in it: the turn job
-- (leaderboard::refresh_annulled) then computes the pilots of the turn again,
-- takes the annulled stats off meta.war_pilot and adds the row here.
-- Filled once below with every annulled row of the decided turns of the
-- latest season, so nothing annulled before this migration counts twice.
CREATE TABLE IF NOT EXISTS meta.public_file (
    path        text        PRIMARY KEY CHECK (path <> '' AND length(path) <= 200),
    players     uuid[]      NOT NULL,
    turns       timestamptz[] NOT NULL,
    revs        integer[]   NOT NULL CHECK (cardinality(revs) = cardinality(turns)),
    written_at  timestamptz NOT NULL
);
ALTER TABLE meta.turn ADD COLUMN IF NOT EXISTS pilots_rev integer NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS meta.turn_annulled (
    turn_end   timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    result_id  bigint      NOT NULL,
    PRIMARY KEY (turn_end, result_id)
);
INSERT INTO meta.turn_annulled (turn_end, result_id)
SELECT t.turn_end, g.result_id
FROM meta.turn t
JOIN public.gateway_result g ON g.round = t.round AND g.turn = t.turn AND g.annulled_at IS NOT NULL
WHERE t.season = (SELECT season FROM meta.turn ORDER BY turn_end DESC LIMIT 1)
ON CONFLICT DO NOTHING;
-- The turn job looks for annulled rows on every run: only those are indexed.
CREATE INDEX IF NOT EXISTS gateway_result_annulled_turn ON public.gateway_result (round, turn) WHERE annulled_at IS NOT NULL;
