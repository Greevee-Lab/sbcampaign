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
-- W902 (review of addendum 9), two more counts:
--   last_season_turns_before_start: decided turns of the last season
--     (meta.turn.season of the latest turn) that ended at or before the
--     running public.season started. Expected 0: the turn change, the
--     final computation and the turn job only look at turns that ended
--     after the start (leaderboard.rs RUNNING_TURNS); such a turn would
--     never be stored or computed again. Not 0 only right after a season
--     reset before the new season's first turn change (then it is the
--     number of the old season's turns and running_season_turns is 0).
--   pilots_legacy_cut_at_zero: pilots of the wars reaching back over a
--     reset whose legacy base before the cut (war_pilot - share + late -
--     annulled after, per field, as the migration computes it) is below
--     zero in a field: the migration cuts it to 0. The leaderboard holds
--     more for them than the old war step and the ledger explain, i.e. a
--     write to public.leaderboard without a ledger row (e.g.
--     command::add_user_point, the upstream protocol path). Meaningful
--     before the migration only (afterwards war_pilot holds the base plus
--     the shares). Expected 0.
--
-- Runs on the schema before the migration (only columns of
-- w822_meta_map.sql and the ledger) and after it; changes nothing (a
-- read-only transaction, rolled back). Run by the operator with the user
-- before the deploy (deploy/README.md "War on fields (W880)"). W902 R1:
-- statement_timeout 30 s for the transaction (a slow check stops
-- instead of holding a snapshot open on the live database).
BEGIN TRANSACTION READ ONLY;
SET LOCAL statement_timeout = '30s';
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
    SELECT rs.war, g.player_id,
           g.applied_at <= rs.decided_at AND g.annulled_at > rs.decided_at AS annulled_after,
           g.applied_at > rs.decided_at AND g.annulled_at IS NULL AS late,
           coalesce(g.applied_points, g.points) AS p
    FROM rs
    JOIN wars ON wars.war = rs.war
    JOIN public.gateway_result g ON g.round = rs.round AND g.turn = rs.turn
    WHERE g.kind = 'user_points' AND g.applied_at IS NOT NULL AND g.faction::text IN ('hsd', 'prf', 'rb')
),
-- W902: the legacy base before the cut at zero, as sql/fork/w880_public_files.sql computes it
-- (share = the leaderboard of the running season's turns, fix = late - annulled after).
share AS (
    SELECT rs.war, l.xuid AS player,
           sum(l.stat4) AS points, sum(l.stat3) AS kills, sum(l.stat5) AS deaths, sum(l.stat6) AS wins, sum(l.stat7) AS sorties
    FROM rs
    JOIN wars ON wars.war = rs.war
    JOIN public.leaderboard l ON l.round = rs.round AND l.turn = rs.turn
    WHERE l.faction::text IN ('hsd', 'prf', 'rb')
    GROUP BY rs.war, l.xuid
),
fixsum AS (
    SELECT war, player_id AS player,
           sum(CASE WHEN late THEN p[4] ELSE -p[4] END) AS points, sum(CASE WHEN late THEN p[3] ELSE -p[3] END) AS kills,
           sum(CASE WHEN late THEN p[5] ELSE -p[5] END) AS deaths, sum(CASE WHEN late THEN p[6] ELSE -p[6] END) AS wins,
           sum(CASE WHEN late THEN p[7] ELSE -p[7] END) AS sorties
    FROM fix WHERE late OR annulled_after
    GROUP BY war, player_id
),
cut AS (
    SELECT DISTINCT w.player
    FROM meta.war_pilot w
    JOIN wars ON wars.war = w.war
    LEFT JOIN share s ON s.war = w.war AND s.player = w.player
    LEFT JOIN fixsum f ON f.war = w.war AND f.player = w.player
    WHERE w.points - coalesce(s.points, 0) + coalesce(f.points, 0) < 0
       OR w.kills - coalesce(s.kills, 0) + coalesce(f.kills, 0) < 0
       OR w.deaths - coalesce(s.deaths, 0) + coalesce(f.deaths, 0) < 0
       OR w.wins - coalesce(s.wins, 0) + coalesce(f.wins, 0) < 0
       OR w.sorties - coalesce(s.sorties, 0) + coalesce(f.sorties, 0) < 0
)
SELECT (SELECT count(*) FROM rs) AS running_season_turns,
       (SELECT count(*) FROM wars) AS wars_over_reset,
       (SELECT count(*) FROM meta.war_pilot p WHERE p.war IN (SELECT war FROM wars)) AS pilots_in_those_wars,
       (SELECT count(*) FROM fix WHERE annulled_after) AS results_annulled_after_decision,
       (SELECT count(DISTINCT player_id) FROM fix WHERE annulled_after) AS pilots_annulled_after_decision,
       (SELECT count(*) FROM fix WHERE late) AS results_booked_late,
       (SELECT count(DISTINCT player_id) FROM fix WHERE late) AS pilots_booked_late,
       (SELECT count(*) FROM meta.turn t
        WHERE t.season = (SELECT season FROM meta.turn ORDER BY turn_end DESC LIMIT 1)
          AND t.turn_end <= (SELECT started_at FROM public.season WHERE status = 'running')) AS last_season_turns_before_start,
       (SELECT count(*) FROM cut) AS pilots_legacy_cut_at_zero;
ROLLBACK;
