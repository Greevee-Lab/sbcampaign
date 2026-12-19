#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
#
# Checks the maintenance of an instance database end to end on a fresh,
# empty database, with synthetic data shaped like a running season (players
# with display names, renamed players with reservations, Core API accesses
# and audit, game audit, results ledger, pilots, garage, leaderboard):
#
#   1. migrate (this release, test seed) and fill the season,
#   2. migrate again (nothing to do), annul one identity's results,
#   3. season reset through deploy/server/maint.sh (report, dry run, then
#      apply with an encrypted backup): the campaign is empty, the core
#      unchanged row for row,
#   4. restore.sh brings the campaign of the backup back and keeps the core;
#      a dump with other schema files (fork_migrations) is refused without
#      RESTORE_CORE; with RESTORE_CORE a dump comes back whole, also into a
#      database just made with createdb; a refused or unreadable dump is
#      kept, a dump from before 0.10.0 is warned about; a truncated dump,
#      an error in the middle of the restore, another open session and a
#      systemctl without answer leave the database exactly as it was, and
#      the confirmation files go also when there is no dump (W950),
#   5. the production database needs the confirmation, a database outside
#      MAINT_DATABASES is refused.
#
#   tools/test_maint.sh <empty database>
#
# Environment: the usual PG* variables; PLAYERS [40] synthetic players.
# Needs gpg (throwaway key in a temporary home). Synthetic data only.
# Replaces tools/test_core_split.sh (W937): the takeover from a database
# before the core split and the way back are gone with the campaign restart
# with 0.10.0.
set -euo pipefail
db=${1:?usage: test_maint.sh <empty database>}
[[ "$db" =~ ^[a-z_][a-z0-9_]{0,40}$ ]] || { echo "invalid database name: $db" >&2; exit 2; }
players=${PLAYERS:-40}
[[ "$players" =~ ^[0-9]+$ ]] && [ "$players" -ge 5 ] && [ "$players" -le 99999 ] || { echo "PLAYERS: 5..99999" >&2; exit 2; }
src=$(cd "$(dirname "$0")/.." && pwd -P)
work=$(mktemp -d)
# A second database for the disaster recovery into a fresh database (W945 S1).
dr=${db}_dr
# A copy for a dump that fails in the middle of the restore (W950 M2), and a
# session held open against the database (W950 S2).
bad=${db}_bad
holder=
trap '[ -z "$holder" ] || kill "$holder" 2>/dev/null; rm -rf "$work"; dropdb --if-exists "$dr" 2>/dev/null; dropdb --if-exists "$bad" 2>/dev/null; true' EXIT
export PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning"
psql_db() { psql -X -q -v ON_ERROR_STOP=1 -d "$db" "$@"; }
# (tr: psql on Windows ends lines with CR LF)
q() { psql_db -At -F ' ' -c "$1" | tr -d '\r'; }
fail() { echo "FAIL: $*" >&2; exit 1; }

# Row count and md5 per core table (whole row as text, sorted).
fingerprint() {
  local t
  for t in provider player identity display_name display_name_reservation display_name_blocklist api_access api_idempotency; do
    q "SELECT '$t', count(*), md5(coalesce(string_agg(x::text, chr(10) ORDER BY x::text), '')) FROM core.$t x"
  done
}
# The whole database (all schemas with constraints and indexes, every row)
# as one checksum; the random \restrict key of pg_dump 18 left out.
dbstate() { pg_dump --no-owner --no-privileges -d "$db" | grep -vE '^\\(un)?restrict ' | md5sum; }

# ---- 1. A running season ----------------------------------------------------
echo "== 1. migrate and fill a season"
bash "$src/deploy/server/migrate.sh" "$db" sql/fork/test_seed.sql | tail -n 1
# The test seed brings players of its own; the synthetic ones are counted apart.
seed_players=$(q "SELECT count(*) FROM core.player")
seed_accounts=$(q "SELECT count(*) FROM accounts")
psql_db -v n="$players" <<'SQL'
-- Synthetic Steelbound accounts 990001.. (pseudo-XUID 0x53424C01_<id>).
CREATE TEMP TABLE synth AS
SELECT g, (990000 + g) AS account,
       lpad(to_hex(x'53424C0100000000'::bigint + 990000 + g), 32, '0')::uuid AS pid,
       'Pilot ' || translate(g::text, '0123456789', 'abcdefghjk') AS name,
       'Old ' || translate(g::text, '0123456789', 'abcdefghjk') AS old_name
