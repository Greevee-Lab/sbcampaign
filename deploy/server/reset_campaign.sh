#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
#
# Campaign reset into a NEW database, keeping the accounts (W919). For a
# release whose base schema changed, so that migrate.sh stops on the old
# database (W911: the lobby key columns are part of fork/w820_fundament.sql)
# and the season reset (campaign_reset(), maint.sh) cannot be used.
#
#   reset_campaign.sh [--accept-seed-diff] <old-db> <new-db>
#   reset_campaign.sh --no-accounts <new-db>
#
# 1. <new-db> must exist and be empty (no tables), or not exist; then it is
#    created (needs CREATEDB, otherwise the admin creates it first:
#    createdb -O <service role> <new-db>).
# 2. The full schema of this release: migrate.sh <new-db> sql/fork/preseason.sql
#    (one settings row, the shop catalog, the seeded providers and name
#    blocklist; no player data).
# 3. Unless --no-accounts: the account tables of the core (ACCOUNT_TABLES:
#    players, identities, display names, name reservations and change limits,
#    core audit) are copied from <old-db> with pg_dump --data-only, loaded in
#    one transaction, sequences set to the copied maximum. Nothing of the
#    campaign: pilots, garage, results, battles, leaderboard, war, awards,
#    accounts of supply points, game audit, Elo and VT ratings, the Core API
#    accesses (written from the configuration at start) and request cache.
#    The seeded tables (SEED_TABLES) are compared with the old database;
#    a difference stops the copy unless --accept-seed-diff.
# 4. Checks: per account table the row count and content hash equal to the
#    old database (0 rows with --no-accounts); every campaign table empty
#    except settings (1 row) and shop (the catalog); exit 1 if any fails.
#
# <old-db> is only read: every connection to it is a read-only session
# (default_transaction_read_only) and pg_dump reads one snapshot. It is
# never changed, renamed or dropped here; switching the instance to the new
# database is a separate step (deploy/README.md, "Campaign restart with a
# new database"). Prints counts, never contents. Runs as the service user
# (peer login over the local socket) like migrate.sh; PGHOST/PGPORT/PGUSER
# work for tests.
set -euo pipefail

usage() {
  echo "usage: reset_campaign.sh [--accept-seed-diff] <old-db> <new-db>" >&2
  echo "       reset_campaign.sh --no-accounts <new-db>" >&2
  exit 2
}

accounts=true
accept_seed_diff=false
args=()
for a in "$@"; do
  case "$a" in
  --no-accounts) accounts=false ;;
  --accept-seed-diff) accept_seed_diff=true ;;
  -*) usage ;;
  *) args+=("$a") ;;
  esac
