-- SPDX-License-Identifier: AGPL-3.0-only
--
-- K15 (W823): internal Elo of the players (Steelbound campaign concept §12.1).
--
-- One rating per player in the core: a career over all campaigns of this
-- instance, it survives a season reset (fork/season_reset.sql only empties
-- schema public and checks that the core did not change). The rating feeds
-- the bot strength of a battle (§12.2) and is never public: the public export
-- (src/campaign_core/public.rs) does not read these tables, a test guards it.
--
-- Battles are referred to by value (battle_id of the result pairing plus the
-- time of the battle), like every other link between core and campaign: no
-- foreign key between the schemas (fork/core_split.sql).
--
-- The rating tables are core tables of this release only: the way back to a
-- release before the core split (fork/core_unsplit.sql, DROP SCHEMA core)
-- drops them; the ratings then start again at the veteran.

CREATE TABLE core.rating (
    player_id         uuid             PRIMARY KEY REFERENCES core.player (player_id),
    rating            double precision NOT NULL CHECK (rating BETWEEN 0 AND 4000),
    -- Rated battles so far.
    games             integer          NOT NULL DEFAULT 0 CHECK (games >= 0),
    -- Battles left with K 40 (10 for a new player, at least 5 again after
    -- 8 weeks without a battle).
    provisional_left  smallint         NOT NULL CHECK (provisional_left BETWEEN 0 AND 10),
    -- Time of the newest rated battle of the player.
    updated_at        timestamptz      NOT NULL
);

CREATE TABLE core.rating_event (
    rating_event_id  bigint           GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    player_id        uuid             NOT NULL REFERENCES core.player (player_id),
    -- The battle: id of the rated battle of the campaign and its time.
    battle_id        bigint           NOT NULL,
    fought_at        timestamptz      NOT NULL,
    -- The bot plan of the battle (public.battle_plan, by value), if any.
    plan_id          uuid,
    side             smallint         NOT NULL CHECK (side IN (0, 1)),
    rating_before    double precision NOT NULL,
    rating_after     double precision NOT NULL,
    -- Expectation of the player's side and its result (1 win, 0 loss, 0.5 draw).
    expected         double precision NOT NULL CHECK (expected BETWEEN 0 AND 1),
    result           double precision NOT NULL CHECK (result IN (0, 0.5, 1)),
    k                smallint         NOT NULL CHECK (k IN (20, 40)),
    created_at       timestamptz      NOT NULL DEFAULT now(),
    UNIQUE (battle_id, fought_at, player_id)
);
CREATE INDEX rating_event_player_idx ON core.rating_event (player_id, fought_at);
CREATE INDEX rating_event_fought_idx ON core.rating_event (fought_at);
CREATE INDEX rating_event_plan_idx ON core.rating_event (plan_id) WHERE plan_id IS NOT NULL;
