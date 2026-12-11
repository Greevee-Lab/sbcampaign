-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W822 (K20): meta campaign "Feldzug um Regionen" as an open war
-- (KONZEPT_KAMPAGNE.md 11.4 and 11.5). Additive: a schema of its own, nothing
-- else changes. The rules live in the server (src/campaign_core/meta_map.rs);
-- the map (11 regions of Hai Shi Dao, neighbours, start owners) is data in
-- src/campaign_core/meta_hai_shi_dao.json.
--
-- Why a schema of its own: a war runs until one side holds all 11 regions,
-- which can take more than a year. It does not depend on the campaign season:
-- the season reset (fork/season_reset.sql) empties every table in schema
-- public and starts the round counter at 1 again, and leaves schema meta
-- alone. Turns are therefore identified by their end (settings."period"),
-- which only grows, and `season` counts the campaign seasons as the meta map
-- sees them (a new one whenever the round counter starts over).
--
-- The turn-end hook (meta_store::turn_end, called by the turn-change job)
-- decides a turn once: it writes meta.turn, updates meta.region and adds the
-- pilots and VTs of the turn to the war sums, in one transaction. When a side
-- holds every region the war ends and the next war starts at the next turn on
-- the start map. Glory only: nothing here feeds money, VTs or prices.

CREATE SCHEMA meta;

CREATE TABLE meta.war (
    war          integer     PRIMARY KEY CHECK (war > 0),
    map          text        NOT NULL DEFAULT 'hai-shi-dao',
    started_at   timestamptz NOT NULL DEFAULT now(),
    -- End of the turn that ended the war, and the side that holds every region.
    ended_at     timestamptz,
    winner       text        CHECK (winner IN ('hsd', 'prf', 'rb')),
    CHECK ((ended_at IS NULL) = (winner IS NULL))
);

-- Ownership now. since_turn_end = end of the turn after which the owner holds
-- the region (NULL = since the start of the war).
CREATE TABLE meta.region (
    war            integer     NOT NULL REFERENCES meta.war (war) ON DELETE CASCADE,
    region         text        NOT NULL,
    owner          text        CHECK (owner IN ('hsd', 'prf', 'rb')),
    since_turn_end timestamptz,
    PRIMARY KEY (war, region)
);

-- One decided turn: quotas (won / possible sectors), war points, placement of
-- the compared sides, the change.
CREATE TABLE meta.turn (
    turn_end       timestamptz PRIMARY KEY,
    war            integer     NOT NULL REFERENCES meta.war (war) ON DELETE CASCADE,
    -- Turn of the war, 1, 2, ... ("week").
    week           integer     NOT NULL CHECK (week > 0),
    season         smallint    NOT NULL CHECK (season > 0),
    round          smallint    NOT NULL CHECK (round > 0),
    turn           smallint    NOT NULL CHECK (turn BETWEEN 1 AND 8),
    hsd_won        smallint    NOT NULL,
    hsd_possible   smallint    NOT NULL,
    prf_won        smallint    NOT NULL,
    prf_possible   smallint    NOT NULL,
    rb_won         smallint    NOT NULL,
    rb_possible    smallint    NOT NULL,
    hsd_points     bigint      NOT NULL,
    prf_points     bigint      NOT NULL,
    rb_points      bigint      NOT NULL,
    -- Compared sides, first to last (empty when no side was compared).
    placement      text[]      NOT NULL,
    change_region  text,
    change_from    text        CHECK (change_from IN ('hsd', 'prf', 'rb')),
    change_to      text        CHECK (change_to IN ('hsd', 'prf', 'rb')),
    change_hq      boolean     NOT NULL DEFAULT false,
    war_won        boolean     NOT NULL DEFAULT false,
    battles        integer     NOT NULL DEFAULT 0,
    decided_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE (war, week),
    UNIQUE (season, round, turn),
    CHECK ((change_region IS NULL) = (change_to IS NULL)),
    CHECK (change_region IS NOT NULL OR (change_from IS NULL AND NOT change_hq AND NOT war_won)),
    CHECK (NOT change_hq OR change_from IS NOT NULL)
);

-- Pilot sums of a war (leaderboard rows of its decided turns). side = the side
-- of the pilot's latest turn. Names are read from the core when exporting.
CREATE TABLE meta.war_pilot (
    war      integer NOT NULL REFERENCES meta.war (war) ON DELETE CASCADE,
    player   uuid    NOT NULL,
    side     text    NOT NULL CHECK (side IN ('hsd', 'prf', 'rb')),
    points   bigint  NOT NULL DEFAULT 0,
    kills    bigint  NOT NULL DEFAULT 0,
    deaths   bigint  NOT NULL DEFAULT 0,
    wins     bigint  NOT NULL DEFAULT 0,
    sorties  bigint  NOT NULL DEFAULT 0,
    PRIMARY KEY (war, player)
);

-- VTs driven in a war per side (battle_vt of its decided turns).
CREATE TABLE meta.war_vt (
    war      integer  NOT NULL REFERENCES meta.war (war) ON DELETE CASCADE,
    side     text     NOT NULL CHECK (side IN ('hsd', 'prf', 'rb')),
    vt_type  smallint NOT NULL,
    battles  bigint   NOT NULL DEFAULT 0,
    PRIMARY KEY (war, side, vt_type)
);
