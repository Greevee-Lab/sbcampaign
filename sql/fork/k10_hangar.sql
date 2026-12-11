-- SPDX-License-Identifier: AGPL-3.0-only
--
-- K10 (W830): trade offers of the campaign rules (KONZEPT_KAMPAGNE.md §3.3):
-- only VT for VT, values at most 30 % apart, by offer and acceptance, so the
-- two pilots need not be online at the same time. The hangar (600 per pilot
-- and side, space = the game's VT value +0xA0) needs no table: the values come
-- from the server configuration (src/campaign_core/hangar.rs).
--
-- Only used with [campaign] steelbound_rules = true. A season reset
-- (fork/season_reset.sql) empties the table with the campaign.

CREATE TABLE trade_offer (
    offer_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    round       smallint    NOT NULL,
    -- The pilot who offers `give` and wants `want` of `to_player`.
    from_player uuid        NOT NULL,
    to_player   uuid        NOT NULL CHECK (to_player <> from_player),
    give_type   smallint    NOT NULL,
    give_serial bigint      NOT NULL,
    want_type   smallint    NOT NULL,
    want_serial bigint      NOT NULL,
    created_at  timestamptz NOT NULL,
    expires_at  timestamptz NOT NULL CHECK (expires_at > created_at),
    state       text        NOT NULL DEFAULT 'open'
                CHECK (state IN ('open', 'accepted', 'declined', 'cancelled', 'expired', 'failed')),
    closed_at   timestamptz,
    -- Why an acceptance failed (VT gone, values, hangar).
    reason      text,
    CHECK ((state = 'open') = (closed_at IS NULL)),
    CHECK ((state = 'failed') = (reason IS NOT NULL))
);
-- One open offer per pair of VTs.
CREATE UNIQUE INDEX trade_offer_one_open ON trade_offer (give_type, give_serial, want_type, want_serial)
    WHERE state = 'open';
CREATE INDEX trade_offer_to ON trade_offer (to_player) WHERE state = 'open';
