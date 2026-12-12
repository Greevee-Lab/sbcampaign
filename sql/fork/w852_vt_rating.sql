-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W852: combat value per VT type ("Kampfwert", Steelbound campaign concept
-- §12.1/§12.3, user decision 12.12.2026), tracked like Elo from the rated
-- battles (src/campaign_core/vt_combat.rs).
--
-- Core tables like core.rating (K15): one value per VT type and version of
-- the start values for the whole instance, it survives a season reset, never
-- public (the public export does not read these tables). The start values
-- are versioned data in the strength table ([vt_combat] version); the server
-- reads and tracks only the rows of its version, a new version starts again
-- from its start values and the rows of older versions stay as history.

CREATE TABLE core.vt_rating (
    -- Version of the start values this value was tracked from.
    seed_version  text             NOT NULL CHECK (length(seed_version) BETWEEN 1 AND 64),
    vt_type       smallint         NOT NULL CHECK (vt_type BETWEEN 0 AND 31),
    rating        double precision NOT NULL CHECK (rating BETWEEN -3000 AND 3000),
    -- Rated battles with this type since the start values of seed_version.
    games         integer          NOT NULL CHECK (games >= 0),
    updated_at    timestamptz      NOT NULL,
    PRIMARY KEY (seed_version, vt_type)
);

CREATE TABLE core.vt_rating_event (
    vt_rating_event_id  bigint           GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    vt_type             smallint         NOT NULL CHECK (vt_type BETWEEN 0 AND 31),
    seed_version        text             NOT NULL,
    -- The battle, by value like core.rating_event.
    battle_id           bigint           NOT NULL,
    fought_at           timestamptz      NOT NULL,
    rating_before       double precision NOT NULL,
    rating_after        double precision NOT NULL,
    -- Expectation of side 0 of the battle.
    expected            double precision NOT NULL CHECK (expected BETWEEN 0 AND 1),
    created_at          timestamptz      NOT NULL DEFAULT now(),
    UNIQUE (seed_version, battle_id, fought_at, vt_type)
);
CREATE INDEX vt_rating_event_fought_idx ON core.vt_rating_event (fought_at);
