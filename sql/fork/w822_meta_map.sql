-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W822 (K20): meta campaign "Feldzug um Regionen" (KONZEPT_KAMPAGNE.md 11.4).
-- Additive: three new tables, nothing else changes. The rules live in the
-- server (src/campaign_core/meta_map.rs); the map (11 regions of Hai Shi Dao,
-- neighbours, start owners) is data in src/campaign_core/meta_hai_shi_dao.json.
--
-- A season has 5 rounds. `first_round` is the campaign round (settings.round,
-- wartide.round) of its round 1; round k of the season is campaign round
-- first_round + k - 1. The round-end hook (meta_store::round_end, called by the
-- turn-change job) decides a round once: it writes meta_round and updates
-- meta_region in one transaction; after round 5 (or a fallen HQ) it closes the
-- season. Glory only: nothing here feeds money, VTs or prices.

CREATE TABLE meta_season (
    season       integer     PRIMARY KEY CHECK (season > 0),
    map          text        NOT NULL DEFAULT 'hai-shi-dao',
    first_round  smallint    NOT NULL UNIQUE CHECK (first_round > 0),
    started_at   timestamptz NOT NULL DEFAULT now(),
    ended_at     timestamptz,
    ended_round  smallint    CHECK (ended_round BETWEEN 1 AND 5),
    winner       text        CHECK (winner IN ('hsd', 'prf', 'rb')),
    decided_by   text        CHECK (decided_by IN ('regions', 'quota_sum', 'order')),
    CHECK ((ended_at IS NULL) = (winner IS NULL) AND (winner IS NULL) = (ended_round IS NULL))
);

-- Ownership now. since_round = the round of the season after which the owner
-- holds the region (0 = since the start).
CREATE TABLE meta_region (
    season       integer  NOT NULL REFERENCES meta_season (season) ON DELETE CASCADE,
    region       text     NOT NULL,
    owner        text     CHECK (owner IN ('hsd', 'prf', 'rb')),
    since_round  smallint NOT NULL DEFAULT 0 CHECK (since_round BETWEEN 0 AND 5),
    PRIMARY KEY (season, region)
);

-- One decided round: quotas (won / possible sectors), placement, the change.
CREATE TABLE meta_round (
    season          integer     NOT NULL REFERENCES meta_season (season) ON DELETE CASCADE,
    round           smallint    NOT NULL CHECK (round BETWEEN 1 AND 5),
    campaign_round  smallint    NOT NULL UNIQUE,
    hsd_won         smallint    NOT NULL,
    hsd_possible    smallint    NOT NULL,
    prf_won         smallint    NOT NULL,
    prf_possible    smallint    NOT NULL,
    rb_won          smallint    NOT NULL,
    rb_possible     smallint    NOT NULL,
    place1          text        NOT NULL CHECK (place1 IN ('hsd', 'prf', 'rb')),
    place2          text        NOT NULL CHECK (place2 IN ('hsd', 'prf', 'rb')),
    place3          text        NOT NULL CHECK (place3 IN ('hsd', 'prf', 'rb')),
    change_region   text,
    change_from     text        CHECK (change_from IN ('hsd', 'prf', 'rb')),
    change_to       text        CHECK (change_to IN ('hsd', 'prf', 'rb')),
    change_hq       boolean     NOT NULL DEFAULT false,
    decided_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (season, round),
    CHECK ((change_region IS NULL) = (change_to IS NULL)),
    CHECK (change_region IS NOT NULL OR (change_from IS NULL AND NOT change_hq))
);
