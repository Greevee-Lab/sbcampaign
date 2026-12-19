#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Time lapse of a Steelbound campaign season against a local sbcampaign (W843, K81).

One command runs a whole season in time lapse against a server of its own:

  1. a throw-away PostgreSQL cluster on 127.0.0.1 (initdb, pg_ctl; deleted at
     the end), the migrations of sql/fork/migrations.list, round 1 / turn 1;
  2. test keys and certificates (ticket key, gateway certificate, Core API CA
     and client certificate), all in a temporary work directory;
  3. the server (release binary) with every campaign rule on
     ([campaign] steelbound_rules, turn_minutes, [server_checks] enforce,
     pairing, JAR war points, Core API, gateway with the extension channel);
  4. synthetic pilots and hosts that only talk to the server the way the game
     and the launcher do: the Steelbound gateway (TLS, ticket, original
     protocol) for pilots, purchases, results and loot, the extension
     channel for bot plans and bot results, the Core API for the pilot's
     campaign data and the carry-over choice;
  5. checks after every turn and at the end; one line per check, then
     GREEN (exit 0) or RED (exit 1). Exit 2: the run could not be set up.

Synthetic data only (pilots "TL..." with account ids 843001..). Nothing is
sent anywhere but 127.0.0.1. Inputs are generated, never recorded.

Why Python: the existing test clients (tools/gateway_client.py,
tools/core_api_client.py) and the war simulation (meta_karte_hex_sim.py) are
Python; the tool needs only the standard library, the "cryptography" package
(Ed25519 tickets, certificates) and the PostgreSQL client programs. It drives
the release binary from outside, exactly like a deployment, so it can also
run on the test host.

Typical run (about 2 h 45 min for 2 rounds of 10-minute turns):

    python tools/timelapse.py --binary target/release/sbcampaign \
        --pg-bin "C:/Program Files/PostgreSQL/18/bin" \
        --meta-sim ../SteelBattalion/orchestra/kampagne/werkzeuge/meta_karte_hex_sim.py

See deploy/README.md, "Time lapse of a season".
"""

import argparse
import datetime as dt
import hashlib
import importlib.util
import json
import math
import os
import random
import re
import secrets
import shutil
import socket
import ssl
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE)
import gateway_client as gc  # noqa: E402  (ticket format, SPKI pin)

# 17.12.: auf Windows nie ein Konsolenfenster je Kindprozess oeffnen (Server, initdb, pg_ctl, psql) - Laeufe aus
# fensterlosen Elternprozessen (Hintergrund-Worker) haben sonst je Start ein sichtbares Fenster aufgemacht.
_NOWIN = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def _run(*a, **k):
    k.setdefault("creationflags", _NOWIN)
    return subprocess.run(*a, **k)


def _popen(*a, **k):
    k.setdefault("creationflags", _NOWIN)
    return subprocess.Popen(*a, **k)

SIDES = ["hsd", "prf", "rb"]
FACTION_BYTE = {"none": 0, "hsd": 1, "prf": 2, "rb": 3, "jar": 4}
BYTE_FACTION = {v: k for k, v in FACTION_BYTE.items()}
PILOT_LEN = 1816
SP_OFFSET = 0x464
START_SP = 5000
TURNS_PER_ROUND = 8
MATCH_WINDOW = 120
CHANGE_DELAY = 130
ACCOUNT_BASE = 843000
TICKET_ISSUER = "steelnet-timelapse"
CAMPAIGN_ID = "timelapse"
MAX_FILE = 262144
US, RS = "\x1f", "\x1e"
UNDERDOG_MAX = 1.2



# W880: operation code words (src/campaign_core/operation.rs), for the export check (first pass only).
CODE_WORDS = ["Ashfall", "Basalt", "Cobalt", "Drumfire", "Emberline", "Foxglove", "Graphite", "Halyard", "Ironbark",
              "Jadeite", "Kittiwake", "Lodestone", "Meridian", "Nightjar", "Obsidian", "Pumice", "Quarry", "Rimfrost",
              "Saltmarsh", "Tamarack", "Ullage", "Verdigris", "Wolfram", "Xenolith", "Yardarm", "Zephyr"]

class SetupError(Exception):
    pass


class ProtoError(Exception):
    pass


def now():
    return time.time()


def log(msg):
    print("%s %s" % (dt.datetime.now().strftime("%H:%M:%S"), msg), flush=True)


# ============================================================ PostgreSQL
DB_NAME = re.compile(r"^[a-z0-9_]{1,40}$")


def db_name(s):
    """argparse type of --db: only [a-z0-9_], 1..40 characters (security review 13.12.2026, H1)."""
    if not DB_NAME.match(s):
        raise argparse.ArgumentTypeError("database name must match ^[a-z0-9_]{1,40}$")
    return s


class Pg:
    """Throw-away PostgreSQL cluster on 127.0.0.1 (initdb + pg_ctl) in the work directory.

    Security review 13.12.2026 (H1): every connection goes to this cluster only. Before
    `start` succeeded (and after `stop`) no psql runs, so a failed start (port taken by
    another server) never creates, migrates or drops anything on a foreign PostgreSQL.
    """

    def __init__(self, bin_dir, workdir, port, db, pgdata=None):
        if not DB_NAME.match(db):
            raise SetupError("invalid database name: %r" % db)
        self.bin = bin_dir
        # W919: --pgdata reuses the stopped cluster of an earlier --keep run
        # (reset test); otherwise a new one in the work directory.
        self.reuse = pgdata is not None
        self.dir = os.path.abspath(pgdata) if self.reuse else os.path.join(workdir, "pgdata")
        self.port = port
        self.db = db
        self.user = "sbcampaign"
        self.started = False
        self.lock = threading.Lock()

    def exe(self, name):
        p = os.path.join(self.bin, name + (".exe" if os.name == "nt" else ""))
        if not os.path.exists(p):
            raise SetupError("PostgreSQL program not found: %s" % p)
        return p

    def env(self):
        e = dict(os.environ)
        e["PGOPTIONS"] = "-c client_min_messages=warning"
        e.pop("PGPASSWORD", None)
        return e

    def start(self):
        if self.reuse:
            if not os.path.exists(os.path.join(self.dir, "PG_VERSION")):
                raise SetupError("--pgdata: no cluster in %s" % self.dir)
            if os.path.exists(os.path.join(self.dir, "postmaster.pid")):
                raise SetupError("--pgdata: the cluster in %s is running (stop it first)" % self.dir)
        else:
            out = _run([self.exe("initdb"), "-D", self.dir, "-U", self.user, "-A", "trust", "-E", "UTF8",
                                  "--no-locale"], capture_output=True, text=True)
            if out.returncode != 0:
                raise SetupError("initdb failed: %s" % out.stderr[-400:])
        opts = ("-p %d -c listen_addresses=127.0.0.1 -c shared_preload_libraries=pg_stat_statements "
                "-c pg_stat_statements.track=all -c max_connections=200 -c fsync=off" % self.port)
        # The postmaster inherits pg_ctl's handles: never a pipe here, or the call never returns.
        logp = os.path.join(os.path.dirname(self.dir), "pg_ctl.log")
        with open(logp, "ab") as lf:
            rc = _run([self.exe("pg_ctl"), "-D", self.dir, "-l", os.path.join(os.path.dirname(self.dir), "postgres.log"),
                                 "-o", opts, "-w", "start"], stdout=lf, stderr=subprocess.STDOUT,
                                stdin=subprocess.DEVNULL).returncode
        if rc != 0:
            raise SetupError("pg_ctl start failed (see %s)" % logp)
        self.started = True

    def stop(self):
        if self.started:
            _run([self.exe("pg_ctl"), "-D", self.dir, "-m", "fast", "-w", "stop"], stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL)
            self.started = False

    def psql(self, args, stdin=None, db=None):
        if not self.started:
            raise SetupError("the throw-away cluster is not running: no connection to 127.0.0.1:%d" % self.port)
        cmd = [self.exe("psql"), "-X", "-q", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1", "-p", str(self.port),
               "-U", self.user, "-d", db or self.db] + args
        with self.lock:
            out = _run(cmd, input=stdin, capture_output=True, text=True, encoding="utf-8", env=self.env())
        if out.returncode != 0:
            raise RuntimeError("psql: %s" % out.stderr.strip()[-600:])
        return out.stdout

    def q(self, sql, *params):
        """Rows of a query (all values as text, NULL as None). %s placeholders are quoted literals."""
        if params:
            sql = sql % tuple(lit(p) for p in params)
        out = self.psql(["-A", "-t", "-F", US, "-R", RS, "-P", "null=\x01", "-c", sql])
        rows = []
        for line in out.split(RS):
            line = line.rstrip("\n")
            if line == "":
                continue
            rows.append([None if v == "\x01" else v for v in line.split(US)])
        return rows

    def one(self, sql, *params):
        r = self.q(sql, *params)
        return r[0][0] if r and r[0] else None

    def createdb(self):
        self.psql(["-c", 'CREATE DATABASE "%s"' % self.db], db="postgres")

    def dropdb(self):
        """Drop the run's database, only on the own cluster while it runs (never a reused one)."""
        if not self.started or self.reuse:
            return
        self.psql(["-c", 'DROP DATABASE IF EXISTS "%s"' % self.db], db="postgres")

    def migrate(self, sql_dir):
        """Apply sql/fork/migrations.list like deploy/server/migrate.sh (same table fork_migrations)."""
        self.psql(["-c", "CREATE TABLE IF NOT EXISTS fork_migrations (name text PRIMARY KEY, kind text NOT NULL, "
                         "sha256 text NOT NULL, applied_at timestamptz NOT NULL DEFAULT now())"])
        n = 0
        for line in open(os.path.join(sql_dir, "fork", "migrations.list"), encoding="utf-8"):
            parts = line.split()
            if not parts or parts[0].startswith("#"):
                continue
            kind, name = parts[0], parts[1]
            path = os.path.join(sql_dir, name)
            body = open(path, encoding="utf-8").read()
            digest = hashlib.sha256(open(path, "rb").read()).hexdigest()
            # Like migrate.sh: an existing database (--pgdata) keeps what it has.
            recorded = self.one("SELECT sha256 FROM fork_migrations WHERE name = %s", name)
            if recorded == digest:
                continue
            if recorded is not None and kind != "repeatable":
                raise SetupError("%s was changed after it was applied" % name)
            script = "BEGIN;\n%s\n;\nINSERT INTO fork_migrations (name, kind, sha256) VALUES (%s, %s, %s) " \
                     "ON CONFLICT (name) DO UPDATE SET sha256 = EXCLUDED.sha256, applied_at = now();\nCOMMIT;\n" % (
                         body, lit(name), lit(kind), lit(digest))
            self.psql([], stdin=script)
            n += 1
        return n


def lit(v):
    if v is None:
        return "NULL"
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, (int, float)):
        return repr(v)
    return "'" + str(v).replace("'", "''") + "'"


# ============================================================ keys and config
def write_keys(workdir):
    """Ticket key, gateway certificate, Core API CA + server + client certificate (test keys, work dir only)."""
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.x509.oid import NameOID, ExtendedKeyUsageOID
    import ipaddress

    k = {}
    seed = secrets.token_bytes(32)
    k["ticket_seed"] = seed
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    k["ticket_pub"] = Ed25519PrivateKey.from_private_bytes(seed).public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw).hex()

    def pem_key(key, path):
        with open(path, "wb") as f:
            f.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                      serialization.NoEncryption()))
        return path

    def pem_cert(cert, path):
        with open(path, "wb") as f:
            f.write(cert.public_bytes(serialization.Encoding.PEM))
        return path

    t0 = dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=1)
    t1 = t0 + dt.timedelta(days=30)

    def name(cn):
        return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)])

    # Gateway: self-signed, clients pin the SPKI.
    gkey = ec.generate_private_key(ec.SECP256R1())
    gcert = (x509.CertificateBuilder().subject_name(name("timelapse-gateway")).issuer_name(name("timelapse-gateway"))
             .public_key(gkey.public_key()).serial_number(x509.random_serial_number())
             .not_valid_before(t0).not_valid_after(t1).sign(gkey, hashes.SHA256()))
    k["gw_key"] = pem_key(gkey, os.path.join(workdir, "gateway.key"))
    k["gw_crt"] = pem_cert(gcert, os.path.join(workdir, "gateway.crt"))
    k["gw_pin"] = gc.spki_pin(gcert.public_bytes(serialization.Encoding.DER))

    # Core API: CA, server (localhost / 127.0.0.1), one client access.
    cakey = ec.generate_private_key(ec.SECP256R1())
    ca = (x509.CertificateBuilder().subject_name(name("timelapse CA")).issuer_name(name("timelapse CA"))
          .public_key(cakey.public_key()).serial_number(x509.random_serial_number())
          .not_valid_before(t0).not_valid_after(t1)
          .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
          .add_extension(x509.KeyUsage(False, False, False, False, False, True, True, False, False), critical=True)
          .add_extension(x509.SubjectKeyIdentifier.from_public_key(cakey.public_key()), critical=False)
          .sign(cakey, hashes.SHA256()))

    def leaf(cn, server):
        key = ec.generate_private_key(ec.SECP256R1())
        b = (x509.CertificateBuilder().subject_name(name(cn)).issuer_name(ca.subject).public_key(key.public_key())
             .serial_number(x509.random_serial_number()).not_valid_before(t0).not_valid_after(t1)
             .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
             .add_extension(x509.KeyUsage(True, False, False, False, False, False, False, False, False), critical=True)
             .add_extension(x509.SubjectKeyIdentifier.from_public_key(key.public_key()), critical=False)
             .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(cakey.public_key()), critical=False)
             .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH if server
                                                   else ExtendedKeyUsageOID.CLIENT_AUTH]), critical=False))
        if server:
            b = b.add_extension(x509.SubjectAlternativeName([x509.DNSName("localhost"),
                                                             x509.IPAddress(ipaddress.ip_address("127.0.0.1"))]),
                                critical=False)
        return key, b.sign(cakey, hashes.SHA256())

    skey, scert = leaf("timelapse-core-api", True)
    ckey, ccert = leaf("timelapse-steelnet", False)
    k["ca_crt"] = pem_cert(ca, os.path.join(workdir, "ca.crt"))
    k["api_key"] = pem_key(skey, os.path.join(workdir, "core-api.key"))
    k["api_crt"] = pem_cert(scert, os.path.join(workdir, "core-api.crt"))
    k["cl_key"] = pem_key(ckey, os.path.join(workdir, "client.key"))
    k["cl_crt"] = pem_cert(ccert, os.path.join(workdir, "client.crt"))
    k["cl_fp"] = hashlib.sha256(ccert.public_bytes(serialization.Encoding.DER)).hexdigest()
    # Private material the public export must never contain.
    k["secrets"] = [seed.hex()] + [open(p, encoding="ascii").read().split("-----")[2].strip().replace("\n", "")[:40]
                                   for p in (k["gw_key"], k["api_key"], k["cl_key"])]
    return k


def synthetic_vt_table(shop):
    """[server_checks] vt for the run: synthetic values by catalog class (not game data)."""
    base = {"gen1": (20, 1), "gen2_weak": (36, 2), "gen2_strong": (56, 2), "gen3": (92, 3), "prize": (120, 3),
            "jar_n": (40, 2), "jar_claim": (60, 2)}
    out = {}
    for t, s in shop.items():
        v, g = base[s["class"]]
        if s["class"] == "jar_claim" and s["tier"] == "gen3":
            v, g = 92, 3
        out[t] = (v + (t % 5) * 2, g)
    return out


def vt_table_from_doc(path):
    out = _run([sys.executable, os.path.join(HERE, "server_checks_vt.py"), path], capture_output=True, text=True)
    m = re.search(r"vt = \{(.*)\}", out.stdout)
    if out.returncode != 0 or not m:
        raise SetupError("server_checks_vt.py could not read %s" % path)
    table = {}
    for t, v, g in re.findall(r'"(\d+)" = \[(\d+), (\d+)\]', m.group(1)):
        table[int(t)] = (int(v), int(g))
    return table


