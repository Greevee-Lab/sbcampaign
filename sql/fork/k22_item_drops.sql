-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W924 (K22, #269): the original item drops of the campaign, rolled by the
-- server (src/campaign_core/items.rs).
--
-- The game rolls once per battle after a win in the campaign (9 of 256) and,
-- on a hit, gives every pilot of the winning side one item, weighted from
-- the pool of the current turn; the item lands in the pilot record
-- (Pilot+0x21C, 30 counters). Under Steelbound the server rolls instead of
-- the game: at the end of his mission a pilot asks over the extension channel
-- with the lobby key of his mission (`item_roll`), the server rolls once per
-- pilot and key (`item_roll`) and, on a hit, draws the pilot's item
-- (`item_drop`, state 'rolled'). The game credits exactly that item after a
-- win. At the settlement of the battle with that key the drop is confirmed
-- for a pilot whose side won a scored battle and who reported the win
-- himself; every other drop of the key is refused, and the key never rolls
-- again. Confirmed drops raise the pilot's item account (`item_account`),
-- the upper bound of every item counter; a stored pilot record above it is
-- corrected (`[item_drops] mode = "enforce"`) and audited.
--
-- Contents: numbers, times and the random lobby key (never exported). A
-- season reset empties these tables like every table in schema public.

-- One roll per pilot and key (security review W932 M1: a hit belongs to the
-- pilot and his battle, never to a key other pilots could use). Open while
-- the battle of the key is not settled and the roll not expired; a pilot has
-- at most one open roll.
CREATE TABLE item_roll (
    roll_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    player_id  uuid        NOT NULL,
    lobby_key  bytea       NOT NULL CHECK (octet_length(lobby_key) = 16),
    round      smallint    NOT NULL,
    turn       smallint    NOT NULL,
    -- Item tier of the roll: the turn, the last turn of a round 9.
    tier       smallint    NOT NULL,
    hit        boolean     NOT NULL,
    rolled_at  timestamptz NOT NULL,
    -- The battle of the key was settled, or the roll expired / was dropped
    -- (pilot deleted or new): closed, never rolls or drops again.
    closed_at  timestamptz,
    battle_id  bigint      REFERENCES battle (battle_id) ON DELETE SET NULL,
    UNIQUE (player_id, lobby_key)
);
-- Review W933 N4: the battles and reports of a key (roll_at, settlement,
-- open rolls); IF NOT EXISTS, the migration stays idempotent for them.
CREATE INDEX IF NOT EXISTS battle_lobby_key_idx ON battle (lobby_key);
CREATE INDEX IF NOT EXISTS gateway_result_lobby_key_idx ON gateway_result (lobby_key, player_id);
CREATE INDEX item_roll_open_idx ON item_roll (player_id) WHERE closed_at IS NULL;
CREATE INDEX item_roll_key_idx ON item_roll (lobby_key) WHERE closed_at IS NULL;

CREATE TABLE item_drop (
    drop_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Season of the round (NULL without the K05 clock tables' row).
    season_id  integer,
    round      smallint    NOT NULL,
    turn       smallint    NOT NULL,
    tier       smallint    NOT NULL,
    lobby_key  bytea       NOT NULL,
    player_id  uuid        NOT NULL,
    item       smallint    NOT NULL CHECK (item >= 0 AND item < 30),
    -- rolled: drawn, battle not settled yet; confirmed: counted in the
    -- account; refused: the pilot did not win this battle (reason).
    state      text        NOT NULL DEFAULT 'rolled' CHECK (state IN ('rolled', 'confirmed', 'refused')),
    reason     text,
    battle_id  bigint      REFERENCES battle (battle_id) ON DELETE SET NULL,
    rolled_at  timestamptz NOT NULL,
    settled_at timestamptz,
    -- At most one item per pilot and battle (one key per mission).
    UNIQUE (player_id, lobby_key),
    FOREIGN KEY (player_id, lobby_key) REFERENCES item_roll (player_id, lobby_key) ON DELETE CASCADE
);
CREATE INDEX item_drop_key_idx ON item_drop (lobby_key) WHERE state = 'rolled';
CREATE INDEX item_drop_player_idx ON item_drop (player_id, rolled_at DESC);

-- The item account of a pilot: the most he can hold of each item (confirmed
-- drops, minus what his saves showed less of).
CREATE TABLE item_account (
    player_id  uuid        PRIMARY KEY,
    -- 30 counters, 0 .. 99, index = item (Pilot+0x21C + index).
    items      smallint[]  NOT NULL CHECK (cardinality(items) = 30),
    -- A save waits for the settlement of a battle of the pilot.
    pending    boolean     NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- I6 (K10): items handed over in the game's trade (ITEM TRADE, trade object
-- kind 2: the giver's counter -n, the receiver's +n; both records arrive
-- together in TradeUserInfo). Only a conserved hand-over between two pilots
-- of the same side moves on the item accounts, and only what the giver's
-- account covers. An item the giver holds from a drop of a battle not
-- settled yet waits ('pending') and moves when that drop is confirmed;
-- a refused drop refuses it ('refused'). One row per item and trade.
CREATE TABLE item_trade (
    trade_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    giver_id    uuid        NOT NULL,
    receiver_id uuid        NOT NULL CHECK (receiver_id <> giver_id),
    item        smallint    NOT NULL CHECK (item >= 0 AND item < 30),
    amount      smallint    NOT NULL CHECK (amount > 0 AND amount <= 99),
    -- applied: moved on the accounts; pending: waits for the giver's drop;
    -- refused: not moved (reason).
    state       text        NOT NULL CHECK (state IN ('applied', 'pending', 'refused')),
    reason      text,
    traded_at   timestamptz NOT NULL,
    settled_at  timestamptz
);
CREATE INDEX item_trade_giver_idx ON item_trade (giver_id) WHERE state = 'pending';
CREATE INDEX item_trade_receiver_idx ON item_trade (receiver_id) WHERE state = 'pending';

-- S1 (security review W932, PO 18.12.2026): the last real side of a pilot and
-- his last change between two real sides. Items stay with the pilot over a
-- side change (like the game), but he can neither give nor receive items in
-- a trade until the end of the turn after the change.
CREATE TABLE item_side (
    player_id     uuid        PRIMARY KEY,
    -- Faction as the game numbers it (1 HSD, 2 PRF, 3 RB, 4 JAR).
    faction       smallint    NOT NULL,
    changed_round smallint,
    changed_turn  smallint,
    changed_at    timestamptz
);
