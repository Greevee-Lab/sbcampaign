-- SPDX-License-Identifier: AGPL-3.0-only
--
-- K17 (W835): results of the bots of a campaign battle, and the link of a
-- bot plan (K16, battle_plan) to the extension channel (K04).
--
-- battle_plan gets
--   wire_id      the plan id on the wire (u64 as bigint): the low 64 bits of
--                the random (v4) plan_id, never 0, unique. The server always
--                looks a plan up by wire_id AND host_player_id (the identity
--                of the ticket), so a guessed id of another host finds nothing.
--   request_key  hash of the host and the lobby's shape (sides, slots, host's
--                VT; the other humans are unconfirmed claims and do not
--                count): the same shape gets the same plan while it is open
--                (no re-rolling of bot VTs).
--   map          the map of the request (the host's view; 0 = not known).
--   superseded_at  at most ONE open plan per host and turn: a request for
--                another shape supersedes the open one; a superseded plan
--                takes no result (it comes back if its shape is asked again).
--
-- bot_result: one row per plan (UNIQUE plan_id: every result is taken once).
-- Round, turn, sides and the plan's bot strength are copied from the plan,
-- never from the report. 'pending' until the battle of the host's report is
-- settled (campaign_core/battle.rs); then 'counted' (the bots count in that
-- battle: pairing, war points, Elo anchors) or 'rejected' (cross-check with
-- the humans' reports failed; audit row), 'unmatched' when no battle of the
-- host came in time; 'annulled' when the host's results were annulled
-- (annul_identity_results takes the bots' war points back too). Fallback results (no plan) are refused at the gateway
-- and never stored.
--
-- Campaign data (schema public): a season reset empties it. Players by value
-- only (no foreign key into the core). Never part of the public export.

ALTER TABLE battle_plan
    ADD COLUMN wire_id     bigint CHECK (wire_id <> 0),
    ADD COLUMN request_key text   CHECK (char_length(request_key) BETWEEN 1 AND 64),
    ADD COLUMN "map"       smallint,
    ADD COLUMN superseded_at timestamptz;

CREATE UNIQUE INDEX battle_plan_wire_idx ON battle_plan (wire_id) WHERE wire_id IS NOT NULL;
CREATE INDEX battle_plan_request_idx ON battle_plan (host_player_id, round, turn, request_key) WHERE request_key IS NOT NULL;

CREATE TABLE bot_result (
    result_id       bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    plan_id         uuid        NOT NULL UNIQUE REFERENCES battle_plan (plan_id) ON DELETE CASCADE,
    host_player_id  uuid        NOT NULL,
    identity_id     uuid        NOT NULL,
    received_at     timestamptz NOT NULL,
    -- From the plan.
    round           smallint    NOT NULL,
    turn            smallint    NOT NULL,
    "map"           smallint,
    side0           faction     NOT NULL,
    side1           faction     NOT NULL,
    humans0         smallint    NOT NULL,
    humans1         smallint    NOT NULL,
    strength0       smallint,
    strength1       smallint,
    -- From the report: 0 draw (also the time end, code 6), 1 side 0, 2 side 1.
    winner          smallint    NOT NULL CHECK (winner IN (0, 1, 2)),
    -- No human opponent reported (the bots were a party of the pairing).
    bot_only        boolean     NOT NULL DEFAULT false,
    status          text        NOT NULL DEFAULT 'pending'
                                CHECK (status IN ('pending', 'counted', 'rejected', 'unmatched', 'annulled')),
    battle_id       bigint      REFERENCES battle (battle_id) ON DELETE SET NULL,
    -- Short reason code of 'rejected' / 'unmatched'.
    note            text,
    settled_at      timestamptz,
    CHECK ((status = 'pending') = (settled_at IS NULL))
);

CREATE INDEX bot_result_pending_idx ON bot_result (host_player_id, round, turn, received_at) WHERE status = 'pending';
CREATE INDEX bot_result_battle_idx ON bot_result (battle_id);

CREATE TABLE bot_result_bot (
    result_id   bigint   NOT NULL REFERENCES bot_result (result_id) ON DELETE CASCADE,
    idx         smallint NOT NULL,
    side        smallint NOT NULL CHECK (side IN (0, 1)),
    vt_type     smallint NOT NULL,
    kills       smallint NOT NULL CHECK (kills >= 0),
    losses      smallint NOT NULL CHECK (losses >= 0),
    bases       smallint NOT NULL CHECK (bases >= 0),
    -- War points applied for this bot (counted results, after the farm brake).
    war_points  integer,
    PRIMARY KEY (result_id, idx)
);

-- K17 (W835, decisions of the coordinator 12.12.): a bot-only battle (no
-- human opponent reported, the bots were a party) counts only for the fixed
-- war points, the war (sector wins), the Elo (bot anchors) and the battle
-- count of the purchase limits; never for ranking/statistics points, turn
-- awards, round rank, claims or underdog activity (the humans' own stats are
-- not checked by anybody). Up to [campaign] bot_only_battles_per_turn per
-- host and turn; above it not even war points or the purchase count
-- (ranked = false), the Elo still.
--   battle_scored / battle_scored_pilot: scored battles with a human on both
--     sides (awards, round rank, claims, underdog, farm brake);
--   battle_counted_pilot: also the bot-only battles up to the cap (battle
--     count of the purchase limits);
--   the Elo reads the battle tables itself.
ALTER TABLE battle ADD COLUMN ranked boolean NOT NULL DEFAULT true;
ALTER TABLE battle ADD COLUMN bot_only boolean NOT NULL DEFAULT false;

CREATE OR REPLACE VIEW battle_scored AS
SELECT b.battle_id, b.round, b.turn, b."map", b.opened_at, b.settled_at, b.winner, b.draw, b.note
FROM battle b
WHERE b.outcome = 'scored' AND b.ranked AND NOT b.bot_only;

CREATE OR REPLACE VIEW battle_scored_pilot AS
SELECT b.battle_id, b.round, b.turn, b."map", b.settled_at,
       g.result_id, g.player_id, g.identity_id, g.faction, g.side,
       CASE WHEN b.draw THEN NULL ELSE g.side = b.winner END AS won,
       v.vt_type, g.points
FROM battle b
JOIN gateway_result g ON g.battle_id = b.battle_id AND g.kind = 'user_points' AND g.annulled_at IS NULL
LEFT JOIN battle_vt v ON v.result_id = g.result_id
WHERE b.outcome = 'scored' AND b.ranked AND NOT b.bot_only;

CREATE VIEW battle_counted_pilot AS
SELECT b.battle_id, b.round, b.turn, b."map", b.settled_at, b.bot_only,
       g.result_id, g.player_id, g.identity_id, g.faction, g.side
FROM battle b
JOIN gateway_result g ON g.battle_id = b.battle_id AND g.kind = 'user_points' AND g.annulled_at IS NULL
WHERE b.outcome = 'scored' AND b.ranked;

-- W835 (review of the extension channel, M1): side_counts reads accepted game
-- writes of the last day / turn; without this index every request scanned
-- audit_log.
CREATE INDEX audit_log_game_write_idx ON audit_log (at) WHERE action = 'game_write' AND outcome = 'ok';
