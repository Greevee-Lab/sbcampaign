# Deploying sbcampaign

How this fork runs on its Linux server. The server is shared with other
services, so everything here works without root: a host admin tool installs
the unit files and forces user, group, cgroup slice and the file system
sandbox. No Rust toolchain is needed on the server; binaries come from the CI
artifact of a commit.

Host names and addresses are never stored in this repository. The deploy
script takes the ssh target from the environment.

## Layout on the server

| Path | Content | Writable by |
|---|---|---|
| `/opt/steelcore/releases/<commit12>/` | one release: `sbcampaign`, `sql/`, `deploy/`, `tools/`, `COMMIT` | deploy user |
| `/opt/steelcore/releases/current` | symlink to the active release | deploy user |
| `/opt/steelcore/releases/test` | symlink to the release of the test instance (same as `current`, or newer after `deploy.sh --test`) | deploy user |
| `/opt/steelcore/units/` | unit files, installed by the admin tool | deploy user |
| `/etc/steelcore/steelcore.toml` | production config (database `steelcore`, port 23457) | deploy user, service |
| `/etc/steelcore/steelcore-test.toml` | test config (database `steelcore_test`, port 23458) | deploy user, service |
| `/etc/steelcore/core-api/` | Core API TLS: `ca.crt`, `server.crt`, `server.key` (0640) | deploy user, service |
| `/etc/steelcore/gateway/` | Steelbound gateway TLS: `server.crt`, `server.key` (0640) | deploy user, service |
| `/etc/steelcore/admin.token`, `admin-test.token` | W923: token of the admin page (0640, group `steelcore`; optional, see "Admin page") | deploy user, read by service |
| `/etc/steelcore/annul/` | request file of `steelcore-annul` (normally empty) | deploy user, service |
| `/etc/steelcore/maint/` | request files of `steelcore-maint` / `steelcore-test-maint` (normally empty, mode 2770) | deploy user, service |
| `/etc/steelcore/backup-pubkey.asc` | OpenPGP public key for backups | deploy user |
| `/etc/steelcore/restore/` | drop folder for a decrypted dump (normally empty) | deploy user, service |
| `/var/lib/steelcore/backups/` | encrypted backups (`<db>-<UTC time>.dump.gpg`) | service |
| `/var/lib/steelcore/status/` | collected status and table fingerprints | service |
| `/var/lib/steelcore/public/` | public campaign data `<campaign>.json` (0755/0644, read by steelnet) | service |
| `/var/lib/steelcore/public-name.key` | secret key of the `Pilot #NNNN` placeholders (0600) | service |
| `/var/lib/steelcore/theatre-tables.bin` | W880: the game's theatre tables from the operator's `loc.xbe` (0640, never in a repository; optional, see "Theatre tables") | admin, read by service |

The services run as user `steelcore` in `steelcore.slice` (one core, 512 MB in
total) and may only write `/var/lib/steelcore` and `/etc/steelcore`. The
database is a local PostgreSQL with peer login over the Unix socket (Linux user
`steelcore` = role `steelcore`). The deploy user has no database access; all
database work runs inside the services below.

## Units (`deploy/units/`)

| Unit | Type | What it does |
|---|---|---|
| `steelcore` | notify | campaign service, database `steelcore`, `127.0.0.1:23457` |
| `steelcore-test` | notify | test campaign, database `steelcore_test` (synthetic data only), `127.0.0.1:23458`; runs `releases/test` |
| `steelcore-migrate` | oneshot | `sql/fork/migrations.list` on both databases, plus a one-time seed each |
| `steelcore-test-migrate` | oneshot | the same for the test database only, with the test release (`deploy.sh --test`) |
| `steelcore-maint` | oneshot, by hand | season reset or report of the production database (backup first, confirmation file) |
| `steelcore-test-maint` | oneshot, by hand | the same for the test database, with the test release; cannot touch production |
| `steelcore-backup` + `.timer` | oneshot, daily 04:30 UTC | encrypted `pg_dump` of both databases, 14 days retention |
| `steelcore-restore` | oneshot, by hand | restore a decrypted dump from the drop folder |
| `steelcore-annul` | oneshot, by hand | annul the reported results of one identity (request file) |
| `steelcore-status` + `.timer` | oneshot, every 10 min | database ping, migrations, newest backup, fingerprints |
| `steelcore-public` + `.timer` | oneshot, every 2 min | public campaign data of the production database (reads only; W880 addendum 7: writes `meta.public_file`, the bookkeeping of its own files; see "Public campaign data") |
| `steelcore-calibration` + `.timer` | oneshot, weekly Monday 06:30 UTC | calibration report of the bot plans into the status directory (admin only, 0640; FORK.md "Internal Elo and bot plans") |

The original protocol listens on loopback only (`bind_ip = "127.0.0.1"`): it
trusts the XUID the game reports. Public access goes through the Steelbound
gateway (TLS + ticket, production port 47100, test 47103, see below), which
refuses to start unless `bind_ip` is a loopback address. Because of the public
gateway port the units no longer carry `IPAddressDeny=any`; the Core API stays
on loopback through its bind address.

## Deploy

Requirements on the operator machine: `gh` (logged in), `ssh`, `tar`, bash.

```sh
export STEELCORE_SSH=<deploy-user>@<host>
export STEELCORE_SSH_KEY=~/.ssh/<key>          # optional
deploy/deploy.sh <commit>                       # e.g. deploy/deploy.sh 47f73d3
```

The script finds the successful CI run of the commit, downloads the artifact
`sbcampaign-x86_64-<sha>`, uploads it to `releases/<commit12>/` and runs
`deploy/server/activate.sh` on the server, which

1. points `releases/current` at the new release,
2. copies changed unit files to `/opt/steelcore/units/` and installs them with
   the admin tool,
3. runs `steelcore-migrate` (on failure `current` is switched back and nothing
   is restarted),
4. restarts `steelcore` and `steelcore-test`, starts both timers,
5. prints the status check,
6. keeps the newest five releases.

### Test first

`deploy/deploy.sh --test <commit>` deploys a release to the **test instance
only**: it points `releases/test` (not `current`) at the release, installs only
the `steelcore-test*` units, migrates only `steelcore_test`
(`steelcore-test-migrate`) and restarts only `steelcore-test`. Production keeps
its release, units, database and process. A failed test migration switches
`releases/test` back. A normal deploy of the same commit afterwards points both
links at it. The first test deploy needs a release that contains this feature;
before it, `steelcore-test` ran the release of `current`.

Other commands:

```sh
deploy/deploy.sh --status                 # status check
deploy/deploy.sh --releases               # releases on the server, * = active
deploy/deploy.sh --rollback <commit12>    # back to an older release
```

