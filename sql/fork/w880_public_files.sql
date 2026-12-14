-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W880 addendum 7 (review of addenda 5/6): the two bounded exceptions to the
-- immutable leaderboard and archive files of the export (docs/SCHEMA2.md
-- "Rewritten files").
--
-- meta.public_file: per written file below war/ (path relative to war/) the
-- players it contains, the decided turns it covers with their revision
-- (meta.turn.pilots_rev) when it was written. The export (meta_export) writes
-- a file again when one of its players is hidden now (banned account or
-- suspended identity) or one of its turns was computed again after an
-- annulment since (another pilots_rev). It is the only table the export
-- writes.
--
-- meta.turn_annulled: the annulled ledger rows already reflected in a decided
-- turn. The turn change (leaderboard::record) claims the annulled rows of its
-- turn before it reads the results; a row annulled later is not in it: the
-- turn job (leaderboard::refresh_annulled) claims it, computes the pilots of
-- the turn again and sets the war sums of its pilots again.
--
-- Addendum 8 (review N7): meta.war_pilot is no longer added up and
-- corrected by subtraction; it is derived:
--   war_pilot(war, player) = meta.war_pilot_legacy (the turns decided before
--   this migration whose pilots are not stored: earlier seasons, their
--   leaderboard is gone) + the war shares of the war's stored turns
--   (meta.turn_pilot.war_side / war_sums: the leaderboard rows of the three
--   sides, stat4, stat3, stat5, stat6, stat7, as the war step summed them).
-- Below, once: the war shares of the stored turns of the running season and
-- the legacy base from the leaderboard, then meta.war_pilot of the wars of
-- the running season set again (base + the running season's shares as the
-- leaderboard holds them now: annulments already taken off, late results of
-- a turn in). No annulled row is marked here: a turn whose pilots are not
-- stored yet claims them itself when the next turn change stores it (before
-- it reads), and a stored turn with annulled rows not in meta.turn_annulled
-- is computed again by the turn job (absolute, so harmless).
-- Assumes that addenda 6-8 are deployed together (no stored turn of an
-- earlier season exists yet). Running twice changes nothing.
--
-- The running season: the season of the latest decided turn, only its turns
-- that ended after the running public.season started (after a season reset
-- and before the new season's first turn change: none).
CREATE TABLE IF NOT EXISTS meta.public_file (
    path        text        PRIMARY KEY CHECK (path <> '' AND length(path) <= 200),
    players     uuid[]      NOT NULL,
    turns       timestamptz[] NOT NULL,
    revs        integer[]   NOT NULL CHECK (cardinality(revs) = cardinality(turns)),
    written_at  timestamptz NOT NULL
);
ALTER TABLE meta.turn ADD COLUMN IF NOT EXISTS pilots_rev integer NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS meta.turn_annulled (
    turn_end   timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    result_id  bigint      NOT NULL,
    PRIMARY KEY (turn_end, result_id)
);
ALTER TABLE meta.turn_pilot ADD COLUMN IF NOT EXISTS war_side text CHECK (war_side IN ('hsd', 'prf', 'rb'));
ALTER TABLE meta.turn_pilot ADD COLUMN IF NOT EXISTS war_sums bigint[] NOT NULL DEFAULT '{0,0,0,0,0}'
    CHECK (cardinality(war_sums) = 5);
CREATE TABLE IF NOT EXISTS meta.war_pilot_legacy (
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
CREATE TEMP TABLE w880_rs AS
SELECT t.turn_end, t.war, t.round, t.turn
FROM meta.turn t
WHERE t.season = (SELECT season FROM meta.turn ORDER BY turn_end DESC LIMIT 1)
  AND t.turn_end > coalesce((SELECT started_at FROM public.season WHERE status = 'running'), '-infinity');
-- The war share of every pilot and turn of the running season (as
-- leaderboard::from_results).
CREATE TEMP TABLE w880_share AS
SELECT rs.war, rs.turn_end, l.xuid AS player,
       (array_agg(l.faction::text ORDER BY l."map" DESC, l.faction))[1] AS side,
       sum(l.stat4)::bigint AS points, sum(l.stat3)::bigint AS kills, sum(l.stat5)::bigint AS deaths,
       sum(l.stat6)::bigint AS wins, sum(l.stat7)::bigint AS sorties
FROM w880_rs rs
JOIN public.leaderboard l ON l.round = rs.round AND l.turn = rs.turn
WHERE l.faction::text IN ('hsd', 'prf', 'rb')
GROUP BY rs.war, rs.turn_end, l.xuid
HAVING sum(abs(l.stat3) + abs(l.stat4) + abs(l.stat5) + abs(l.stat6) + abs(l.stat7)) > 0;
UPDATE meta.turn_pilot p SET war_side = s.side, war_sums = ARRAY[s.points, s.kills, s.deaths, s.wins, s.sorties]
FROM w880_share s
WHERE p.turn_end = s.turn_end AND p.player = s.player;
-- Legacy base: wars with a turn outside the running season that still run
-- or have turns in it: what meta.war_pilot holds beyond the running
-- season's shares (never below zero). Kept on a second run.
INSERT INTO meta.war_pilot_legacy (war, player, side, points, kills, deaths, wins, sorties)
SELECT w.war, w.player, w.side,
       greatest(w.points - coalesce(s.points, 0), 0), greatest(w.kills - coalesce(s.kills, 0), 0),
       greatest(w.deaths - coalesce(s.deaths, 0), 0), greatest(w.wins - coalesce(s.wins, 0), 0),
       greatest(w.sorties - coalesce(s.sorties, 0), 0)
FROM meta.war_pilot w
LEFT JOIN (SELECT war, player, sum(points) AS points, sum(kills) AS kills, sum(deaths) AS deaths,
                  sum(wins) AS wins, sum(sorties) AS sorties
           FROM w880_share GROUP BY war, player) s ON s.war = w.war AND s.player = w.player
WHERE EXISTS (SELECT 1 FROM meta.turn t WHERE t.war = w.war AND t.turn_end NOT IN (SELECT turn_end FROM w880_rs))
  AND (EXISTS (SELECT 1 FROM w880_rs rs WHERE rs.war = w.war)
       OR EXISTS (SELECT 1 FROM meta.war x WHERE x.war = w.war AND x.ended_at IS NULL))
ON CONFLICT (war, player) DO NOTHING;
-- meta.war_pilot of the wars of the running season: base + shares (as
-- leaderboard::war_sums); a pilot with neither is removed.
WITH tot AS (
    SELECT war, player, sum(points) AS points, sum(kills) AS kills, sum(deaths) AS deaths,
           sum(wins) AS wins, sum(sorties) AS sorties, (array_agg(side ORDER BY turn_end DESC))[1] AS side
    FROM w880_share GROUP BY war, player
),
k AS (
    SELECT war, player FROM meta.war_pilot WHERE war IN (SELECT war FROM w880_rs)
    UNION SELECT war, player FROM tot
),
v AS (
    SELECT k.war, k.player, coalesce(tot.side, b.side) AS side,
           coalesce(tot.points, 0) + coalesce(b.points, 0) AS points,
           coalesce(tot.kills, 0) + coalesce(b.kills, 0) AS kills,
           coalesce(tot.deaths, 0) + coalesce(b.deaths, 0) AS deaths,
           coalesce(tot.wins, 0) + coalesce(b.wins, 0) AS wins,
           coalesce(tot.sorties, 0) + coalesce(b.sorties, 0) AS sorties
    FROM k LEFT JOIN tot ON tot.war = k.war AND tot.player = k.player
    LEFT JOIN meta.war_pilot_legacy b ON b.war = k.war AND b.player = k.player
),
gone AS (
    DELETE FROM meta.war_pilot w USING v WHERE w.war = v.war AND w.player = v.player AND v.side IS NULL
)
INSERT INTO meta.war_pilot (war, player, side, points, kills, deaths, wins, sorties)
SELECT war, player, side, points, kills, deaths, wins, sorties FROM v WHERE side IS NOT NULL
ON CONFLICT (war, player) DO UPDATE SET
    side = EXCLUDED.side, points = EXCLUDED.points, kills = EXCLUDED.kills,
    deaths = EXCLUDED.deaths, wins = EXCLUDED.wins, sorties = EXCLUDED.sorties;
DROP TABLE w880_share;
DROP TABLE w880_rs;
-- The turn job looks for annulled rows on every run: only those are indexed.
CREATE INDEX IF NOT EXISTS gateway_result_annulled_turn ON public.gateway_result (round, turn) WHERE annulled_at IS NOT NULL;