FROM generate_series(1, :n) g;

INSERT INTO core.player (player_id, created_at) SELECT pid, now() - make_interval(hours => g) FROM synth;
INSERT INTO core.identity (provider_id, external_id, player_id, verified_by, created_at, last_seen_at, suspended)
SELECT 'steelbound', account::text, pid, CASE WHEN g % 2 = 0 THEN 'ticket' ELSE 'first_login' END,
       now() - make_interval(hours => g), now() - make_interval(mins => g), g % 17 = 0
FROM synth;
-- Display names: most players; every 5th renamed two days ago (old name
-- reserved, next change in five days).
INSERT INTO core.display_name (player_id, name, name_key, skeleton, changed_at)
SELECT pid, name, lower(name), replace(replace(translate(lower(name), 'i10 ', 'llo'), 'rn', 'm'), 'vv', 'w'),
       CASE WHEN g % 5 = 0 THEN now() - interval '2 days' ELSE now() - interval '20 days' END
FROM synth WHERE g % 7 <> 0;
INSERT INTO core.display_name_reservation (player_id, name_key, skeleton, until)
SELECT pid, lower(old_name), replace(replace(translate(lower(old_name), 'i10 ', 'llo'), 'rn', 'm'), 'vv', 'w'),
       now() + interval '28 days'
FROM synth WHERE g % 5 = 0 AND g % 7 <> 0;
INSERT INTO core.display_name_blocklist (term, contains) VALUES ('synthblock', true);
INSERT INTO core.api_access (access_id, provider_id, cert_sha256, scopes) VALUES
    ('steelnet-synth', 'steelbound', repeat('ab', 32), ARRAY['identity:write', 'profile:write', 'read:public']),
    ('stats-synth', NULL, repeat('cd', 32), ARRAY['read:public']);
UPDATE core.api_access SET revoked_at = now() WHERE access_id = 'stats-synth';
INSERT INTO core.api_idempotency (access_id, key, method, request_hash, response)
SELECT 'steelnet-synth', 'key-' || g, 'SetDisplayName', sha256(g::text::bytea), CASE WHEN g % 3 = 0 THEN NULL ELSE sha256(('r' || g)::bytea) END
FROM synth WHERE g % 7 <> 0;
-- Core audit (identities, Core API writes) and game audit (campaign).
INSERT INTO core.audit_log (at, source, action, identity_id, player_id, detail)
SELECT now() - make_interval(hours => s.g), 'gateway', 'identity_created', i.identity_id, s.pid, 'steelbound verified_by=ticket'
FROM synth s JOIN core.identity i ON i.player_id = s.pid;
INSERT INTO core.audit_log (at, source, action, identity_id, player_id, access_id, provider_id, method, outcome)
SELECT now() - make_interval(mins => s.g), 'steelnet-synth', 'api_write', i.identity_id, s.pid, 'steelnet-synth', 'steelbound', 'SetDisplayName', 'ok'
FROM synth s JOIN core.identity i ON i.player_id = s.pid WHERE s.g % 7 <> 0;
INSERT INTO audit_log (at, source, action, identity_id, player_id, provider_id, method, outcome)
SELECT now() - make_interval(mins => s.g * 3 + k), 'gateway-steelbound', 'game_write', i.identity_id, s.pid, 'steelbound',
       (ARRAY['NewUserInfo', 'SetUserInfo', 'AddUserPoint'])[k], 'ok'
FROM synth s JOIN core.identity i ON i.player_id = s.pid, generate_series(1, 3) k WHERE s.g % 4 <> 0;
-- Campaign: pilots (every 4th player has not played yet), garage,
-- leaderboard, results ledger.
INSERT INTO accounts (xuid, xname, faction, pilot, "language")
SELECT pid, name, (ARRAY['hsd', 'prf', 'rb']::faction[])[1 + g % 3], decode(repeat('5a', 96), 'hex'), 'en'
FROM synth WHERE g % 4 <> 0;
INSERT INTO accounts (xuid) SELECT pid FROM synth WHERE g % 4 = 0;
INSERT INTO garage ("type", "serial", xuid, faction)
SELECT 1 + g % 4, 900000 + g, pid, (ARRAY['hsd', 'prf', 'rb']::faction[])[1 + g % 3] FROM synth WHERE g % 4 <> 0;
INSERT INTO leaderboard (xuid, faction, round, turn, "map", stat1, stat2)
SELECT pid, (ARRAY['hsd', 'prf', 'rb']::faction[])[1 + g % 3], 1, 1, 1, 10 + g, g FROM synth WHERE g % 4 <> 0;
INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, "map", faction, points, lobby_key)
SELECT i.identity_id, s.pid, 'user_points', 1, 1, 1, (ARRAY['hsd', 'prf', 'rb']::faction[])[1 + s.g % 3],
       ARRAY[10 + s.g, s.g, 0, 0, 0, 0, 0, 0, 0, 0]::bigint[], decode(repeat('5a', 16), 'hex')
