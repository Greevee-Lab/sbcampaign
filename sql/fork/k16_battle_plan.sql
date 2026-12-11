-- SPDX-License-Identifier: AGPL-3.0-only
--
-- K16 (W823): bot plans of campaign battles (Steelbound campaign concept
-- §2.1, §12.2, §12.3).
--
-- The host asks when the mission starts (bot_plan_req over the extension
-- channel); the server picks the bot VTs and the bot strength per side and
-- answers with the plan and its id. One row per plan: the input it was
-- computed from (lobby, players' Elo, catalog, sorties for the weights), the
-- plan, the predicted win chance of side 0 and the version of the bot strength
-- table. The plan is a pure function of input and plan id, so the server can
-- recompute every plan (src/campaign_core/bot_plan.rs).
--
-- Campaign data (schema public): a season reset empties it. Players are named
-- by value only (host_player_id, player ids inside input), no foreign key into
-- the core (fork/core_split.sql). The input holds players' Elo: admin data,
-- never exported (the public export does not read this table).

CREATE TABLE battle_plan (
    plan_id         uuid             PRIMARY KEY,
    created_at      timestamptz      NOT NULL DEFAULT now(),
    -- The player whose host asked for the plan.
    host_player_id  uuid,
    round           smallint         NOT NULL,
    turn            smallint         NOT NULL,
    table_version   text             NOT NULL CHECK (char_length(table_version) BETWEEN 1 AND 64),
    -- Predicted win chance of side 0 (the first side of the request).
    win_chance      double precision NOT NULL CHECK (win_chance BETWEEN 0 AND 1),
    -- A side with bots sits at an end of the strength scale (0 or 300).
    at_limit        boolean          NOT NULL,
    input           jsonb            NOT NULL,
    plan            jsonb            NOT NULL
);
CREATE INDEX battle_plan_created_idx ON battle_plan (created_at);
