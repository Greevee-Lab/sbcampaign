-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W880 addendum 9 (review W898, 2): read-only check before the deploy of
-- sql/fork/w880_public_files.sql. Shows whether the legacy part of the
-- migration has anything to do: wars that reach back over a season reset
-- (a decided turn outside the running season, and a turn in it or still
-- running), their pilots, and the results of the running season's turns of
-- those wars that were annulled after their turn was decided or booked
-- after it (late). Counts only: no names, no ids.
--
--   psql -X -d <database> -f deploy/check_w880_legacy.sql
--
-- Runs on the schema before the migration (only columns of
-- w822_meta_map.sql and the ledger) and after it; changes nothing (a
-- read-only transaction, rolled back). Run by the operator with the user
-- before the deploy (deploy/README.md "War on fields (W880)").
BEGIN TRANSACTION READ ONLY;
WITH rs AS (
    -- The running season as the migration sees it.
    SELECT t.turn_end, t.war, t.round, t.turn, t.decided_at
    FROM meta.turn t
    WHERE t.season = (SELECT season FROM meta.turn ORDER BY turn_end DESC LIMIT 1)
      AND t.turn_end > coalesce((SELECT started_at FROM public.season WHERE status = 'running'), '-infinity')
),
wars AS (
    SELECT w.war FROM meta.war w
    WHERE EXISTS (SELECT 1 FROM meta.turn t WHERE t.war = w.war AND t.turn_end NOT IN (SELECT turn_end FROM rs))
      AND (EXISTS (SELECT 1 FROM rs WHERE rs.war = w.war) OR w.ended_at IS NULL)
),
fix AS (
    SELECT g.player_id,
           g.applied_at <= rs.decided_at AND g.annulled_at > rs.decided_at AS annulled_after,
           g.applied_at > rs.decided_at AND g.annulled_at IS NULL AS late
    FROM rs
    JOIN wars ON wars.war = rs.war
    JOIN public.gateway_result g ON g.round = rs.round AND g.turn = rs.turn
    WHERE g.kind = 'user_points' AND g.applied_at IS NOT NULL AND g.faction::text IN ('hsd', 'prf', 'rb')
)
SELECT (SELECT count(*) FROM rs) AS running_season_turns,
       (SELECT count(*) FROM wars) AS wars_over_reset,
       (SELECT count(*) FROM meta.war_pilot p WHERE p.war IN (SELECT war FROM wars)) AS pilots_in_those_wars,
       (SELECT count(*) FROM fix WHERE annulled_after) AS results_annulled_after_decision,
       (SELECT count(DISTINCT player_id) FROM fix WHERE annulled_after) AS pilots_annulled_after_decision,
       (SELECT count(*) FROM fix WHERE late) AS results_booked_late,
       (SELECT count(DISTINCT player_id) FROM fix WHERE late) AS pilots_booked_late;
ROLLBACK;
