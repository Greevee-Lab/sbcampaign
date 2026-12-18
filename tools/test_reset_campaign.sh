#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
#
# Checks deploy/server/reset_campaign.sh (W919) on a fresh, empty database:
#
#   1. build an "old" database (migrations + test seed) and add synthetic
#      players, identities, campaign pilots, a display name, a reservation
#      and core audit rows,
#   2. reset into a new database: exit 0, the old database unchanged (row
#      count and md5 of every table), the accounts equal, the campaign empty,
#      the core audit sequence after the copied rows,
#   3. a second reset into the same new database is refused (exit 2),
#   4. --no-accounts: no player in the new database,
#   5. a seeded table changed by hand stops the copy (exit 1) unless
#      --accept-seed-diff,
#   6. (W919 S2/K3) a copy that fails after the migration (an identity of a
#      provider the new database does not have): exit 1, only the SQLSTATE
#      in the output (no row contents), the new database marked incomplete,
#      the ABORTED message; a stop at the seed check (5.) likewise,
#   7. (W919 K4) another open connection to the old database: refused
#      (exit 2) before anything is created.
#
# Every finished reset leaves reset_state with completed_at set.
#
#   tools/test_reset_campaign.sh <empty database>
#
# Environment: the usual PG* variables (the role may create databases).
# OLD_RELEASE=<dir>: build the old database with the migrations of another
# release (a checkout or unpacked release with sql/ and deploy/server/), e.g.
# one from before the base schema of 0.10.0 (W937): the reset of the deploy.
# Creates <db>_new, <db>_blank, <db>_mod, <db>_mod_new, <db>_fk, <db>_fk_new
# and <db>_k4 and drops them at the end. Synthetic data only.
set -euo pipefail
db=${1:?usage: test_reset_campaign.sh <empty database>}
[[ "$db" =~ ^[a-z_][a-z0-9_]{0,40}$ ]] || { echo "invalid database name: $db" >&2; exit 2; }
src=$(cd "$(dirname "$0")/.." && pwd -P)
reset="$src/deploy/server/reset_campaign.sh"
export PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning"
q() { local d=$1; shift; psql -X -q -At -v ON_ERROR_STOP=1 -d "$d" "$@"; }
extra=("${db}_new" "${db}_blank" "${db}_mod" "${db}_mod_new" "${db}_fk" "${db}_fk_new" "${db}_k4")
cleanup() { for d in "${extra[@]}"; do dropdb --if-exists "$d" 2>/dev/null || true; done; }
trap cleanup EXIT
cleanup
fail() { echo "FAIL: $*" >&2; exit 1; }
# State of the reset marker: "completed", "open" or "none".
marker() {
  q "$1" -c "SELECT CASE WHEN to_regclass('public.reset_state') IS NULL THEN 'none'
                         WHEN EXISTS (SELECT 1 FROM reset_state WHERE completed_at IS NULL) THEN 'open'
                         ELSE 'completed' END"
}