FROM synth s JOIN core.identity i ON i.player_id = s.pid WHERE s.g % 4 <> 0;
UPDATE shop SET vtstock = greatest(vtstock - 3, 0), "serial" = "serial" + 3 WHERE vtlimit IS NOT NULL;
SQL
all_players=$((seed_players + players))
accounts=$((seed_accounts + players))
[ "$(q "SELECT count(*) FROM core.player")" = "$all_players" ] || fail "players"
[ "$(q "SELECT count(*) FROM accounts")" = "$accounts" ] || fail "accounts"
# Campaign tables may reference each other (e.g. battle_vt -> gateway_result), never the core.
[ "$(q "SELECT count(*) FROM pg_constraint c JOIN pg_class r ON r.oid = c.confrelid WHERE c.contype = 'f' AND c.connamespace = 'public'::regnamespace AND r.relnamespace = 'core'::regnamespace")" = 0 ] ||
  fail "campaign tables reference the core"
game_audit=$(q "SELECT count(*) FROM audit_log WHERE action = 'game_write'")
echo "   season: $all_players players, $(q "SELECT count(*) FROM core.identity") identities," \
  "$(q "SELECT count(*) FROM core.display_name") display names, $(q "SELECT count(*) FROM core.display_name_reservation") reservations," \
  "$game_audit game audit rows, $(q "SELECT count(*) FROM gateway_result") results, $accounts accounts"

# ---- 2. Idempotent, annulment ----------------------------------------------
echo "== 2. second run, annulment"
bash "$src/deploy/server/migrate.sh" "$db" sql/fork/test_seed.sql | tail -n 1 | grep -q " 0 applied" ||
  fail "second migrate run applied something"
annul=$(q "SELECT user_reports, now_suspended FROM annul_identity_results('steelbound', '990001', true, false, 'test')")
[ "$annul" = "1 t" ] || fail "annul: $annul"
[ "$(q "SELECT count(*) FROM core.audit_log WHERE action = 'identity_suspended'")" = 1 ] || fail "annul: core audit"
[ "$(q "SELECT count(*) FROM audit_log WHERE action = 'results_annulled'")" = 1 ] || fail "annul: campaign audit"
fingerprint >"$work/core.txt"

# ---- 3. Season reset --------------------------------------------------------
echo "== 3. season reset (maint.sh)"
export GNUPGHOME=$work/gnupg MAINT_DIR=$work/maint BACKUP_DIR=$work/backups MAINT_DATABASES=$db \
  MAINT_SKIP_SERVICE_CHECK=1 BACKUP_PUBKEY=$work/pub.asc
mkdir -p "$GNUPGHOME" "$MAINT_DIR"; chmod 700 "$GNUPGHOME" 2>/dev/null || true
gpg --batch --quiet --passphrase '' --quick-gen-key 'synthetic backup test' ed25519 cert never 2>/dev/null
fpr=$(gpg --batch --list-keys --with-colons 2>/dev/null | awk -F: '/^fpr/ {print $10; exit}')
gpg --batch --quiet --passphrase '' --quick-add-key "$fpr" cv25519 encr never 2>/dev/null
gpg --batch --armor --export "$fpr" >"$BACKUP_PUBKEY"
core_fp=$(q "SELECT campaign_reset_core_fingerprint()" | md5sum | cut -d' ' -f1)

