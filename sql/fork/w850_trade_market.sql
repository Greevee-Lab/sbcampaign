-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W850: trade market of a side (KONZEPT_KAMPAGNE.md §3.3, launcher page
-- "Trade"). A pilot offers one of his VTs on his side and names the VT type he
-- wants for it; any other pilot of the same side may accept by giving a VT of
-- that type. Only VT for VT, values at most 30 % apart, both hangars within
-- 600 afterwards, only in the running turn of the offer's round
-- (src/campaign_core/trade_market.rs). The two pilots need not be online at
-- the same time.
--
-- The directed offers of W830 (trade_offer, one named partner and VT) stay
-- as they are; this table is the side-wide board the launcher shows.
--
-- Only used with [campaign] steelbound_rules = true. A season reset
-- (fork/season_reset.sql) empties the table with the campaign.

CREATE TABLE trade_market (
    offer_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Public handle of the offer (random, the only id in an answer).
    handle      uuid        NOT NULL DEFAULT gen_random_uuid() UNIQUE,
    round       smallint    NOT NULL,
    side        faction     NOT NULL CHECK (side <> 'none'),
    from_player uuid        NOT NULL,
    give_type   smallint    NOT NULL,
    give_serial bigint      NOT NULL,
    want_type   smallint    NOT NULL,
    created_at  timestamptz NOT NULL,
    expires_at  timestamptz NOT NULL CHECK (expires_at > created_at),
    state       text        NOT NULL DEFAULT 'open'
                CHECK (state IN ('open', 'accepted', 'cancelled', 'expired', 'failed')),
    closed_at   timestamptz,
    -- Accepted: who took it and with which VT.
    taker       uuid        CHECK (taker IS NULL OR taker <> from_player),
    take_serial bigint,
    -- Why the offer failed (the offered VT gone, values, hangar).
    reason      text,
    CHECK ((state = 'open') = (closed_at IS NULL)),
    CHECK ((state = 'accepted') = (taker IS NOT NULL AND take_serial IS NOT NULL)),
    CHECK ((state = 'failed') = (reason IS NOT NULL))
);
-- One open offer per VT.
CREATE UNIQUE INDEX trade_market_one_open ON trade_market (give_type, give_serial) WHERE state = 'open';
CREATE INDEX trade_market_side ON trade_market (round, side) WHERE state = 'open';
CREATE INDEX trade_market_from ON trade_market (from_player, created_at);