done
if $accounts; then
  [ ${#args[@]} -eq 2 ] || usage
  old=${args[0]}
  new=${args[1]}
else
  [ ${#args[@]} -eq 1 ] || usage
  old=
  new=${args[0]}
fi
for d in $old $new; do
  [[ "$d" =~ ^[a-z_][a-z0-9_]*$ ]] || { echo "invalid database name: $d" >&2; exit 2; }
done
[ "$old" != "$new" ] || { echo "old and new database are the same" >&2; exit 2; }

release=$(cd "$(dirname "$0")/../.." && pwd -P)

# The accounts (schema core, fork/core_split.sql), in load order.
ACCOUNT_TABLES=(core.player core.identity core.display_name core.display_name_reservation core.audit_log)
# Filled by the migrations (identity.sql, core_api.sql): compared, not copied.
# Columns without the creation time.
declare -A SEED_COLS=(
  [core.provider]="provider_id, display_name, player_id_rule, pseudo_xuid_prefix, trust_level, enabled"
  [core.display_name_blocklist]="term, contains"
)
# Core tables that are campaign data or rebuilt at start: must stay empty.
CORE_EMPTY=(core.rating core.rating_event core.vt_rating core.vt_rating_event core.api_access core.api_idempotency)
# Public tables the pre-season migration fills.
PUBLIC_SEEDED="'fork_migrations', 'settings', 'shop'"

export PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning"
psql_on() { local db=$1; shift; psql -X -q -v ON_ERROR_STOP=1 -d "$db" "$@"; }
psql_new() { psql_on "$new" "$@"; }
psql_old() { PGOPTIONS="$PGOPTIONS -c default_transaction_read_only=on" psql_on "$old" "$@"; }

# Row count and content hash of a table (formula of the status fingerprint).
fingerprint() { # <psql function> <table> [columns]
  local fn=$1 t=$2 cols=${3:-}
  local row="t::text"
  [ -n "$cols" ] && row="ROW($cols)::text"
  $fn -At -c "SELECT count(*) || '|' || coalesce(md5(string_agg(md5($row), '' ORDER BY md5($row))), '-') FROM $t AS t"
}

# ---- old database ---------------------------------------------------------------
if $accounts; then
  split=$(psql_old -At -c "SELECT to_regclass('core.player') IS NOT NULL")
  [ "$split" = t ] || { echo "$old: no schema core (database before the core split): refused" >&2; exit 2; }
fi

# ---- new database ---------------------------------------------------------------
# Exists when a connection works (no connection to another database: the
# role may only be allowed its own databases in pg_hba.conf).
if ! psql_new -At -c "SELECT 1" >/dev/null 2>&1; then
  createdb "$new" || { echo "could not create or reach $new: create it as admin (createdb -O <service role> $new) and allow the role in pg_hba.conf, then run again" >&2; exit 2; }
  echo "$new: created"
fi
tables=$(psql_new -At -c "SELECT count(*) FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema')")
[ "$tables" = 0 ] || { echo "$new is not empty ($tables tables): refused (only a new, empty database)" >&2; exit 2; }

bash "$release/deploy/server/migrate.sh" "$new" sql/fork/preseason.sql | tail -1

# ---- accounts -----------------------------------------------------------------------
fail=0
if $accounts; then
  for t in "${ACCOUNT_TABLES[@]}"; do
    n=$(psql_new -At -c "SELECT count(*) FROM $t")
    [ "$n" = 0 ] || { echo "$new: $t has $n rows after the migration: refused" >&2; exit 1; }
  done
  seed_diff=0
  for t in "${!SEED_COLS[@]}"; do
    a=$(fingerprint psql_old "$t" "${SEED_COLS[$t]}")
    b=$(fingerprint psql_new "$t" "${SEED_COLS[$t]}")
    if [ "$a" != "$b" ]; then
      echo "seed table $t differs: old ${a%%|*} rows, new ${b%%|*} rows (content hash differs)"
      seed_diff=1
    fi
  done
  if [ $seed_diff = 1 ] && ! $accept_seed_diff; then
    echo "stopped: a seeded table differs between $old and $new (a change by hand?);" >&2
    echo "  check it, then drop $new and run again with --accept-seed-diff" >&2
    exit 1
  fi

  dump=$(mktemp)
  trap 'rm -f "$dump"' EXIT
  chmod 600 "$dump"
  targs=()
  for t in "${ACCOUNT_TABLES[@]}"; do targs+=(-t "$t"); done
  # A snapshot of the old database; pg_dump only reads.
  PGOPTIONS="$PGOPTIONS -c default_transaction_read_only=on" \
    pg_dump --data-only --no-owner --no-privileges --no-comments "${targs[@]}" -d "$old" >"$dump"
  {
    cat "$dump"
    # Sequences (core.audit_log.audit_id) after the highest copied value.
    cat <<'SQL'
DO $$
DECLARE r record; m bigint;
BEGIN
    FOR r IN SELECT c.table_schema AS s, c.table_name AS t, c.column_name AS col
             FROM information_schema.columns c
             WHERE c.table_schema = 'core'
               AND c.table_name IN ('player', 'identity', 'display_name', 'display_name_reservation', 'audit_log')
               AND (c.is_identity = 'YES' OR c.column_default LIKE 'nextval%')
    LOOP
        EXECUTE format('SELECT max(%I) FROM %I.%I', r.col, r.s, r.t) INTO m;
        PERFORM setval(pg_get_serial_sequence(format('%I.%I', r.s, r.t), r.col), coalesce(m, 0) + 1, false);
    END LOOP;
END $$;
SQL
  } | psql_new -1 >/dev/null
  rm -f "$dump"
  echo "$new: accounts copied from $old"
fi

# ---- checks --------------------------------------------------------------------------
check() { # <ok?> <text>
  if [ "$1" = ok ]; then echo "  ok   $2"; else echo "  FAIL $2"; fail=1; fi
}
echo "checks:"
for t in "${ACCOUNT_TABLES[@]}"; do
  b=$(fingerprint psql_new "$t")
  if $accounts; then
    a=$(fingerprint psql_old "$t")
    [ "$a" = "$b" ] && check ok "$t: ${b%%|*} rows, same content as $old" || check fail "$t: old ${a%%|*} rows, new ${b%%|*} rows or content differs"
  else
    [ "${b%%|*}" = 0 ] && check ok "$t: empty (--no-accounts)" || check fail "$t: ${b%%|*} rows, expected none"
  fi
done
for t in "${CORE_EMPTY[@]}"; do
  n=$(psql_new -At -c "SELECT count(*) FROM $t")
  [ "$n" = 0 ] && check ok "$t: empty" || check fail "$t: $n rows, expected none"
done
nonempty=$(psql_new -At <<SQL
DO \$\$
DECLARE r record; n bigint; bad text := '';
BEGIN
    FOR r IN SELECT tablename FROM pg_tables WHERE schemaname = 'public' AND tablename NOT IN ($PUBLIC_SEEDED) ORDER BY 1 LOOP
        EXECUTE format('SELECT count(*) FROM public.%I', r.tablename) INTO n;
        IF n > 0 THEN bad := bad || ' ' || r.tablename || '=' || n; END IF;
    END LOOP;
    PERFORM set_config('reset.bad', bad, false);
END \$\$;
SELECT current_setting('reset.bad');
SQL
)
nonempty=$(echo "$nonempty" | tr -d '\n')
[ -z "${nonempty// /}" ] && check ok "campaign tables (public) empty" || check fail "campaign tables not empty:$nonempty"
settings=$(psql_new -At -c "SELECT count(*) FROM settings")
[ "$settings" = 1 ] && check ok "settings: one pre-season row" || check fail "settings: $settings rows"
shop=$(psql_new -At -c "SELECT count(*) FROM shop")
[ "$shop" -gt 0 ] && check ok "shop: catalog with $shop rows" || check fail "shop: empty"
players=$(psql_new -At -c "SELECT count(*) FROM core.player")
names=$(psql_new -At -c "SELECT count(*) FROM core.display_name")

if [ $fail = 0 ]; then
  echo "$new: ready ($players players, $names display names kept; campaign empty)."
  echo "Next: switch the instance to $new (deploy/README.md, \"Campaign restart with a new database\")."
else
  echo "RESET CHECK FAILED: $new is not in use; drop it and look into the cause." >&2
  exit 1
fi