echo "report" >"$MAINT_DIR/$db.request"
bash "$src/deploy/server/maint.sh" "$db" | tr -d '\r' >"$work/report.txt"
grep -q "^core player $all_players$" "$work/report.txt" || fail "report: core players"
grep -q "^campaign accounts $accounts$" "$work/report.txt" || fail "report: campaign accounts"
grep -q "^settings " "$work/report.txt" || fail "report: period"
echo "reset start=2030-01-08T18:00Z" >"$MAINT_DIR/$db.request"
if bash "$src/deploy/server/maint.sh" "$db" >/dev/null 2>&1; then :; else fail "dry run with start"; fi
echo "report start=2030-01-08T18:00Z" >"$MAINT_DIR/$db.request"
if bash "$src/deploy/server/maint.sh" "$db" >/dev/null 2>&1; then fail "report with start accepted"; fi
echo "unsplit apply" >"$MAINT_DIR/$db.request"
if bash "$src/deploy/server/maint.sh" "$db" >/dev/null 2>&1; then fail "unknown action accepted"; fi
echo "reset" >"$MAINT_DIR/$db.request"
bash "$src/deploy/server/maint.sh" "$db" | tr -d '\r' >"$work/dry.txt"
[ ! -e "$MAINT_DIR/$db.request" ] || fail "request not deleted"
grep -q "^campaign accounts $accounts$" "$work/dry.txt" || fail "dry run: accounts"
[ "$(q "SELECT count(*) FROM accounts")" = "$accounts" ] || fail "dry run changed data"

echo "reset apply start=2030-01-08T18:00Z" >"$MAINT_DIR/$db.request"
bash "$src/deploy/server/maint.sh" "$db" >"$work/reset.txt"
grep -q "season reset done" "$work/reset.txt" || fail "reset did not finish"
ls "$BACKUP_DIR"/"$db"-*.dump.gpg >/dev/null 2>&1 || fail "no backup before the reset"
for t in accounts garage leaderboard gateway_result; do
  [ "$(q "SELECT count(*) FROM $t")" = 0 ] || fail "reset: $t not empty"
