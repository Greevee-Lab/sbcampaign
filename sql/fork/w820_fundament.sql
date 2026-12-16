-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W820 (K01-K03): result pairing, server checks of supply points, purchases
-- and captures (additive).
--
-- K01 battles (#205). The game has no match id: the pilots of one battle
-- report at its end, each console on its own. A battle is every report of
-- the same round, turn and map within MATCH_WINDOW (120 s) of the battle's
-- first report, each pilot at most once (the grouping of W529,
-- campaign_core/public.rs group_matches). The gateway assigns every ledger
-- row to a battle when it arrives; once the window is over the battle is
-- settled (campaign_core/battle.rs): paired or not, winner, conflict rule.
-- War points (AddMissionPoint -> wartide) are applied at settlement and only
-- for scored battles (when [server_checks] paired_results is on; otherwise
-- they are applied at once, as before, and applied_at is set at once).
--
-- K02 supply point account (#207): the server's upper bound of a pilot's
-- supply points (Pilot+0x464), see campaign_core/checks.rs.
--
-- Contents: numbers and times the campaign stores anyway. No names, no pilot
-- data. Campaign data: a season reset empties these tables like every table
-- in schema public. Never part of the public export.

CREATE TABLE battle (
    battle_id   bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    round       smallint    NOT NULL,
    turn        smallint    NOT NULL,
    "map"       smallint    NOT NULL,
    -- The first report of the battle; the window runs from here.
    opened_at   timestamptz NOT NULL,
    settled_at  timestamptz,
    -- scored: both sides reported and the result is clear (or resolved by
    -- majority); unpaired: only one side reported; annulled: conflict with a
    -- tie of the reports.
    outcome     text        CHECK (outcome IN ('scored', 'unpaired', 'annulled')),
    -- Winner side of a scored battle; NULL with draw = true, or not scored.
    winner      faction,
    draw        boolean     NOT NULL DEFAULT false,
    -- Short reason code: consistent, majority, tie, one_side, no_result.
    note        text,
    -- W911: the lobby key of every report in the battle (see lobby_key_claim).
    lobby_key   bytea       NOT NULL CHECK (octet_length(lobby_key) = 16),
    CHECK ((settled_at IS NULL) = (outcome IS NULL))
);

CREATE INDEX battle_open_idx ON battle (round, turn, "map", opened_at) WHERE settled_at IS NULL;

ALTER TABLE gateway_result
    ADD COLUMN battle_id  bigint REFERENCES battle (battle_id) ON DELETE SET NULL,
    -- When the row was applied to the upstream tables (leaderboard, wartide).
    -- NULL: a war point report waiting for its battle, or not counted.
    ADD COLUMN applied_at timestamptz,
    -- The side a pilot fought for (user_points), set at settlement. Equal to
    -- faction except for JAR mercenaries, whose side comes from the pairing.
    ADD COLUMN side       faction,
    -- W911: the lobby key the pilot claimed for this mission (the result is
    -- refused without one); a battle only takes reports of its own key.
    -- W920: NOT NULL from the start, no transition (the schema needs a new
    -- database, deploy/README).
    ADD COLUMN lobby_key  bytea NOT NULL CHECK (octet_length(lobby_key) = 16);

-- Every row before this migration was applied when it arrived.
UPDATE gateway_result SET applied_at = at;

CREATE INDEX gateway_result_battle_idx ON gateway_result (battle_id);

-- W911: lobby keys. The original result reports carry nothing that tells the
-- lobby, so two lobbies on the same map inside the match window would become
-- one battle (W910). A Steelbound host draws a random 16-byte key for every
-- mission and hands it to its members over the lobby's encrypted rule
-- channel; every pilot sends it over his own extension connection
-- (`lobby_key`, bound to the ticket identity) and it lands here. The
-- gateway refuses a result report of a pilot without a claim inside the
-- sortie window (audit 'no_lobby_key'); the report carries the newest claim
-- (gateway_result.lobby_key) and a battle only takes reports of its own key
-- (battle.lobby_key, src/campaign_core/battle.rs). The key is random, not
-- personal, never exported. Claims older than the sortie window are deleted
-- when the pilot sends a new one; a season reset empties the table. A
-- repeat of the same key only renews `at` (W920, ON CONFLICT).
CREATE TABLE lobby_key_claim (
    claim_id   bigserial   PRIMARY KEY,
    player_id  uuid        NOT NULL,
    lobby_key  bytea       NOT NULL CHECK (octet_length(lobby_key) = 16 AND lobby_key <> '\x00000000000000000000000000000000'::bytea),
    at         timestamptz NOT NULL DEFAULT now(),
    -- W920: one row per pilot and key; a repeat only renews `at`.
    UNIQUE (player_id, lobby_key)
);
CREATE INDEX lobby_key_claim_player_idx ON lobby_key_claim (player_id, at DESC);

-- ---- K01: scored battles, the interface for W822 (map) and W823 (Elo) ----

-- One row per scored battle (paired, winner or draw).
CREATE VIEW battle_scored AS
SELECT b.battle_id, b.round, b.turn, b."map", b.opened_at, b.settled_at, b.winner, b.draw, b.note
FROM battle b
WHERE b.outcome = 'scored';

-- One row per pilot of a scored battle (the pilot's user_points report).
-- side = the side the pilot fought for (JAR: resolved side, NULL if the
-- pairing could not tell); won = the battle result for that side.
CREATE VIEW battle_scored_pilot AS
SELECT b.battle_id, b.round, b.turn, b."map", b.settled_at,
       g.result_id, g.player_id, g.identity_id, g.faction, g.side,
       CASE WHEN b.draw THEN NULL ELSE g.side = b.winner END AS won,
       v.vt_type, g.points
FROM battle b
JOIN gateway_result g ON g.battle_id = b.battle_id AND g.kind = 'user_points' AND g.annulled_at IS NULL
LEFT JOIN battle_vt v ON v.result_id = g.result_id
WHERE b.outcome = 'scored';

-- ---- K02: supply point account ------------------------------------------

CREATE TABLE sp_account (
    player_id        uuid        PRIMARY KEY,
    -- Upper bound of the pilot's supply points now.
    bound            bigint      NOT NULL,
    -- Last reported value (pilot save) that is not checked yet because a
    -- battle of the pilot was not settled yet; NULL = nothing waiting.
    pending_reported bigint,
    -- Purchases since that save (they are already taken off bound).
    pending_spent    bigint      NOT NULL DEFAULT 0,
    -- Last round whose round-end bonus (SupplyPoint) was credited.
    bonus_round      smallint,
    updated_at       timestamptz NOT NULL DEFAULT now()
);
