#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
#
# Restore a decrypted backup, run by steelcore-restore.service (oneshot).
#
# The server cannot decrypt backups (no private key). The operator decrypts
# locally and drops the plain dump into RESTORE_DIR as <database>.dump, then
# starts this service. The script
#   1. refuses unless the matching service is stopped
#      (steelcore -> steelcore.service, steelcore_test -> steelcore-test.service),
#   2. for the production database also requires RESTORE_DIR/CONFIRM_PRODUCTION,
#   3. restores the campaign only (schema public: drop, recreate,
#      pg_restore --schema=public) and keeps the core (schema core: players,
#      identities, display names) and the meta war (schema meta, W822: a war
#      outlasts the season) as they are; this is the normal case, e.g.
#      the campaign of yesterday with today's players and names,
#   4. or, only if RESTORE_DIR/RESTORE_CORE exists, restores everything
#      (drops schemas public, core and meta, restores the whole dump): disaster
#      recovery. A campaign-only restore needs a dump with the same schema
#      files as the database (the names in fork_migrations, W937): a dump of
#      another schema (e.g. from before the campaign restart with 0.10.0)
#      would put a campaign beside a core and meta it was not built for, so
#      it can only be restored this way (also into a database just made
#      with createdb, which has no fork_migrations yet); a dump from before
#      0.10.0 (no fork/base_0100.sql) gets a warning line, the next
#      migrate.sh refuses such a database,
#   5. reads the whole dump before anything changes (a truncated or
#      unreadable dump, or one without fork_migrations, is refused, W950 M1),
#   6. replaces in ONE transaction: the drops and the pg_restore output run in
#      one psql session, COMMIT only after pg_restore wrote the whole dump;
#      any error on the way leaves the database as it was, constraints and
#      indexes included (W950 M2); the transaction first refuses when another
#      client is connected to the database (W950 S2, as reset_campaign.sh),
#   7. deletes the plain dump only after a successful restore: a refused or
#      failed restore leaves it in RESTORE_DIR for another try (otherwise
#      the operator deletes it by hand); the confirmation files go on every
#      exit, also when the folder holds no or several dumps (W950 S1).
#
# Environment: RESTORE_DIR [/etc/steelcore/restore],
#              RESTORE_TEST_DATABASES (tests only: further allowed databases)
set -euo pipefail