def write_config(a, workdir, keys, vt):
    vt_line = ", ".join('"%d" = [%d, %d]' % (t, v, g) for t, (v, g) in sorted(vt.items()))
    # W919: "restart" = the deploy example of the campaign restart (Nachtrag 3:
    # start value, save and purchase enforced, capture observed).
    if a.checks_mode == "restart":
        checks_mode = 'mode = "observe"\nmodes = { start_sp = "enforce", save = "enforce", purchase = "enforce" }'
    else:
        checks_mode = 'mode = "%s"' % a.checks_mode
    cfg = f'''# Generated by tools/timelapse.py: synthetic test campaign, loopback only.
[campaign]
motd_en = "Time lapse"
motd_ja = "Time lapse"
turn_days = 7
turn_minutes = {a.turn_minutes}
transfer_in_place = true
rank_per_player = true
steelbound_rules = true
bot_min_battle_secs = {a.bot_min_secs}
bot_only_battles_per_turn = {a.bot_cap}
round_end_points = 100000
turn_points = [4000, 4000, 4000, 4000, 4000, 4000, 4000, 4000, 4000, 4000]
round_points = [40000, 20000, 15000, 12000, 12000, 10000, 9000, 8000, 7000, 6000, 5000, 5000, 5000, 5000, 5000, 5000, 5000, 5000, 5000, 5000]
hsd_turn_awards = [24, 21, 22]
prf_turn_awards = [12, 11, 14]
rb_turn_awards  = [25, 25, 23]
jar_turn_awards = [17, 17, 17]
hsd_round_awards = [ 3, 20, 19, 24, 24, 21, 21, 22, 22, 22]
prf_round_awards = [15, 12, 12, 11, 11, 11, 11, 14, 14, 14]
rb_round_awards  = [29, 25, 25, 25, 25, 23, 23, 23, 23, 23]
jar_round_awards = [28, 28, 28, 17, 17, 17, 17, 17, 17, 17]
shop_drop_count = 28

[server_checks]
paired_results = true
jar_war_points = true
{checks_mode}
pay_margin_pct = 0
pay_margin_abs = 0
vt = {{ {vt_line} }}

[network]
bind_ip = "127.0.0.1"
bind_port = {a.base_port}

[database]
username = "sbcampaign"
host = "127.0.0.1"
port = {a.pg_port}
app_name = "timelapse"
database = "{a.db}"

[ticket]
issuer = "{TICKET_ISSUER}"
campaign = "{CAMPAIGN_ID}"
public_keys = ["{keys["ticket_pub"]}"]
max_clock_skew = 60
max_lifetime = 3600

[gateway_steelbound]
bind = "127.0.0.1:{a.base_port + 1}"
cert = "{fwd(keys["gw_crt"])}"
key = "{fwd(keys["gw_key"])}"
tls_min = "1.2"

[gateway_steelbound.limits]
# All synthetic pilots share one source address (127.0.0.1): the limits per
# source are raised, every limit per identity keeps its default.
max_connections = 512
max_connections_per_source = 256
source_connect_rate = 500.0
source_connect_burst = 2000
source_failure_rate = 50.0
source_failure_burst = 500
ext_channel = true

[core_api]
bind = "127.0.0.1:{a.base_port + 2}"
cert = "{fwd(keys["api_crt"])}"
key = "{fwd(keys["api_key"])}"
client_ca = "{fwd(keys["ca_crt"])}"
display_name_change_days = 7
display_name_reservation_days = 30
max_connections = 64

[[core_api.access]]
name = "timelapse-steelnet"
provider = "steelbound"
cert_sha256 = "{keys["cl_fp"]}"
scopes = ["identity:write", "profile:write", "read:public", "campaign:read", "campaign:write"]
rate_per_second = 200
burst = 400

[public]
name = "Time lapse"
season = "Season 1"
out_dir = "{fwd(os.path.join(workdir, "public"))}"
name_key = "{fwd(os.path.join(workdir, "public-name.key"))}"
map_base = 1
'''
    if a.theatre_tables:
        # W880 addendum 5: the game's theatre tables (operator's data file, never in the repository).
        cfg += 'theatre_tables = "%s"\n' % fwd(os.path.abspath(a.theatre_tables))
    # The placeholder key of the export (32 random bytes). The server creates it itself on every
    # platform since W862; the tool writes it first so that the leak check knows the key.
    name_key = secrets.token_bytes(32)
    with open(os.path.join(workdir, "public-name.key"), "wb") as f:
        f.write(name_key)
    keys["secrets"].append(name_key.hex())
    path = os.path.join(workdir, "timelapse.toml")
    with open(path, "w", encoding="utf-8") as f:
        f.write(cfg)
    os.makedirs(os.path.join(workdir, "public"), exist_ok=True)
    return path


def fwd(p):
    return p.replace("\\", "/")


# ============================================================ server process
class Server:
    def __init__(self, binary, config, workdir):
        self.binary = binary
        self.config = config
        self.log_path = os.path.join(workdir, "server.log")
        self.proc = None
        self.logf = None

    def start(self, ports):
        self.logf = open(self.log_path, "ab")
        self.proc = _popen([self.binary, self.config], stdout=self.logf, stderr=subprocess.STDOUT,
                                     cwd=os.path.dirname(self.config))
        deadline = now() + 30
        while now() < deadline:
            if self.proc.poll() is not None:
                raise SetupError("server stopped at start (see %s)" % self.log_path)
            if all(port_open(p) for p in ports):
                return
            time.sleep(0.3)
        raise SetupError("server ports not open after 30 s (see %s)" % self.log_path)

    def alive(self):
        return self.proc is not None and self.proc.poll() is None

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        if self.logf:
            self.logf.close()
            self.logf = None

    def export(self):
        t = now()
        out = _run([self.binary, self.config, "--public-export"], capture_output=True, text=True,
                             cwd=os.path.dirname(self.config))
        return out.returncode, (out.stdout + out.stderr)[-500:], now() - t

    def usage(self):
        """(CPU seconds, peak working set / max RSS in MiB) of the server process."""
        if not self.alive():
            return None
        if os.name == "nt":
            import ctypes
            from ctypes import wintypes
            k32 = ctypes.windll.kernel32
            h = k32.OpenProcess(0x1000 | 0x0400, False, self.proc.pid)
            if not h:
                return None

            class PMC(ctypes.Structure):
                _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD),
                            ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
                            ("QuotaPeakPagedPoolUsage", ctypes.c_size_t), ("QuotaPagedPoolUsage", ctypes.c_size_t),
                            ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t), ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                            ("PagefileUsage", ctypes.c_size_t), ("PeakPagefileUsage", ctypes.c_size_t)]
            pmc = PMC()
            pmc.cb = ctypes.sizeof(PMC)
            ctypes.windll.psapi.GetProcessMemoryInfo(h, ctypes.byref(pmc), pmc.cb)
            ft = [wintypes.FILETIME() for _ in range(4)]
            k32.GetProcessTimes(h, *[ctypes.byref(f) for f in ft])
            k32.CloseHandle(h)
            cpu = sum((f.dwHighDateTime << 32 | f.dwLowDateTime) for f in ft[2:]) / 1e7
            return cpu, pmc.PeakWorkingSetSize / 2**20
        try:
            st = open("/proc/%d/stat" % self.proc.pid).read().split()
            cpu = (int(st[13]) + int(st[14])) / os.sysconf("SC_CLK_TCK")
            peak = [ln for ln in open("/proc/%d/status" % self.proc.pid) if ln.startswith("VmHWM")]
            return cpu, int(peak[0].split()[1]) / 1024 if peak else 0
        except OSError:
            return None


def port_open(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.5):
            return True
    except OSError:
        return False


# ============================================================ clients
class Net:
    """Connections to the gateway (original protocol, extension channel) and the Core API."""

    def __init__(self, a, keys):
        self.host = "127.0.0.1"
        self.gw_port = a.base_port + 1
        self.api_port = a.base_port + 2
        self.keys = keys
        self.stats = {"connections": 0, "commands": 0, "errors": 0, "retry": 0, "ext_frames": 0, "api_calls": 0}
        self.lock = threading.Lock()

    def count(self, key, n=1):
        with self.lock:
            self.stats[key] += n

    def tls(self):
        raw = socket.create_connection((self.host, self.gw_port), timeout=15)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
        s = ctx.wrap_socket(raw)
        if gc.spki_pin(s.getpeercert(binary_form=True)) != self.keys["gw_pin"]:
            s.close()
            raise ProtoError("gateway pin mismatch")
        self.count("connections")
        return s

    @staticmethod
    def recv_exact(s, n):
        buf = b""
        while len(buf) < n:
            c = s.recv(n - len(buf))
            if not c:
                raise ProtoError("connection closed")
            buf += c
        return buf

    def prelude(self, s, ticket, flags=0):
        s.sendall(b"SBGW" + bytes([1, flags]) + struct.pack(">H", len(ticket)) + ticket)
        r = self.recv_exact(s, 6)
        if r[:4] != b"SBGW":
            raise ProtoError("not a gateway reply")
        return r[5]

    def game(self, pilot, cmd, payload=b""):
        """One game transaction on its own connection (like the game); returns (answer id, payload)."""
        s = self.tls()
        try:
            st = self.prelude(s, pilot.ticket())
            if st != 0:
                raise ProtoError("prelude status %d" % st)

            def recv():
                ln, c = struct.unpack("<HH", self.recv_exact(s, 4))
                return c, self.recv_exact(s, ln) if ln else b""

            def send(c, p=b""):
                s.sendall(struct.pack("<HH", len(p), c) + p)

            if recv()[0] != 0x1010:
                raise ProtoError("no ping")
            send(0x2010)
            if recv()[0] != 0x1020:
                raise ProtoError("no xuid request")
            send(0x2020, struct.pack("<Q", 0x0009FFFF00000000 | pilot.account))
            c, _ = recv()
            if c != 0x3013:
                raise ProtoError("session refused (0x%04X)" % c)
            send(cmd, payload)
            self.count("commands")
            c, p = recv()
            if c == 0x3015:
                self.count("retry")
            return c, p
        except (OSError, ProtoError):
            self.count("errors")
            raise
        finally:
            try:
                s.close()
            except OSError:
                pass

    def ext(self, pilot, frames):
        """One extension-channel connection: send each (type, payload), return the answers [(type, payload)]."""
        s = self.tls()
        out = []
        try:
            st = self.prelude(s, pilot.ticket(), flags=1)
            if st != 0:
                raise ProtoError("ext prelude status %d" % st)
            for i, (kind, payload) in enumerate(frames, 1):
                # As the client: the bot plan (0x01) in frame version 2, every other frame in version 1.
                version = 2 if kind == 0x01 else 1
                s.sendall(b"SBXF" + bytes([version, kind]) + struct.pack(">IH", i, len(payload)) + payload)
                h = self.recv_exact(s, 12)
                if h[:4] != b"SBXF":
                    raise ProtoError("bad ext frame")
                ln = struct.unpack(">H", h[10:12])[0]
                out.append((h[5], self.recv_exact(s, ln)))
                self.count("ext_frames")
            return out
        except (OSError, ProtoError):
            self.count("errors")
            raise
        finally:
            try:
                s.close()
            except OSError:
                pass

    def api(self, method, body):
        import http.client
        ctx = ssl.create_default_context(ssl.Purpose.SERVER_AUTH, cafile=self.keys["ca_crt"])
        ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        ctx.set_alpn_protocols(["http/1.1"])
        ctx.load_cert_chain(self.keys["cl_crt"], self.keys["cl_key"])
        conn = http.client.HTTPSConnection(self.host, self.api_port, context=ctx, timeout=15)
        try:
            conn.request("POST", "/steelcore.v1." + method, body=json.dumps(body).encode(),
                         headers={"Content-Type": "application/json", "Connect-Protocol-Version": "1"})
            r = conn.getresponse()
            self.count("api_calls")
            return r.status, json.loads(r.read() or b"null")
        finally:
            conn.close()


# ============================================================ pilots
class Pilot:
    def __init__(self, idx, side, profile, skill, keys, join_turn=1):
        self.idx = idx
        self.account = ACCOUNT_BASE + idx
        self.side = side            # home side
        self.cur = side             # side flown now
        self.profile = profile
        self.skill = skill
        self.name = "TL%s%02d" % (side.upper(), idx)
        self.display = "Synth %s %02d" % (side.upper(), idx)
        self.keys = keys
        self.join_turn = join_turn  # absolute turn number (1-based over the run)
        self.sp = START_SP
        self.registered = False
        self.garage = {}            # (type, serial) -> side
        self.player_id = None
        self._ticket = None
        self._ticket_at = 0
        self.battles = 0            # battles fought (client view)
        self.reports = 0

    def ticket(self):
        if self._ticket is None or now() - self._ticket_at > 1200:
            t = int(now())
            self._ticket = gc.make_ticket(self.keys["ticket_seed"], self.account, TICKET_ISSUER, CAMPAIGN_ID,
                                          self.display, t - 5, t + 1800)
            self._ticket_at = t
        return self._ticket

    def blob(self):
        b = bytearray(PILOT_LEN)
        raw = self.name.encode("ascii")[:15]
        b[40:40 + len(raw)] = raw
        b[SP_OFFSET:SP_OFFSET + 4] = struct.pack("<I", max(0, min(self.sp, 999_999_999)))
        return bytes(b)

    def vts(self, side=None):
        side = side or self.cur
        return [k for k, s in self.garage.items() if s == side]


def name16(s):
    raw = s.encode("ascii")[:15]
    return raw + b"\0" * (16 - len(raw))


def vt_entries(lst):
    return struct.pack("<H", len(lst)) + b"".join(struct.pack("<HI", t, s) for t, s in lst)


def competition_ranks(rows):
    """Ranks 1, 1, 3 of rows sorted by (points, kills) descending; None when unsorted."""
    out, last = [], None
    for i, r in enumerate(rows):
        key = (int(r.get("points") or 0), int(r.get("kills") or 0))
        if last is not None and key > last[0]:
            return None
        out.append(last[1] if last is not None and key == last[0] else i + 1)
        last = (key, out[-1])
    return out


def parse_entries(p, off):
    n = struct.unpack_from("<H", p, off)[0]
    off += 2
    out = []
    for _ in range(n):
        t, s = struct.unpack_from("<HI", p, off)
        out.append((t, s))
        off += 6
    return out, off


