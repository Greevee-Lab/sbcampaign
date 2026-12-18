-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Seeded rows of the base schema (fork/base_0100.sql, W937): the identity
-- providers, the display name blocklist, the VT catalog of the shop and the
-- default campaign options. No player data. The same rows on every database;
-- the production pre-season row and the synthetic test data are the seeds of
-- migrate.sh (fork/preseason.sql, fork/test_seed.sql).
--
-- Idempotent (ON CONFLICT DO NOTHING): applied again it changes no row, also
-- none an operator changed since (blocklist terms, campaign options).

INSERT INTO core.provider (provider_id, display_name, player_id_rule, pseudo_xuid_prefix, trust_level, enabled) VALUES
    ('steelbound', 'Steelbound',     'pseudo_xuid', 1396853761, 1, true),   -- 0x53424C01
    ('insignia',   'Insignia (XUID)', 'xuid',        NULL,      1, false)   -- prepared, no gateway yet
ON CONFLICT (provider_id) DO NOTHING;

INSERT INTO core.display_name_blocklist (term, contains) VALUES
    ('admin', true), ('moderator', true), ('steelcore', true), ('steelbound', true),
    ('official', true), ('gamemaster', true), ('system', false), ('server', false),
    ('support', false), ('everyone', false), ('here', false)
ON CONFLICT (term) DO NOTHING;

-- The VT catalog. Upstream fills the shop with a one-off import from its old
-- MySQL database (sql/shop_migration.sql, not in the migration list); without
-- rows the game cannot buy a VT and MISSION SELECT stays disabled. Columns
-- see the table shop; one row per line, read by the tests
-- (src/campaign_core/bot_plan_tests.rs, w852_tests.rs).
INSERT INTO shop ("type", faction, "cost", vtstock, vtlimit, "serial", turn, name, class, capcom_cost, claim_tier) VALUES
    ( 0, 'hsd',   12, NULL, NULL, 1, 1, 'Vitzh',             'gen1',          1200, NULL),
    ( 1, 'hsd',   14,   30,   30, 1, 3, 'm-Vitzh',           'gen1',          1400, NULL),
    ( 2, 'hsd',   10, NULL, NULL, 1, 1, 'Vortex',            'gen1',          1000, NULL),
    ( 3, 'hsd', 3000,    1,    1, 1, 8, 'Juggernaut',        'prize',       150000, NULL),
    ( 5, 'prf',   22,   25,   25, 1, 1, 'Falchion',          'gen1',          2200, NULL),
    ( 6, 'prf',  100,   15,   15, 1, 4, 'Blade',             'gen2_weak',     4600, NULL),
    ( 7, 'prf',   25, NULL, NULL, 1, 1, 'Decider',           'gen1',          2500, NULL),
    ( 8, 'hsd',   30, NULL, NULL, 1, 2, 'Scare Face',        'gen1',          3000, NULL),
    ( 9, 'hsd',   25,   25,   25, 1, 3, 'Scare Face A1',     'gen1',          2500, NULL),
    (10, 'prf',  110, NULL, NULL, 1, 4, 'Prominence M1',     'gen2_weak',     5000, NULL),
    (11, 'prf',  400,    6,    6, 1, 5, 'Prominence M2',     'gen2_strong',  10000, 'gen2_strong'),
    (12, 'prf',  600,    3,    3, 1, 6, 'Prominence M3',     'gen2_strong',  20000, 'gen2_strong'),
    (13, 'hsd',  120, NULL, NULL, 1, 4, 'Scare Face II',     'gen2_weak',     6000, NULL),
    (14, 'prf',  400,    4,    4, 1, 5, 'Rapier',            'gen2_weak',    20000, NULL),
    (15, 'prf', 2600,    2,    2, 1, 7, 'Quasar',            'gen3',        130000, 'gen3'),
    (16, 'jar',  170, NULL, NULL, 1, 5, 'Jaralaccs C',       'jar_claim',     8500, 'gen2_strong'),
    (17, 'jar',  400,    4,    4, 1, 6, 'Jaralaccs NS-R',    'jar_claim',    20000, 'gen2_strong'),
    (18, 'jar',  160, NULL, NULL, 1, 5, 'Jaralaccs N',       'jar_n',         8000, NULL),
    (19, 'hsd',  800,    2,    2, 1, 7, 'Regal Dress N',     'gen3',         50000, 'gen3'),
    (20, 'hsd',  800,    2,    2, 1, 7, 'Regal Dress A',     'gen3',         50000, 'gen3'),
    (21, 'hsd',  550,    3,    3, 1, 5, 'Behemoth',          'gen2_strong',   7000, 'gen2_strong'),
    (22, 'hsd',  120,   15,   15, 1, 5, 'Maelstrom',         'gen2_weak',     6500, NULL),
    (23, 'rb',   300,    4,    4, 1, 5, 'Sheepdog',          'gen2_weak',     6000, NULL),
    (24, 'hsd',  260,    4,    4, 1, 6, 'Garpike',           'gen2_strong',  13000, 'gen2_strong'),
    (25, 'rb',   300,    6,    6, 1, 6, 'Siegeszug',         'gen2_strong',  15000, 'gen2_strong'),
    (26, 'rb',    18,   25,   25, 1, 3, 'Colt Executive',    'gen1',          1800, NULL),
    (27, 'rb',    15, NULL, NULL, 1, 3, 'Colt',              'gen1',          1500, NULL),
    (28, 'jar', 1200,    2,    2, 1, 7, 'Jaralaccs Macabre', 'jar_claim',   120000, 'gen3'),
    (29, 'rb',  4000,    1,    1, 1, 7, 'Earth Shaker',      'prize',       200000, NULL),
    (30, 'rb',    90, NULL, NULL, 1, 4, 'Yellow Jacket',     'gen2_weak',     4500, NULL),
    (31, 'prf',   20,   20,   20, 1, 2, 'Decider Volcanic',  'gen1',          2000, NULL)
ON CONFLICT ("type") DO NOTHING;

-- One row of campaign options with the defaults (bot fill on).
INSERT INTO campaign_option (one) VALUES (true) ON CONFLICT (one) DO NOTHING;
