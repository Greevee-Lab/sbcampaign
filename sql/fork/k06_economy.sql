-- SPDX-License-Identifier: AGPL-3.0-only
--
-- K06/K07/K13 (W821): catalog classes, Capcom prices, purchase counters and
-- the underdog factor of the campaign rules (KONZEPT_KAMPAGNE.md §1, §3, §4, §5).
--
-- Only used with [campaign] steelbound_rules = true (src/campaign_core/economy.rs);
-- without it the shop behaves like upstream and these columns are not read.

-- Class of every VT type and its Capcom price.
--   class: gen1 | gen2_weak | gen2_strong | gen3 | prize | jar_n | jar_claim
--          (prize = Juggernaut, Earth Shaker: only a round prize, never sold)
--   capcom_cost: price in supply points from the game's own VT table
--          (media/Eng_data/eng_data.eng, field +0xAC, read from the Line of
--          Contact disc). shop.cost keeps the upstream catalog (QuantX, cost
--          x 100), which differs for 20 types (orchestra ANALYSE_WENIG_SPIELER §7.7).
--          The game charges ShopList cost x 100, so capcom_cost is a multiple of 100.
ALTER TABLE shop ADD COLUMN class text CHECK (class IN ('gen1', 'gen2_weak', 'gen2_strong', 'gen3', 'prize', 'jar_n', 'jar_claim'));
ALTER TABLE shop ADD COLUMN capcom_cost integer CHECK (capcom_cost > 0 AND capcom_cost % 100 = 0 AND capcom_cost / 100 <= 65535);

UPDATE shop AS s SET class = v.class, capcom_cost = v.capcom_cost
FROM (VALUES
    ( 0, 'gen1',          1200),  -- Vitzh
    ( 1, 'gen1',          1400),  -- m-Vitzh
    ( 2, 'gen1',          1000),  -- Vortex
    ( 3, 'prize',       150000),  -- Juggernaut
    ( 5, 'gen1',          2200),  -- Falchion
    ( 6, 'gen2_weak',     4600),  -- Blade
    ( 7, 'gen1',          2500),  -- Decider
    ( 8, 'gen1',          3000),  -- Scare Face
    ( 9, 'gen1',          2500),  -- Scare Face A1
    (10, 'gen2_weak',     5000),  -- Prominence M1
    (11, 'gen2_strong',  10000),  -- Prominence M2
    (12, 'gen2_strong',  20000),  -- Prominence M3
    (13, 'gen2_weak',     6000),  -- Scare Face II
    (14, 'gen2_weak',    20000),  -- Rapier
    (15, 'gen3',        130000),  -- Quasar
    (16, 'jar_claim',     8500),  -- Jaralaccs C
    (17, 'jar_claim',    20000),  -- Jaralaccs NS-R
    (18, 'jar_n',         8000),  -- Jaralaccs N
    (19, 'gen3',         50000),  -- Regal Dress N
    (20, 'gen3',         50000),  -- Regal Dress A
    (21, 'gen2_strong',   7000),  -- Behemoth
    (22, 'gen2_weak',     6500),  -- Maelstrom
    (23, 'gen2_weak',     6000),  -- Sheepdog
    (24, 'gen2_strong',  13000),  -- Garpike
    (25, 'gen2_strong',  15000),  -- Siegeszug
    (26, 'gen1',          1800),  -- Colt Executive
    (27, 'gen1',          1500),  -- Colt
    (28, 'jar_claim',   120000),  -- Jaralaccs Macabre
    (29, 'prize',       200000),  -- Earth Shaker
    (30, 'gen2_weak',     4500),  -- Yellow Jacket
    (31, 'gen1',          2000)   -- Decider Volcanic
) AS v ("type", class, capcom_cost)
WHERE s."type" = v."type";

-- Purchases per pilot, side, turn and limited class (K07). Written in the
-- same transaction as the garage rows of the purchase.
CREATE TABLE purchase_count (
    player_id uuid     NOT NULL,
    faction   faction  NOT NULL,
    round     smallint NOT NULL,
    turn      smallint NOT NULL,
    class     text     NOT NULL CHECK (class IN ('gen2_weak', 'jar_n')),
    bought    integer  NOT NULL DEFAULT 0 CHECK (bought >= 0),
    PRIMARY KEY (player_id, faction, round, turn, class)
);

-- Underdog factor per side for a turn (K13), from the rated battles of the
-- turn before (written by the turn change). Only HSD, PRF and RB; JAR is
-- always 1 and has no row.
CREATE TABLE underdog (
    round    smallint         NOT NULL,
    turn     smallint         NOT NULL,
    faction  faction          NOT NULL CHECK (faction IN ('hsd', 'prf', 'rb')),
    -- Rated battles of the side in the turn before (pilot battles).
    activity integer          NOT NULL CHECK (activity >= 0),
    factor   double precision NOT NULL CHECK (factor >= 1 AND factor <= 1.2),
    PRIMARY KEY (round, turn, faction)
);