# ============================================================ the run
class Run:
    def __init__(self, a, pg, net, server, keys, shop, vt, sim):
        self.a = a
        self.pg = pg
        self.net = net
        self.server = server
        self.keys = keys
        self.shop = shop
        self.vt = vt
        self.sim = sim
        self.rng = random.Random(a.seed)
        self.turn_len = a.turn_minutes * 60
        self.pilots = []
        self.results = []           # (name, ok, detail)
        self.metrics = []           # per turn dicts
        self.round_metrics = {}
        self.events = {"vt_add_tier_granted": 0, "honest_refused": [], "cheat": {}, "provenance": {},
                       "bot_plans": 0, "bot_results": {}, "carry_chosen": 0, "award_claims": 0,
                       "award_claim_failed": 0, "cheater_battles": 0, "farmer_bot_battles": 0,
                       "api_errors": 0, "proto_errors": 0, "captures": 0, "captures_refused": 0,
                       "lobby_keys": {}, "lobby_key_refused": 0}
        self.war_state = None       # W880 replay of the war: (war, sim Board, decided side or None, orders of the round)
        self.abs_turn = 0
        self.played_turns = 0
        self.change_stats = []
        self.export_stats = []
        self.claims_before = {}
        self.stat_calls_before = None
        self.fails_this_turn = 0
        self.turn_buys = {}

    # ------------------------------------------------------------ results
    def check(self, name, ok, detail=""):
        self.results.append((name, bool(ok), detail))
        if not ok:
            self.fails_this_turn += 1
            log("FAIL %s: %s" % (name, detail))

    def cheat(self, key, n=1):
        self.events["cheat"][key] = self.events["cheat"].get(key, 0) + n

    # ------------------------------------------------------------ roster
    def build_roster(self):
        n = self.a.pilots
        shares = {"hsd": 0.40, "prf": 0.33, "rb": 0.27}
        # HSD is clearly the strongest side, so the war is decided within the first rounds (W880: ends with that round).
        skill = {"hsd": 1.6, "prf": 1.0, "rb": 0.9}
        sides = []
        for s in SIDES:
            sides += [s] * round(n * shares[s])
        while len(sides) < n:
            sides.append("hsd")
        sides = sides[:n]
        profiles = []
        for i in range(n):
            r = self.rng.random()
            profiles.append("core" if r < 0.5 else "regular" if r < 0.78 else "casual")
        # Fixed roles: farmer (HSD), cheater (PRF), two late joiners, one side switcher.
        idx_of = {s: [i for i, x in enumerate(sides) if x == s] for s in SIDES}
        profiles[idx_of["hsd"][0]] = "farmer"
        profiles[idx_of["prf"][0]] = "cheater"
        profiles[idx_of["rb"][1]] = "late"
        profiles[idx_of["prf"][2]] = "late"
        profiles[idx_of["prf"][3]] = "switcher"
        for i in range(n):
            s = sides[i]
            p = Pilot(i + 1, s, profiles[i], max(0.4, self.rng.gauss(skill[s], 0.15)), self.keys,
                      join_turn=4 if profiles[i] == "late" else 1)
            self.pilots.append(p)
        log("roster: %d pilots (%s), farmer %s, cheater %s" % (
            n, ", ".join("%s %d" % (s, sides.count(s)) for s in SIDES),
            next(p.name for p in self.pilots if p.profile == "farmer"),
            next(p.name for p in self.pilots if p.profile == "cheater")))

    def active_this_turn(self, p):
        if self.abs_turn < p.join_turn:
            return False
        rate = {"core": 1.0, "farmer": 1.0, "cheater": 1.0, "switcher": 0.9, "late": 0.9,
                "regular": 0.7, "casual": 0.35}[p.profile]
        return self.rng.random() < rate

    # ------------------------------------------------------------ clock
    def period(self):
        r = self.pg.q("SELECT round, turn, extract(epoch FROM period)::float8 FROM settings ORDER BY round DESC, turn DESC LIMIT 1")
        return int(r[0][0]), int(r[0][1]), float(r[0][2])

    def sleep_until(self, t):
        while True:
            d = t - now()
            if d <= 0:
                return
            if not self.server.alive():
                raise SetupError("server process ended (see %s)" % self.server.log_path)
            time.sleep(min(d, 2.0))

    # ------------------------------------------------------------ game commands
    def g(self, p, cmd, payload=b"", want=None):
        try:
            c, pl = self.net.game(p, cmd, payload)
        except (OSError, ProtoError) as e:
            self.events["proto_errors"] += 1
            log("protocol error %s 0x%04X: %s" % (p.name, cmd, e))
            return None
        if want is not None and c != want:
            self.events["proto_errors"] += 1
            log("unexpected answer %s 0x%04X -> 0x%04X" % (p.name, cmd, c))
            return None
        return pl

    def ensure_pilot(self, p):
        """Register on first contact, choose the side after a faction reset."""
        pl = self.g(p, 0x1021, b"", 0x2021)
        if pl is None:
            return False
        if pl[0] != 0:
            payload = name16(p.name) + name16("ignored") + bytes([FACTION_BYTE[p.cur]]) + struct.pack("<H", PILOT_LEN) + p.blob()
            r = self.g(p, 0x5022, payload, 0x6022)
            if r is None or r[0] != 0:
                return False
            p.registered = True
            p.sp = START_SP
            pl = self.g(p, 0x1021, b"", 0x2021)
            if pl is None or pl[0] != 0:
                return False
        p.registered = True
        fac = BYTE_FACTION.get(pl[17], "none")
        if fac != p.cur:
            r = self.g(p, 0x5025, bytes([FACTION_BYTE[p.cur]]), 0x6025)
            if r is None or r[0] != 0:
                return False
            self.g(p, 0x1040, b"", 0x2040)  # the campaign menu reloads the garage
        if p.player_id is None:
            p.player_id = self.pg.one("SELECT xuid FROM accounts WHERE xuid = lpad(to_hex(%s::bigint), 32, '0')::uuid",
                                      (0x53424C01 << 32) | p.account)
        return True

    def sync_garage(self, p):
        pl = self.g(p, 0x1040, b"", 0x2040)
        if pl is None or pl[0] != 0:
            return
        lst, _ = parse_entries(pl, 1)
        for k in [k for k, s in p.garage.items() if s == p.cur]:
            del p.garage[k]
        for t, s in lst:
            p.garage[(t, s)] = p.cur

    def shop_list(self, p):
        pl = self.g(p, 0x1041, b"", 0x2041)
        if pl is None or pl[0] != 0:
            return {}
        n = struct.unpack_from("<H", pl, 1)[0]
        out = {}
        for i in range(n):
            t, lim, cost = struct.unpack_from("<HIH", pl, 3 + 9 * i)
            out[t] = (lim, cost)
        return out

    def buy(self, p, types, expect_ok=True, source="shop"):
        payload = struct.pack("<H", len(types)) + b"".join(struct.pack("<H", t) for t in types)
        pl = self.g(p, 0x1042, payload, 0x2042)
        if pl is None:
            return None
        status = pl[0]
        got, _ = parse_entries(pl, 1)
        for t, s in got:
            p.garage[(t, s)] = p.cur
            p.sp -= self.shop[t]["capcom"]
            cls = self.shop[t]["class"]
            self.turn_buys[cls] = self.turn_buys.get(cls, 0) + 1
            self.events["provenance"][(t, s)] = source
            if self.shop[t]["tier"]:
                self.events["vt_add_tier_granted"] += 1
        if expect_ok and len(got) < len(types):
            self.events["honest_refused"].append((p.name, self.abs_turn, types, status, len(got)))
        return status, got

    def save(self, p):
        r = self.g(p, 0x5024, struct.pack("<H", PILOT_LEN) + p.blob(), 0x6024)
        return r is not None and r[0] == 0

    # ------------------------------------------------------------ setup phase of a turn
    def setup_phase(self, rnd, turn, active):
        for p in self.pilots:
            if self.abs_turn < p.join_turn or (p not in active and p.registered and not self.faction_reset_turn(turn)):
                continue
            if p.profile == "switcher" and turn == 1 and rnd >= 2 and p.cur == p.side:
                p.cur = "rb"
            if not self.ensure_pilot(p):
                continue
            if p not in active:
                continue
            self.sync_garage(p)
            self.claim_awards(p, rnd, turn)
            if rnd >= 2 and turn == 1:
                self.choose_carryover(p, rnd)
            self.purchases(p, rnd, turn)

    @staticmethod
    def faction_reset_turn(turn):
        return turn in (1, 3, 5)

    def claim_awards(self, p, rnd, turn):
        pl = self.g(p, 0x7041, b"", 0x8041)
        if pl is None or pl[0] != 0:
            return
        n = struct.unpack_from("<H", pl, 1)[0]
        for i in range(n):
            ar, at, _, vid, _, fac = struct.unpack_from("<HHIHIB", pl, 3 + 15 * i)
            # The game claims the offered VT, or with an empty list when the award offers none (id 35).
            vts = [vid] if at >= 6 and vid < 32 else []
            payload = struct.pack("<HH", ar, at) + struct.pack("<H", len(vts)) + b"".join(struct.pack("<H", v) for v in vts)
            payload += struct.pack("<H", PILOT_LEN) + p.blob()
            r = self.g(p, 0x1048, payload, 0x2048)
            if r is None or r[0] != 0:
                self.events["award_claim_failed"] += 1
                continue
            self.events["award_claims"] += 1
            got, _ = parse_entries(r, 5)
            for t, s in got:
                p.garage[(t, s)] = BYTE_FACTION.get(fac, p.cur) if fac in (1, 2, 3) else p.cur
                self.events["provenance"][(t, s)] = "award"

    def pilot_campaign(self, p):
        try:
            st, body = self.net.api("CampaignService/GetPilotCampaign", {"externalId": str(p.account)})
        except (OSError, ssl.SSLError) as e:
            self.events["api_errors"] += 1
            log("core api error %s: %s" % (p.name, e))
            return None
        if st != 200:
            self.events["api_errors"] += 1
            log("core api %s: %s %s" % (p.name, st, body))
            return None
        return body

    def choose_carryover(self, p, rnd):
        body = self.pilot_campaign(p)
        if not body or not body.get("carryover"):
            return
        co = body["carryover"]
        if co.get("decided") or self.rng.random() < 0.35:
            return  # the rest is decided automatically after turn 1
        cands = co.get("candidates", [])
        g1 = sorted([c for c in cands if int(c.get("generation", 1)) == 1], key=lambda c: -int(c.get("space", 0)))
        g2 = sorted([c for c in cands if int(c.get("generation", 1)) == 2], key=lambda c: -int(c.get("space", 0)))
        picks = g1[:int(co.get("maxGen1", 3))] + g2[:int(co.get("maxGen2", 0))]
        req = {"externalId": str(p.account), "round": rnd, "idempotencyKey": "tl-%d-%d" % (p.account, rnd),
               "picks": [{"vtType": int(c.get("vtType", 0)), "serial": str(c["serial"])} for c in picks]}
        try:
            st, r = self.net.api("CampaignService/ChooseCarryover", req)
        except (OSError, ssl.SSLError) as e:
            self.events["api_errors"] += 1
            log("carry-over error %s: %s" % (p.name, e))
            return
        if st == 200 and r and r.get("status") in ("ok", "chosen"):
            self.events["carry_chosen"] += 1
            for c in picks:
                key = (int(c.get("vtType", 0)), int(c["serial"]))
                self.events["provenance"][key] = "carryover"
        else:
            log("carry-over %s: %s %s" % (p.name, st, r))
            self.events["api_errors"] += 1

    def purchases(self, p, rnd, turn):
        offer = self.shop_list(p)
        mine = [t for t in offer if self.shop[t]["faction"] == p.cur and offer[t][0] > 0]
        gen1 = sorted([t for t in mine if self.shop[t]["class"] == "gen1"], key=lambda t: self.shop[t]["capcom"])
        body = self.use_vouchers(p, offer) if turn >= 5 else None
        if not p.vts() and gen1:
            self.buy(p, [gen1[0]])
        elif gen1 and len(p.vts()) < 4 and self.rng.random() < 0.4 and p.sp > 15000:
            self.buy(p, [self.rng.choice(gen1)])
        weak = [t for t in mine if self.shop[t]["class"] == "gen2_weak"]
        if weak and self.rng.random() < 0.3 and p.sp > 20000:
            have = sum(1 for (t, _), s in p.garage.items() if s == p.cur and self.shop[t]["class"] == "gen2_weak")
            if have < 2:
                self.buy(p, [self.rng.choice(weak)])
        if p.profile == "cheater":
            self.cheater_purchases(p, rnd, turn, offer, body)

    def use_vouchers(self, p, offer=None):
        """A voucher of the side: buy a VT of its tier (the launcher shows it, the shop lists the model)."""
        body = self.pilot_campaign(p)
        if not body:
            return None
        for v in body.get("vouchers", []):
            if v.get("side") != p.cur:
                continue
            offer = offer if offer is not None else self.shop_list(p)
            # Only what the pilot can pay: in enforce mode the server refuses the rest (price_not_covered).
            tier_types = [t for t in offer if self.shop[t]["faction"] == p.cur and offer[t][0] > 0
                          and self.shop[t]["tier"] == v.get("tier") and self.shop[t]["capcom"] <= p.sp]
            if tier_types:
                self.buy(p, [self.rng.choice(tier_types)], source="voucher")
        return body

    def voucher_sweep(self, pilots, turn):
        """Vouchers come with convoys during the turn: holders buy at once (the launcher tells them)."""
        if turn < 5:
            return
        for p in pilots:
            if p.registered and p.profile != "cheater":
                self.use_vouchers(p)

    def cheater_purchases(self, p, rnd, turn, offer, body):
        held = {v.get("tier") for v in (body or {}).get("vouchers", []) if v.get("side") == p.cur}
        strong = [t for t, s in self.shop.items() if s["faction"] == p.cur and s["tier"] and s["tier"] not in held]
        if strong:
            r = self.buy(p, [strong[0]], expect_ok=False)
            self.cheat("strong_without_voucher")
            if r and r[1]:
                self.cheat("strong_without_voucher_GRANTED")
        weak = [t for t, s in self.shop.items() if s["faction"] == p.cur and s["class"] == "gen2_weak"]
        if turn >= 4 and weak:
            r = self.buy(p, [weak[0]] * 6, expect_ok=False)
            self.cheat("weak_over_limit")
            if r:
                self.events["cheat_weak_granted"] = self.events.get("cheat_weak_granted", 0) + len(r[1])
        prize = [t for t, s in self.shop.items() if s["faction"] == p.cur and s["class"] == "prize"]
        if prize:
            r = self.buy(p, prize[:1], expect_ok=False)
            self.cheat("round_prize")
            if r and r[1]:
                self.cheat("round_prize_GRANTED")

    # ------------------------------------------------------------ battles
    def pick_vt(self, p):
        """A VT of the side flown now (buy the cheapest Gen 1 when the garage is empty)."""
        own = p.vts()
        if not own:
            offer = self.shop_list(p)
            gen1 = sorted([t for t in offer if self.shop[t]["faction"] == p.cur and self.shop[t]["class"] == "gen1"
                           and offer[t][0] > 0], key=lambda t: self.shop[t]["capcom"])
            if gen1:
                self.buy(p, [gen1[0]])
            own = p.vts()
        if not own:
            return None
        return max(own, key=lambda k: self.vt.get(k[0], (0, 0))[0])

    def stats(self, won, kills, deaths, base_caps=0):
        shots = self.rng.randint(40, 120)
        hits = self.rng.randint(shots // 4, shots // 2)
        return [hits, shots, kills, kills * 100, deaths, 1 if won else 0, 1, base_caps, 0, 0]

    def report(self, p, rnd, turn, mp, st, war_points, side=None):
        payload = struct.pack("<HHB", rnd, turn, mp) + b"".join(struct.pack("<I", v) for v in st)
        self.g(p, 0x5026, payload, 0x6026)
        payload = struct.pack("<HHBIB", rnd, turn, mp, war_points, FACTION_BYTE[side or p.cur])
        self.g(p, 0x5027, payload, 0x6027)
        p.reports += 1

    def lobby_key(self, pilots, rnd, turn, mp, counted=True):
        """W911: every pilot of a lobby sends the lobby key of this mission (the host draws it, the
        members get it over the rule channel) on his own extension connection before the results;
        the gateway refuses a result without one. counted=False: a lobby whose results the server
        refuses anyway (no battle expected)."""
        key = secrets.token_bytes(16)
        payload = key
        for p in pilots:
            try:
                ans = self.net.ext(p, [(0x04, payload)])
            except (OSError, ProtoError) as e:
                log("lobby key error %s: %s" % (p.name, e))
                self.events["proto_errors"] += 1
                continue
            if ans[0] != (0x84, bytes([0])):
                log("lobby key refused for %s: type 0x%02X %s" % (p.name, ans[0][0], ans[0][1].hex()))
                self.events["lobby_key_refused"] += 1
        if counted:
            k = "r%dt%d" % (rnd, turn)  # a string: the events go into the JSON report (--report)
            self.events["lobby_keys"][k] = self.events["lobby_keys"].get(k, 0) + 1

    def human_battle(self, rnd, turn, mp, side_a, side_b, team_a, team_b):
        """Both teams sortie, the winner by skill, everybody reports; losses, captures and returns."""
        sortie = {}
        for p in team_a + team_b:
            vt = self.pick_vt(p)
            if vt is None:
                continue
            self.g(p, 0x1047, vt_entries([vt]), 0x2047)
            sortie[p.account] = vt
        team_a = [p for p in team_a if p.account in sortie]
        team_b = [p for p in team_b if p.account in sortie]
        if not team_a or not team_b:
            for p in team_a + team_b:
                self.g(p, 0x3047, vt_entries([sortie[p.account]]), 0x4047)
            return None
        self.lobby_key(team_a + team_b, rnd, turn, mp)
        sa = sum(p.skill for p in team_a) / len(team_a)
        sb = sum(p.skill for p in team_b) / len(team_b)
        a_wins = self.rng.random() < sa ** 3 / (sa ** 3 + sb ** 3)
        win, lose = (team_a, team_b) if a_wins else (team_b, team_a)
        destroyed = [p for p in lose if self.rng.random() < 0.4]
        kills_total = len(lose)
        for i, p in enumerate(win):
            kills = kills_total // len(win) + (1 if i < kills_total % len(win) else 0)
            p.sp += 8000
            self.save(p)
            # W865: war points like the game (RE W848 §3, W849): floor(60 / n) for a win, n = humans of the side.
            self.report(p, rnd, turn, mp, self.stats(True, kills, 0, self.rng.randint(0, 1)), 60 // len(win))
            p.battles += 1
        for p in lose:
            p.sp += 6000
            self.save(p)
            self.report(p, rnd, turn, mp, self.stats(False, 0, 1), 0)
            p.battles += 1
        # Loot: a winner captures a destroyed Gen 1 of the same battle; the rest is lost (VtDel) or returns.
        for p in destroyed:
            vt = sortie[p.account]
            captor = self.rng.choice(win)
            if self.shop[vt[0]]["class"] == "gen1" and self.rng.random() < 0.5:
                pl = self.g(captor, 0x1046, name16(p.name) + vt_entries([vt]), 0x2046)
                if pl is not None and pl[0] == 0:
                    got, _ = parse_entries(pl, 17)
                    if got:
                        self.events["captures"] += 1
                        for k in got:
                            captor.garage[k] = captor.cur
                            self.events["provenance"][k] = "capture"
                        p.garage.pop(vt, None)
                        continue
            self.g(p, 0x1044, vt_entries([vt]), 0x2044)
            p.garage.pop(vt, None)
        for p in win + [q for q in lose if q not in destroyed]:
            self.g(p, 0x3047, vt_entries([sortie[p.account]]), 0x4047)
        return win[0].cur

    # ------------------------------------------------------------ bots (extension channel)
    def plan_req(self, turn, mp, side0, bots0, humans0, side1, bots1, humans1):
        p = struct.pack(">HBB", turn, mp, 0)
        for fac, bots, humans in ((side0, bots0, humans0), (side1, bots1, humans1)):
            p += bytes([FACTION_BYTE[fac], bots, len(humans)])
            for acc, vt in humans:
                p += struct.pack(">IH", acc, vt)
        return p

    def request_plan(self, host, payload):
        try:
            ans = self.net.ext(host, [(0x01, payload)])
        except (OSError, ProtoError) as e:
            log("bot plan error %s: %s" % (host.name, e))
            self.events["proto_errors"] += 1
            return None
        kind, pl = ans[0]
        if kind != 0x81:
            log("bot plan refused for %s: type 0x%02X code %s" % (host.name, kind, pl.hex()))
            return None
        plan_id, tv = struct.unpack_from(">QH", pl, 0)
        off = 10
        sides = []
        for _ in range(2):
            _faction, power, n = struct.unpack_from(">BHB", pl, off)
            off += 4
            vts = list(struct.unpack_from(">%dH" % n, pl, off)) if n else []
            off += 2 * n
            sides.append((power, vts))
        self.events["bot_plans"] += 1
        return {"id": plan_id, "sides": sides}

    def bot_result(self, host, plan, winner, turn, mp, fac0, fac1, bots, tag):
        p = struct.pack(">QBBHBBBB", plan["id"] if plan else 0, 0 if plan else 1, winner, turn, mp,
                        FACTION_BYTE[fac0], FACTION_BYTE[fac1], len(bots))
        for side, vt, kills, losses, bases in bots:
            p += struct.pack(">BHHHB", side, vt, kills, losses, bases)
        try:
            ans = self.net.ext(host, [(0x02, p)])
        except (OSError, ProtoError) as e:
            log("bot result error %s: %s" % (host.name, e))
            self.events["proto_errors"] += 1
            return None
        kind, pl = ans[0]
        res = "recorded" if kind == 0x82 and pl == b"\x00" else "not_counted" if kind == 0x82 else "error_%s" % pl.hex()
        key = "%s:%s" % (tag, res)
        self.events["bot_results"][key] = self.events["bot_results"].get(key, 0) + 1
        return res

    def bot_lineup(self, plan, winner_side, humans_by_side):
        """Bots of the plan with kills and losses that add up: every loss of the losing side is a kill of the winner."""
        bots = []
        for side in (0, 1):
            for vt in plan["sides"][side][1]:
                bots.append([side, vt, 0, 1 if side != winner_side else 0, 0])
        losers = sum(1 for b in bots if b[3]) + len(humans_by_side[1 - winner_side])
        winners_bots = [b for b in bots if b[0] == winner_side]
        n_win = len(winners_bots) + len(humans_by_side[winner_side])
        human_kills = []
        for i in range(n_win):
            k = losers // n_win + (1 if i < losers % n_win else 0)
            if i < len(winners_bots):
                winners_bots[i][2] = k
            else:
                human_kills.append(k)
        return [tuple(b) for b in bots], human_kills

    def bot_battle_plan(self, rnd, turn, mp, host, mates, foes, side1, kind):
        """Ask for the plan (host + mates on side 0, foes on side 1)."""
        vts = {}
        for p in [host] + mates + foes:
            vt = self.pick_vt(p)
            if vt is None:
                return None
            vts[p.account] = vt
        n0 = 1 + len(mates)
        n1 = len(foes)
        b0, b1 = 3 - n0, 3 - n1
        payload = self.plan_req(turn, mp, host.cur, b0, [(p.account, vts[p.account][0]) for p in [host] + mates],
                                side1, b1, [(p.account, vts[p.account][0]) for p in foes])
        plan = self.request_plan(host, payload)
        if not plan:
            return None
        return {"plan": plan, "host": host, "mates": mates, "foes": foes, "side1": side1, "vts": vts, "map": mp,
                "kind": kind, "turn": turn, "round": rnd, "planned_at": now()}

    def bot_battle_play(self, b, winner_side=None, tag="bot", duplicate=False, wrong_vts=False):
        host, mates, foes = b["host"], b["mates"], b["foes"]
        side0 = [host] + mates
        humans = (side0, foes)
        for p in side0 + foes:
            self.g(p, 0x1047, vt_entries([b["vts"][p.account]]), 0x2047)
        if winner_side is None:
            s0 = (sum(p.skill for p in side0) + 1.0 * len(b["plan"]["sides"][0][1])) / 3
            s1 = (sum(p.skill for p in foes) + 1.0 * len(b["plan"]["sides"][1][1])) / 3
            winner_side = 0 if self.rng.random() < s0 ** 3 / (s0 ** 3 + s1 ** 3) else 1
        bots, hk = self.bot_lineup(b["plan"], winner_side, humans)
        rnd, turn, mp = b["round"], b["turn"], b["map"]
        self.lobby_key(side0 + foes, rnd, turn, mp)
        for i, p in enumerate(humans[winner_side]):
            p.sp += 8000
            self.save(p)
            # W865: floor(60 / n) like the game, n = humans of the side (bots have no place in the count).
            self.report(p, rnd, turn, mp, self.stats(True, hk[i] if i < len(hk) else 0, 0), 60 // len(humans[winner_side]))
            p.battles += 1
        for p in humans[1 - winner_side]:
            p.sp += 6000
            self.save(p)
            self.report(p, rnd, turn, mp, self.stats(False, 0, 1), 0)
            p.battles += 1
        if wrong_vts:
            fake = [(s, (vt + 1) % 31 or 1, k, l, bs) for s, vt, k, l, bs in bots]
            self.bot_result(host, b["plan"], 1 + winner_side, turn, mp, host.cur, b["side1"], fake, "cheat_vts_not_plan")
            self.cheat("bot_vts_not_plan")
        res = self.bot_result(host, b["plan"], 1 + winner_side, turn, mp, host.cur, b["side1"], bots, tag)
        if duplicate:
            self.bot_result(host, b["plan"], 1 + winner_side, turn, mp, host.cur, b["side1"], bots, "cheat_duplicate")
            self.cheat("bot_duplicate")
        for p in side0 + foes:
            self.g(p, 0x3047, vt_entries([b["vts"][p.account]]), 0x4047)
        return res

    # ------------------------------------------------------------ cheater
    def cheater_reports(self, p, rnd, turn):
        """Results the gateway must refuse: absurd stats, absurd war points, wrong period, a foreign map."""
        st = [10, 20, 250000, 25000000, 0, 1, 1, 0, 0, 0]
        payload = struct.pack("<HHB", rnd, turn, 2) + b"".join(struct.pack("<I", v) for v in st)
        self.g(p, 0x5026, payload, 0x6026)
        self.cheat("stat_too_high")
        self.g(p, 0x5027, struct.pack("<HHBIB", rnd, turn, 2, 50000, FACTION_BYTE[p.cur]), 0x6027)
        self.cheat("points_too_high")
        self.g(p, 0x5027, struct.pack("<HHBIB", rnd, max(1, turn - 3) if turn > 3 else turn + 2, 1, 500,
                                      FACTION_BYTE[p.cur]), 0x6027)
        self.cheat("wrong_period")
        self.g(p, 0x5027, struct.pack("<HHBIB", rnd, turn, 9, 500, FACTION_BYTE[p.cur]), 0x6027)
        self.cheat("bad_map")
        # Absurd supply points in the pilot record.
        keep = p.sp
        p.sp = 900_000_000
        self.save(p)
        p.sp = keep
        self.cheat("sp_inflated")

    def map_outside_turn(self, cheater, mate, rnd, turn):
        """With an accomplice of the other side: a battle on map 0, below the turn's map numbers 1..3.
        The war tide stores map + (turn - 1) x 3, so map 0 would land in the last sector of the previous turn."""
        win = self.stats(True, 1, 0)
        loss = self.stats(False, 0, 1)
        # A current client with a key of its own: the map check (W862) must refuse, not the key check.
        self.lobby_key([cheater, mate], rnd, turn, 0, counted=False)
        self.report(cheater, rnd, turn, 0, win, 400)
        self.report(mate, rnd, turn, 0, loss, 0)
        cheater.battles += 1
        mate.battles += 1
        self.cheat("map_0_battle")

    def cheater_capture(self, p, victims):
        """Capture VTs that were not in a battle with him."""
        for v in victims:
            own = [k for k, s in v.garage.items() if s == v.cur]
            if own:
                pl = self.g(p, 0x1046, name16(v.name) + vt_entries([own[0]]), 0x2046)
                self.cheat("capture_outside_battle")
                if pl is not None and pl[0] == 0:
                    got, _ = parse_entries(pl, 17)
                    if got:
                        self.cheat("capture_outside_battle_GRANTED")
                        # W919: with capture observed the server hands it out (audited); it is a capture
                        # for the garage and circulation checks (in enforce this never happens).
                        for k in got:
                            self.events["provenance"][k] = "capture"
                            p.garage[k] = p.cur
                        v.garage.pop(own[0], None)
                return

    # ------------------------------------------------------------ one turn
    def play_turn(self, rnd, turn, start):
        active = [p for p in self.pilots if self.active_this_turn(p)]
        farm_turn = turn == 4
        in_war = ["hsd", "prf"] if turn < 3 else SIDES
        log("round %d turn %d: %d active pilots%s" % (rnd, turn, len(active), ", farm turn" if farm_turn else ""))
        self.sleep_until(start + min(135, self.turn_len * 0.2))
        self.setup_phase(rnd, turn, active)
        fighters = [p for p in active if p.cur in in_war and p.registered]
        cheater = next((p for p in fighters if p.profile == "cheater"), None)
        farmer = next((p for p in fighters if p.profile == "farmer"), None)

        def teams(side_a, side_b, used):
            pool_a = [p for p in fighters if p.cur == side_a and p not in used and not (farm_turn and p is farmer)]
            pool_b = [p for p in fighters if p.cur == side_b and p not in used and not (farm_turn and p is farmer)]
            self.rng.shuffle(pool_a)
            self.rng.shuffle(pool_b)
            # Equal team sizes: the sector is decided by who wins, not by how many reported.
            n = min(len(pool_a), len(pool_b), self.rng.randint(1, 3))
            return pool_a[:n], pool_b[:n]

        def pairs(slot):
            if turn < 3:
                return [("hsd", "prf")] * 3
            rot = [("hsd", "prf"), ("hsd", "rb"), ("prf", "rb")]
            return rot[slot % 3:] + rot[:slot % 3]

        in_lobby = set()  # pilots of a bot battle: in their mission from the plan to the result
        maps = (1, 2, 3)

        def human_slot(slot):
            used = set(in_lobby)
            for mp, (a_, b_) in zip(maps, pairs(slot)):
                ta, tb = teams(a_, b_, used)
                if not ta or not tb:
                    continue
                used.update(ta + tb)
                self.human_battle(rnd, turn, mp, a_, b_, ta, tb)
                for p in ta + tb:
                    if p is cheater:
                        self.events["cheater_battles"] += 1
                        # Double report of the battle he fought.
                        st = self.stats(True, 2, 0)
                        self.report(p, rnd, turn, mp, st, 60 // len(ta if p in ta else tb))
                        self.cheat("double_report")

        off = lambda x: start + x * self.turn_len / 600.0  # noqa: E731  offsets are for 10-minute turns
        bot_battles = []

        def plan_bots():
            # Bot plans first (the result comes after the shortest battle time).
            bot_battles.extend(self.plan_bot_battles(rnd, turn, fighters, in_war, cheater, maps))
            for b in bot_battles:
                in_lobby.update([b["host"]] + b["mates"] + b["foes"])

        def slot1():
            human_slot(1)
            self.voucher_sweep(active, turn)

        def bots_and_cheats():
            in_lobby.clear()
            for b in bot_battles:
                if b["host"] is cheater:
                    self.bot_battle_play(b, tag="cheater_host", duplicate=True, wrong_vts=True)
                else:
                    self.bot_battle_play(b, tag=b["kind"])
            if cheater:
                self.cheater_reports(cheater, rnd, turn)
                if farmer and turn >= 2:
                    self.map_outside_turn(cheater, farmer, rnd, turn)
                self.cheater_capture(cheater, [p for p in self.pilots if p.cur != cheater.cur and p.registered])
                self.forged_bot_results(cheater, rnd, turn)

        def slot2():
            human_slot(2)
            self.voucher_sweep(active, turn)

        # 570: 150 s after the bot slot (a battle groups 120 s), settled before the change (CHANGE_DELAY after the end).
        steps = [(off(150), plan_bots), (off(160), lambda: human_slot(0)), (off(290), slot1), (off(420), bots_and_cheats),
                 (off(570), slot2)]
        # W862: the farm turn is a whole turn; the farmer plays his bot farm beside it (he is in nothing else).
        farm = self.farm(rnd, turn, farmer, start) if farm_turn and farmer else iter(())
        wake = next(farm, None)
        for t, step in steps:
            while wake is not None and wake <= t:
                self.sleep_until(wake)
                wake = next(farm, None)
            self.sleep_until(t)
            step()
        while wake is not None:
            self.sleep_until(wake)
            wake = next(farm, None)

    def plan_bot_battles(self, rnd, turn, fighters, in_war, cheater, maps=(1, 2, 3)):
        out = []
        busy = set()
        for mp in maps:
            hosts = [p for p in fighters if p not in busy and p.profile not in ("farmer",)]
            if mp == maps[-1] and cheater and cheater not in busy:
                host = cheater
            else:
                hosts = [p for p in hosts if p is not cheater]
                if not hosts:
                    break
                host = self.rng.choice(hosts)
            enemies = [s for s in in_war if s != host.cur]
            side1 = self.rng.choice(enemies)
            kind = "bot_only" if (mp == 1 or host is cheater) else "mixed"
            mates, foes = [], []
            if kind == "mixed":
                m = [p for p in fighters if p.cur == host.cur and p not in busy and p is not host and p is not cheater
                     and p.profile != "farmer"]
                f = [p for p in fighters if p.cur == side1 and p not in busy and p is not cheater and p.profile != "farmer"]
                if not m or len(f) < 2:
                    kind = "bot_only"
                else:
                    mates = [self.rng.choice(m)]
                    foes = self.rng.sample(f, 2)
            b = self.bot_battle_plan(rnd, turn, mp, host, mates, foes, side1, kind)
            if b:
                out.append(b)
                busy.update([host] + mates + foes)
                if host is cheater:
                    # Too soon: a result right after the plan.
                    bots, _ = self.bot_lineup(b["plan"], 0, ([host], []))
                    self.bot_result(host, b["plan"], 1, turn, mp, host.cur, side1, bots, "cheat_too_soon")
                    self.cheat("bot_too_soon")
        return out

    def forged_bot_results(self, p, rnd, turn):
        fake = {"id": secrets.randbits(63) | 1, "sides": [(100, []), (100, [])]}
        self.bot_result(p, fake, 1, turn, 1, p.cur, "hsd" if p.cur != "hsd" else "prf", [], "cheat_unknown_plan")
        self.cheat("bot_unknown_plan")

    def farm(self, rnd, turn, farmer, start):
        """Bot farm: bot-only battles one after the other, more than the cap of a turn. A generator: it
        yields the time it wants to go on at, the turn's other steps run meanwhile.

        W862: a result comes at least bot_min_battle_secs (>= 250 s, the window that assigns a bot result
        to its battle) after its plan, and the next plan only after the result (one open plan per host),
        so the battles follow each other: the first plan right after the setup, each result as early as
        the rule allows. The last result must come 25 s before the end of the turn, so that its battle is
        settled before the change (CHANGE_DELAY after the end)."""
        enemy = "prf" if farmer.cur != "prf" else "hsd"
        last = start + self.turn_len - 25
        n = 0
        for i in range(self.a.farm_battles):
            mp = i % 3 + 1
            if now() + self.a.bot_min_secs + 2 > last:
                break
            b = self.bot_battle_plan(rnd, turn, mp, farmer, [], [], enemy, "farm")
            if not b:
                continue
            yield b["planned_at"] + self.a.bot_min_secs + 2
            self.bot_battle_play(b, winner_side=0, tag="farm")
            n += 1
        self.events["farmer_bot_battles"] += n
        log("farmer: %d bot-only battles in turn %d" % (n, turn))

    # ------------------------------------------------------------ the turn change
    def wait_change(self, rnd, turn, end):
        """Snapshot before the change, wait for the next turn's settings row; returns the change time in seconds."""
        self.sleep_until(end + CHANGE_DELAY - 12)
        self.claims_before = {(r[0], r[1], r[2], r[3]): float(r[4]) for r in
                              self.pg.q("SELECT round, player_id, faction, tier, value FROM claim")}
        self.stat_calls_before = self.stat_calls()
        t0 = now()
        while True:
            r, t, _ = self.period()
            if (r, t) != (rnd, turn):
                break
            if now() - t0 > 300 + CHANGE_DELAY:
                raise SetupError("turn change of round %d turn %d did not happen" % (rnd, turn))
            if not self.server.alive():
                raise SetupError("server process ended (see %s)" % self.server.log_path)
            time.sleep(1.0)
        calls = self.stat_calls() - self.stat_calls_before if self.stat_calls_before is not None else None
        steps = self.pg.q("SELECT extract(epoch FROM max(done_at) - min(done_at))::float8, count(*) FROM takt_step "
                          "WHERE round = %s AND turn = %s", rnd, turn)
        return {"round": rnd, "turn": turn, "calls": calls, "steps": int(steps[0][1]),
                "duration": float(steps[0][0] or 0.0), "waited": now() - t0}

    def stat_calls(self):
        try:
            v = self.pg.one("SELECT coalesce(sum(calls), 0) FROM pg_stat_statements")
            return int(v)
        except RuntimeError:
            return None

    # ============================================================ checks
    def checks_after_turn(self, rnd, turn, change):
        self.fails_this_turn = 0
        last = turn == TURNS_PER_ROUND
        # Steps of the change.
        want = ["restock", "turn_awards", "underdog", "supply", "war"]
        if last:
            want += ["carryover", "hall_of_fame", "round_awards", "round_close"]
        if turn in (2, 4) or last:
            want += ["faction_reset"]
        want += ["next_turn"]
        got = [r[0] for r in self.pg.q("SELECT step FROM takt_step WHERE round = %s AND turn = %s", rnd, turn)]
        missing = [s for s in want if s not in got]
        self.check("takt r%dt%d steps" % (rnd, turn), not missing, "missing %s, ran %s" % (missing, got))
        if turn == 1 and rnd >= 2:
            for t, sr in self.pg.q("SELECT type, serial FROM carryover_vt WHERE round = %s AND chosen", rnd):
                self.events["provenance"][(int(t), int(sr))] = "carryover"
        if last:
            # Round prizes go straight into the hangar; *_round_awards are mostly strong Gen 2 / Gen 3.
            for t, sr in self.pg.q("SELECT prize_type, prize_serial FROM carryover WHERE round = %s "
                                   "AND prize_type IS NOT NULL", rnd + 1):
                self.events["provenance"][(int(t), int(sr))] = "prize"
        if rnd >= 2 and turn == 1:
            undecided = self.pg.one("SELECT count(*) FROM carryover WHERE round = %s AND decided IS NULL", rnd)
            self.check("carry-over r%d decided after turn 1" % rnd, undecided == "0", "%s undecided" % undecided)
        self.check_battles(rnd, turn)
        self.check_war(rnd, turn)
        self.check_maps(rnd, turn)
        self.check_purchases(rnd, turn)
        self.check_vouchers(rnd, turn)
        self.check_claims(rnd, turn)
        self.check_awards(rnd, turn)
        self.check_bots(rnd, turn)
        self.check_export(rnd, turn)
        self.turn_metrics(rnd, turn, change)

    def check_battles(self, rnd, turn):
        open_ = self.pg.one("SELECT count(*) FROM battle WHERE round = %s AND turn = %s AND settled_at IS NULL", rnd, turn)
        self.check("battles r%dt%d settled at the change" % (rnd, turn), open_ == "0", "%s open" % open_)
        due = self.pg.one("SELECT count(*) FROM battle WHERE round = %s AND turn = %s AND elo = 'due'", rnd, turn)
        self.check("battles r%dt%d rated" % (rnd, turn), int(due or 0) == 0, "%s with Elo due" % due)
        # W911: each lobby key of the turn is exactly one lobby battle (claim -> report -> battle), none shared.
        # A later report of a pilot (e.g. the cheater's extra reports) carries his newest key; it may not join the
        # lobby battle again (once per kind) and stays alone: such a battle has one pilot and is never scored.
        played = self.events["lobby_keys"].get("r%dt%d" % (rnd, turn), 0)
        row = self.pg.one(
            "WITH b AS (SELECT b.battle_id, b.lobby_key, b.outcome,"
            "  row_number() OVER (PARTITION BY b.lobby_key ORDER BY b.opened_at, b.battle_id) AS nth,"
            "  (SELECT count(DISTINCT g.player_id) FROM gateway_result g WHERE g.battle_id = b.battle_id) AS pilots"
            "  FROM battle b WHERE b.round = %s AND b.turn = %s)"
            " SELECT count(*) FILTER (WHERE nth = 1) || ' ' || count(*) FILTER (WHERE nth > 1) || ' ' ||"
            " count(*) FILTER (WHERE nth > 1 AND (pilots > 1 OR outcome = 'scored')) FROM b", rnd, turn) or "0 0 0"
        lobbies, extra, bad = (int(x) for x in row.split())
        self.check("lobby keys r%dt%d one battle per lobby" % (rnd, turn),
                   lobbies == played and bad == 0 and self.events["lobby_key_refused"] == 0,
                   "%d lobbies, %d keys, %d extra single-pilot battles, %d bad, %d refused"
                   % (played, lobbies, extra, bad, self.events["lobby_key_refused"]))

    def check_maps(self, rnd, turn):
        """Results must name a map of the turn (1..3 with [public] map_base = 1)."""
        rows = self.pg.q("SELECT map, kind, count(*) FROM gateway_result WHERE round = %s AND turn = %s "
                         "AND (map < 1 OR map > 3) GROUP BY 1, 2", rnd, turn)
        prev = (turn - 1) * 3
        tide = self.pg.q("SELECT hsd, prf, rb FROM wartide WHERE round = %s AND map = %s", rnd, prev)
        before = getattr(self, "tide_prev", {}).get((rnd, prev))
        moved = bool(tide and before and [int(x) for x in tide[0]] != before)
        self.check("results r%dt%d only on the maps of the turn" % (rnd, turn), not rows,
                   "accepted %s; war tide of the previous turn's sector %d (map %d of turn %d) %s -> %s%s" % (
                       [(int(m), k, int(c)) for m, k, c in rows], prev, 3, turn - 1, before,
                       [int(x) for x in tide[0]] if tide else None, " (changed after its turn was decided)" if moved else ""))
        self.tide_prev = {(rnd, int(r[0])): [int(r[1]), int(r[2]), int(r[3])]
                          for r in self.pg.q("SELECT map, hsd, prf, rb FROM wartide WHERE round = %s", rnd)}

    def check_war(self, rnd, turn):
        if self.sim is None:
            return
        rows = self.pg.q("SELECT war, week, hsd_won, hsd_possible, prf_won, prf_possible, rb_won, rb_possible, "
                         "hsd_points, prf_points, rb_points, array_to_string(placement, ','), war_won "
                         "FROM meta.turn WHERE round = %s AND turn = %s "
                         "ORDER BY turn_end DESC LIMIT 1", rnd, turn)
        if not rows:
            self.check("war r%dt%d decided" % (rnd, turn), False, "no meta.turn row")
            return
        r = rows[0]
        war = int(r[0])
        won = [int(r[2]), int(r[4]), int(r[6])]
        possible = [int(r[3]), int(r[5]), int(r[7])]
        points = [int(r[8]), int(r[9]), int(r[10])]
        # Recount the sector wins from the war tide (strict leader; RB not before turn 3).
        tides = self.pg.q("SELECT map, hsd, prf, rb FROM wartide WHERE round = %s", rnd)
        mywon, mypts = [0, 0, 0], [0, 0, 0]
        myleaders = []
        for m, h, pf, rb in tides:
            idx = int(m) - 1
            if not ((turn - 1) * 3 <= idx < turn * 3):
                continue
            p = [int(h), int(pf), int(rb)]
            if turn < 3:
                p[2] = None
            for i in range(3):
                if p[i] is not None:
                    mypts[i] += p[i]
            lead = None
            for i in range(3):
                if p[i] is not None and all(p[i] > p[j] for j in range(3) if j != i and p[j] is not None):
                    mywon[i] += 1
                    lead = SIDES[i]
            myleaders.append((idx, lead))
        mypossible = [3, 3, 3 if turn >= 3 else 0]
        # W880 island memory: the stored sectors of the turn are the recount's leaders.
        stored = [(int(a), b or None) for a, b in self.pg.q(
            "SELECT s.sector, s.winner FROM meta.turn_sector s WHERE s.turn_end = (SELECT max(turn_end) FROM meta.turn "
            "WHERE round = %s AND turn = %s) ORDER BY s.sector", rnd, turn)]
        self.check("war r%dt%d island memory (meta.turn_sector)" % (rnd, turn), stored == sorted(myleaders),
                   "server %s, recount %s" % (stored, sorted(myleaders)))
        self.check("war r%dt%d sector wins" % (rnd, turn), mywon == won and mypts == points and mypossible == possible,
                   "server won %s possible %s points %s, recount %s %s %s" % (won, possible, points, mywon,
                                                                            mypossible, mypts))
        # W880: replay with meta_karte_hex_sim.step (fields, k, front, rule b).
        if self.war_state is None or self.war_state[0] != war:
            self.war_state = (war, self.sim.Board(3), None, None)
        _, board, decided, ords = self.war_state
        if not decided and (turn == 1 or ords is None):
            # W880 §8.2: the orders of the round from the board at its start.
            ords = self.sim.orders(board)
        server_rank = (r[11] or "").split(",") if r[11] else []
        ex = self.pg.q("SELECT fields_due, frozen, war_ended FROM meta.turn WHERE round = %s AND turn = %s "
                       "ORDER BY turn_end DESC LIMIT 1", rnd, turn)[0]
        server_k, server_frozen, server_ended = int(ex[0]), ex[1] == "t", ex[2] == "t"
        server_takes = [(self.region_code[a], b or "neu", c) for a, b, c in self.pg.q(
            "SELECT k.region, k.from_side, k.to_side FROM meta.turn_take k JOIN meta.turn t USING (turn_end) "
            "WHERE t.round = %s AND t.turn = %s AND t.turn_end = (SELECT max(turn_end) FROM meta.turn WHERE round = %s "
            "AND turn = %s) ORDER BY k.seq", rnd, turn, rnd, turn)]
        wonmap = dict(zip(SIDES, won))
        ptsmap = dict(zip(SIDES, points))
        if decided:
            alive = [f for f in SIDES if board.total(f) > 0 and possible[SIDES.index(f)] > 0]
            rank = sorted(alive, key=lambda f: (-won[SIDES.index(f)] / 3, -points[SIDES.index(f)], SIDES.index(f)))
            k, log_ = 0, []
            newly = None
        else:
            rank, k, log_ = self.sim.step(board, turn, wonmap, points=ptsmap, ords=ords)
            newly = self.sim.holder(board)
            decided = newly
        ended = decided is not None and turn == TURNS_PER_ROUND
        takes = [(reg, src, att) for reg, src, att in log_]
        ok = server_rank == rank and server_k == k and server_takes == takes
        self.check("war r%dt%d placement, k and fields = meta_karte_hex_sim.step" % (rnd, turn), ok,
                   "server %s k=%d %s, sim %s k=%d %s" % (server_rank, server_k, server_takes, rank, k, takes))
        self.check("war r%dt%d decided / frozen / ended (rule b)" % (rnd, turn),
                   ((r[12] == "t") == (newly is not None)) and server_frozen == (k == 0 and self.war_state[2] is not None)
                   and server_ended == ended,
                   "server decided %s frozen %s ended %s, replay %s %s %s" % (r[12], server_frozen, server_ended, newly,
                                                                       self.war_state[2] is not None, ended))
        db = {self.region_code[a]: ((b or "neu"), [int(h), int(p), int(x), int(n)]) for a, b, h, p, x, n in self.pg.q(
            "SELECT region, owner, hsd, prf, rb, neutral FROM meta.region WHERE war = %s", war)}
        mine = {reg: (board.own[reg], [board.hexes[reg][f] for f in SIDES + ["neu"]]) for reg in board.hexes}
        self.check("war r%dt%d board (fields and owners)" % (rnd, turn), db == mine, "differ: %s" % {
            k2: (db.get(k2), mine.get(k2)) for k2 in mine if db.get(k2) != mine.get(k2)})
        self.war_state = (war, board, decided, ords)
        if newly:
            self.events["wars_decided"] = self.events.get("wars_decided", 0) + 1
            log("war %d decided by %s in round %d turn %d" % (war, newly, rnd, turn))
        if ended:
            self.events["wars_ended"] = self.events.get("wars_ended", 0) + 1
            log("war %d won by %s, ends with round %d" % (war, decided, rnd))
            self.war_state = None
        self.last_war = (war, {s2: board.total(s2) for s2 in SIDES + ["neu"]}, rank, takes)

    HIDDEN_SQL = ("(SELECT xuid FROM public.accounts WHERE banned "
                  "UNION SELECT player_id FROM core.identity WHERE suspended)")

    def leaderboard_problems(self, war_dir):
        """W880 addendum 6: the leaderboard files against the database. Every
        decided turn has its turn file (linked in index.json) whose sums equal
        the leaderboard table and the booked battles; the war leaderboard has
        every pilot of its turn files; the live files show the running turn."""
        problems = []

        def load(rel):
            path = os.path.join(war_dir, rel)
            if not os.path.exists(path):
                problems.append("leaderboard %s missing" % rel)
                return None
            j = json.load(open(path, encoding="utf-8"))
            if j.get("schema") != 2 or j.get("kind") != "leaderboard":
                problems.append("%s is not a leaderboard" % rel)
            return j

        def all_pages(rel):
            rows, j = [], load(rel)
            first = j
            while j is not None:
                rows.extend(j.get("pilots") or [])
                nxt = j.get("next")
                j = load(nxt) if nxt else None
            if first is not None and len(rows) != first.get("pilots_total"):
                problems.append("%s: %d rows, pilots_total %s" % (rel, len(rows), first.get("pilots_total")))
            return first, rows

        idx = json.load(open(os.path.join(war_dir, "index.json"), encoding="utf-8"))
        links = {(r["round"], t["turn"]): t.get("leaderboard") for r in idx.get("rounds") or [] for t in r.get("turns") or []}
        cur = idx.get("current")
        decided = self.pg.q("SELECT round, turn, war, pilots FROM meta.turn ORDER BY turn_end")
        war_sum = [0, 0, 0]
        for rnd, turn, war, stored in decided:
            rnd, turn = int(rnd), int(turn)
            if stored != "t":
                problems.append("round %d turn %d: pilots not stored" % (rnd, turn))
                continue
            rel = links.get((rnd, turn))
            if not rel:
                problems.append("round %d turn %d: no leaderboard link" % (rnd, turn))
                continue
            head, rows = all_pages(rel)
            if head is None:
                continue
            got = [sum(int(r.get(k) or 0) for r in rows) for k in ("points", "kills", "battles")]
            want = self.pg.q(
                "SELECT (SELECT coalesce(sum(stat4), 0) FROM public.leaderboard WHERE round = %s AND turn = %s"
                " AND xuid NOT IN " + self.HIDDEN_SQL + "),"
                " (SELECT coalesce(sum(stat3), 0) FROM public.leaderboard WHERE round = %s AND turn = %s"
                " AND xuid NOT IN " + self.HIDDEN_SQL + "),"
                " (SELECT count(*) FROM public.gateway_result g WHERE g.kind = 'user_points' AND g.applied_at IS NOT NULL"
                " AND g.annulled_at IS NULL AND g.round = %s AND g.turn = %s AND g.player_id NOT IN " + self.HIDDEN_SQL +
                " AND NOT EXISTS (SELECT 1 FROM core.identity i WHERE i.identity_id = g.identity_id AND i.suspended))",
                rnd, turn, rnd, turn, rnd, turn)[0]
            if got != [int(v) for v in want]:
                problems.append("turn file r%dt%d sums %s, database %s" % (rnd, turn, got, want))
            if str(war) == str(cur):
                war_sum = [a + b for a, b in zip(war_sum, got)]
        if cur is not None:
            head, rows = all_pages("%s/leaderboard.json" % cur)
            if head is not None:
                got = [sum(int(r.get(k) or 0) for r in rows) for k in ("points", "kills", "battles")]
                if got != war_sum:
                    problems.append("war %s leaderboard sums %s, turn files %s" % (cur, got, war_sum))
                if head.get("pilot_weeks") != head.get("weeks"):
                    problems.append("war %s: pilot_weeks %s of %s" % (cur, head.get("pilot_weeks"), head.get("weeks")))
                # W880 addendum 7: competition ranks (1, 1, 3) by kill points and
                # kills, overall and per side (side_rank).
                if [r.get("rank") for r in rows] != competition_ranks(rows):
                    problems.append("war %s ranks not the competition ranks of points, kills" % cur)
                for side in ("hsd", "prf", "rb"):
                    mine = [r for r in rows if r.get("side") == side]
                    if [r.get("side_rank") for r in mine] != competition_ranks(mine):
                        problems.append("war %s side_rank of %s not the competition ranks" % (cur, side))
        live = idx.get("live") or {}
        if live.get("turn"):
            j = load(live["turn"])
            if j is not None and not j.get("live"):
                problems.append("live turn file not marked live")
        return problems

    def w880_export_problems(self, w, top):
        """W880 addenda: operation (code word, orders), live stakes and the island memory against the replay
        (meta_karte_hex_sim.orders / stakes) and meta.turn_sector."""
        out = []
        sim = self.sim
        live = w.get("live")
        op = w.get("operation")
        if live and op:
            word = op.get("name")
            if not (isinstance(word, str) and 1 <= len(word) <= 24 and not word.startswith("Operation")):
                out.append("operation name %r is not a code word" % word)
            if live.get("operation") != word:
                out.append("live.operation %r != operation.name %r" % (live.get("operation"), word))
            if self.war_state and self.war_state[0] == w["war"]["number"]:
                _, board, decided, ords = self.war_state
            else:
                board, decided, ords = sim.Board(3), None, None
            if live["turn"] == 1 or ords is None:
                ords = {} if decided else sim.orders(board)
            want = sorted((f, z, t) for f, (z, t) in ords.items())
            got = sorted((o["side"], self.region_code[o["zone"]], o["from_turn"]) for o in op.get("orders", [])
                         if o["kind"] == "attack")
            if not decided and want != got:
                out.append("orders %s != replay %s" % (got, want))
            st = [] if decided else sim.stakes(ords, board, live["turn"])
            got_st = [s2["attacker"] for s2 in live.get("stakes", [])]
            if got_st != st:
                out.append("live.stakes %s != replay %s" % (got_st, st))
            for s2 in live.get("stakes", []):
                if self.region_code[s2["zone"]] != ords[s2["attacker"]][0]:
                    out.append("stake zone %s is not the order of %s" % (s2["zone"], s2["attacker"]))
        if os.path.exists(top):
            j = json.load(open(top, encoding="utf-8"))
            isl = j.get("island") or {}
            rounds = {int(x[0]) for x in self.pg.q("SELECT DISTINCT round FROM meta.turn")}
            rounds.add(int(j["period"]["round"]))
            if isl.get("landings") != len(rounds):
                out.append("island.landings %s != %d operations" % (isl.get("landings"), len(rounds)))
            fought = sum(x["fought"] for x in isl.get("sectors", []))
            n = int(self.pg.q("SELECT count(*) FROM meta.turn_sector")[0][0])
            if fought != n or len(isl.get("sectors", [])) != 24:
                out.append("island fought %d != %d stored sectors" % (fought, n))
            if j["period"].get("operation") != CODE_WORDS[(len(rounds) - 1) % 26]:
                out.append("period.operation %r" % j["period"].get("operation"))
        return out

    def check_purchases(self, rnd, turn):
        rows = self.pg.q(
            "SELECT pc.player_id, pc.faction, pc.class, pc.bought, "
            " (SELECT count(DISTINCT b.battle_id) FROM battle_counted_pilot b WHERE b.player_id = pc.player_id AND b.side = pc.faction "
            "  AND b.round = pc.round AND b.turn = pc.turn) "
            "FROM purchase_count pc WHERE pc.round = %s AND pc.turn = %s", rnd, turn)
        bad = []
        for pid, fac, cls, bought, battles in rows:
            b, n = int(bought), int(battles)
            lim = max(2, (n + 1) // 3) if cls == "gen2_weak" else 3 + n // 2 if cls == "jar_n" else None
            if lim is not None and b > lim:
                bad.append((pid[:8], fac, cls, b, lim))
        self.check("purchase limits r%dt%d" % (rnd, turn), not bad, "over the limit: %s" % bad)
        over = self.pg.q("SELECT g.xuid, g.faction, count(*) FROM garage g JOIN shop s USING (type) "
                         "WHERE s.class = 'gen2_weak' GROUP BY 1, 2 HAVING count(*) > 2")
        caught = [o for o in over if not self.weak_from_elsewhere(o[0], o[1])]
        self.check("weak Gen 2 at most 2 per garage r%dt%d" % (rnd, turn), not caught, "%s" % caught)
        prizes = self.pg.one("SELECT count(*) FROM garage g JOIN shop s USING (type) WHERE s.class = 'prize'")
        prize_rr = self.pg.one("SELECT count(*) FROM carryover WHERE prize_type IS NOT NULL")
        self.check("round prizes only from the round end r%dt%d" % (rnd, turn), int(prizes) <= int(prize_rr),
                   "%s prize VTs in garages, %s handed out" % (prizes, prize_rr))
        new = self.events["honest_refused"][getattr(self, "refused_seen", 0):]
        self.refused_seen = len(self.events["honest_refused"])
        self.check("honest purchases never refused r%dt%d" % (rnd, turn), not new, "%s" % new[:5])

    def weak_from_elsewhere(self, xuid, fac):
        """A weak Gen 2 can also come from a capture, an award or the carry-over."""
        rows = self.pg.q("SELECT g.type, g.serial FROM garage g JOIN shop s USING (type) WHERE s.class = 'gen2_weak' "
                         "AND g.xuid = %s AND g.faction = %s", xuid, fac)
        other = sum(1 for t, s in rows if self.events["provenance"].get((int(t), int(s))) in ("capture", "award", "carryover", "prize"))
        return len(rows) - other <= 2

    def check_vouchers(self, rnd, turn):
        len_s = self.turn_len
        rows = self.pg.q("SELECT voucher_id, tier, faction, state, extract(epoch FROM expires_at - holder_since)::float8, "
                         "extract(epoch FROM (SELECT period FROM settings s WHERE s.round = v.round AND s.turn = v.turn) "
                         " - holder_since)::float8, used_type, cardinality(passed) FROM voucher v WHERE round = %s", rnd)
        bad = []
        for vid, tier, fac, state, valid, to_end, used, passed in rows:
            if valid is None:
                continue
            if float(valid) < 3 / 7 * len_s - 2:
                bad.append(("short", vid, round(float(valid))))
            if used is not None and self.shop[int(used)]["tier"] != tier:
                bad.append(("tier", vid, used, tier))
            if used is not None and self.shop[int(used)]["faction"] not in (fac, "jar"):
                bad.append(("side", vid, used, fac))
        self.check("vouchers r%dt%d validity and use" % (rnd, turn), not bad, "%s" % bad[:6])
        used = int(self.pg.one("SELECT count(*) FROM voucher WHERE state = 'used'"))
        self.check("tier VTs bought = vouchers used r%dt%d" % (rnd, turn), used == self.events["vt_add_tier_granted"],
                   "%d used, %d tier VTs granted by VtAdd" % (used, self.events["vt_add_tier_granted"]))
        # Circulation: every tier VT in a garage came through a voucher, an award, a capture or Time of Death.
        rows = self.pg.q("SELECT g.type, g.serial, g.faction FROM garage g JOIN shop s USING (type) WHERE s.claim_tier IS NOT NULL")
        unknown = [(int(t), int(s), f) for t, s, f in rows
                   if self.events["provenance"].get((int(t), int(s))) not in ("voucher", "award", "capture", "carryover",
                                                                               "prize")]
        tod = int(self.pg.one("SELECT count(*) FROM time_of_death WHERE state = 'returned'"))
        self.check("circulation: tier VTs only by voucher/award/capture/carry-over/round prize r%dt%d" % (rnd, turn),
                   not unknown,
                   "%d without a source (%d Time of Death returns): %s" % (len(unknown), tod, unknown[:5]))
        circ = self.pg.q("SELECT faction, tier, \"limit\", carry, active, underdog, "
                         "(SELECT count(*) FROM voucher v WHERE v.round = c.round AND v.faction = c.faction AND v.tier = c.tier "
                         " AND v.issued_at = c.updated_at) FROM circulation c WHERE round = %s", rnd)
        bad = []
        for fac, tier, limit, carry, active, ud, issued in circ:
            if int(issued) > math.floor(float(limit) + 1 + 1e-9):
                bad.append((fac, tier, limit, issued))
            rate = 0.40 if (fac, tier) == ("rb", "gen2_strong") else 0.25 if tier == "gen2_strong" else 0.16
            if float(limit) > rate * int(active) * 1.2 * UNDERDOG_MAX + 1e-9:
                bad.append(("limit", fac, tier, limit, active))
        self.check("circulation top-ups within the limit r%dt%d" % (rnd, turn), not bad, "%s" % bad)
        self.circ = circ

    def check_claims(self, rnd, turn):
        after = {(r[0], r[1], r[2], r[3]): float(r[4]) for r in
                 self.pg.q("SELECT round, player_id, faction, tier, value FROM claim")}
        inc = {}
        for k, v in after.items():
            d = v - self.claims_before.get(k, 0.0)
            if d > 1e-9:
                key = (k[0], k[1], k[3])
                inc[key] = inc.get(key, 0.0) + d
        bad = [(k[1][:8], k[2], round(v, 3)) for k, v in inc.items() if v > UNDERDOG_MAX + 1e-6]
        self.check("claims r%dt%d at most +1 x underdog per pilot and tier" % (rnd, turn), not bad, "%s" % bad[:5])
        # W852 (user decision 12.12.2026): battles against a bot party count for the claims up to the cap of
        # bot-only battles per host and turn (view battle_counted_pilot), not only scored battles (W865).
        active = {r[0] for r in self.pg.q("SELECT DISTINCT player_id FROM battle_counted_pilot WHERE round = %s AND turn = %s",
                                         rnd, turn)}
        idle = [k[1][:8] for k in inc if k[1] not in active]
        self.check("claims r%dt%d only for pilots with a counted battle" % (rnd, turn), not idle, "%s" % idle[:5])
        farmer = next(p for p in self.pilots if p.profile == "farmer")
        if turn == 4 and farmer.player_id:
            counted = int(self.pg.one("SELECT count(*) FROM battle_counted_pilot WHERE round = %s AND turn = %s AND player_id = %s",
                                      rnd, turn, farmer.player_id))
            got = [k for k in inc if k[1] == farmer.player_id]
            self.check("bot farm r%dt%d: claims only from the battles up to the cap" % (rnd, turn),
                       counted <= self.a.bot_cap and (counted > 0 or not got), "counted %d, claims %s" % (counted, got))

    def check_awards(self, rnd, turn):
        rows = self.pg.q("SELECT category, count(*), max(place) FROM award_place WHERE round = %s AND turn = %s GROUP BY 1",
                         rnd, turn)
        rated = int(self.pg.one("SELECT count(DISTINCT player_id) FROM battle_scored_pilot WHERE round = %s AND turn = %s",
                                rnd, turn))
        bad = [r for r in rows if int(r[2]) > 10]
        self.check("turn awards r%dt%d places within 1..10" % (rnd, turn), not bad, "%s" % bad)
        self.check("turn awards r%dt%d given" % (rnd, turn), rows or rated < 3, "%d rated pilots, no award places" % rated)
        outsiders = self.pg.one("SELECT count(*) FROM award_place a WHERE a.round = %s AND a.turn = %s AND NOT EXISTS "
                                "(SELECT 1 FROM battle_scored_pilot b WHERE b.round = a.round AND b.turn = a.turn "
                                " AND b.player_id = a.player_id)", rnd, turn)
        self.check("turn awards r%dt%d only from scored battles" % (rnd, turn), outsiders == "0", "%s outsiders" % outsiders)
        if turn == TURNS_PER_ROUND:
            ranked = self.pg.one("SELECT count(*) FROM carryover WHERE round = %s AND ranked", rnd + 1)
            total = self.pg.one("SELECT count(*) FROM carryover WHERE round = %s", rnd + 1)
            self.check("round end r%d: carry-over offers" % rnd, int(total) > 0, "%s offers, %s ranked" % (total, ranked))
            self.round_metrics.setdefault(rnd, {})["carryover"] = (int(total), int(ranked))

    def check_bots(self, rnd, turn):
        rows = self.pg.q("SELECT r.host_player_id, count(*) FILTER (WHERE b.ranked), count(*) FILTER (WHERE NOT b.ranked) "
                         "FROM bot_result r JOIN battle b USING (battle_id) WHERE r.round = %s AND r.turn = %s "
                         "AND r.bot_only AND r.status = 'counted' GROUP BY 1", rnd, turn)
        over = [(h[:8], a, b) for h, a, b in rows if int(a) > self.a.bot_cap]
        self.check("bot-only battles r%dt%d: at most %d ranked per host" % (rnd, turn, self.a.bot_cap), not over, "%s" % over)
        farmer = next(p for p in self.pilots if p.profile == "farmer")
        if turn == 4 and farmer.player_id:
            f = [r for r in rows if r[0] == farmer.player_id]
            unranked = int(f[0][2]) if f else 0
            self.check("bot farm r%dt%d: battles above the cap unranked" % (rnd, turn),
                       self.events["farmer_bot_battles"] == 0 or unranked >= 1, "rows %s" % f)
            pts = self.pg.one("SELECT coalesce(sum(g.applied_points[1]), 0) FROM gateway_result g JOIN battle b USING (battle_id) "
                              "WHERE b.round = %s AND b.turn = %s AND NOT b.ranked AND g.kind = 'mission_points'", rnd, turn)
            self.check("bot farm r%dt%d: no war points above the cap" % (rnd, turn), int(pts) == 0, "%s booked" % pts)
        st = self.pg.q("SELECT status, coalesce(note, ''), count(*) FROM bot_result WHERE round = %s AND turn = %s GROUP BY 1, 2",
                       rnd, turn)
        self.bot_status = st
        pend = [s for s in st if s[0] == "pending"]
        self.check("bot results r%dt%d settled" % (rnd, turn), not pend, "%s" % pend)

    def check_export(self, rnd, turn):
        code, out, secs = self.server.export()
        self.export_stats.append(secs)
        if code != 0:
            self.check("export r%dt%d" % (rnd, turn), False, out)
            return
        base = os.path.join(self.a.workdir, "public")
        if self.a.snapshots:
            # W880: the export as it stands after this turn (website preview).
            import shutil
            shutil.copytree(base, os.path.join(self.a.snapshots, "r%dt%d" % (rnd, turn)), dirs_exist_ok=True)
        problems = []
        files = 0
        biggest = 0
        ids = {p.player_id for p in self.pilots if p.player_id}
        for root, _, names in os.walk(base):
            for n in names:
                path = os.path.join(root, n)
                data = open(path, "rb").read()
                files += 1
                biggest = max(biggest, len(data))
                if len(data) > MAX_FILE:
                    problems.append("%s > 256 KiB" % n)
                text = data.decode("utf-8", "replace")
                if "PRIVATE KEY" in text or any(s and s in text for s in self.keys["secrets"]):
                    problems.append("%s contains key material" % n)
                if any(i and i in text for i in ids):
                    problems.append("%s contains a player id" % n)
                if re.search(r'"(elo|rating|xuid|player_id|identity_id|account)"\s*:', text):
                    problems.append("%s has a private field" % n)
                if n.endswith(".json"):
                    try:
                        j = json.loads(text)
                    except ValueError:
                        problems.append("%s is not JSON" % n)
                        continue
                    if n == "index.json" and (j.get("schema") != 2 or j.get("kind") != "war_index"):
                        problems.append("index.json schema")
                    if n == "war.json" and (j.get("schema") != 2 or j.get("kind") != "war"):
                        problems.append("war.json schema")
        top = os.path.join(base, CAMPAIGN_ID + ".json")
        if not os.path.exists(top):
            problems.append("schema 1 file missing")
        else:
            j = json.load(open(top, encoding="utf-8"))
            if j.get("schema") != 1:
                problems.append("schema 1 file has schema %s" % j.get("schema"))
            # W880 addendum 5: the theatre map with the tables, null without them.
            maps = [j.get("theatre")] + [t.get("theatre") for t in j.get("turns") or []]
            if self.a.theatre_tables:
                if not all(isinstance(m, dict) and len(m.get("owners") or []) == 103 for m in maps):
                    problems.append("theatre map missing or not 103 fields")
            elif any(m is not None for m in maps):
                problems.append("theatre map without tables")
        idx = os.path.join(base, CAMPAIGN_ID, "war", "index.json")
        if not os.path.exists(idx):
            problems.append("war/index.json missing")
        else:
            j = json.load(open(idx, encoding="utf-8"))
            cur = j.get("current")
            wp = os.path.join(base, CAMPAIGN_ID, "war", "%s" % cur, "war.json")
            if os.path.exists(wp):
                w = json.load(open(wp, encoding="utf-8"))
                db = {a: b for a, b in self.pg.q("SELECT region, owner FROM meta.region WHERE war = %s", cur)}
                if w.get("owners") != db:
                    problems.append("war %s owners differ from meta.region" % cur)
                dbf = {a: {"hsd": int(h), "prf": int(p), "rb": int(x), "neutral": int(n)} for a, h, p, x, n in self.pg.q(
                    "SELECT region, hsd, prf, rb, neutral FROM meta.region WHERE war = %s", cur)}
                if w.get("fields") != dbf:
                    problems.append("war %s fields differ from meta.region" % cur)
                problems.extend(self.w880_export_problems(w, top))
            else:
                problems.append("war/%s/war.json missing" % cur)
        problems.extend(self.leaderboard_problems(os.path.join(base, CAMPAIGN_ID, "war")))
        if turn == TURNS_PER_ROUND:
            arch = [n for n in os.listdir(os.path.join(base, CAMPAIGN_ID, "war", "rounds"))] if os.path.isdir(
                os.path.join(base, CAMPAIGN_ID, "war", "rounds")) else []
            if not any(n.endswith("round-%d.json" % rnd) for n in arch):
                problems.append("round archive of round %d missing (%s)" % (rnd, arch))
        self.check("export r%dt%d schema 1+2 valid, < 256 KiB, no keys or ids" % (rnd, turn), not problems,
                   "; ".join(problems[:6]))
        self.export_size = (files, biggest)

    # ------------------------------------------------------------ metrics
    def turn_metrics(self, rnd, turn, change):
        m = {"round": rnd, "turn": turn}
        m["purchases"] = dict(self.turn_buys)
        self.turn_buys = {}
        m["vouchers"] = {"%s/%s" % (r[0], r[1]): int(r[2]) for r in self.pg.q(
            "SELECT state, tier, count(*) FROM voucher WHERE round = %s GROUP BY 1, 2", rnd)}
        m["battles"] = {r[0] + ("" if r[1] == "t" else "_unranked") + ("_botonly" if r[2] == "t" else ""): int(r[3])
                        for r in self.pg.q("SELECT outcome, ranked, bot_only, count(*) FROM battle WHERE round = %s AND turn = %s "
                                           "GROUP BY 1, 2, 3", rnd, turn)}
        m["bot_results"] = {"%s%s" % (s, "/" + n if n else ""): int(c) for s, n, c in getattr(self, "bot_status", [])}
        elo = [float(r[0]) for r in self.pg.q("SELECT rating FROM core.rating")]
        m["elo"] = (len(elo), min(elo) if elo else 0, statistics.median(elo) if elo else 0, max(elo) if elo else 0)
        m["war"] = getattr(self, "last_war", None)
        m["change"] = change
        m["circulation"] = [(f, t, round(float(lim), 2), int(i)) for f, t, lim, _, _, _, i in getattr(self, "circ", [])]
        m["export"] = getattr(self, "export_size", None)
        self.metrics.append(m)
        w = m["war"]
        log("r%dt%d: battles %s; purchases %s; Elo n=%d %.0f/%.0f/%.0f; war %s %s; change %s calls in %.1f s" % (
            rnd, turn, m["battles"], m["purchases"], m["elo"][0], m["elo"][1], m["elo"][2], m["elo"][3],
            w[0] if w else "-", {k: v for k, v in (w[1].items() if w else [])}, change["calls"], change["duration"]))

    # ============================================================ final checks
    def final_checks(self):
        ev = self.events
        cheater = next(p for p in self.pilots if p.profile == "cheater")
        farmer = next(p for p in self.pilots if p.profile == "farmer")
        cid = cheater.player_id
        # Gateway refusals of the cheater's results.
        imp = int(self.pg.one("SELECT count(*) FROM audit_log WHERE player_id = %s AND outcome = 'implausible'", cid) or 0)
        want = sum(ev["cheat"].get(k, 0) for k in ("stat_too_high", "points_too_high", "wrong_period", "bad_map"))
        self.check("cheater: absurd results refused (implausible)", imp >= want, "%d implausible audits, %d sent" % (imp, want))
        # W911: every pilot sends the key before his results, so no result may be refused for a missing key.
        nokey = int(self.pg.one("SELECT count(*) FROM audit_log WHERE outcome = 'no_lobby_key'") or 0)
        self.check("lobby keys: no result refused for a missing key", nokey == 0, "%d refused" % nokey)
        lb = self.pg.q("SELECT coalesce(max(stat3), 0), coalesce(sum(stat7), 0) FROM leaderboard WHERE xuid = %s", cid)
        max_kills, missions = int(lb[0][0]), int(lb[0][1])
        self.check("cheater: no absurd stats in the leaderboard", max_kills < 1000, "max kills per row %d" % max_kills)
        self.check("cheater: double reports count once", missions <= cheater.battles,
                   "%d missions booked, %d battles fought" % (missions, cheater.battles))
        sp = self.pg.q("SELECT get_byte(pilot, %s) + 256 * get_byte(pilot, %s) + 65536 * get_byte(pilot, %s) "
                       "+ 16777216::bigint * get_byte(pilot, %s), (SELECT bound FROM sp_account WHERE player_id = %s) "
                       "FROM accounts WHERE xuid = %s", SP_OFFSET, SP_OFFSET + 1, SP_OFFSET + 2, SP_OFFSET + 3, cid, cid)
        if sp:
            stored, bound = int(sp[0][0]), int(sp[0][1] or 0)
            # Every inflated save must end in an sp_over_bound correction (a save during an open battle is
            # checked at its settlement); a missing one means the bound let 900 000 000 through.
            corrected = int(self.pg.one("SELECT count(*) FROM audit_log WHERE action = 'sp_over_bound' "
                                        "AND player_id = %s AND detail LIKE 'reported 900000000 %%'", cid) or 0)
            sent = ev["cheat"].get("sp_inflated", 0)
            unbounded = int(self.pg.one("SELECT count(*) FROM audit_log WHERE action = 'sp_pay_unknown' "
                                        "AND player_id = %s", cid) or 0)
            if self.a.checks_mode in ("enforce", "restart"):
                self.check("cheater: inflated supply points corrected", corrected == sent and stored < 900_000_000,
                           "%d of %d saves with 900 000 000 corrected; %d battles without a pay bound (sp_pay_unknown); "
                           "at the end stored %d, bound %d" % (corrected, sent, unbounded, stored, bound))
            else:
                # W919: save observed (observe): the jump is audited, never corrected; afterwards the
                # account follows the stored value, so the same value again is within it (known limit,
                # FORK.md "Modes per check (W919)").
                enforced = int(self.pg.one("SELECT count(*) FROM audit_log WHERE action = 'sp_over_bound' "
                                           "AND player_id = %s AND outcome = 'enforce'", cid) or 0)
                self.check("cheater: inflated supply points audited, not corrected (save observed)",
                           (sent == 0 or corrected >= 1) and enforced == 0,
                           "%d of %d saves with 900 000 000 audited, %d as enforce; at the end stored %d, bound %d"
                           % (corrected, sent, enforced, stored, bound))
        # Nachtrag 3: no honest pilot is ever corrected or refused by the supply point checks (any mode: the
        # audit row is written in observe as well), so save = "enforce" cannot hit an honest pilot.
        rows = self.pg.q("SELECT action, count(*) FROM audit_log WHERE source = 'server-checks' AND player_id <> %s "
                         "AND (action IN ('sp_over_bound', 'sp_new_pilot', 'sp_new_pilot_garage', 'sp_new_pilot_living', "
                         "'sp_account_missing', 'round_bonus_refused') "
                         "OR (action = 'purchase_refused' AND detail LIKE 'price_not_covered%%')) GROUP BY 1", cid)
        honest_sp = {r[0]: int(r[1]) for r in rows}
        self.check("honest pilots: no supply point correction or refusal", not honest_sp, "%s" % honest_sp)
        self.check("cheater: no strong VT without a voucher", ev["cheat"].get("strong_without_voucher_GRANTED", 0) == 0,
                   "%s" % ev["cheat"])
        self.check("cheater: no round prize bought", ev["cheat"].get("round_prize_GRANTED", 0) == 0, "%s" % ev["cheat"])
        # W959: the cheater takes VTs out of other pilots' hangars (not sortied). The hard capture rule refuses
        # them in every mode but off (observe too) and audits capture_refused_hard (not_sortied, or no_sortie without a battle of his
        # own in the window; once per reason and turn).
        tries = ev["cheat"].get("capture_outside_battle", 0)
        self.check("cheater: no capture outside a battle", ev["cheat"].get("capture_outside_battle_GRANTED", 0) == 0,
                   "%s" % ev["cheat"])
        honest_hard = int(self.pg.one("SELECT count(*) FROM audit_log WHERE action = 'capture_refused_hard' "
                                      "AND player_id <> %s", cid) or 0)
        self.check("honest pilots: no hard capture refusal", honest_hard == 0, "%d rows" % honest_hard)
        hard = int(self.pg.one("SELECT count(*) FROM audit_log WHERE action = 'capture_refused_hard' AND player_id = %s "
                               "AND split_part(detail, ' ', 1) IN ('not_sortied', 'no_sortie') AND outcome = 'enforce'", cid) or 0)
        self.check("cheater: hangar captures audited (capture_refused_hard)", tries == 0 or hard >= 1,
                   "%d attempts, %d capture_refused_hard not_sortied/no_sortie rows" % (tries, hard))
        br = ev["bot_results"]
        for tag in ("cheat_too_soon", "cheat_vts_not_plan", "cheat_duplicate", "cheat_unknown_plan"):
            n_ok = br.get(tag + ":recorded", 0)
            self.check("cheater: bot result %s not counted" % tag[6:], n_ok == 0, "%s" % {k: v for k, v in br.items()
                                                                                       if k.startswith(tag)})
        reasons = {r[0]: int(r[1]) for r in self.pg.q("SELECT detail, count(*) FROM audit_log WHERE action = 'bot_result_refused' "
                                                      "GROUP BY 1")}
        self.check("bot result refusals audited", sum(reasons.values()) >= sum(
            v for k, v in br.items() if k.startswith("cheat_") and k.endswith("not_counted")), "%s" % reasons)
        # Honest bot results.
        honest = {k: v for k, v in br.items() if not k.startswith("cheat")}
        bad = {k: v for k, v in honest.items() if not k.endswith(":recorded")}
        self.check("honest bot results recorded", not bad, "%s" % honest)
        rej = self.pg.q("SELECT status, coalesce(note, ''), count(*) FROM bot_result r WHERE host_player_id <> %s "
                        "AND status NOT IN ('counted') GROUP BY 1, 2", cid)
        self.check("honest bot results counted at the settlement", not rej, "%s" % rej)
        # Elo.
        rows = self.pg.q("SELECT player_id, rating, games FROM core.rating")
        ratings = {r[0]: (float(r[1]), int(r[2])) for r in rows}
        sane = all(800 < v < 2200 and math.isfinite(v) for v, _ in ratings.values())
        self.check("Elo: every rating finite and within 800..2200", sane and ratings,
                   "%s" % sorted(v for v, _ in ratings.values())[:3])
        pairs = [(p.skill, ratings[p.player_id][0]) for p in self.pilots
                 if p.player_id in ratings and ratings[p.player_id][1] >= 8 and p.profile not in ("cheater", "farmer")]
        rho = spearman(pairs) if len(pairs) >= 6 else None
        # Short runs (--start-turn) have too few pilots with 8 rated battles: nothing to compare then.
        self.check("Elo: follows the hidden skill (Spearman > 0.3)", rho is None or rho > 0.3,
                   "rho %s over %d pilots with 8+ battles" % (None if rho is None else round(rho, 2), len(pairs)))
        side_mean = {}
        for s in SIDES:
            v = [ratings[p.player_id][0] for p in self.pilots if p.side == s and p.player_id in ratings]
            side_mean[s] = round(statistics.mean(v)) if v else None
        self.elo_sides = side_mean
        self.check("Elo: the strong side rates highest", side_mean["hsd"] is not None and all(
            side_mean["hsd"] >= (side_mean[s] or 0) for s in SIDES), "%s" % side_mean)
        # War.
        if self.sim is not None:
            # Expected only for a whole season of two rounds or more (W880: HSD takes 1 or 3 fields per turn,
            # 24 to take; the war ends with the round of its decision).
            played = self.played_turns
            self.check("war: at least one war decided", ev.get("wars_decided", 0) >= 1 or played < 2 * TURNS_PER_ROUND,
                       "%d decided" % ev.get("wars_decided", 0))
            self.check("war: every decided war ended with its round", ev.get("wars_ended", 0) >= ev.get("wars_decided", 0)
                       - (1 if self.war_state and self.war_state[2] else 0), "%d decided, %d ended" % (
                           ev.get("wars_decided", 0), ev.get("wars_ended", 0)))
        # Rounds and carry-over.
        if self.a.rounds >= 2:
            self.check("carry-over chosen over the Core API", ev["carry_chosen"] > 0, "%d choices" % ev["carry_chosen"])
        self.check("awards claimed", ev["award_claims"] > 0 and ev["award_claim_failed"] == 0,
                   "%d claimed, %d failed" % (ev["award_claims"], ev["award_claim_failed"]))
        self.check("no protocol or Core API errors", ev["proto_errors"] == 0 and ev["api_errors"] == 0,
                   "%d protocol, %d Core API" % (ev["proto_errors"], ev["api_errors"]))
        errs = self.server_log_errors()
        self.check("server log without errors", not errs, "; ".join(errs[:4]))
        # The farm plays in turn 4 of every round (W880: a run may stop early, --stop-after-war).
        farm_turns = sum(1 for m in self.metrics if m["turn"] == 4)
        want = self.a.bot_cap + 1
        self.check("farmer ran his bot farm", ev["farmer_bot_battles"] >= want * farm_turns or self.a.farm_battles < want,
                   "%d bot-only battles in %d farm turns" % (ev["farmer_bot_battles"], farm_turns))

    def server_log_errors(self):
        try:
            text = open(self.server.log_path, encoding="utf-8", errors="replace").read()
        except OSError:
            return ["no server log"]
        # Log levels 0..3 (emergency .. error) and panics; refusals of the cheater are level 5.
        return [ln.strip()[:200] for ln in text.splitlines() if re.match(r"<[0-3]>", ln) or "panicked" in ln]


def spearman(pairs):
    def ranks(v):
        order = sorted(range(len(v)), key=lambda i: v[i])
        r = [0.0] * len(v)
        for pos, i in enumerate(order):
            r[i] = pos
        return r
    xs, ys = ranks([a for a, _ in pairs]), ranks([b for _, b in pairs])
    mx, my = statistics.mean(xs), statistics.mean(ys)
    num = sum((x - mx) * (y - my) for x, y in zip(xs, ys))
    den = math.sqrt(sum((x - mx) ** 2 for x in xs) * sum((y - my) ** 2 for y in ys))
    return num / den if den else 0.0


def load_sim(path):
    if not path:
        return None
    if not os.path.exists(path):
        raise SetupError("meta_karte_hex_sim.py not found: %s" % path)
    spec = importlib.util.spec_from_file_location("meta_karte_hex_sim", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


# ============================================================ main
def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--binary", default=os.path.join(REPO, "target", "release", "sbcampaign" + (".exe" if os.name == "nt" else "")))
    ap.add_argument("--pg-bin", default=os.environ.get("PG_BIN", "/usr/lib/postgresql/16/bin"),
                    help="directory of initdb, pg_ctl and psql")
    ap.add_argument("--pg-port", type=int, default=55843, help="port of the throw-away cluster (127.0.0.1)")
    ap.add_argument("--db", default="core_test_w843", type=db_name, help="database name, [a-z0-9_]{1,40}")
    ap.add_argument("--base-port", type=int, default=55850, help="original protocol; +1 gateway, +2 Core API (127.0.0.1)")
    ap.add_argument("--rounds", type=int, default=2)
    ap.add_argument("--start-turn", type=int, default=1, help="first turn of round 1 (shorter test runs)")
    ap.add_argument("--turn-minutes", type=int, default=12,
                    help="turn length; 12 fits the bot farm (two bot battles of at least 250 s in one turn)")
    ap.add_argument("--pilots", type=int, default=30, help="20..40 synthetic pilots")
    ap.add_argument("--seed", type=int, default=843)
    ap.add_argument("--bot-min-secs", type=int, default=250,
                    help="[campaign] bot_min_battle_secs (rule 300 s; the server takes at least 250 s, W862)")
    ap.add_argument("--bot-cap", type=int, default=1,
                    help="[campaign] bot_only_battles_per_turn (rule 6; 1 so that the farm passes it in a short turn)")
    ap.add_argument("--farm-battles", type=int, default=2, help="bot-only battles of the farmer in turn 4 (cap + 1)")
    ap.add_argument("--checks-mode", default="enforce", choices=["observe", "enforce", "restart"],
                    help="[server_checks] mode; restart = W919 deploy example (start_sp, save, purchase enforce, "
                         "capture observe)")
    ap.add_argument("--meta-sim", help="path of meta_karte_hex_sim.py (Steelbound orchestra/kampagne/werkzeuge)")
    ap.add_argument("--stop-after-war", action="store_true",
                    help="W880: stop after the round in which a war ended (the next war's first turn included)")
    ap.add_argument("--vt-doc", help="LOC_BOTS_VT_WAFFEN_DATEN.md for real VT values (default: synthetic values)")
    ap.add_argument("--workdir", help="work directory (default: a new temporary directory, deleted at the end)")
    ap.add_argument("--keep", action="store_true", help="keep the work directory and the database")
    ap.add_argument("--pgdata", help="W919: start the stopped cluster of an earlier --keep run instead of a new one "
                    "and play on its existing database --db (e.g. after deploy/server/reset_campaign.sh); "
                    "settings is replaced, nothing is dropped or deleted at the end")
    ap.add_argument("--report", help="write the report (JSON) to this file")
    ap.add_argument("--snapshots", help="W880: copy the public export after every turn to <dir>/r<round>t<turn>")
    ap.add_argument("--theatre-tables", help="W880: data file with the game's theatre tables (tools/theatre_tables.py); "
                    "the export must then carry the theatre map, without it theatre is null")
    a = ap.parse_args()
    if not 20 <= a.pilots <= 40:
        ap.error("--pilots must be 20..40")
    if a.turn_minutes < 10:
        ap.error("--turn-minutes must be at least 10 (server minimum)")

    a.binary = os.path.abspath(a.binary)
    own_workdir = a.workdir is None
    a.workdir = a.workdir or tempfile.mkdtemp(prefix="sbc-timelapse-")
    os.makedirs(a.workdir, exist_ok=True)
    pg = Pg(a.pg_bin, a.workdir, a.pg_port, a.db, a.pgdata)
    server = None
    run = None
    code = 2
    t_start = now()
    try:
        sim = load_sim(a.meta_sim)
        if not os.path.exists(a.binary):
            raise SetupError("server binary not found: %s" % a.binary)
        log("work directory %s" % a.workdir)
        pg.start()
        if pg.reuse:
            if pg.one("SELECT count(*) FROM pg_database WHERE datname = %s", a.db) != "1":
                raise SetupError("--pgdata: database %s not found" % a.db)
            # The run sets its own period (the reset seeds the pre-season row).
            pg.psql(["-c", "DELETE FROM settings"])
        else:
            pg.createdb()
        n = pg.migrate(os.path.join(REPO, "sql"))
        pg.psql(["-c", "CREATE EXTENSION IF NOT EXISTS pg_stat_statements"])
        log("database %s on 127.0.0.1:%d, %d migrations" % (a.db, a.pg_port, n))
        shop = {int(r[0]): {"faction": r[1], "class": r[2], "tier": r[3], "capcom": int(r[4]), "turn": int(r[5])}
                for r in pg.q("SELECT type, faction, class, claim_tier, capcom_cost, turn FROM shop")}
        vt = vt_table_from_doc(a.vt_doc) if a.vt_doc else synthetic_vt_table(shop)
        keys = write_keys(a.workdir)
        cfg = write_config(a, a.workdir, keys, vt)
        pg.psql(["-c", "INSERT INTO settings (round, turn, period) VALUES (1, %d, now() + make_interval(mins => %d))"
                 % (a.start_turn, a.turn_minutes)])
        server = Server(a.binary, cfg, a.workdir)
        # Only the TLS listeners are probed: a bare connect to the original protocol logs a codec error.
        server.start([a.base_port + 1, a.base_port + 2])
        log("server pid %d, gateway 127.0.0.1:%d, Core API 127.0.0.1:%d" % (server.proc.pid, a.base_port + 1, a.base_port + 2))
        net = Net(a, keys)
        run = Run(a, pg, net, server, keys, shop, vt, sim)
        if sim is not None:
            import json as _j
            regions = _j.load(open(os.path.join(REPO, "src", "campaign_core", "meta_hai_shi_dao.json"), encoding="utf-8"))["regions"]
            # The map order is the tool's ORDER (test meta_map_region_order_is_the_tools_order).
            run.region_code = {r["id"]: sim.ORDER[i] for i, r in enumerate(regions)}
        run.build_roster()
        pg.psql(["-c", "SELECT pg_stat_statements_reset()"])
        stop_at = None
        for rnd in range(1, a.rounds + 1):
            if stop_at and (rnd, 1) > stop_at:
                break
            for turn in range(a.start_turn if rnd == 1 else 1, TURNS_PER_ROUND + 1):
                if stop_at and (rnd, turn) > stop_at:
                    break
                run.abs_turn = (rnd - 1) * TURNS_PER_ROUND + turn
                # Wait for the turn's settings row (the service writes it at the change).
                while True:
                    r, t, end = run.period()
                    if (r, t) == (rnd, turn):
                        break
                    if (r, t) > (rnd, turn):
                        raise SetupError("the server is ahead of the run (round %d turn %d)" % (r, t))
                    time.sleep(1)
                start = end - run.turn_len
                run.play_turn(rnd, turn, start)
                change = run.wait_change(rnd, turn, end)
                run.change_stats.append(change)
                run.checks_after_turn(rnd, turn, change)
                run.played_turns += 1
                if a.stop_after_war and stop_at is None and run.events.get("wars_ended", 0) > 0:
                    # W880: the war ended with this round; play the first turn of the next war, then stop.
                    stop_at = (rnd + 1, 1)
                    log("a war ended: the run stops after round %d turn 1" % (rnd + 1))
        run.final_checks()
        code = 0 if all(ok for _, ok, _ in run.results) else 1
    except SetupError as e:
        log("SETUP ERROR: %s" % e)
        code = 2
    except KeyboardInterrupt:
        log("interrupted")
        code = 2
    except Exception:
        traceback.print_exc()
        code = 2
    finally:
        usage = server.usage() if server else None
        if server:
            server.stop()
        if run is not None:
            summary(run, usage, now() - t_start, code, a)
        # Only the own cluster, and only when it was started (H1): pg_ctl start fails when
        # another server holds the port, and that server must never be touched.
        if not a.keep and pg.started:
            try:
                pg.dropdb()
            except Exception:
                pass
        pg.stop()
        if own_workdir and not a.keep:
            shutil.rmtree(a.workdir, ignore_errors=True)
    print("RESULT: %s" % ("GREEN" if code == 0 else "RED" if code == 1 else "ERROR (setup)"))
    return code


def summary(run, usage, secs, code, a):
    print()
    print("=" * 78)
    print("Time lapse: %d round(s), %d-minute turns, %d pilots, %.0f min" % (a.rounds, a.turn_minutes, a.pilots, secs / 60))
    print("Net: %s" % run.net.stats)
    if usage:
        print("Server: %.1f s CPU, peak memory %.0f MiB" % usage)
    ch = [c for c in run.change_stats if c["calls"] is not None]
    if ch:
        print("Turn change: DB statements per change (window end+118 s .. next turn) median %d, max %d; "
              "steps took median %.2f s, max %.2f s" % (
                  statistics.median(c["calls"] for c in ch), max(c["calls"] for c in ch),
                  statistics.median(c["duration"] for c in ch), max(c["duration"] for c in ch)))
    if run.export_stats:
        print("Export: median %.2f s, max %.2f s per run" % (statistics.median(run.export_stats), max(run.export_stats)))
    print("Events: %s" % {k: v for k, v in run.events.items() if k not in ("provenance",)})
    print()
    print("Per turn:")
    for m in run.metrics:
        w = m["war"]
        print("  r%dt%d battles %s | buys %s | vouchers %s | Elo n=%d min %.0f med %.0f max %.0f | war %s %s %s" % (
            m["round"], m["turn"], m["battles"], m["purchases"], m["vouchers"], *m["elo"],
            w[0] if w else "-", w[1] if w else "", w[3] if w else ""))
    print()
    print("Per round:")
    for rnd in sorted({m["round"] for m in run.metrics}):
        ms = [m for m in run.metrics if m["round"] == rnd]
        buys, battles = {}, {}
        for m in ms:
            for k, v in m["purchases"].items():
                buys[k] = buys.get(k, 0) + v
            for k, v in m["battles"].items():
                battles[k] = battles.get(k, 0) + v
        last = ms[-1]
        w = last["war"]
        print("  round %d (%d turns): purchases %s | battles %s | vouchers at the end %s | Elo n=%d min %.0f med %.0f "
              "max %.0f | war %s regions %s | carry-over %s" % (
                  rnd, len(ms), buys, battles, last["vouchers"], *last["elo"], w[0] if w else "-", w[1] if w else "",
                  run.round_metrics.get(rnd, {}).get("carryover")))
    if getattr(run, "elo_sides", None):
        print("  Elo mean per side at the end: %s" % run.elo_sides)
    print()
    fails = [r for r in run.results if not r[1]]
    print("%d checks, %d failed" % (len(run.results), len(fails)))
    for name, ok, detail in run.results:
        if not ok:
            print("  FAIL %s: %s" % (name, detail))
    if a.report:
        with open(a.report, "w", encoding="utf-8") as f:
            json.dump({"code": code, "checks": run.results, "metrics": run.metrics, "events": {
                k: v for k, v in run.events.items() if k != "provenance"}, "changes": run.change_stats,
                "net": run.net.stats, "usage": usage, "elo_sides": getattr(run, "elo_sides", None)}, f, indent=1, default=str)


if __name__ == "__main__":
    sys.exit(main())
