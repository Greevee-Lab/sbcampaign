-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W832 (K11, K12, K13 applied): turn awards from scored battles, round rank,
-- carry-over into the next round, farm brake on ranking and war points, JAR
-- underdog bonus. Only used with [campaign] steelbound_rules (FORK.md
-- "Steelbound awards and carry-over"). Campaign data: a season reset empties
-- every table here.

-- ---- K13: points as applied ----------------------------------------------

-- What a result added to the leaderboard (user_points, the ten stats) or the
-- war tide (mission_points) after the farm brake; NULL = as reported (results
-- before this release, or applied when they arrived). The annulment
-- (gateway_annul.sql) takes back exactly these values.
ALTER TABLE gateway_result ADD COLUMN applied_points bigint[];
-- Number of the battle among the pilot's scored battles in its sector and
-- turn (1-based) when the farm brake was applied.
ALTER TABLE gateway_result ADD COLUMN farm_n smallint CHECK (farm_n >= 1);

-- Supply points the server owes a pilot but cannot pay itself (the game
-- computes and stores supply points in the pilot record): JAR underdog bonus
-- per won battle, carry-over of 10 % of the supply points, winner side bonus.
-- delivered_at stays NULL until a delivery path to the game exists (W832
-- report, open RE question).
CREATE TABLE sp_credit (
    credit_id    bigserial   PRIMARY KEY,
    player_id    uuid        NOT NULL,
    round        smallint    NOT NULL,
    turn         smallint    NOT NULL,
    reason       text        NOT NULL CHECK (reason IN ('jar_underdog', 'carryover_sp', 'winner_side')),
    amount       integer     NOT NULL CHECK (amount > 0),
    -- jar_underdog: the pilot's result of the won battle (once per result).
    result_id    bigint      UNIQUE,
    created_at   timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz,
    CHECK ((reason = 'jar_underdog') = (result_id IS NOT NULL))
);
-- Carry-over credits once per pilot and round.
CREATE UNIQUE INDEX sp_credit_round_once ON sp_credit (player_id, round, reason) WHERE reason <> 'jar_underdog';
CREATE INDEX sp_credit_open ON sp_credit (player_id) WHERE delivered_at IS NULL;

-- ---- K11: turn award places and round rank --------------------------------

-- Places of the turn awards (category 1 accuracy, 2 kill points, 3 win rate,
-- 4 base captures; the order of awards.rank1..rank4). Kept after the claim
-- (the awards row is deleted then): the round rank reads them.
CREATE TABLE award_place (
    round     smallint         NOT NULL,
    turn      smallint         NOT NULL CHECK (turn >= 1),
    player_id uuid             NOT NULL,
    category  smallint         NOT NULL CHECK (category BETWEEN 1 AND 4),
    place     integer          NOT NULL CHECK (place >= 1),
    score     double precision NOT NULL,
    -- The side the pilot played most in the turn.
    faction   faction          NOT NULL,
    PRIMARY KEY (round, turn, player_id, category)
);

-- Round rank per pilot at the round end. place NULL = no rank (fewer than 3
-- active turns). prize: 'first' (round prize 1 of the side), 'top10' (round
-- prize 2-3), 'top30' (round prize 4-10); prize_type = the VT.
CREATE TABLE round_rank (
    round        smallint NOT NULL,
    player_id    uuid     NOT NULL,
    faction      faction  NOT NULL,
    active_turns smallint NOT NULL CHECK (active_turns >= 0),
    score        integer  NOT NULL,
    kill_points  bigint   NOT NULL,
    place        integer  CHECK (place >= 1),
    prize        text     CHECK (prize IN ('first', 'top10', 'top30')),
    prize_type   smallint,
    PRIMARY KEY (round, player_id)
);

-- ---- K12: carry-over ------------------------------------------------------

-- One row per pilot with at least one active turn in the old round; round =
-- the new round. decided NULL: the pilot can still choose (until the end of
-- turn 1 of the new round), then 'pilot' or 'auto'.
CREATE TABLE carryover (
    round        smallint    NOT NULL,
    player_id    uuid        NOT NULL,
    ranked       boolean     NOT NULL,
    winner_side  boolean     NOT NULL,
    prize_type   smallint,
    prize_serial bigint,
    prize_faction faction,
    decided      text        CHECK (decided IN ('pilot', 'auto')),
    decided_at   timestamptz,
    PRIMARY KEY (round, player_id)
);

-- The pilot's VTs at the end of the old round that may be carried over
-- (Gen 1 and Gen 2); chosen = carried over into the garage of the new round.
CREATE TABLE carryover_vt (
    round      smallint NOT NULL,
    player_id  uuid     NOT NULL,
    faction    faction  NOT NULL,
    "type"     smallint NOT NULL,
    "serial"   bigint   NOT NULL,
    generation smallint NOT NULL CHECK (generation IN (1, 2)),
    -- Hangar value (K10) and Capcom price: the automatic choice takes the best.
    value      integer  NOT NULL DEFAULT 0,
    cost       integer  NOT NULL DEFAULT 0,
    chosen     boolean  NOT NULL DEFAULT false,
    PRIMARY KEY (round, "type", "serial")
);
CREATE INDEX carryover_vt_pilot ON carryover_vt (round, player_id);
