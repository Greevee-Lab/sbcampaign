-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W911: battles by lobby key (src/campaign_core/battle.rs, assign).
--
-- The original result reports carry nothing that tells the lobby, so two
-- lobbies on the same map inside the match window became one battle (W910).
-- A Steelbound host draws a random 16-byte key for every mission and hands
-- it to its members over the lobby's encrypted rule channel; every pilot
-- sends it over his own extension connection (`lobby_key`, bound to the
-- ticket identity) and it lands in lobby_key_claim. The pilot's next result
-- reports carry his newest claim (gateway_result.lobby_key,
-- src/campaign_core/gateway.rs), and a battle only ever takes reports of
-- its own key (battle.lobby_key; NULL = reports without a key, grouped only
-- with each other as before W911).
--
-- The key is random, not personal, never exported and only matches reports
-- of the same round, turn and map inside one match window. Claims older than the sortie
-- window are deleted when the pilot sends a new one; a season reset empties
-- the table with the other campaign tables (fork/season_reset.sql).

CREATE TABLE lobby_key_claim (
    claim_id   bigserial   PRIMARY KEY,
    player_id  uuid        NOT NULL,
    lobby_key  bytea       NOT NULL CHECK (octet_length(lobby_key) = 16 AND lobby_key <> '\x00000000000000000000000000000000'::bytea),
    at         timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX lobby_key_claim_player_idx ON lobby_key_claim (player_id, at DESC);

ALTER TABLE gateway_result ADD COLUMN lobby_key bytea CHECK (lobby_key IS NULL OR octet_length(lobby_key) = 16);
ALTER TABLE battle ADD COLUMN lobby_key bytea CHECK (lobby_key IS NULL OR octet_length(lobby_key) = 16);
