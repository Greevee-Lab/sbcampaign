-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W880 addendum 6: leaderboards of every decided turn, the source of the
-- turn, round and war leaderboards of the export (meta_export: turn and
-- round files, the full war leaderboard). One row per pilot and decided
-- turn, written with the turn (meta_store::record_pilots) from the
-- verified results only: public.leaderboard (the ten sums), the booked war
-- points of the pilot's mission reports, the booked battles (applied, not
-- annulled, identity not suspended), their wins in order (win streak as
-- best / leading / trailing run and "every battle won", so turns combine
-- exactly) and the VTs of those battles (meta.turn_pilot_vt). Hidden
-- players are stored like meta.war_pilot and left out by the export.
-- meta.turn.pilots marks the turns whose pilots are stored. Turns of the
-- running season decided before addendum 6 are filled in by the next turn
-- change; earlier seasons stay unknown (their leaderboard is gone).
ALTER TABLE meta.turn ADD COLUMN IF NOT EXISTS pilots boolean NOT NULL DEFAULT false;
CREATE TABLE IF NOT EXISTS meta.turn_pilot (
    turn_end     timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    player       uuid        NOT NULL,
    side         text        CHECK (side IN ('hsd', 'prf', 'rb')),
    -- stat1..stat10 of public.leaderboard (hits, shots, kills, kill points,
    -- deaths, mission victories, missions, base captures, captures, tip-overs).
    stats        bigint[]    NOT NULL CHECK (cardinality(stats) = 10),
    war_points   bigint      NOT NULL DEFAULT 0,
    battles      integer     NOT NULL DEFAULT 0 CHECK (battles >= 0),
    streak_best  integer     NOT NULL DEFAULT 0 CHECK (streak_best >= 0),
    streak_head  integer     NOT NULL DEFAULT 0 CHECK (streak_head >= 0),
    streak_tail  integer     NOT NULL DEFAULT 0 CHECK (streak_tail >= 0),
    PRIMARY KEY (turn_end, player),
    CHECK (streak_best <= battles AND streak_head <= streak_best AND streak_tail <= streak_best)
);
CREATE TABLE IF NOT EXISTS meta.turn_pilot_vt (
    turn_end     timestamptz NOT NULL,
    player       uuid        NOT NULL,
    vt_type      smallint    NOT NULL,
    battles      integer     NOT NULL CHECK (battles > 0),
    PRIMARY KEY (turn_end, player, vt_type),
    FOREIGN KEY (turn_end, player) REFERENCES meta.turn_pilot (turn_end, player) ON DELETE CASCADE
);