# Row count and md5 of every table of schemas core and public.
fingerprint() {
  q "$1" <<'SQL'
DO $$
DECLARE r record; n bigint; h text; out text := '';
BEGIN
    FOR r IN SELECT schemaname AS s, tablename AS t FROM pg_tables WHERE schemaname IN ('core', 'public') ORDER BY 1, 2 LOOP
        EXECUTE format('SELECT count(*), coalesce(md5(string_agg(md5(x::text), '''' ORDER BY md5(x::text))), ''-'') FROM %I.%I x', r.s, r.t)
            INTO n, h;
        out := out || r.s || '.' || r.t || ' ' || n || ' ' || h || E'\n';
    END LOOP;
    PERFORM set_config('test.fp', out, false);
END $$;
SELECT current_setting('test.fp');
SQL
}

# 1. old database
old_release=$(cd "${OLD_RELEASE:-$src}" && pwd -P)
bash "$old_release/deploy/server/migrate.sh" "$db" sql/fork/test_seed.sql | tail -1
q "$db" <<'SQL'
-- Five synthetic Steelbound players with identities and campaign pilots.
INSERT INTO core.player (player_id)
SELECT ('00000000-0000-4000-8000-0000000919' || lpad(n::text, 2, '0'))::uuid FROM generate_series(1, 5) n;
INSERT INTO core.identity (provider_id, external_id, player_id, verified_by)
SELECT 'steelbound', (919000 + n)::text, ('00000000-0000-4000-8000-0000000919' || lpad(n::text, 2, '0'))::uuid, 'ticket'
FROM generate_series(1, 5) n;
INSERT INTO accounts (xuid, faction)
SELECT ('00000000-0000-4000-8000-0000000919' || lpad(n::text, 2, '0'))::uuid, 'hsd' FROM generate_series(1, 5) n
ON CONFLICT DO NOTHING;
INSERT INTO core.display_name (player_id, name, name_key, skeleton)
SELECT p.player_id, 'Reset Test', 'reset test', 'reset test' FROM core.player p
WHERE NOT EXISTS (SELECT 1 FROM core.display_name d WHERE d.player_id = p.player_id) ORDER BY p.player_id LIMIT 1;
INSERT INTO core.display_name_reservation (player_id, name_key, skeleton, until)
SELECT player_id, 'old name', 'old name', now() + interval '20 days' FROM core.player ORDER BY player_id LIMIT 1
ON CONFLICT DO NOTHING;
INSERT INTO core.audit_log (source, action, player_id, detail)
SELECT 'core-api', 'reset_test', player_id, 'synthetic' FROM core.player;
SQL
players=$(q "$db" -c "SELECT count(*) FROM core.player")
[ "$players" -gt 0 ] || fail "the test seed has no players"
[ "$(q "$db" -c "SELECT count(*) FROM accounts")" -gt 0 ] || fail "the test seed has no campaign pilots"
before=$(fingerprint "$db")

# 2. reset with the accounts
set +e
out=$(bash "$reset" "$db" "${db}_new")
rc=$?
set -e
[ $rc = 0 ] || { echo "$out"; fail "reset exit $rc"; }
echo "$out" | grep -q "FAIL" && { echo "$out"; fail "a check failed"; }
[ "$(fingerprint "$db")" = "$before" ] || fail "the old database changed"
[ "$(q "${db}_new" -c "SELECT count(*) FROM core.player")" = "$players" ] || fail "players not copied"
[ "$(q "${db}_new" -c "SELECT count(*) FROM accounts")" = 0 ] || fail "campaign pilots copied"
max=$(q "${db}_new" -c "SELECT max(audit_id) FROM core.audit_log")
next=$(q "${db}_new" -c "SELECT nextval('core.audit_log_audit_id_seq')")
[ "$next" -gt "$max" ] || fail "core audit sequence $next not after $max"
[ "$(marker "${db}_new")" = "completed" ] || fail "reset_state of ${db}_new: $(marker "${db}_new"), expected completed"
echo "reset with accounts: ok ($players players)"

# 3. never into a database with tables
set +e
bash "$reset" "$db" "${db}_new" >/dev/null 2>&1
rc=$?
set -e
[ $rc = 2 ] || fail "second reset into the same database: exit $rc, expected 2"
echo "second reset refused: ok"

# 4. complete restart
bash "$reset" --no-accounts "${db}_blank" >/dev/null
[ "$(q "${db}_blank" -c "SELECT count(*) FROM core.player")" = 0 ] || fail "--no-accounts copied players"
[ "$(marker "${db}_blank")" = "completed" ] || fail "--no-accounts: reset_state $(marker "${db}_blank")"
echo "--no-accounts: ok"

# 5. seeded table changed by hand: stops after the migration, marked incomplete
createdb -T "$db" "${db}_mod"
q "${db}_mod" -c "UPDATE core.display_name_blocklist SET contains = NOT contains WHERE term = (SELECT min(term) FROM core.display_name_blocklist)"
set +e
out=$(bash "$reset" "${db}_mod" "${db}_mod_new" 2>&1)
rc=$?
set -e
[ $rc = 1 ] || fail "seed difference: exit $rc, expected 1"
[ "$(q "${db}_mod_new" -c "SELECT count(*) FROM core.player")" = 0 ] || fail "seed difference: accounts copied anyway"
[ "$(marker "${db}_mod_new")" = "open" ] || fail "seed difference: reset_state $(marker "${db}_mod_new"), expected open"
echo "$out" | grep -q "ABORTED: ${db}_mod_new is incomplete" || { echo "$out"; fail "seed difference: no ABORTED message"; }
dropdb "${db}_mod_new"
bash "$reset" --accept-seed-diff "${db}_mod" "${db}_mod_new" >/dev/null
[ "$(marker "${db}_mod_new")" = "completed" ] || fail "--accept-seed-diff: reset_state $(marker "${db}_mod_new")"
echo "seed difference: ok"

# 6. the copy fails after the migration (W919 S2, K3): an identity of a
#    provider only the old database has (synthetic values, recognisable).
createdb -T "$db" "${db}_fk"
q "${db}_fk" <<'SQL'
INSERT INTO core.provider (provider_id, display_name, player_id_rule, trust_level, enabled)
VALUES ('resettestprov', 'Reset Test', 'xuid', 0, false);
INSERT INTO core.player (player_id) VALUES ('00000000-0000-4000-8000-000000091999');
INSERT INTO core.identity (provider_id, external_id, player_id, verified_by)
VALUES ('resettestprov', '91999917', '00000000-0000-4000-8000-000000091999', 'admin');
SQL
set +e
out=$(bash "$reset" --accept-seed-diff "${db}_fk" "${db}_fk_new" 2>&1)
rc=$?
set -e
[ $rc = 1 ] || { echo "$out"; fail "failed copy: exit $rc, expected 1"; }
echo "$out" | grep -q "SQLSTATE 23503" || { echo "$out"; fail "failed copy: SQLSTATE not named"; }
if echo "$out" | grep -qE "91999917|resettestprov|000000091999|Reset Test"; then
  fail "failed copy: row contents in the output"
fi
echo "$out" | grep -q "ABORTED: ${db}_fk_new is incomplete" || { echo "$out"; fail "failed copy: no ABORTED message"; }
[ "$(marker "${db}_fk_new")" = "open" ] || fail "failed copy: reset_state $(marker "${db}_fk_new"), expected open"
[ "$(q "${db}_fk_new" -c "SELECT count(*) FROM core.player")" = 0 ] || fail "failed copy: a part was copied"
echo "failed copy: ok (only the SQLSTATE, marked incomplete)"

# 7. another connection to the old database (W919 K4): refused, nothing created.
psql -X -q -d "$db" -c "SELECT pg_sleep(120)" >/dev/null 2>&1 &
sleeper=$!
for _ in $(seq 1 50); do
  n=$(q "$db" -c "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND query LIKE '%pg_sleep(120)%'")
  [ "$n" -ge 1 ] && break
  sleep 0.2
done
[ "$n" -ge 1 ] || fail "open connection: the test session did not start"
set +e
out=$(bash "$reset" "$db" "${db}_k4" 2>&1)
rc=$?
set -e
q "$db" -c "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND query LIKE '%pg_sleep(120)%'" >/dev/null
wait "$sleeper" 2>/dev/null || true
[ $rc = 2 ] || { echo "$out"; fail "open connection: exit $rc, expected 2"; }
echo "$out" | grep -q "other open connection" || { echo "$out"; fail "open connection: no message"; }
if psql -X -q -At -d "${db}_k4" -c "SELECT 1" >/dev/null 2>&1; then fail "open connection: ${db}_k4 was created"; fi
echo "open connection to the old database: refused, ok"

echo "test_reset_campaign: all checks passed"