done
[ "$(q "SELECT round || '/' || turn || ' ' || to_char(\"period\" AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') FROM settings")" = "1/1 2030-01-08 18:00" ] ||
  fail "reset: settings"
[ "$(q "SELECT count(*) FILTER (WHERE vtstock IS NOT DISTINCT FROM vtlimit AND \"serial\" = 1) FROM shop")" = "$(q "SELECT count(*) FROM shop")" ] ||
  fail "reset: shop"
[ "$(q "SELECT action FROM audit_log")" = campaign_reset ] || fail "reset: campaign audit"
[ "$(q "SELECT campaign_reset_core_fingerprint()" | md5sum | cut -d' ' -f1)" = "$core_fp" ] || fail "reset changed the core"
fingerprint | cmp -s - "$work/core.txt" || fail "reset changed the core (fingerprint)"
echo "   reset: $(grep -c '^campaign ' "$work/dry.txt") campaign tables emptied, core $(grep -c '^core ' "$work/dry.txt") tables kept," \
  "$(q "SELECT count(*) FROM core.player") players, $(q "SELECT count(*) FROM core.display_name") display names unchanged"

# ---- 4. Restore -------------------------------------------------------------
echo "== 4. restore (restore.sh)"
# The backup taken before the reset brings the campaign back (campaign
# only); the core stays as it is.
export RESTORE_DIR=$work/restore RESTORE_TEST_DATABASES="$db $dr"
mkdir -p "$RESTORE_DIR"
gpg --batch --quiet --decrypt -o "$RESTORE_DIR/$db.dump" "$(ls "$BACKUP_DIR"/"$db"-*.dump.gpg | head -n1)" 2>/dev/null
bash "$src/deploy/server/restore.sh" >"$work/restore.txt" 2>&1 || { cat "$work/restore.txt" >&2; fail "restore: campaign only"; }
grep -q "campaign only, the core stays" "$work/restore.txt" || fail "restore: campaign only (message)"
[ ! -e "$RESTORE_DIR/$db.dump" ] || fail "restore: plain dump not deleted"
[ "$(q "SELECT count(*) FROM accounts")" = "$accounts" ] || fail "restore: accounts not back"
[ "$(q "SELECT count(*) FROM audit_log WHERE action = 'game_write'")" = "$game_audit" ] || fail "restore: game audit not back"
fingerprint | cmp -s - "$work/core.txt" || fail "restore changed the core"
# A dump with other schema files (here one fork_migrations row less, as a
# dump of an older release) is refused unless the core is replaced too.
rec=$(q "SELECT name || ' ' || kind || ' ' || sha256 FROM fork_migrations WHERE name = 'fork/base_0100_data.sql'")
[ -n "$rec" ] || fail "fork/base_0100_data.sql not recorded"
q "DELETE FROM fork_migrations WHERE name = 'fork/base_0100_data.sql'" >/dev/null
pg_dump -Fc --no-owner --no-privileges -d "$db" -f "$work/other.dump"
read -r rec_name rec_kind rec_sum <<<"$rec"
q "INSERT INTO fork_migrations (name, kind, sha256) VALUES ('$rec_name', '$rec_kind', '$rec_sum')" >/dev/null
cp "$work/other.dump" "$RESTORE_DIR/$db.dump"
if bash "$src/deploy/server/restore.sh" >"$work/refused.txt" 2>&1; then fail "restore: dump with other schema files accepted without RESTORE_CORE"; fi
grep -q "other schema files" "$work/refused.txt" || { cat "$work/refused.txt" >&2; fail "restore: refusal message"; }
# A refused restore keeps the dump for another try (W945 S1).
cmp -s "$work/other.dump" "$RESTORE_DIR/$db.dump" || fail "restore: refused dump not kept"
grep -q "is kept" "$work/refused.txt" || fail "restore: refusal does not say the dump is kept"
rm -f "$RESTORE_DIR/$db.dump"
[ "$(q "SELECT count(*) FROM accounts")" = "$accounts" ] || fail "refused restore changed the campaign"
fingerprint | cmp -s - "$work/core.txt" || fail "refused restore changed the core"
# An unreadable dump is refused before anything changes, also with
# RESTORE_CORE, and is kept.
echo "not a dump" >"$RESTORE_DIR/$db.dump"
touch "$RESTORE_DIR/RESTORE_CORE"
if bash "$src/deploy/server/restore.sh" >"$work/bad.txt" 2>&1; then fail "restore: unreadable dump accepted"; fi
grep -q "not a readable dump" "$work/bad.txt" || { cat "$work/bad.txt" >&2; fail "restore: unreadable dump message"; }
[ -e "$RESTORE_DIR/$db.dump" ] || fail "restore: unreadable dump not kept"
[ ! -e "$RESTORE_DIR/RESTORE_CORE" ] || fail "restore: RESTORE_CORE not deleted after a failure"
rm -f "$RESTORE_DIR/$db.dump"
[ "$(q "SELECT count(*) FROM accounts")" = "$accounts" ] || fail "unreadable dump changed the campaign"
fingerprint | cmp -s - "$work/core.txt" || fail "unreadable dump changed the core"
# W950: each failed restore below leaves the database exactly as it was.
dbstate >"$work/state.txt"
unchanged() { dbstate | cmp -s - "$work/state.txt" || fail "$1 changed the database"; }
# Confirmation files without a dump go too (W950 S1): a later restore must
# not inherit them (a campaign restore would replace the core as well).
touch "$RESTORE_DIR/RESTORE_CORE" "$RESTORE_DIR/CONFIRM_PRODUCTION"
if bash "$src/deploy/server/restore.sh" >"$work/none.txt" 2>&1; then fail "restore without a dump succeeded"; fi
grep -q "expected exactly one" "$work/none.txt" || { cat "$work/none.txt" >&2; fail "restore without a dump: message"; }
[ ! -e "$RESTORE_DIR/RESTORE_CORE" ] && [ ! -e "$RESTORE_DIR/CONFIRM_PRODUCTION" ] ||
  fail "restore without a dump: confirmation files not deleted"
# A truncated dump (table of contents intact, data cut off) is refused before
# anything changes, in both modes, and kept (W950 M1).
pg_dump -Fc --no-owner --no-privileges -d "$db" -f "$work/full.dump"
size=$(wc -c <"$work/full.dump")
# Cut off the end of the data, but keep the table of contents and the rows of
# fork_migrations readable: what pg_restore --list and the schema file check
# alone would accept (the case of W950 M1).
cut=
for pct in 99 98 97 96 95 94 93 92 91 90; do
  head -c $((size * pct / 100)) "$work/full.dump" >"$work/cut.dump"
  pg_restore --list "$work/cut.dump" >/dev/null 2>&1 || continue
  pg_restore --data-only --table=fork_migrations -f - "$work/cut.dump" 2>/dev/null | grep -q 'fork/base_0100.sql' || continue
  if ! pg_restore -f - "$work/cut.dump" >/dev/null 2>&1; then cut=$pct; break; fi
done
[ -n "$cut" ] || fail "test setup: no truncated dump with readable table of contents and fork_migrations"
for mode in campaign core; do
  cp "$work/cut.dump" "$RESTORE_DIR/$db.dump"
  [ $mode = campaign ] || touch "$RESTORE_DIR/RESTORE_CORE"
  if bash "$src/deploy/server/restore.sh" >"$work/cut.txt" 2>&1; then fail "restore ($mode): truncated dump accepted"; fi
  grep -q "not a readable dump" "$work/cut.txt" || { cat "$work/cut.txt" >&2; fail "restore ($mode): truncated dump message"; }
  cmp -s "$work/cut.dump" "$RESTORE_DIR/$db.dump" || fail "restore ($mode): truncated dump not kept"
  unchanged "truncated dump ($mode)"
done
rm -f "$RESTORE_DIR/$db.dump"
# An error in the middle of the restore (a foreign key to a player missing in
# the dump fails when the constraints come back, after the data) rolls back
# everything (W950 M2).
dropdb --if-exists "$bad" 2>/dev/null
createdb -T "$db" "$bad"
gone=$(psql -X -q -At -v ON_ERROR_STOP=1 -d "$bad" -c "SET session_replication_role = replica;
  WITH d AS (DELETE FROM core.player WHERE player_id = (SELECT player_id FROM core.identity LIMIT 1) RETURNING 1)
  SELECT count(*) FROM d" | tr -d '\r')
[ "$gone" = 1 ] || fail "test setup: no player removed from the copy"
pg_dump -Fc --no-owner --no-privileges -d "$bad" -f "$RESTORE_DIR/$db.dump"
dropdb "$bad"
touch "$RESTORE_DIR/RESTORE_CORE"
if bash "$src/deploy/server/restore.sh" >"$work/mid.txt" 2>&1; then fail "restore: dump with a broken foreign key accepted"; fi
grep -q "is kept" "$work/mid.txt" || { cat "$work/mid.txt" >&2; fail "restore: failed restore does not keep the dump"; }
[ -e "$RESTORE_DIR/$db.dump" ] || fail "restore: dump not kept after an error in the middle"
unchanged "an error in the middle of the restore"
rm -f "$RESTORE_DIR/$db.dump"
# Another open session to the database refuses the restore (W950 S2).
pg_dump -Fc --no-owner --no-privileges -d "$db" -f "$RESTORE_DIR/$db.dump"
PGAPPNAME=test_maint_holder psql -X -q -d "$db" -c "SELECT pg_sleep(120)" >/dev/null 2>&1 &
holder=$!
for _ in $(seq 100); do
  [ "$(q "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'test_maint_holder'")" = 1 ] && break
  sleep 0.2
done
[ "$(q "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'test_maint_holder'")" = 1 ] ||
  fail "test setup: holding session not seen"
if bash "$src/deploy/server/restore.sh" >"$work/busy.txt" 2>&1; then fail "restore with another open session succeeded"; fi
grep -q "other open connection" "$work/busy.txt" || { cat "$work/busy.txt" >&2; fail "restore with another open session: message"; }
q "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = 'test_maint_holder'" >/dev/null
wait "$holder" 2>/dev/null || true
holder=
[ -e "$RESTORE_DIR/$db.dump" ] || fail "restore with another open session: dump not kept"
unchanged "a refused restore (other open session)"
# A systemctl without a clear answer refuses the restore (W950 S2); a running
# service too. (Fake systemctl first in PATH.)
mkdir -p "$work/bin"
for answer in none active; do
  if [ $answer = none ]; then
    printf '#!/bin/bash\necho "Failed to connect to bus" >&2\nexit 1\n' >"$work/bin/systemctl"
  else
    printf '#!/bin/bash\necho active\n' >"$work/bin/systemctl"
  fi
  chmod +x "$work/bin/systemctl"
  if PATH="$work/bin:$PATH" bash "$src/deploy/server/restore.sh" >"$work/sys.txt" 2>&1; then
    fail "restore with systemctl answer '$answer' succeeded"
  fi
  grep -qE "gave no answer|is active: stop it first" "$work/sys.txt" || { cat "$work/sys.txt" >&2; fail "restore with systemctl answer '$answer': message"; }
  unchanged "a refused restore (systemctl $answer)"
done
rm -f "$RESTORE_DIR/$db.dump"
# With RESTORE_CORE everything comes from the dump (disaster recovery).
pg_dump -Fc --no-owner --no-privileges -d "$db" -f "$RESTORE_DIR/$db.dump"
touch "$RESTORE_DIR/RESTORE_CORE"
bash "$src/deploy/server/restore.sh" >"$work/restore.txt" 2>&1 || { cat "$work/restore.txt" >&2; fail "restore: everything"; }
grep -q "everything (campaign and core)" "$work/restore.txt" || fail "restore: everything (message)"
[ ! -e "$RESTORE_DIR/RESTORE_CORE" ] || fail "restore: RESTORE_CORE not deleted"
[ "$(q "SELECT count(*) FROM accounts")" = "$accounts" ] || fail "restore everything: accounts"
fingerprint | cmp -s - "$work/core.txt" || fail "restore everything: core differs"
bash "$src/deploy/server/migrate.sh" "$db" sql/fork/test_seed.sql | tail -n 1 | grep -q " 0 applied" ||
  fail "migrate after restoring everything applied something"
grep -q "WARNING" "$work/restore.txt" && fail "restore everything: warning for a dump of this release"
# Disaster recovery into a database just made with createdb (no
# fork_migrations there, W945 S1): the whole dump comes back, the dump is
# deleted after the success.
dropdb --if-exists "$dr" 2>/dev/null
createdb "$dr"
pg_dump -Fc --no-owner --no-privileges -d "$db" -f "$RESTORE_DIR/$dr.dump"
touch "$RESTORE_DIR/RESTORE_CORE"
bash "$src/deploy/server/restore.sh" >"$work/dr.txt" 2>&1 || { cat "$work/dr.txt" >&2; fail "restore into a fresh database"; }
[ ! -e "$RESTORE_DIR/$dr.dump" ] || fail "restore into a fresh database: dump not deleted after success"
[ "$(db=$dr q "SELECT count(*) FROM accounts")" = "$accounts" ] || fail "restore into a fresh database: accounts"
(db=$dr fingerprint) | cmp -s - "$work/core.txt" || fail "restore into a fresh database: core differs"
bash "$src/deploy/server/migrate.sh" "$dr" sql/fork/test_seed.sql | tail -n 1 | grep -q " 0 applied" ||
  fail "migrate after restoring into a fresh database applied something"
# A dump from before 0.10.0 (no base schema recorded) restores with a warning (W945 K2).
db=$dr q "DELETE FROM fork_migrations WHERE name = 'fork/base_0100.sql'" >/dev/null
pg_dump -Fc --no-owner --no-privileges -d "$dr" -f "$RESTORE_DIR/$dr.dump"
touch "$RESTORE_DIR/RESTORE_CORE"
bash "$src/deploy/server/restore.sh" >"$work/old.txt" 2>&1 || { cat "$work/old.txt" >&2; fail "restore of a dump from before 0.10.0"; }
grep -q "WARNING: .* is from before 0.10.0" "$work/old.txt" || { cat "$work/old.txt" >&2; fail "no warning for a dump from before 0.10.0"; }
dropdb "$dr"
echo "   restore of the pre-reset backup: campaign back ($accounts accounts), core unchanged; dump with other" \
  "schema files and unreadable dump refused and kept; RESTORE_CORE restores everything, also into a" \
  "fresh database; dump from before 0.10.0 warned; truncated dump, error in the middle, open session and" \
  "silent systemctl leave the database unchanged; confirmation files go without a dump"

# ---- 5. Confirmation --------------------------------------------------------
echo "== 5. production confirmation, allowed databases"
echo "reset apply" >"$MAINT_DIR/steelcore.request"
if MAINT_DATABASES=steelcore bash "$src/deploy/server/maint.sh" steelcore >/dev/null 2>&1; then fail "production without confirmation"; fi
echo "reset apply" >"$MAINT_DIR/other.request"
if bash "$src/deploy/server/maint.sh" other >/dev/null 2>&1; then fail "database outside MAINT_DATABASES"; fi
rm -f "$MAINT_DIR/steelcore.request" "$MAINT_DIR/other.request"
echo "$db: season reset, backup, restore and confirmation ok"