A rollback only switches the symlink, reinstalls that release's units and
restarts the services. It never touches the database, so roll back only to
releases whose code understands the current schema. Releases from before the
campaign restart with 0.10.0 do not (see "Campaign restart with a new
database"). Neither does a release from before a `once` migration that the
rolled-back-from release applied: e.g. after `fork/w937_drop_leftovers.sql`
(drops old structures) an older release would expect what is gone. Such a
rollback needs the database back as well: restore a backup taken right
before that deploy with `RESTORE_CORE` (see "Restore"); data written since
is lost. So take a backup before every deploy that brings a new `once` file
(`sudo steelnet-admin svc start steelcore-backup`).

### First setup

Once per server, before the first deploy (all as the deploy user):

```sh
cp deploy/config/steelcore.toml.example      /etc/steelcore/steelcore.toml
cp deploy/config/steelcore-test.toml.example /etc/steelcore/steelcore-test.toml
chmod 0640 /etc/steelcore/*.toml
mkdir -m 2770 /etc/steelcore/restore
# public key of the backup key pair, see "Backups"
cp backup-pubkey.asc /etc/steelcore/backup-pubkey.asc
```

## Migrations

`deploy/server/migrate.sh <database> [seed.sql]` applies the files listed in
`sql/fork/migrations.list` in order:

- `once`: applied exactly once. Changing such a file later is an error; add a
  new file instead.
- `repeatable`: applied again when the content changes (the upstream
  `CREATE OR REPLACE PROCEDURE` files).

Since the campaign restart with 0.10.0 (W937) the list starts with one base
schema, `sql/fork/base_0100.sql` (every table, index and view of the 28
`once` files before it; schema-identical, compared with `pg_dump
--schema-only`), and its seeded rows, `sql/fork/base_0100_data.sql`
(providers, name blocklist, shop catalog, campaign options). A schema change
is a new `once` file at the end of the list, never an edit of the base. A
database built by the old files is refused before anything is applied (a
recorded `once` file that is no longer listed; message "a database from
before the base schema"): it goes over with `reset_campaign.sh` (see
"Campaign restart with a new database").

Each file runs in one transaction together with its record in the table
`fork_migrations` (name, kind, sha256, time). A second run prints
`0 applied, N unchanged`. The seed runs once per database:
`sql/fork/preseason.sql` on production (one `settings` row so the service has a
campaign period; no player data), `sql/fork/test_seed.sql` on the test
database (synthetic data).

### Season start

The production database starts with a pre-season row (round 1, turn 1, one
week) that the service rolls over weekly. On launch day the operator sets the
real start, inside the service context, e.g. with a one-off migration file
that runs `TRUNCATE settings; INSERT INTO settings VALUES (1, 1, <end of turn 1>);`.

## Backups

`steelcore-backup` pipes `pg_dump --format=custom` straight into
`gpg --encrypt --recipient-file /etc/steelcore/backup-pubkey.asc`. Why gpg:
it is installed on the server, encrypts a stream to a public key without a
keyring or trust setup, and authenticates the ciphertext. (`openssl cms` would
need an X.509 certificate and buffers the whole file on decryption.) The
private key never goes to the server: the server can write backups but cannot
read them, which matters because the backup folder is readable for the deploy
group.

Create the key pair on the operator machine (once):

```sh
export GNUPGHOME=~/.steelcore/gnupg; mkdir -p -m 700 "$GNUPGHOME"
gpg --quick-gen-key 'steelcore backup' ed25519 cert never
gpg --quick-add-key <fingerprint> cv25519 encr never
gpg --armor --export <fingerprint>             > backup-pubkey.asc       # to the server
gpg --armor --export-secret-keys <fingerprint> > backup-SECRET.asc       # keep offline
```

Keep the secret key safe and offline (password manager, encrypted storage);
without it the backups are useless. Optionally protect it with a passphrase:
`gpg --passwd <fingerprint>`.

Run a backup now: `sudo steelnet-admin svc start steelcore-backup`.

## Restore

A restore replaces **only the campaign** (schema `public`) and keeps the
core (players, identities, display names) and the war (schema `meta`) as
they are, e.g. yesterday's campaign with today's players and names. Only if
`/etc/steelcore/restore/RESTORE_CORE` exists, the whole dump is restored
(schemas `public`, `core` and `meta`): disaster recovery. A dump with other
schema files than the database (the names in `fork_migrations`, e.g. a dump
from before the campaign restart with 0.10.0) is refused without
`RESTORE_CORE` (W937; before, only a dump from before the core split was).

**Older backups after a schema change.** The comparison is by name: every
deploy that adds a new `once` file to `sql/fork/migrations.list` makes all
backups taken before it restorable **only with `RESTORE_CORE`** - and that
also replaces the players, identities and display names (schema `core`) and
the war (schema `meta`) with the state of the backup; players and names made
since are lost. Take a fresh backup right after such a deploy, and prefer a
backup from after the last schema change when only the campaign should go
back. Under `RESTORE_CORE`, a dump from before 0.10.0 (no
`fork/base_0100.sql` in `fork_migrations`) is restored with a warning line;
the next `migrate.sh` refuses such a database (a campaign restart goes
through `deploy/server/reset_campaign.sh`).

Disaster recovery also works into a database just made with `createdb`
(no `fork_migrations` yet): with `RESTORE_CORE` the database is not asked
for its schema files.

1. Fetch and decrypt a backup on the operator machine:
   ```sh
   ssh "$STEELCORE_SSH" cat /var/lib/steelcore/backups/<db>-<time>.dump.gpg > b.dump.gpg
   GNUPGHOME=~/.steelcore/gnupg gpg --decrypt -o <db>.dump b.dump.gpg
   ```
2. Stop the service that uses the database
   (`steelcore` for `steelcore`, `steelcore-test` for `steelcore_test`):
   `sudo steelnet-admin svc stop steelcore-test`
3. Upload the plain dump as `<db>.dump` into the drop folder:
   `ssh "$STEELCORE_SSH" 'umask 027; cat > /etc/steelcore/restore/steelcore_test.dump' < steelcore_test.dump`
   For the production database also create `/etc/steelcore/restore/CONFIRM_PRODUCTION`;
   to replace the core too, also `/etc/steelcore/restore/RESTORE_CORE`.
   (`umask 027`: the restore service runs as another user of the group, so
   the file cannot be for the owner only; it is a plain copy of every
   player's data - keep it there no longer than needed, see step 4.)
4. `sudo steelnet-admin svc start steelcore-restore` - first reads the
   whole dump (a truncated or unreadable dump, or one without
   `fork_migrations`, is refused before anything changes), then in **one
   transaction**: refuses if another session is connected to the database,
   drops and recreates schema `public` (with `RESTORE_CORE` also drops
   schemas `core` **and** `meta`), runs the `pg_restore` output (without
   `RESTORE_CORE` only `--schema=public`) and commits only after the whole
   dump went in. Any error leaves the database exactly as it was. The
   restore also refuses when `systemctl` does not answer clearly. The
   confirmation files are deleted on every exit, the plain dump only after a
   successful restore: a refused or failed restore keeps it in the drop
   folder for another try (W945) - if you give up, delete it **right away**
   (`/etc/steelcore/restore/<db>.dump`).
5. Start the service again, delete the local plain dump.
6. Compare: `sudo steelnet-admin svc start steelcore-status`, then
   `/var/lib/steelcore/status/fingerprint-<db>.txt` (row count and md5 per
   table) against the copy taken before the backup.

## Status check

```sh
ssh "$STEELCORE_SSH" bash /opt/steelcore/releases/current/deploy/server/status.sh
```

Checks the main service and both timers, that port 23457 is bound to loopback
only, a protocol ping on the main service (`tools/handshake_client.py
--ping-only`: Ping/Pong and the XUID request, no database write), a full
handshake with the period request on the test instance, the collected database
status (at most 30 minutes old) and the age of the newest backup (at most 26
hours). Where a config has `[gateway_steelbound]`, it also checks the gateway
port: listener up, TLS with the key of `/etc/steelcore/gateway/server.crt`
(pin), and a request without ticket is refused (no data touched). Prints
`ok`, or `FAIL` with exit code 1.

## Core API

The network Core API (`steelcore.v1`, see `FORK.md`) starts only if the config
has a `[core_api]` section. It listens on loopback only (production
`127.0.0.1:47101`, test `127.0.0.1:47102`); the units additionally allow only
localhost. A public port follows only when a provider on another host is
connected.

**Certificates** (on the operator's machine; the CA key never goes to a server):

```sh
tools/steelcore-ca.sh init   ~/.steelcore/core-api-ca
tools/steelcore-ca.sh server ~/.steelcore/core-api-ca core-api-server
tools/steelcore-ca.sh client ~/.steelcore/core-api-ca steelnet-eu      # prints cert_sha256
```

Copy `ca.crt`, `core-api-server.crt` and `core-api-server.key` to
`/etc/steelcore/core-api/` as `ca.crt`, `server.crt`, `server.key` (mode 0640,
group `steelcore`). The provider gets its own `<access>.crt`/`.key` plus
`ca.crt`, and its fingerprint goes into `[[core_api.access]]` with the scopes
it needs (see the config examples). Restart the service after config changes.
W838: steelnet needs `campaign:read` and `campaign:write` in addition for the
launcher's "My pilot" page and the carry-over choice; without them the
launcher simply shows no campaign data.

- **Renew** (client certificates default to 397 days, server 825): issue a
  new certificate, add its fingerprint as a second access (other name),
  restart, switch the provider, remove the old access, restart.
- **Revoke:** remove the access and restart. Revoked accesses stay in the
  table `api_access` with `revoked_at` (audit rows keep their name).
- **Server certificate:** replace the files and restart; providers trust the
  CA, not the certificate.
- **Lost or leaked CA key:** create a new CA, reissue all certificates,
  replace `ca.crt` on both sides.

Smoke test on the server (as a user who can read the provider key):

```sh
python3 tools/core_api_client.py --port 47102 --ca ca.crt --cert steelnet-test.crt --key steelnet-test.key \
    steelcore.v1.PlayerService/CheckDisplayName '{"name": "Test Pilot"}'
```

Audit: `SELECT at, access_id, method, outcome FROM core.audit_log WHERE access_id IS NOT NULL ORDER BY at DESC LIMIT 20;`

## Admin page

W923. A small web page for the operator: the campaign at a glance (database,
season, round, turn, pilots per side), the pilot list with search (gamertag or
pilot name, side), a pilot with garage/inventory, vouchers, supply point
account, last sorties and last audit rows, and the one switch an operator may
change there: **bot fill** of this campaign (default on). Off means the server
answers every bot plan request with "no bots" (extension channel error 6) and
the host starts the battle without bots (client 0.10.0). The switch applies to
the next plan request; battles already planned keep their plan and their
result still counts. Every change writes an audit row (`audit_log`, action
`admin_bot_fill`, source `admin-page`, detail `admin session <n> (<sign-in
time>): bot fill on -> off`). A season reset empties the option with the
campaign, so a new campaign starts with bot fill on.

**Rule:** the page listens on loopback only and is exposed only in the
operator's private network (Tailscale, HTTPS) by the host's admin tool, like
the steelnet admin page. No public port, no firewall rule, no TLS code of its
own. Production `127.0.0.1:47081`, test instance `127.0.0.1:47082`.

1. **Token** (once per instance, as the deploy user; `/etc/steelcore` is
   setgid `steelcore`, so the service can read the file):

   ```sh
   umask 027
   python3 -c "import secrets; print(secrets.token_urlsafe(32))" > /etc/steelcore/admin.token
   chmod 640 /etc/steelcore/admin.token
   ```

   The token never goes into a repository, a log or a chat. A new token:
   replace the file and restart the service (every browser signs in again).
   The service refuses to start if the file is missing, gives anything to
   others or group write (mode other than 0640/0600/0440/0400), or the token
   is shorter than 32 characters.

2. **Config:** add to `/etc/steelcore/steelcore.toml` (test:
   `steelcore-test.toml` with port 47082 and `admin-test.token`), then
   restart the service. The units need no change.

   ```toml
   [admin]
   listen = "127.0.0.1:47081"
   token_file = "/etc/steelcore/admin.token"
   ```

3. **Exposure in the private network** (host admin tool / Tailscale, not in
   this repository), e.g. HTTPS on a tailnet port forwarded to
   `http://127.0.0.1:47081`. Behind HTTPS the session cookie is `Secure` with
   the `__Host-` prefix; `secure_cookie = false` is only for a local test over
   plain HTTP.

4. **Check:** `status.sh` checks every configured admin page: listener on
   loopback only, `/login` answers 200, `/` without a session only redirects
   to `/login` (303). It never signs in.

Security (details in Steelbound `poc-native/net/SECURITY.md`, "Admin page of
the campaign service"): sign-in with the token once (SHA-256, constant-time
compare), failed attempts share one bucket (5, then one per 12 s, then 429);
a random session id in an `HttpOnly; SameSite=Strict` cookie, idle 30 min,
at most 12 h, at most 8 sessions, gone on restart; every path except `/login`
and `/style.css` needs a session; the only write and sign-out need the
session's CSRF token, posts from another site are refused (`Sec-Fetch-Site`,
without it `Origin: null`); CSP without script,
`X-Frame-Options: DENY`, `Cache-Control: no-store`, `Referrer-Policy:
same-origin` (W959 Nachtrag 2); bodies up to 4 KiB; every value from the database is
HTML-escaped, invisible format characters (text direction overrides,
zero-width characters) are shown as `[U+XXXX]`. The page shows no tickets,
keys, tokens or IP addresses.

Connections (W923 Nachtrag 1): HTTP/1.1 only, at most 16 at once (more are
closed right after the accept), the request headers must arrive within 10 s
(also between two requests of a kept-alive connection), a connection ends
after 120 s at the latest. Refused sign-ins (wrong token, 429) and refused
connections are logged at most once a minute, with a count, so a loop cannot
trip journald's rate limit for the unit. The units set `LimitNOFILE=4096` as
headroom above the listeners' own limits.

## Bot strength against players (W978)

Since W978 the built-in strength table (version
`w738-pw8-w828-w841-w853-w865-w978-2026-12-20`) sets
`min_strength_vs_humans = 100`: bots whose opposing side has players are
planned at veteran (100) or above; a player's own bots against a side of bots
only still go down to 0. A new release is enough (no migration, no
configuration change); battles already planned keep their plan. A server that
loads its own table (`[bots] strength_table`) keeps the old rule until the
file gets the field (missing = 0). Expect a higher share "at the limit" in
the calibration report: a side held at its floor (100 against players) while
the plan misses 50 % counts as at the limit, and some lobbies (a weak player with Gen-1 own bots in turn 1)
can no longer be balanced to 50 %. See FORK.md, W978 row.

## Steelbound gateway

Public TLS access for Steelbound players (`FORK.md`, "Steelbound gateway").
It starts only if the config has a `[gateway_steelbound]` section, a `[ticket]`
section with at least one public key, and `[network] bind_ip` on loopback.

| Instance | Port | Ticket campaign | Ticket key |
|---|---|---|---|
| `steelcore` | 47100/tcp public | `steelbound-s1` | production key of the issuer (steelnet) |
| `steelcore-test` | 47103/tcp public | `steelbound-test` | separate test key |

The test instance has its own public port so the Steelbound client and testers
can use the test season from outside while production runs; its database only
holds synthetic or test data.

**Key and certificate** (on the operator's machine; one key for both ports =
one pin for clients):

```sh
tools/gateway-cert.sh new ~/.steelcore/gateway     # prints the pin
```

Copy `server.crt` and `server.key` to `/etc/steelcore/gateway/` (mode 0640,
group `steelcore`). The pin goes into the client configuration. `renew`
issues a new certificate for the same key (pin unchanged); a new key needs a
client update first (ship both pins for a while).

**Ticket keys:** the issuer's public key (64 hex digits) goes into `[ticket]
public_keys`; private keys never reach this service. For the test instance
use a separate test key pair:

```sh
python3 -c "import os; print(os.urandom(32).hex())" > ~/.steelcore/ticket-test.key   # keep private
python3 tools/gateway_client.py --key-file ~/.steelcore/ticket-test.key --print-public-key
```

**Open the port** once the listener runs: `sudo steelnet-admin port open 47100
tcp` (47103 for the test instance).

**Test from outside** (synthetic account ids only):

```sh
python3 tools/gateway_client.py --host <server> --port 47103 --pin <pin> \
    --key-file ~/.steelcore/ticket-test.key --account 900001 --case all
```

`valid` registers, loads and saves a pilot and chooses a faction (reporting a
fake `qwUserID` on purpose); `expired`, `forged`, `tampered` and `missing` must
be refused. Exit code 0 = every case as expected. Against production use a
ticket from the issuer (`--ticket-file`, `--case valid`) or only the refusal
cases (no key needed).

**Limits** (`[gateway_steelbound.limits]`, all optional):

| Key | Default | Meaning |
|---|---|---|
| `max_connections` | 256 | open connections in total |
| `max_connections_per_source` | 8 | open connections per IPv4 address / IPv6 /64 |
| `source_connect_rate`, `source_connect_burst` | 2/s, 30 | new connections per source |
| `source_failure_rate`, `source_failure_burst` | 0.1/s, 10 | refused tickets per source before it is dropped before TLS |
| `identity_connect_rate`, `identity_connect_burst` | 2/s, 30 | accepted connections per identity (answer: busy) |
| `identity_command_rate`, `identity_command_burst` | 5/s, 40 | commands per identity (answer: `0x3015`) |
| `results_per_hour`, `identity_result_burst` | 60, 10 | applied results per identity; more are answered but not applied |
| `max_commands_per_connection` | 8 | the game sends one per connection |
| `tls_handshake_timeout_secs`, `prelude_timeout_secs`, `connection_lifetime_secs` | 10, 5, 60 | time limits |
| `max_user_stat` | 100000 | each `AddUserPoint` stat per report |
| `max_mission_points` | 60 | `AddMissionPoint` points per report (W849: the game sends ⌊60/n⌋ for a win, n = humans of the side) |
| `max_map` | (removed) | W862: the maps of a turn are `[public] map_base ..= map_base + 2`; the key is accepted only with that last map |
| `turn_grace` | 1 | results may name the current turn or this many before it (same round); more than a round (8) is valid, the server warns at start (W902) |
| `max_vt_list` | 64 | entries of a VT list |
| `ext_channel` | true | W824 extension channel (bot plan, bot result, side counts, lobby key, item roll); always on since W937, `false` stops the start (every result needs the lobby key, W911) |
| `identity_ext_rate`, `identity_ext_burst` | 0.2/s, 12 | extension requests per identity except plan requests (answer: error `rate_limited`) |
| `identity_plan_rate`, `identity_plan_burst` | 1/s, 10 | bot plan requests per identity (W977b, was 1/30 s, 3; cost and reasons: `FORK.md` "Bot plan limits (W977b)") |
| `identity_plan_start_rate`, `identity_plan_start_burst` | 1/60 s, 3 | W977b start quota: a plan request with the start flag (at the start, when the lobby has no plan yet) is a start request only with a token here (else a lobby request against `identity_plan_*`). Deploy the server before clients with W977b (an older server refuses the flag) |
| `identity_new_plan_rate`, `identity_new_plan_burst` | 1/6 s, 5 | W977b: NEW plans (a new lobby shape = a plan computation) per identity; the same shape again and start requests need no token. Check the TOML for old explicit `identity_plan_*` values: they override the new defaults |
| `identity_key_rate`, `identity_key_burst` | 1/60 s, 4 | lobby keys and item rolls per identity (W920), in addition to `identity_ext_*` |
| `max_ext_frames_per_connection` | 4 | extension frames per connection |

The result bounds are deliberately rough; tighten them once real values are
known. Every write command leaves an audit row:

```sql
SELECT at, method, outcome, identity_id FROM audit_log
WHERE source = 'gateway-steelbound' ORDER BY at DESC LIMIT 20;
```

Log lines of the gateway carry a session number and the account id, never
addresses, tickets or game data.

### Lobby keys (W911)

Steelbound clients from 0.10.0 send the lobby key of every mission over the
extension channel (`lobby_key`). The key is mandatory: the gateway refuses a
result without one (answered like any refused result, nothing applied or
recorded, audit outcome `no_lobby_key`), and a battle only takes reports of
one key, so two lobbies on the same map stay two battles (W910 limit).

There is no migration (beta, user decision 15.12.2026): the key columns and
`lobby_key_claim` are part of the base schema (`fork/base_0100.sql`).
`migrate.sh` therefore stops on a database created before it ("a database
from before the base schema"). Order:

1. Back up the old database (`backup.sh`), stop the service.
2. Create a new, empty database and run `migrate.sh` on it (all campaign
   data starts over). W919: `deploy/server/reset_campaign.sh` does this and
   can carry the accounts (players, identities, display names) over, see
   "Campaign restart with a new database".
3. Deploy the server release and start it.
4. Release the client 0.10.0 and raise the minimum client version
   (steelnet `min_client_version`): older clients send no key, every result
   of theirs would be refused.
5. Check after the first evening:
   `SELECT count(*) FROM audit_log WHERE outcome = 'no_lobby_key' AND at > now() - interval '1 day';`
   (should stay near 0: only clients whose key frame got lost).

## Campaign restart with a new database (W919)

For a release that `migrate.sh` cannot apply to the old database (W911:
base schema changed, beta without migration) the campaign starts over in a
**new** database. `deploy/server/reset_campaign.sh` of the **new** release
builds it and can keep the accounts:

```sh
reset_campaign.sh <old-db> <new-db>          # keep the accounts
reset_campaign.sh --no-accounts <new-db>     # complete restart
```

- `<new-db>` must be new (it is created when the role may create
  databases, otherwise the admin creates it empty first:
  `createdb -O steelcore <new-db>`); a database with tables is refused.
  The service role must be able to connect to both databases (a
  `pg_hba.conf` line per database name would need the new names too).
- Full schema of the release plus the pre-season seed
  (`migrate.sh <new-db> sql/fork/preseason.sql`).
- Accounts = the core tables `core.player`, `core.identity`,
  `core.display_name`, `core.display_name_reservation` (the 30-day
  reservations and the 7-day change limits) and `core.audit_log`, copied
  with `pg_dump --data-only` in one transaction; the sequence of
  `core.audit_log` follows. Not copied (campaign or rebuilt): everything in
  `public` (pilots, garage, results, battles, war, awards, supply point
  accounts, game audit, lobby keys), `core.rating*` and `core.vt_rating*`
  (Elo and VT combat values of the old campaign), `core.api_access` (written
  from `[[core_api.access]]` at start), `core.api_idempotency`. The seeded
  `core.provider` and `core.display_name_blocklist` come from the migration;
  if the old database differs there (a change by hand), the script stops
  (`--accept-seed-diff` after checking).
- Checks at the end, exit 1 on any failure: per account table row count and
  content hash equal to the old database (0 with `--no-accounts`), every
  campaign table empty, one `settings` row, the shop catalog.
- The old database must have no other client connection (the instance
  stopped, every other session closed); otherwise the script refuses
  before it creates anything (exit 2). The check is a snapshot at the
  start, not a lock: stop `steelcore`, `steelcore-test` and every timer
  that connects (backup, maintenance, public export) **before** the reset
  and start them only after switching, or a registration during the copy
  is lost.
- **Incomplete reset:** before the schema the script writes the marker
  table `public.reset_state` with an open row (in one transaction); `completed_at` is set only after
  the copy and every check passed. Any stop after that point prints
  `ABORTED: <new-db> is incomplete ... drop it`, and the server refuses to
  start on a database with an open row (the deploy's start check then
  fails and switches back). Drop the database and run the script again.
- A failed copy names only the SQLSTATE (`VERBOSITY sqlstate`), never the
  rows (names, identities) of the old database. The dump lies in a
  directory only the service user can enter (`mktemp -d`, 0700) and is
  removed on every exit.
- The old database is only read (read-only sessions, one `pg_dump`
  snapshot); the script never changes, renames or drops it. A pilot keeps
  his identity: the next gateway login finds it, no new registration (the
  campaign pilot of the game is created anew, the new season starts at
  5 000 supply points).

**Order** (production; the test instance the same with `steelcore_test`,
there also `migrate.sh steelcore_test sql/fork/test_seed.sql` on a new
database instead of the tool):

1. **Backup:** `sudo steelnet-admin svc start steelcore-backup`, then stop
   `steelcore` and `steelcore-test`. Take the status fingerprint
   (`steelcore-status`) for the comparison.
2. **Reset** with the scripts of the new release (unpacked on the server,
   not yet activated), as the service user: free the name first, so the
   configuration and the units that name the database (`steelcore-migrate`,
   `steelcore-backup`, `steelcore-maint`) stay as they are:
   ```sh
   psql -c 'ALTER DATABASE steelcore RENAME TO steelcore_pre0100'   # admin; content unchanged
   reset_campaign.sh steelcore_pre0100 steelcore                    # or --no-accounts steelcore
   ```
   Alternatively a new name and `[database] database = "<new-db>"` in
   `/etc/steelcore/steelcore.toml`; then the three units above must name it
   too, or the next deploy migrates and backs up the old database.
   On a failed check: drop the new database, rename the old one back.
3. **Server:** `deploy/deploy.sh <commit>`; the migration finds every file
   applied (`0 applied`). Check: `deploy/deploy.sh --status`, then
   `SELECT count(*) FROM core.player;` equals the count the script printed.
4. **steelnet:** release the client 0.10.0 and raise `min_client_version`
   (see "Lobby keys (W911)").

Way back: stop the service, rename the databases back
(`steelcore` -> `steelcore_new0100`, `steelcore_pre0100` -> `steelcore`),
`deploy/deploy.sh --rollback <release before W911>`. Keep the old database
until the new season runs; it is a full copy of the old campaign and
accounts (backups of it are encrypted, see "Backups"). No data of either
database goes into a repository.

## Season reset

A new season empties the campaign of one instance and keeps the core:
players, identities, display names, the 30-day reservations and the 7-day
change limits (`campaign_reset()`, `sql/fork/season_reset.sql`). No dump, no
restore.

```sh
deploy/deploy.sh --reset steelcore_test                              # dry run: what would be emptied, what stays
deploy/deploy.sh --reset steelcore_test apply                        # stop, backup, reset, start
deploy/deploy.sh --reset steelcore apply start=2026-12-09T18:45Z --confirm-production
```

With `apply` the script stops the instance, writes the request to
`/etc/steelcore/maint/<db>.request` (plus `CONFIRM_PRODUCTION` for
production), starts `steelcore-maint` or `steelcore-test-maint`, prints its
log and starts the instance again. `deploy/server/maint.sh`

1. refuses unless the instance is stopped (and, for production, without the
   confirmation file),
2. writes an encrypted backup of the database first (`backup.sh`); if that
   fails, nothing changes,
3. runs `campaign_reset(true, <start>)` in one transaction: every table in
   `public` except `fork_migrations` is emptied, the shop is refilled
   (stock = limit, serials from 1), `settings` gets round 1 / turn 1 ending
   at `start` (default: one week from now), one `campaign_reset` audit row
   starts the new season's game audit; the core is fingerprinted before and
   after (row count and md5 per table) and any difference rolls back,
4. prints the emptied tables with their row counts, the new period and the
   core counts.

The function refuses on a database without schema `core`. A campaign ban
(`accounts.banned`) goes with the reset; use an identity suspension for bans
that outlast a season. Undo: restore the backup of step 2 (campaign only).

## Core and campaign

The core tables (players, identities, names, Core API, ratings) live in
schema `core`, the campaign in `public` (FORK.md, "Core and campaign"). The
core split of 2026 that moved them there is part of the base schema since
0.10.0 (W937); its report table `core.split_report` is dropped by
`sql/fork/w937_drop_leftovers.sql` (W937 Block 3). The report
of a database:

```sh
deploy/deploy.sh --report steelcore      # read only: row counts of every campaign and core table, period
```

The status check shows `core: <n> players, <m> display names`
per database, and the fingerprint files list core tables as `core.<table>`.
Core API audit rows are in `core.audit_log`, game audit rows stay in
`audit_log` (schema `public`).

There is no way back to a release from before the split or the restart
with 0.10.0 (W937): no release before it runs on the new database.

## War on fields (W880)

The war is fought on fields (schema `meta` of `sql/fork/base_0100.sql`,
plus one partial index on `public.gateway_result`). Since the campaign
restart with 0.10.0 (new database, W919) every war is a war of the field
model; the region model of the wars before W880, the legacy base of the war
sums (`meta.war_pilot_legacy`, empty) and the read-only check before the
W880 deploy are gone from the code (W937). Their columns and the empty
table, kept by the base schema so it equals the schema of the old
migrations, are dropped by the first `once` file after it,
`sql/fork/w937_drop_leftovers.sql` (`meta.war.model`, `meta.turn.change_*`,
`meta.war_pilot_legacy`; W937 Block 3).

- **Leaderboards (addendum 6):** `meta.turn_pilot`, `meta.turn_pilot_vt`,
  one row per pilot and decided turn, written at every turn change. The
  public export writes below `war/`: `rounds/season-<s>-round-<r>/` (a
  directory per round with `leaderboard*.json` and `turn-<t>*.json`),
  `<n>/leaderboard*.json` and `live/`; whatever serves `war/` must serve
  these paths too (docs/SCHEMA2.md "Leaderboards", "Serving").
- **Leaderboards vs. bots (W983, `sql/fork/w983_vs_bots.sql`, a `once`
  migration):** `meta.turn_pilot_bots`, `meta.turn_pilot_bots_vt` and
  `meta.turn.bots`, `meta.turn.bots_rev`. The export writes the same lists
  below `war/vs-bots/`; whatever serves `war/` must serve them too (steelnet
  `--public-api`: route and header keys `versus`, `host_reported`, see
  docs/SCHEMA2.md "Leaderboards vs. bots"; deploy that first, otherwise the
  links in `index.json` point to files the API does not hand out). The turns
  of the running season stored before the migration are computed again
  (both parts) at the next turn change; no step by hand. The migration waits
  at most 5 s for its locks (`lock_timeout`; run it outside a turn change).
  **Rollback:** the tables may stay (older code does not read them). A turn
  computed again by the older code (annulment, end of the turn grace) keeps a
  stale part vs. bots, so after a rollback and a new deploy of W983 run once
  `UPDATE meta.turn SET bots = false WHERE season = <running season>;` (the
  next turn change computes those turns again, both parts).
- **Rewritten files (addendum 7):** `meta.public_file` (per written file
  below `war/`: its players, the turns it covers and their revision),
  `meta.turn.pilots_rev` and `meta.turn_annulled` (the annulled ledger rows
  already reflected in a decided turn). **The export writes one table**:
  `meta.public_file` (upserts after a file is written); its reads stay
  read-only snapshots. A file without a record (e.g. left in the export
  directory from an earlier database) is written again, or, for a round
  archive of an earlier season, recorded with the pilots of its wars and
  turns (docs/SCHEMA2.md "Rewritten files").
- **War sums (addenda 8, 9):** `meta.war_pilot` = the war shares of the
  stored turns (`meta.turn_pilot.war_side`, `war_sums`); a turn is computed
  once more, finally, when its turn grace is over (late results), and
  results annulled after a decision are taken off (`meta.turn.finalized`,
  see "Annul results").

## Annul results

Takes back the results an identity reported through the gateway (leaderboard
stats and war tide points from the ledger `gateway_result`), optionally
suspends the identity, and writes an audit row. Runs only on the server, as
the oneshot `steelcore-annul` reading one request line. From the operator's
machine:

```sh
bash deploy/deploy.sh --annul steelcore steelbound 4242            # dry run: counts only
bash deploy/deploy.sh --annul steelcore steelbound 4242 apply suspend
```

(`deploy.sh` writes `/etc/steelcore/annul/request`, starts the unit and shows
its log.) Running it again takes nothing back twice. Awards already handed
out at a turn or round end are not recomputed. Reinstate a suspended identity
with the Core API (`AdminService.SetIdentitySuspended`).

The war's own records (W880 addendum 7): the annulment corrects
`public.leaderboard` and the war tide at once. Turns of the running season
that were decided before it are corrected by the next run of the turn job
(`steelcore`, `leaderboard::refresh_annulled`, journal line `war: N decided
turn(s) computed again after an annulment`): the stored pilots of those turns
(`meta.turn_pilot`) are computed again from the remaining results and the war
sums of their pilots (`meta.war_pilot`) are set again from the stored turns
(W880 addendum 8: absolute, nothing is subtracted; a pilot with nothing left
in the war loses the row). The job claims the annulled rows first (only the
turns of rows it claimed are computed again) and works under the war lock
(`LOCK TABLE meta.war IN SHARE ROW EXCLUSIVE MODE`, like the turn change), so
a turn change, a second job run and an annulment at the same time count
nothing twice; an annulment in the middle of either is claimed by the next
run. Only turns of the running season (ended after `public.season.started_at`)
are looked at, by the turn job as by the turn change and the final
computation below (one filter, W902). A failed rollback of the turn job is
logged (`war: rollback of the annulment refresh failed`); the job reports
the error that made it fail. A turn decided in a turn change that ended at
or before the season start (e.g. a reset whose start lies after a turn
decided late) is therefore never stored; the turn change says so in the
journal (`war: pilots of the turn ending ... not stored`, W902 R1). Both lines
go to stderr like the job's other `war:` lines.

Late results (W880 addendum 9): a report for turn T is accepted while the
running turn is at most T + `[gateway_steelbound.limits] turn_grace`
(default 1, same round). The turn change of T stores the turn as it stands
then; the turn change of T + grace + 1 (or the first one of a later round)
computes it **once more, finally** (`meta.turn.finalized`), with every late
result in, and sets the war sums of its pilots again. So the numbers of a
turn do not depend on whether something in it was annulled; after that only
annulments change it. A turn whose stored pilots did not change keeps its
files (`pilots_rev` only grows on a change). Turns still open at a season
reset are not computed again (their leaderboard is gone): reset after the
first turn change of the round after the season's last round if the late
results of its last turns should count.
The next export then writes the affected files again: the turn files, the
round leaderboard, the war leaderboard, the round archive (running season)
and the `war.json` of an ended war (docs/SCHEMA2.md "Rewritten files"). Not
corrected: the VT mix of a war (`meta.war_vt`, side totals only), the
decided board (turns already decided by the war tide stay decided) and turns
of an earlier season. With `suspend` the pilot is hidden as well and leaves
every public file at the next export.

## Campaign off (emergency)

`sudo steelnet-admin svc stop steelcore` stops the campaign; clients cannot
connect until it is started again. To keep it off across reboots also run
`sudo steelnet-admin svc disable steelcore`. Data stays untouched.

## Theatre tables (W880)

The public export hands out the fields of the theatre map ("War situation"
screen) with the game's own priority lists and swaps
(`src/campaign_core/theatre.rs`). They are game data and are **not** in this
repository; the server reads them from a data file, `[public]
theatre_tables` (default `/var/lib/steelcore/theatre-tables.bin`), at every
export run. Without the file, or with a file that is not the game's table
block (length 0x488, SHA-256 checked), the export logs one line
(`theatre tables not loaded`) and writes `theatre: null`; nothing else
changes and nothing fails.

Making the file needs the operator's own `loc.xbe` (Line of Contact); the
tool only reads it and checks the block, it contains no game bytes itself:

```sh
python3 tools/theatre_tables.py /path/to/loc.xbe theatre-tables.bin   # exit 0: written, 1: no match
```

Copy it to the server and place it as `/var/lib/steelcore/theatre-tables.bin`,
readable by user `steelcore` (for example `root:steelcore`, mode 0640; the
host admin does this, like the TLS files). The next export run picks it up;
no restart needed. It must be a regular file at that path: a symbolic link
(also one to a valid file), a directory, a FIFO or a device is refused
(logged, `theatre: null`). Only the admin can write that path; between the
check and the open there is no guard against swapping in a FIFO, so keep
the directory writable for root only.

Only the `steelcore` user (the export) has to read it. The file never goes
into a repository, a release artifact or a backup outside the server. A new
release needs no new file; the tables only change with another game version
(the check then refuses them, logged).

## Public campaign data

The steelcore web page (core.steelbound.dev) shows the campaign map, rankings,
latest battles and side summaries. On Xbox Live the same campaign data was
public for everyone. The data path:

```
steelcore-public.timer (2 min) -> sbcampaign /etc/steelcore/steelcore.toml --public-export
  -> /var/lib/steelcore/public/<campaign>.json   (atomic: temp file + rename, 0644, <= 256 KiB)
  -> /var/lib/steelcore/public/<campaign>/pilots/<slug>.json   (W527, one per listed pilot, <= 64 KiB)
steelnet --public-api 127.0.0.1:47104 --public-api-dir /var/lib/steelcore/public
  -> GET /v1/campaigns, GET /v1/campaigns/<campaign>.json   (loopback HTTP only)
  -> GET /v1/campaigns/<campaign>/pilots/<slug>.json, GET /v1/campaigns/<campaign>/live.json   (W527)
host Caddy: api.core.steelbound.dev -> reverse_proxy 127.0.0.1:47104   (TLS, Let's Encrypt)
browser on core.steelbound.dev (GitHub Pages) loads the JSON every 60 s (CORS for that origin only)
```

No new public port, no secrets in any repository, no GitHub key on the server.

**The export** (`src/campaign_core/public.rs`, tests `public_tests.rs`):

- One `REPEATABLE READ READ ONLY` transaction (consistent snapshot, cannot
  write), `statement_timeout` 20 s. It uses the read rights the `steelcore`
  role already has (peer login; a separate role would need a separate Linux
  user, which only the host admin can create). Optional hardening later: a
  `NOLOGIN` role with column-level `SELECT` on exactly the columns below,
  `SET ROLE` inside the transaction.
- Reads `settings` (round, turn, end of the turn), `leaderboard` (sums of the
  current round), `wartide` (current round), `gateway_result`
  (`user_points` for the battle feed, `mission_points` for the 24 h trend),
  `accounts` (side, banned), `core.display_name`, `core.identity` (suspended).
- Players appear with their display name only. Without one: `Pilot #NNNN`,
  a keyed hash of (season, player) with the key in `[public] name_key`; the
  number cannot be traced back without the key and changes with the season.
- Never in the file: XUIDs, player/identity/provider ids, account names,
  pilot data, addresses. Banned accounts, suspended identities and annulled
  results are left out; a pilot with nothing left is not ranked. The war tide
  stays the game's sum (it is what the game shows in its pie chart).
- Times are rounded to the minute (battle feed, pilot files, turn ends).
- Schema `"schema": 1`; fields are only added, a change of meaning needs 2.
  One exception (W911, user decision 15.12.2026, beta): `sides[].active` counts
  the pilots of this or the last turn, in turn 1 including the last turn of
  the round before (before: this round only, so every round started at 0).
- A failed run leaves the previous file as it is (exit code != 0, journal).

Fields (schema 1): `generated_at`, `campaign {id, name, season}`, `period
{round, turn, turns_per_round, turn_minutes, turn_started_at, turn_ends_at}`,
`sides[] {id, name, joins_turn, enlisted, active, pilot_points, war_points,
sectors_held, influence, trend {last_24h, prev_24h}}`, `sectors[24] {index,
turn, slot, name, state (closed|contested|upcoming), played, points, share,
leader, battles}`, `leaderboards {overall, hsd, prf, rb}[] {rank, pilot, side, points,
kills, deaths, wins, sorties, captures, hits, shots, base_captures,
capture_count, tippings}`, `pilots[] {pilot, side, round {..}, turn {..} |
null}`, `battles[] {at, turn, sector, side, pilot, result (win|loss|null),
points, kills}`, `totals {ranked_pilots, ranked_pilots_turn, battles_round}`,
W527: `pilots[].slug`, `pilots[].awards` (`[[turn, category, place]]`),
`turns[] {turn, state (closed|contested), ends_at, battles, war_points,
influence, pilot {pilot, side, points, kills, slug} | null, closest {sector,
leader, gap, margin} | null, discord_md (closed turns only)}`, `awards
{categories, per_turn, turns}`.
W529: `matches[] {at, turn, sector, winner (hsd|prf|rb|draw|null), note
(one_side|conflict|null), sides[] {side, result (win|loss|mixed|null), points,
kills, pilots[] {pilot, slug (listed pilots only), result, points, kills}}}`.
W531: `battles[].vt`, `matches[].sides[].pilots[].vt`, pilot files
`battles[].vt` (VT name or `null`), `sides[].top_vts[] {vt, battles}` (at most
3), `vts_since` (UTC day of the first recorded sortie or `null`), pilot files
`vts[] {vt, driven, lost, wins, kills, points}`, `favorite_vt {vt, battles} |
null`, `killed_by_type[] {vt, kills}`.
W880 addendum 5: `theatre {owners[103]}` and `turns[].theatre` (owner of
every field of the theatre map, `null` without the game's tables; see
"Theatre tables (W880)" and docs/SCHEMA2.md).
W835: `battles[].unrated` and pilot files `battles[].unrated` (`true` only for
a result whose stats were never booked for the rankings: unpaired, annulled
battle, battle against bots only; absent otherwise); the battle entries show
the booked stats where there are booked ones; `trend` counts booked war
points (and those of counted bot results); `vts[]` reads booked results only.

Pilot profiles, turn reports, awards (W527):

- **Slugs:** from the shown name (lower case, every run of other characters
  becomes `-`), unique in the document: real names first, then placeholders,
  each in name order; a taken slug gets `-2`, `-3`. Never an id. Only the
  pilots in `pilots` get a slug and a file.
- **Pilot files** `<out_dir>/<campaign>/pilots/<slug>.json`: `schema`,
  `campaign {id}`, `period {round, turn}`, `pilot`, `slug`, `side`, `round`,
  `turn`, `history[] {turn, side, ten sums}` (turns with games),
  `favorite_sector {sector, battles}` (most battles, tie: the later sector),
  `battles[]` (the latest 10, same form as the feed without `pilot`),
  `awards[] {turn, category, rank}`. Same privacy rules and the same read-only
  transaction as the main file. Written before the main file, changed files
  only (unchanged ones keep their time stamp and ETag); files of pilots that
  are no longer listed are removed after the main file. Only names of the slug
  form are ever written or removed in that directory.
- **Turns:** one entry per turn so far. `war_points` = the three sectors of
  that turn; `influence` = the game's war influence after that turn (sectors up
  to the turn, open ones shared, RB from turn 3), so the running turn equals
  `sides[].influence`. `pilot` = most kill points in the turn (then kills, then
  name). `closest` = the played sector with the smallest war-point gap between
  the two best sides in the war (`gap` in war points, `margin` in share points
  like the pie chart). A "turned around" sector is not computed: the tables
  hold sums only, no time line per sector.
- **Battles per sector** (`sectors[].battles`, W528): pilot results in that
  sector this round, counted like `turns[].battles` (same filter: no banned,
  suspended or annulled), so the three sectors of a turn add up to the turn.
  No new query: the sum of the per-pilot counts behind `favorite_sector`.
  Lead changes per sector are not exported for the same reason as above.
- **Matches** (`matches[]`, W529, `[public] matches`, default 30, at most
  50): the same pilot results as `battles[]` (same filter: no banned,
  suspended or annulled report), grouped into whole battles, newest first.
  There is no match id in the data. Every pilot of a match reports on its own
  at the end of the match, so one match = the reports of one round, turn and
  sector (map) that arrive at most 120 s after its first report
  (`MATCH_WINDOW_SECS`), each pilot at most once (a second report of the same
  pilot starts a new match). Live data 26.11.2026: in all four matches both
  reports came within the same minute, the matches themselves were 11 to 16
  minutes apart; 120 s leaves room for slow consoles in big matches and is far
  shorter than one match. Two separate matches in the same sector that end
  within 120 s of each other with different pilots would be shown as one.
  `at` = the last report, to the minute. Per side: sums of points and kills,
  the pilots best first; the winner first, otherwise the game order.
  **Winner:** the one side whose pilots reported `win`; two sides with `win`,
  or one side whose pilots disagree: `null` with `note = "conflict"`; every
  reporting side lost: `draw`; only one side reported: shown anyway with
  `note = "one_side"` (a win stays a win, a loss has no winner). The export
  reads the newest 1 200 results for this (`MATCH_ROWS`); when there are more,
  a match that began within 120 s of the oldest one read is left out, as it
  may miss reports. `matches[]` gives way first (oldest matches) if the file
  would grow past 95 % of its limit; nothing else is shortened.
- **VTs** (W531, table `battle_vt`, `fork/base_0100.sql`): the
  game names the VTs of a sortie in VtSortie (0x1047) at the start of a
  mission; every VT of a sortie has the same type (the others are reserve VTs
  for a respawn). The result (AddUserPoint 0x5026) carries no VT. The gateway
  stores the type of every accepted sortie (only VTs the player owns on that
  side; no serials) and links the newest open sortie of the same player and
  side, at most 120 minutes old (`SORTIE_WINDOW_MINUTES`, mission clock 60:00
  plus headroom), to the player's next `user_points` result. No sortie, an
  older one, a sortie of the other side or a second result for one sortie:
  the battle has no VT (`null`), nothing is guessed. Aborted missions leave an
  open row that is never linked. **driven** = battles with that own VT,
  **lost** = the game's deaths stat (stat5 = VTs lost in the mission), wins,
  kills, kill points per own VT type (exact). **killed_by_type**: the game
  reports only the number of kills, so kills count for a VT type only where it
  is clear: every pilot on the other sides of the grouped match (as in
  `matches[]`) reported and drove the same type; in every other match the
  kills stay in the sums only. Limits: an opponent who did not report (or is
  hidden: banned, suspended, annulled) is not seen. VT names come from
  `shop.name` (cut at 20 characters; a type without a shop row is `VT <type>`).
  VT ratings (`eng_data.eng`) are never read or exported. Statistics start
  with the deploy of this version (`vts_since`); older battles have no VT.
- **Discord text** (`turns[].discord_md`, closed turns only): ready-made
  markdown for the steward, nothing posts it. Names and sector names are
  stripped of markdown, mention and link characters. Example:
  `curl -s https://api.core.steelbound.dev/v1/campaigns/steelbound-s1.json |
  jq -r '.turns[] | select(.state == "closed") | .discord_md' | tail -n 7`.
- **Awards:** the `awards` table loses a row as soon as the pilot claims the
  award in the game (`award_claim` deletes it), so it is no history. The export
  computes the turn awards of every closed turn of the round again from the
  leaderboard with the rules of `give_turn_award.sql`: `rank1` weapon accuracy
  (`stat1 * 1000 / stat2`, at least 50 shots in the turn), `rank2` kill points
  (`stat4 > 0`; the game files it under "kill count" when it shows the
  award), `rank3` mission victory rate (`stat6 * 1000 / stat7`, at least 5
  missions in the turn), `rank4` base captures (`stat8 > 0`); top 10 per
  category (integer per mille as in the SQL, equal values by name). Banned
  and suspended pilots are not ranked, annulled results are not counted, so
  the list can differ from what the game handed out when a result was
  annulled or a pilot banned later. Round awards (`turn = 0`, top 20) only
  exist after turn 8 and are not shown yet.
- Size: the largest configuration (250 pilots, 100 per leaderboard, 100
  battles, every value at 7 digits, turn 8) gives 236 KB without matches
  (test, below 95 % of the limit); with 50 matches of 12 pilots there is room
  for 8 of them there. The defaults with 30 matches of 12 pilots, every value
  at 7 digits: about 182 KB; a pilot file at most about 4.4 KB. Demo (57
  pilots, 30 matches): 58 KB.

Rankings (W526): `pilots` is the full ranking list, every ranked pilot of
the round in kill-point order with two blocks of the ten sums, `round` and
`turn` (the current turn only, `null` without games this turn): `hits,
shots, kills, points, deaths, wins, sorties, base_captures, capture_count,
tippings`. The page ranks any category and side from it, like the game's
rank screen (round or turn). More than `[public] ranking_pilots` (default
200, at most 250) pilots: the leaders of every single sum (round and turn)
stay first, the rest follows kill points; `totals.ranked_pilots` is always
the real count. The largest configuration stays below the 256 KiB limit
(test). The file is written compact (no indentation) since W526. Names:
`sorties` is "missions played" (stat7); the W524 field `captures` in
`leaderboards` is stat8, the **base** captures, and keeps that meaning (=
`base_captures`); stat9 is `capture_count`.

Sectors and maps: in turn t the game offers missions 3t-2, 3t-1, 3t and
sends `map = ((mission - 1) % 3) + 1`, i.e. 1..3 per turn (`[public]
map_base = 1`, the default since W525). So the war tide's `map_id` is the
mission number 1..24 and `sectors[i]` is mission i+1; `[public]
sector_names` takes the 24 mission names (list in the config template). A
battle outside this round's 24 sectors gets `sector: null`.

Meaning of `leaderboard.stat1..10` (upstream rank categories,
`src/command.rs`): 1 hits, 2 shots (accuracy = 1/2), 3 kills, 4 kill points,
5 deaths, 6 mission victories, 7 missions played, 8 base captures, 9 capture
count, 10 tippings. Upstream rank categories (`RankCategory`): weapon
accuracy (1/2, at least 200 shots per round or 50 per turn), kill count,
kill points, death count, mission victories (6/7, at least 20 missions per
round or 5 per turn), base captures, capture count, tippings; awards for
accuracy, kill points, mission victories and base captures. `leaderboards`
rank by kill points, then kills.

**Setup** (once, production database only):

1. `[public]` section in `/etc/steelcore/steelcore.toml` (see
   `deploy/config/steelcore.toml.example`).
2. Install `steelcore-public.service` + `.timer` with the admin tool, enable
   the timer. First run by hand: `sudo steelnet-admin svc start
   steelcore-public`, then check the journal line `public export: ...`.
3. steelnet must be able to read the directory: `/var/lib/steelcore` needs
   `o+x` (or an ACL `u:steelnet:x`), `/var/lib/steelcore/public` is created
   0755 (W527: `public/<campaign>/pilots` too, by the exporter with umask
   0022). The key file stays 0600.
4. steelnet switch, Caddy entry and DNS: steelnet `deploy/README.md` (W524)
   and `deploy/caddy-api.core.example`.

Check locally: `curl -s http://127.0.0.1:47104/v1/campaigns` on the server.

## Time lapse of a season (K81)

`tools/timelapse.py` plays a whole season in time lapse against a server of
its own and ends with GREEN (exit 0) or RED (exit 1; exit 2 = could not be
set up). It never touches a running instance: it creates a throw-away
PostgreSQL cluster on 127.0.0.1 (`initdb`, `pg_ctl`, deleted at the end;
no connection before that cluster runs, so a failed start, e.g. the port
taken by another server, creates or drops nothing there; `--db` only
`[a-z0-9_]{1,40}`),
applies `sql/fork/migrations.list`, writes test keys and a configuration with
every campaign rule into a temporary directory, starts the release binary on
loopback ports and drives it with 20 to 40 synthetic pilots ("TL...", account
ids 843001 and up): gateway (TLS + ticket) for pilots, purchases, results and
captures, the extension channel for bot plans and bot results, the Core API
for vouchers and the carry-over choice. Among them a bot farmer (more
bot-only battles than the cap of a turn) and a cheater (absurd stats and war
points, double reports, wrong period and map, inflated supply points,
purchases without voucher or over the limit, a round prize, captures outside
a battle, forged, early, duplicate and wrong bot results).

Checks after every turn: the turn-change steps, every battle settled and
rated, the open war recounted from `wartide` and replayed with `step` of
`meta_karte_hex_sim.py` (W880: placement, k, every field taken, the board
with fields and owners, decision, frozen turns and the end with the round,
rule b), purchase limits,
weak Gen 2 per garage, round prizes, vouchers (validity, tier, side, one
used voucher per bought tier VT), circulation (no tier VT without voucher,
award, capture or carry-over; top-ups within the limit), claims (+1 x
underdog at most, only pilots with a counted battle: scored or a bot battle
up to the cap, W852/W865), turn awards (scored battles only),
bot-only cap per host, export schema 1 and 2 (valid JSON, < 256 KiB, no key
material, player ids or private fields, war owners and fields =
`meta.region`, round archive). At the end: the cheater's results without
effect, honest bot results counted, Elo finite and following the hidden
skill, at least one war decided and every decided war ended with its round,
carry-over and award claims, no protocol errors, a clean server log.
Report: per turn battles, purchases, vouchers, Elo spread, war state, and
the database statements and duration of every turn change
(`pg_stat_statements`).

```sh
cargo build --release --no-default-features
python3 tools/timelapse.py --binary target/release/sbcampaign \
    --pg-bin /usr/lib/postgresql/16/bin \
    --meta-sim <steelbound>/orchestra/kampagne/werkzeuge/meta_karte_hex_sim.py \
    --report /tmp/timelapse.json
```

- Defaults: 2 rounds of 12-minute turns (about 3 h 20 min; HSD is the strong
  side, so the war is usually decided in round 2 and, rule b, ends with it),
  30 pilots, seed 843. `--stop-after-war` (W880) ends the run after the first
  turn of the round that follows a war's end, so `--rounds 4
  --stop-after-war` covers a whole decided war without playing on.
  `--snapshots <dir>` (W880) copies the public export after every turn to
  `<dir>/r<round>t<turn>` (website preview). The replay also checks the
  orders, the stakes of the live turn, the stored sectors of every turn and
  the island memory (W880 addenda). `--rounds`,
  `--turn-minutes` (at least 10, the server minimum), `--pilots`,
  `--start-turn` (shorter runs), `--keep` (keep the work directory and the
  database for a look afterwards).
- `bot_min_battle_secs` is 250 instead of 300 (`--bot-min-secs`; the server
  takes no less, W862: the window that assigns a bot result to its battle),
  and `bot_only_battles_per_turn` is 1 instead of 6 (`--bot-cap`): the farmer
  passes the cap with two bot battles in one turn (`--farm-battles`), which
  needs 12-minute turns (the default of `--turn-minutes`; 16 turns take
  about 3 h 20 min). The rule itself is checked with the cheater's early
  result. Pilots of a bot lobby play nothing else until its result, as in
  the game.
- Honest pilots report war points like the game (W865): ⌊60 / n⌋ for a win,
  n = humans of the side, 0 otherwise (the gateway takes at most 60).
- VT values are synthetic by catalog class; `--vt-doc
  <steelbound>/orchestra/kampagne/LOC_BOTS_VT_WAFFEN_DATEN.md` uses the real
  table (game data, stays in the temporary configuration).
- The limits per source address are raised in the generated configuration
  (all pilots share 127.0.0.1); every limit per identity keeps its default.
- Needs Python 3 with `cryptography` and the PostgreSQL client and server
  programs (`initdb`, `pg_ctl`, `psql`), nothing else. Ports: PostgreSQL
  55843, server 55850-55852 (`--pg-port`, `--base-port`).

**On the test host** (test campaign, never the production instance): run it
as the service user in a scratch directory with the release that is going to
be deployed, before `deploy.sh --test`. It needs no access to
`/etc/steelcore` or to the test database: everything is its own. Because the
run takes hours, start it in `tmux` or as a transient unit (`systemd-run
--user --unit timelapse python3 ...`) and read the result line at the end.

## Logs

`sudo steelnet-admin logs steelcore [lines]` (also `steelcore-test`,
`steelcore-migrate`, `steelcore-backup`, `steelcore-restore`,
`steelcore-annul`, `steelcore-status`). Client log lines carry the XUID and name of the account
(upstream behaviour); keep the journal retention of the host short.
