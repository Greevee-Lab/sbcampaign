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
#      --accept-seed-diff.
#
#   tools/test_reset_campaign.sh <empty database>
#
# Environment: the usual PG* variables (the role may create databases).
# Creates <db>_new, <db>_blank, <db>_mod, <db>_mod_new and drops them at the
# end. Synthetic data only.
set -euo pipefail
db=${1:?usage: test_reset_campaign.sh <empty database>}
[[ "$db" =~ ^[a-z_][a-z0-9_]{0,40}$ ]] || { echo "invalid database name: $db" >&2; exit 2; }
src=$(cd "$(dirname "$0")/.." && pwd -P)
reset="$src/deploy/server/reset_campaign.sh"
export PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning"
q() { local d=$1; shift; psql -X -q -At -v ON_ERROR_STOP=1 -d "$d" "$@"; }
extra=("${db}_new" "${db}_blank" "${db}_mod" "${db}_mod_new")
cleanup() { for d in "${extra[@]}"; do dropdb --if-exists "$d" 2>/dev/null || true; done; }
trap cleanup EXIT
cleanup
fail() { echo "FAIL: $*" >&2; exit 1; }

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
bash "$src/deploy/server/migrate.sh" "$db" sql/fork/test_seed.sql | tail -1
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
echo "--no-accounts: ok"

# 5. seeded table changed by hand
createdb -T "$db" "${db}_mod"
q "${db}_mod" -c "UPDATE core.display_name_blocklist SET contains = NOT contains WHERE term = (SELECT min(term) FROM core.display_name_blocklist)"
set +e
bash "$reset" "${db}_mod" "${db}_mod_new" >/dev/null 2>&1
rc=$?
set -e
[ $rc = 1 ] || fail "seed difference: exit $rc, expected 1"
[ "$(q "${db}_mod_new" -c "SELECT count(*) FROM core.player")" = 0 ] || fail "seed difference: accounts copied anyway"
dropdb "${db}_mod_new"
bash "$reset" --accept-seed-diff "${db}_mod" "${db}_mod_new" >/dev/null
echo "seed difference: ok"

echo "test_reset_campaign: all checks passed"
