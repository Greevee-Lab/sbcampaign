-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W880: the open war on a board of fields, rule b (KRIEG_UND_KAMPAGNE.md 2.4
-- and 7.1). Additive to fork/w822_meta_map.sql; rules in
-- src/campaign_core/meta_map.rs.
--
-- - Every region has 3 fields; meta.region keeps the owner and gets the
--   fields per side and neutral. Migration: every region of every war gets 3
--   fields of its owner (the running war goes on from there; ended wars keep
--   their final state). Only rows without fields are filled, so running the
--   statements again changes nothing.
-- - meta.war.model: 'regions' for wars fought before W880 (their turns moved
--   whole regions, meta.turn.change_*), 'fields' for the running and every
--   new war.
-- - Rule b: when one side holds every field the war is decided
--   (meta.war.decided_*); the board freezes and the war ends with the end of
--   the round (after turn 8). meta.turn.war_won now means "a side holds
--   everything after this turn" (region model: the war ended with it; field
--   model: the war was decided by it); war_ended marks the turn with which a
--   war ended, frozen the turns between decision and end.
-- - meta.turn_take: the fields that changed hands in a turn of the field
--   model, in order.
-- Glory only: nothing here feeds money, VTs or prices.

ALTER TABLE meta.war ADD COLUMN IF NOT EXISTS model text NOT NULL DEFAULT 'regions'
    CHECK (model IN ('regions', 'fields'));
ALTER TABLE meta.war ADD COLUMN IF NOT EXISTS decided_side text CHECK (decided_side IN ('hsd', 'prf', 'rb'));
ALTER TABLE meta.war ADD COLUMN IF NOT EXISTS decided_turn_end timestamptz;
ALTER TABLE meta.war ADD COLUMN IF NOT EXISTS decided_week integer;
ALTER TABLE meta.war ADD COLUMN IF NOT EXISTS decided_season smallint;
ALTER TABLE meta.war ADD COLUMN IF NOT EXISTS decided_round smallint;
ALTER TABLE meta.war ADD COLUMN IF NOT EXISTS decided_turn smallint;
ALTER TABLE meta.war DROP CONSTRAINT IF EXISTS war_decided_complete;
ALTER TABLE meta.war ADD CONSTRAINT war_decided_complete CHECK (
    (decided_side IS NULL) = (decided_turn_end IS NULL)
    AND (decided_side IS NULL) = (decided_week IS NULL)
    AND (decided_side IS NULL) = (decided_season IS NULL)
    AND (decided_side IS NULL) = (decided_round IS NULL)
    AND (decided_side IS NULL) = (decided_turn IS NULL));

-- The running war goes on in the field model; new wars too.
UPDATE meta.war SET model = 'fields' WHERE ended_at IS NULL AND model = 'regions';
ALTER TABLE meta.war ALTER COLUMN model SET DEFAULT 'fields';

ALTER TABLE meta.region ADD COLUMN IF NOT EXISTS hsd smallint;
ALTER TABLE meta.region ADD COLUMN IF NOT EXISTS prf smallint;
ALTER TABLE meta.region ADD COLUMN IF NOT EXISTS rb smallint;
ALTER TABLE meta.region ADD COLUMN IF NOT EXISTS neutral smallint;
UPDATE meta.region SET
    hsd = CASE WHEN owner = 'hsd' THEN 3 ELSE 0 END,
    prf = CASE WHEN owner = 'prf' THEN 3 ELSE 0 END,
    rb = CASE WHEN owner = 'rb' THEN 3 ELSE 0 END,
    neutral = CASE WHEN owner IS NULL THEN 3 ELSE 0 END
WHERE hsd IS NULL OR prf IS NULL OR rb IS NULL OR neutral IS NULL;
ALTER TABLE meta.region ALTER COLUMN hsd SET NOT NULL;
ALTER TABLE meta.region ALTER COLUMN prf SET NOT NULL;
ALTER TABLE meta.region ALTER COLUMN rb SET NOT NULL;
ALTER TABLE meta.region ALTER COLUMN neutral SET NOT NULL;
ALTER TABLE meta.region DROP CONSTRAINT IF EXISTS region_fields;
ALTER TABLE meta.region ADD CONSTRAINT region_fields CHECK (
    hsd >= 0 AND prf >= 0 AND rb >= 0 AND neutral >= 0 AND hsd + prf + rb + neutral = 3);

ALTER TABLE meta.turn ADD COLUMN IF NOT EXISTS fields_due smallint NOT NULL DEFAULT 0
    CHECK (fields_due BETWEEN 0 AND 3);
ALTER TABLE meta.turn ADD COLUMN IF NOT EXISTS frozen boolean NOT NULL DEFAULT false;
ALTER TABLE meta.turn ADD COLUMN IF NOT EXISTS war_ended boolean NOT NULL DEFAULT false;
-- Region model: a won war ended with the turn that won it.
UPDATE meta.turn t SET war_ended = true
FROM meta.war w
WHERE t.war = w.war AND w.model = 'regions' AND t.war_won AND NOT t.war_ended;
-- war_won no longer needs a region change (field model: the takes are in
-- meta.turn_take). Replace W822's check by the same check without war_won.
DO $$
DECLARE c text;
BEGIN
    FOR c IN
        SELECT conname FROM pg_constraint
        WHERE conrelid = 'meta.turn'::regclass AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%change_region IS NOT NULL%war_won%'
    LOOP
        EXECUTE format('ALTER TABLE meta.turn DROP CONSTRAINT %I', c);
    END LOOP;
END $$;
ALTER TABLE meta.turn DROP CONSTRAINT IF EXISTS turn_change_complete;
ALTER TABLE meta.turn ADD CONSTRAINT turn_change_complete CHECK (
    change_region IS NOT NULL OR (change_from IS NULL AND NOT change_hq));

CREATE TABLE IF NOT EXISTS meta.turn_take (
    turn_end   timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    -- Order of the fields within the turn, 1, 2, 3.
    seq        smallint    NOT NULL CHECK (seq BETWEEN 1 AND 3),
    region     text        NOT NULL,
    from_side  text        CHECK (from_side IN ('hsd', 'prf', 'rb')),
    to_side    text        NOT NULL CHECK (to_side IN ('hsd', 'prf', 'rb')),
    PRIMARY KEY (turn_end, seq),
    CHECK (from_side IS DISTINCT FROM to_side)
);

-- W880 addendum 2 (KRIEG_UND_KAMPAGNE.md 8.5): island memory. The winner of
-- every played sector of a decided turn (sector index of the round 0..23,
-- strict leader from wartide as the turn's score; NULL: no strict leader).
-- meta.turn.sectors marks the turns whose sectors are stored. Turns of the
-- running season decided before W880 are filled in from public.wartide by
-- the next turn change (meta_store::record_sectors); earlier seasons stay
-- unknown (their wartide is gone). Orders and stakes (8.2/8.3) are not
-- stored: they follow from the board at the start of a round.
ALTER TABLE meta.turn ADD COLUMN IF NOT EXISTS sectors boolean NOT NULL DEFAULT false;
CREATE TABLE IF NOT EXISTS meta.turn_sector (
    turn_end   timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    sector     smallint    NOT NULL CHECK (sector BETWEEN 0 AND 23),
    winner     text        CHECK (winner IN ('hsd', 'prf', 'rb')),
    PRIMARY KEY (turn_end, sector)
);
