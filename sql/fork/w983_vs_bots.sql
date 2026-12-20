-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W983 (#284): leaderboards "vs. bots", a part of their own next to the
-- leaderboards of addendum 6 (`meta.turn_pilot`, "vs. players").
--
-- One row per pilot and decided turn with battles against bots: the scored
-- bot-only battles (`battle.bot_only`, no human opponent) with a counted bot
-- result, within the cap per host and turn (`battle.ranked`). Such a battle
-- books nothing in `public.leaderboard` (W835: nobody cross-checks the
-- humans' own stats there), so this part is computed from the ledger
-- (src/campaign_core/leaderboard.rs `from_bot_battles`) and never mixed
-- into `meta.turn_pilot`, `meta.war_pilot` or the rankings.
--
-- Checked by the server: battles, wins (winner of the settlement),
-- missions (= battles), win streak, VTs, war points (booked, as
-- `applied_points`). As reported by the pilot's own result, not
-- cross-checked: hits, shots, kills, kill points, deaths, base captures,
-- captures, tip-overs.
--
-- Stored with the turn (leaderboard::record) like `meta.turn_pilot`, because
-- the season reset empties the ledger: the turn, round and war lists vs.
-- bots survive it. Hidden players are stored and left out by the export.
--
-- Rollback: the tables may stay (older code does not read them). After a
-- rollback and a new deploy of W983, let the turns of the running season be
-- computed again: UPDATE meta.turn SET bots = false WHERE season = <running>
-- (the next turn change recomputes them, deploy/README.md).

-- migrate.sh applies the file in one transaction: wait at most 5 s for the
-- lock of meta.turn (the turn change holds the war lock), then give up.
SET LOCAL lock_timeout = '5s';

CREATE TABLE meta.turn_pilot_bots (
    turn_end     timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    player       uuid        NOT NULL,
    -- The side of most of the pilot's battles against bots in the turn (the
    -- side of the settlement, `gateway_result.side`).
    side         text        CHECK (side IN ('hsd', 'prf', 'rb')),
    -- The order of public.leaderboard (hits, shots, kills, kill points,
    -- deaths, mission victories, missions, base captures, captures,
    -- tip-overs), summed over the pilot's own reports, except stats[6]: the
    -- battles the settlement says the pilot's side won, and stats[7]: the
    -- battles.
    stats        bigint[]    NOT NULL CHECK (cardinality(stats) = 10),
    war_points   bigint      NOT NULL DEFAULT 0,
    battles      integer     NOT NULL DEFAULT 0 CHECK (battles >= 0),
    streak_best  integer     NOT NULL DEFAULT 0 CHECK (streak_best >= 0),
    streak_head  integer     NOT NULL DEFAULT 0 CHECK (streak_head >= 0),
    streak_tail  integer     NOT NULL DEFAULT 0 CHECK (streak_tail >= 0),
    PRIMARY KEY (turn_end, player),
    CHECK (streak_best <= battles AND streak_head <= streak_best AND streak_tail <= streak_best)
);

-- The VTs of those battles (as meta.turn_pilot_vt).
CREATE TABLE meta.turn_pilot_bots_vt (
    turn_end     timestamptz NOT NULL,
    player       uuid        NOT NULL,
    vt_type      smallint    NOT NULL,
    battles      integer     NOT NULL CHECK (battles > 0),
    PRIMARY KEY (turn_end, player, vt_type),
    FOREIGN KEY (turn_end, player) REFERENCES meta.turn_pilot_bots (turn_end, player) ON DELETE CASCADE
);

-- The turn's part vs. bots is stored (`bots`) and its revision (computed
-- again after an annulment or at the end of the turn grace, as
-- `pilots_rev`). Turns stored before W983 have `bots = false`: the next turn
-- change computes the turns of the running season again (both parts); a turn
-- of an earlier season stays without (its ledger is gone).
ALTER TABLE meta.turn ADD COLUMN bots boolean NOT NULL DEFAULT false;
ALTER TABLE meta.turn ADD COLUMN bots_rev integer NOT NULL DEFAULT 0;
