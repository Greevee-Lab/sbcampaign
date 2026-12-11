-- SPDX-License-Identifier: AGPL-3.0-only
--
-- K05 (W821): campaign clock Season -> Round -> Turn.
--
-- A round has 8 turns of 7 days; the turn changes on Monday 06:00 UTC, a round
-- ends on Sunday (with that change) and the next round starts at once. A
-- season is a series of rounds (5, KONZEPT_KAMPAGNE.md §11.4) with its own war
-- map. settings (round, turn, period) stays the clock the game reads; these
-- tables add what the game does not know: seasons, start/end/status of every
-- round, and a journal of the turn change.
--
-- Only used with [campaign] steelbound_rules = true (src/campaign_core/takt.rs).
-- A season reset (fork/season_reset.sql) empties them with the campaign.

CREATE TABLE season (
    season_id  integer     GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Number of the season in this campaign, 1, 2, ...
    number     smallint    NOT NULL UNIQUE CHECK (number >= 1),
    started_at timestamptz NOT NULL,
    ended_at   timestamptz,
    status     text        NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'done')),
    CHECK ((status = 'done') = (ended_at IS NOT NULL))
);
-- At most one running season.
CREATE UNIQUE INDEX season_one_running ON season ((true)) WHERE status = 'running';

CREATE TABLE "round" (
    -- The game's round number (settings.round).
    round        smallint    PRIMARY KEY,
    season_id    integer     NOT NULL REFERENCES season (season_id),
    -- Number of the round inside its season, 1 .. 5.
    season_round smallint    NOT NULL CHECK (season_round >= 1),
    starts_at    timestamptz NOT NULL,
    -- End of turn 8 (planned; with a short test turn length the same rule in minutes).
    ends_at      timestamptz NOT NULL,
    status       text        NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'done')),
    UNIQUE (season_id, season_round),
    CHECK (ends_at > starts_at)
);
-- At most one running round.
CREATE UNIQUE INDEX round_one_running ON "round" ((true)) WHERE status = 'running';

-- Journal of the turn change: one row per finished step of the change at the
-- end of (round, turn). A step and its row are written in one transaction, so
-- a restart in the middle of a change skips what is done and repeats nothing.
CREATE TABLE takt_step (
    round   smallint    NOT NULL,
    turn    smallint    NOT NULL,
    step    text        NOT NULL,
    done_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (round, turn, step)
);