dir=${RESTORE_DIR:-/etc/steelcore/restore}
# The confirmation files always go (a new try needs a new confirmation), so
# the trap comes before any check (W950 S1); the plain dump only after a
# successful restore (W945 S1: a failed disaster recovery must not lose the
# only copy of the backup on the server).
done_ok=0
dump=
cleanup() {
  rm -f "$dir/CONFIRM_PRODUCTION" "$dir/RESTORE_CORE"
  [ -n "$dump" ] || return 0
  if [ "$done_ok" = 1 ]; then
    rm -f "$dump"
  else
    echo "restore not done: $dump is kept (try again or delete it by hand)" >&2
  fi
}
trap cleanup EXIT
shopt -s nullglob
dumps=("$dir"/*.dump)
[ ${#dumps[@]} -eq 1 ] || { echo "expected exactly one <database>.dump in $dir, found ${#dumps[@]}" >&2; exit 2; }
dump=${dumps[0]}

db=$(basename "$dump" .dump)
case "$db" in
steelcore_test) unit=steelcore-test.service ;;
steelcore)
  unit=steelcore.service
  [ -f "$dir/CONFIRM_PRODUCTION" ] || { echo "restoring the production database needs $dir/CONFIRM_PRODUCTION" >&2; exit 2; }
  ;;
*)
  # Tests only: another database named in RESTORE_TEST_DATABASES.
  [[ "$db" =~ ^[a-z_][a-z0-9_]*$ && " ${RESTORE_TEST_DATABASES:-} " == *" $db "* ]] ||
    { echo "unknown database: $db" >&2; exit 2; }
  unit=steelcore-restore-test-$db.service
  ;;
esac

# The service must be stopped. A systemctl that gives no clear answer (no
# bus, timeout) stops the restore instead of letting it run on (W950 S2);
# other sessions and timers are caught by the connection check below.
# (No systemctl at all: a test machine.)
if command -v systemctl >/dev/null; then
  state=$(timeout 30 systemctl is-active "$unit" 2>/dev/null) || true
  case "$state" in
  inactive | failed) ;;
  '') echo "systemctl gave no answer for $unit: refused (stop the service, then try again)" >&2; exit 2 ;;
  *) echo "$unit is $state: stop it first (steelnet-admin svc stop ${unit%.service})" >&2; exit 2 ;;
  esac
fi

# The schema files applied to the dump and to the database (names only: a
# repeatable file may differ in content between releases and is applied
# again by the next migrate.sh).
migrations() { sort | tr -d '\r'; }
# W950 M1: pg_restore --list reads only the table of contents at the start;
# writing the whole dump to nowhere reads every entry, so a truncated dump
# is refused here, before anything changes.
pg_restore -f /dev/null "$dump" || { echo "$(basename "$dump") is not a readable dump" >&2; exit 2; }
dump_migrations=$(pg_restore --data-only --table=fork_migrations -f - "$dump" |
  awk '/^COPY / { on = 1; next } /^\\\.$/ { on = 0 } on { print $1 }' | migrations)
[ -n "$dump_migrations" ] ||
  { echo "$(basename "$dump") has no fork_migrations rows: not a steelcore backup, refused" >&2; exit 2; }

if [ -f "$dir/RESTORE_CORE" ]; then
  # The database is not asked for its schema files here: disaster recovery
  # may restore into a database just made with createdb (no fork_migrations).
  if ! grep -qx 'fork/base_0100.sql' <<<"$dump_migrations"; then
    echo "WARNING: $(basename "$dump") is from before 0.10.0 (no fork/base_0100.sql in fork_migrations):" \
      "the next migrate.sh refuses this database; a campaign restart needs deploy/server/reset_campaign.sh" >&2
  fi
  echo "restoring $(basename "$dump") into $db: everything (campaign and core)"
  drop='DROP SCHEMA IF EXISTS core CASCADE; DROP SCHEMA IF EXISTS meta CASCADE;'
  only=()
else
  db_migrations=$(psql -X -q -At -d "$db" -c 'SELECT name FROM fork_migrations' | migrations)
  if [ "$dump_migrations" != "$db_migrations" ]; then
    echo "$(basename "$dump") has other schema files than $db (fork_migrations): restore it only with" \
      "$dir/RESTORE_CORE (replaces the core and meta too)" >&2
    exit 2
  fi
  echo "restoring $(basename "$dump") into $db: campaign only, the core stays"
  drop=
  only=(--schema=public)
fi
# W950 M2: one transaction. COMMIT is written only after pg_restore wrote
# the whole dump; an error (ON_ERROR_STOP), a truncated input or a kill
# before it ends the session without COMMIT, and PostgreSQL rolls back
# everything, the drops included. (Not psql -1: at the end of a truncated
# input it commits what came so far.)
{
  cat <<'SQL'
SET client_min_messages = warning;
BEGIN;
DO $$
DECLARE n bigint;
BEGIN
  SELECT count(*) INTO n FROM pg_stat_activity
   WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend';
  IF n > 0 THEN
    RAISE EXCEPTION 'restore refused: % other open connection(s) to this database (stop the service and close every other session)', n;
  END IF;
END $$;
SQL
  echo "$drop DROP SCHEMA public CASCADE; CREATE SCHEMA public;"
  pg_restore --no-owner --no-privileges ${only[@]+"${only[@]}"} -f - "$dump" && echo 'COMMIT;'
} | psql -X -q -v ON_ERROR_STOP=1 -d "$db" >/dev/null
done_ok=1
echo "restore of $db done"
