-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Base schema of steelcore since the campaign restart with 0.10.0 (W937).
--
-- One file instead of the 28 `once` migrations from before the restart
-- (fork/base_schema.sql ... fork/k22_item_drops.sql, see git history): the
-- restart builds a new database (deploy/server/reset_campaign.sh), so no
-- database ever needs the old steps. The schema is the same as the one the
-- old migrations built, object for object (pg_dump --schema-only compared,
-- W937 report); the data migrations of the old files (backfills, the core
-- split copy, the W880 field and war-sum conversions) are gone because a new
-- database has nothing to convert. Seeded rows: fork/base_0100_data.sql.
--
-- Future changes are new `once` files listed after the base files in
-- fork/migrations.list; never change this file (migrate.sh refuses a
-- changed `once` file).
--
-- Three parts, each in its own schema:
--   public  the campaign: upstream tables of the game protocol and the
--           Steelbound campaign rules. A season reset (fork/season_reset.sql)
--           empties every table here.
--   core    players, identities, names, Core API, internal ratings. Survives
--           a season reset. No foreign key between core and the other
--           schemas: they refer to each other by value (player_id,
--           identity_id, battle_id).
--   meta    the open war across seasons. Untouched by the season reset.

-- ===========================================================================
-- public: upstream tables
-- ===========================================================================
--
-- The upstream repository ships data migration scripts and stored procedures
-- (sql/*.sql) but no CREATE TABLE statements; these tables were derived from
-- the queries in src/ and the column lists of the upstream migration scripts.

CREATE TYPE faction AS ENUM ('none', 'hsd', 'prf', 'rb', 'jar');
CREATE TYPE language AS ENUM ('ja', 'en');

CREATE TABLE accounts (
    xuid       uuid        PRIMARY KEY,
    xname      varchar(16) DEFAULT NULL,
    faction    faction     NOT NULL DEFAULT 'none',
    pilot      bytea       DEFAULT NULL,
    "language" language    DEFAULT NULL,
    banned     boolean     NOT NULL DEFAULT false
);

CREATE TABLE settings (
    round    smallint    NOT NULL,
    turn     smallint    NOT NULL,
    "period" timestamptz NOT NULL,
    PRIMARY KEY (round, turn)
);

-- The VT catalog of the reinforcement shop (rows: fork/base_0100_data.sql).
-- faction: hsd = Hai Shi Dao, prf = Pacific Rim Forces, rb = guerrilla
-- forces, jar = Jaralaccs. turn = first turn of a round in which the VT is
-- sold. A new season starts with full stock (vtstock = vtlimit, NULL =
-- unlimited) and serial numbers from 1.
CREATE TABLE shop (
    "type"      smallint    PRIMARY KEY,
    faction     faction     NOT NULL,
    "cost"      integer     NOT NULL,
    vtstock     smallint    DEFAULT NULL,
    vtlimit     smallint    DEFAULT NULL,
    "serial"    bigint      NOT NULL DEFAULT 1,
    turn        smallint    NOT NULL,
    name        varchar(32) NOT NULL,
    -- K06 (campaign rules only, src/campaign_core/economy.rs): class of the
    -- VT type (prize = Juggernaut, Earth Shaker: only a round prize, never
    -- sold).
    class       text        CHECK (class IN ('gen1', 'gen2_weak', 'gen2_strong', 'gen3', 'prize', 'jar_n', 'jar_claim')),
    -- K06: price in supply points from the game's own VT table
    -- (media/Eng_data/eng_data.eng, field +0xAC, read from the Line of
    -- Contact disc). cost keeps the upstream catalog (QuantX, cost x 100),
    -- which differs for 20 types. The game charges ShopList cost x 100, so
    -- capcom_cost is a multiple of 100.
    capcom_cost integer     CHECK (capcom_cost > 0 AND capcom_cost % 100 = 0 AND capcom_cost / 100 <= 65535),
    -- K08: claim tier of the VT types handed out by voucher: strong Gen 2
    -- and Gen 3; Jaralaccs C and NS-R count as strong Gen 2, Jaralaccs
    -- Macabre as Gen 3. NULL for every other class.
    claim_tier  text        CHECK (claim_tier IN ('gen2_strong', 'gen3')),
    CONSTRAINT shop_claim_tier_of_class
        CHECK ((claim_tier IS NOT NULL) = (class IN ('gen2_strong', 'gen3', 'jar_claim')))
);

CREATE TABLE garage (
    "type"   smallint NOT NULL,
    "serial" bigint   NOT NULL,
    xuid     uuid     NOT NULL,
    faction  faction  NOT NULL,
    sortied  boolean  NOT NULL DEFAULT false,
    PRIMARY KEY ("type", "serial")
);
CREATE INDEX garage_xuid_faction ON garage (xuid, faction);

CREATE TABLE leaderboard (
    xuid    uuid     NOT NULL,
    faction faction  NOT NULL,
    round   smallint NOT NULL,
    turn    smallint NOT NULL,
    "map"   smallint NOT NULL,
    stat1   integer  NOT NULL DEFAULT 0,
    stat2   integer  NOT NULL DEFAULT 0,
    stat3   integer  NOT NULL DEFAULT 0,
    stat4   integer  NOT NULL DEFAULT 0,
    stat5   integer  NOT NULL DEFAULT 0,
    stat6   integer  NOT NULL DEFAULT 0,
    stat7   integer  NOT NULL DEFAULT 0,
    stat8   integer  NOT NULL DEFAULT 0,
    stat9   integer  NOT NULL DEFAULT 0,
    stat10  integer  NOT NULL DEFAULT 0,
    PRIMARY KEY (xuid, faction, round, turn, "map")
);

CREATE TABLE wartide (
    round smallint NOT NULL,
    "map" smallint NOT NULL,
    hsd   integer  NOT NULL DEFAULT 0,
    prf   integer  NOT NULL DEFAULT 0,
    rb    integer  NOT NULL DEFAULT 0,
    PRIMARY KEY (round, "map")
);

CREATE TABLE awards (
    xuid  uuid     NOT NULL,
    round smallint NOT NULL,
    turn  smallint NOT NULL,
    rank1 integer  DEFAULT NULL,
    rank2 integer  DEFAULT NULL,
    rank3 integer  DEFAULT NULL,
    rank4 integer  DEFAULT NULL,
    PRIMARY KEY (xuid, round, turn)
);

CREATE TABLE graveyard (
    id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    xuid  uuid        NOT NULL,
    pilot bytea       DEFAULT NULL,
    tod   timestamptz NOT NULL DEFAULT now()
);

-- ===========================================================================
-- core: players, identities, names, Core API (ADR-0002, FORK.md "Core and
-- campaign")
-- ===========================================================================
--
-- A player owns pilot, garage, awards and leaderboard rows. A player is known
-- by one or more identities, one per provider account, for example
-- (steelbound, <account id>) or (insignia, <XUID>). player_id is the
-- campaign's account UUID (accounts.xuid, by value):
--   * insignia:   the XUID as UUID: lpad(to_hex(xuid), 32, '0')::uuid
--   * steelbound: the same derivation applied to the pseudo-XUID
--                 0x53424C01_<account id> (account id 1 .. 2^32-1)

CREATE SCHEMA core;

CREATE TABLE core.provider (
    provider_id         text        PRIMARY KEY CHECK (provider_id ~ '^[a-z][a-z0-9_]{1,31}$'),
    display_name        text        NOT NULL,
    -- How the player_id of a new identity is derived from its external id.
    player_id_rule      text        NOT NULL CHECK (player_id_rule IN ('xuid', 'pseudo_xuid')),
    -- High 32 bits of the pseudo-XUID range ('pseudo_xuid' providers only).
    pseudo_xuid_prefix  bigint      CHECK (pseudo_xuid_prefix BETWEEN 1 AND 2147483647),
    trust_level         smallint    NOT NULL DEFAULT 0,
    enabled             boolean     NOT NULL DEFAULT false,
    created_at          timestamptz NOT NULL DEFAULT now(),
    CHECK ((player_id_rule = 'pseudo_xuid') = (pseudo_xuid_prefix IS NOT NULL))
);

CREATE TABLE core.player (
    player_id   uuid        PRIMARY KEY,
    created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE core.identity (
    identity_id   uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    provider_id   text        NOT NULL REFERENCES core.provider (provider_id),
    external_id   text        NOT NULL CHECK (external_id ~ '^[0-9a-f]{1,16}$|^[1-9][0-9]{0,9}$'),
    player_id     uuid        NOT NULL REFERENCES core.player (player_id),
    verified_by   text        NOT NULL CHECK (verified_by IN ('backfill', 'first_login', 'ticket', 'link_code', 'admin')),
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_seen_at  timestamptz NOT NULL DEFAULT now(),
    -- Suspended identities may not play (reported by ResolveIdentity).
    suspended     boolean     NOT NULL DEFAULT false,
    UNIQUE (provider_id, external_id)
);
CREATE INDEX identity_player_idx ON core.identity (player_id);

-- Identity changes and Core API writes: who (identity/player, access,
-- provider), what (action, method, outcome), when. Never game input, no
-- request contents. Game writes are audited in public.audit_log.
CREATE TABLE core.audit_log (
    audit_id     bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at           timestamptz NOT NULL DEFAULT now(),
    source       text        NOT NULL,
    action       text        NOT NULL,
    identity_id  uuid        REFERENCES core.identity (identity_id),
    player_id    uuid        REFERENCES core.player (player_id),
    detail       text,
    access_id    text,
    provider_id  text,
    method       text,
    outcome      text
);
CREATE INDEX audit_log_player_idx ON core.audit_log (player_id, at);
CREATE INDEX audit_log_access_idx ON core.audit_log (access_id, at);

-- The player's display name (gamertag): unique across all providers, also
-- by its look-alike skeleton (rules in src/core_api/names.rs).
CREATE TABLE core.display_name (
    player_id   uuid        PRIMARY KEY REFERENCES core.player (player_id),
    name        text        NOT NULL CHECK (char_length(name) BETWEEN 1 AND 15),
    name_key    text        NOT NULL UNIQUE,
    skeleton    text        NOT NULL UNIQUE,
    changed_at  timestamptz NOT NULL DEFAULT now()
);

-- A given-up name stays reserved for its previous owner for a while.
CREATE TABLE core.display_name_reservation (
    player_id   uuid        NOT NULL REFERENCES core.player (player_id),
    name_key    text        NOT NULL,
    skeleton    text        NOT NULL,
    until       timestamptz NOT NULL,
    PRIMARY KEY (player_id, name_key)
);
CREATE INDEX display_name_reservation_skeleton_idx ON core.display_name_reservation (skeleton);

-- Terms no display name may be or (contains = true) contain. Compared on the
-- look-alike skeleton, so "Adm1n" matches "admin". Operators add more rows.
CREATE TABLE core.display_name_blocklist (
    term      text    PRIMARY KEY CHECK (term ~ '^[a-z0-9 ]{2,15}$'),
    contains  boolean NOT NULL DEFAULT true
);

-- Provider accesses of the Core API, mirrored from the configuration at
-- startup (the configuration is the source). Never deleted: audit rows keep
-- referring to them by name.
CREATE TABLE core.api_access (
    access_id     text        PRIMARY KEY CHECK (access_id ~ '^[a-z0-9][a-z0-9_.-]{1,63}$'),
    provider_id   text        REFERENCES core.provider (provider_id),
    cert_sha256   text        NOT NULL CHECK (cert_sha256 ~ '^[0-9a-f]{64}$'),
    scopes        text[]      NOT NULL,
    first_seen_at timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    revoked_at    timestamptz
);

-- Idempotency keys of write calls (kept 24 hours).
CREATE TABLE core.api_idempotency (
    access_id     text        NOT NULL,
    key           text        NOT NULL,
    method        text        NOT NULL,
    request_hash  bytea       NOT NULL,
    response      bytea,
    created_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (access_id, key)
);
CREATE INDEX api_idempotency_created_idx ON core.api_idempotency (created_at);

-- The checked copy of the core split (2026). Empty on a new database; kept
-- so the schema equals the one of the old migrations (W937 report:
-- proposals).
CREATE TABLE core.split_report (
    name   text        PRIMARY KEY,
    rows   bigint      NOT NULL,
    md5    text        NOT NULL,
    at     timestamptz NOT NULL DEFAULT now()
);

-- K15 (W823): internal Elo of the players (campaign concept §12.1). A career
-- over all campaigns of this instance; it feeds the bot strength of a battle
-- (§12.2) and is never public (the public export does not read these
-- tables, a test guards it). Battles are referred to by value (battle_id of
-- the result pairing plus the time of the battle).
CREATE TABLE core.rating (
    player_id         uuid             PRIMARY KEY REFERENCES core.player (player_id),
    rating            double precision NOT NULL CHECK (rating BETWEEN 0 AND 4000),
    -- Rated battles so far.
    games             integer          NOT NULL DEFAULT 0 CHECK (games >= 0),
    -- Battles left with K 40 (10 for a new player, at least 5 again after
    -- 8 weeks without a battle).
    provisional_left  smallint         NOT NULL CHECK (provisional_left BETWEEN 0 AND 10),
    -- Time of the newest rated battle of the player.
    updated_at        timestamptz      NOT NULL
);

CREATE TABLE core.rating_event (
    rating_event_id  bigint           GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    player_id        uuid             NOT NULL REFERENCES core.player (player_id),
    -- The battle: id of the rated battle of the campaign and its time.
    battle_id        bigint           NOT NULL,
    fought_at        timestamptz      NOT NULL,
    -- The bot plan of the battle (public.battle_plan, by value), if any.
    plan_id          uuid,
    side             smallint         NOT NULL CHECK (side IN (0, 1)),
    rating_before    double precision NOT NULL,
    rating_after     double precision NOT NULL,
    -- Expectation of the player's side and its result (1 win, 0 loss, 0.5 draw).
    expected         double precision NOT NULL CHECK (expected BETWEEN 0 AND 1),
    result           double precision NOT NULL CHECK (result IN (0, 0.5, 1)),
    k                smallint         NOT NULL CHECK (k IN (20, 40)),
    created_at       timestamptz      NOT NULL DEFAULT now(),
    UNIQUE (battle_id, fought_at, player_id)
);
CREATE INDEX rating_event_player_idx ON core.rating_event (player_id, fought_at);
CREATE INDEX rating_event_fought_idx ON core.rating_event (fought_at);
CREATE INDEX rating_event_plan_idx ON core.rating_event (plan_id) WHERE plan_id IS NOT NULL;

-- W852: combat value per VT type ("Kampfwert", campaign concept §12.1/§12.3),
-- tracked like Elo from the rated battles (src/campaign_core/vt_combat.rs).
-- One value per VT type and version of the start values for the whole
-- instance, never public. The start values are versioned data in the
-- strength table ([vt_combat] version); the server reads and tracks only the
-- rows of its version, rows of older versions stay as history.
CREATE TABLE core.vt_rating (
    -- Version of the start values this value was tracked from.
    seed_version  text             NOT NULL CHECK (length(seed_version) BETWEEN 1 AND 64),
    vt_type       smallint         NOT NULL CHECK (vt_type BETWEEN 0 AND 31),
    rating        double precision NOT NULL CHECK (rating BETWEEN -3000 AND 3000),
    -- Rated battles with this type since the start values of seed_version.
    games         integer          NOT NULL CHECK (games >= 0),
    updated_at    timestamptz      NOT NULL,
    PRIMARY KEY (seed_version, vt_type)
);

CREATE TABLE core.vt_rating_event (
    vt_rating_event_id  bigint           GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    vt_type             smallint         NOT NULL CHECK (vt_type BETWEEN 0 AND 31),
    seed_version        text             NOT NULL,
    -- The battle, by value like core.rating_event.
    battle_id           bigint           NOT NULL,
    fought_at           timestamptz      NOT NULL,
    rating_before       double precision NOT NULL,
    rating_after        double precision NOT NULL,
    -- Expectation of side 0 of the battle.
    expected            double precision NOT NULL CHECK (expected BETWEEN 0 AND 1),
    created_at          timestamptz      NOT NULL DEFAULT now(),
    UNIQUE (seed_version, battle_id, fought_at, vt_type)
);
CREATE INDEX vt_rating_event_fought_idx ON core.vt_rating_event (fought_at);

-- ===========================================================================
-- public: Steelbound gateway, results, battles
-- ===========================================================================
--
-- Contents of the campaign tables below: numbers and times the campaign
-- stores anyway, random keys. No names, no pilot data, no addresses; never
-- part of the public export unless said so. Players and identities by value
-- (no foreign key into the core).

-- Game writes through a gateway and the annulments (actions 'game_write',
-- 'results_annulled', ...): who, what, when. Never game input.
CREATE TABLE audit_log (
    audit_id     bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at           timestamptz NOT NULL DEFAULT now(),
    source       text        NOT NULL,
    action       text        NOT NULL,
    identity_id  uuid,
    player_id    uuid,
    detail       text,
    access_id    text,
    provider_id  text,
    method       text,
    outcome      text
);
CREATE INDEX audit_log_player_idx ON audit_log (player_id, at);
CREATE INDEX audit_log_access_idx ON audit_log (access_id, at);
-- W835 (review of the extension channel, M1): side_counts reads accepted
-- game writes of the last day / turn.
CREATE INDEX audit_log_game_write_idx ON audit_log (at) WHERE action = 'game_write' AND outcome = 'ok';

-- K01 (W820) battles. The game has no match id: the pilots of one battle
-- report at its end, each console on its own. A battle is every report of
-- the same round, turn, map and lobby key within MATCH_WINDOW (120 s) of the
-- battle's first report, each pilot at most once. The gateway assigns every
-- ledger row to a battle when it arrives; once the window is over the battle
-- is settled (src/campaign_core/battle.rs): paired or not, winner, conflict
-- rule. War points are applied at settlement and only for scored battles
-- (with [server_checks] paired_results; otherwise at once).
CREATE TABLE battle (
    battle_id   bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    round       smallint    NOT NULL,
    turn        smallint    NOT NULL,
    "map"       smallint    NOT NULL,
    -- The first report of the battle; the window runs from here.
    opened_at   timestamptz NOT NULL,
    settled_at  timestamptz,
    -- scored: both sides reported and the result is clear (or resolved by
    -- majority); unpaired: only one side reported; annulled: conflict with a
    -- tie of the reports.
    outcome     text        CHECK (outcome IN ('scored', 'unpaired', 'annulled')),
    -- Winner side of a scored battle; NULL with draw = true, or not scored.
    winner      faction,
    draw        boolean     NOT NULL DEFAULT false,
    -- Short reason code: consistent, majority, tie, one_side, no_result.
    note        text,
    -- W911: the lobby key of every report in the battle (see lobby_key_claim).
    lobby_key   bytea       NOT NULL CHECK (octet_length(lobby_key) = 16),
    -- W829: Elo update of a scored battle (campaign rules). 'due' is set in
    -- the transaction that settles it; battle::rate_due applies every due
    -- battle in time order on the core pool (once per battle by the unique
    -- key of core.rating_event) and then marks it 'done'. 'skipped': cannot
    -- be rated (not exactly two sides with players; an audit row says why).
    -- NULL: not rated (rules off, unpaired or annulled battles).
    elo         text        CHECK (elo IN ('due', 'done', 'skipped')),
    -- K17 (W835): a bot-only battle (no human opponent reported, the bots
    -- were a party) counts only for the fixed war points, the war (sector
    -- wins), the Elo (bot anchors) and the battle count of the purchase
    -- limits; never for ranking points, turn awards, round rank, claims or
    -- underdog activity. Up to [campaign] bot_only_battles_per_turn per host
    -- and turn; above it not even war points or the purchase count
    -- (ranked = false), the Elo still.
    ranked      boolean     NOT NULL DEFAULT true,
    bot_only    boolean     NOT NULL DEFAULT false,
    -- W862: the bot plan of the battle's host. The host's own report of a
    -- planned battle opens or joins the battle of that plan, other reports
    -- join it only while they fit the plan's humans per side, so a bot
    -- result (one per plan) is bound to its battle by the plan. NULL = a
    -- battle without a plan. No foreign key: plans without a result are
    -- deleted after 35 days.
    plan_id     uuid,
    CHECK ((settled_at IS NULL) = (outcome IS NULL))
);
CREATE INDEX battle_open_idx ON battle (round, turn, "map", opened_at) WHERE settled_at IS NULL;
CREATE INDEX battle_elo_due_idx ON battle (opened_at, battle_id) WHERE elo = 'due';
CREATE INDEX battle_plan_link_idx ON battle (plan_id) WHERE plan_id IS NOT NULL;
-- Review W933 N4: the battles of a key (roll_at, settlement, open rolls).
CREATE INDEX battle_lobby_key_idx ON battle (lobby_key);

-- Ledger of reported results. Every result a player reports through a
-- gateway (AddUserPoint -> leaderboard, AddMissionPoint -> wartide) is
-- written here with the identity that reported it. The upstream tables only
-- hold sums, so this ledger is what makes "annul the results of one
-- identity" possible (annul_identity_results in fork/gateway_annul.sql).
CREATE TABLE gateway_result (
    result_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at           timestamptz NOT NULL DEFAULT now(),
    identity_id  uuid        NOT NULL,
    player_id    uuid        NOT NULL,
    kind         text        NOT NULL CHECK (kind IN ('user_points', 'mission_points')),
    round        smallint    NOT NULL,
    turn         smallint    NOT NULL,
    "map"        smallint    NOT NULL,
    faction      faction     NOT NULL,
    points       bigint[]    NOT NULL CHECK (cardinality(points) IN (1, 10)),
    annulled_at  timestamptz,
    battle_id    bigint      REFERENCES battle (battle_id) ON DELETE SET NULL,
    -- When the row was applied to the upstream tables (leaderboard, wartide).
    -- NULL: a war point report waiting for its battle, or not counted.
    applied_at   timestamptz,
    -- The side a pilot fought for (user_points), set at settlement. Equal to
    -- faction except for JAR mercenaries, whose side comes from the pairing.
    side         faction,
    -- W911: the lobby key the pilot claimed for this mission (the result is
    -- refused without one); a battle only takes reports of its own key.
    lobby_key    bytea       NOT NULL CHECK (octet_length(lobby_key) = 16),
    -- K13 (W832): what the result added to the leaderboard (user_points, the
    -- ten stats) or the war tide (mission_points) after the farm brake;
    -- NULL = as reported (applied when it arrived). The annulment takes back
    -- exactly these values.
    applied_points bigint[],
    -- Number of the battle among the pilot's scored battles in its sector and
    -- turn (1-based) when the farm brake was applied.
    farm_n       smallint    CHECK (farm_n >= 1)
);
CREATE INDEX gateway_result_open_idx ON gateway_result (identity_id) WHERE annulled_at IS NULL;
CREATE INDEX gateway_result_battle_idx ON gateway_result (battle_id);
-- W880: the turn job looks for annulled rows on every run: only those are
-- indexed.
CREATE INDEX gateway_result_annulled_turn ON gateway_result (round, turn) WHERE annulled_at IS NOT NULL;
-- Review W933 N4: the reports of a key.
CREATE INDEX gateway_result_lobby_key_idx ON gateway_result (lobby_key, player_id);

-- W531: which VT a pilot took into a battle. The game names the VTs of a
-- sortie in VtSortie (0x1047: u16 count, then count x (u16 type, u32
-- serial)) when the mission starts; the result (AddUserPoint 0x5026) carries
-- no VT. The gateway writes one row per accepted sortie and links it to the
-- pilot's next user_points result. No serials.
CREATE TABLE battle_vt (
    battle_vt_id bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    sortied_at   timestamptz NOT NULL DEFAULT now(),
    identity_id  uuid        NOT NULL,
    player_id    uuid        NOT NULL,
    faction      faction     NOT NULL,
    -- The VT type of the battle: the first VT of the sortie. The game sends
    -- VTs of one type per sortie (the type picked in the sortie menu; more
    -- than one VT = reserve VTs for a respawn), so this is the type for all.
    vt_type      smallint    NOT NULL,
    -- Every VT type of the sortie in the game's order (one entry per VT).
    vt_types     smallint[]  NOT NULL CHECK (cardinality(vt_types) >= 1),
    -- The pilot's result of this battle; NULL until it arrives (or for ever,
    -- when the mission was aborted).
    result_id    bigint      UNIQUE REFERENCES gateway_result (result_id) ON DELETE CASCADE,
    linked_at    timestamptz
);
-- The gateway looks for the newest open sortie of a player.
CREATE INDEX battle_vt_open_idx ON battle_vt (player_id, sortied_at DESC) WHERE result_id IS NULL;

-- W911: lobby keys. The original result reports carry nothing that tells the
-- lobby, so two lobbies on the same map inside the match window would become
-- one battle. A Steelbound host draws a random 16-byte key for every mission
-- and hands it to its members over the lobby's encrypted rule channel; every
-- pilot sends it over his own extension connection (`lobby_key`, bound to
-- the ticket identity) and it lands here. The gateway refuses a result
-- report of a pilot without a claim inside the sortie window (audit
-- 'no_lobby_key'). The key is random, not personal, never exported. Claims
-- older than the sortie window are deleted when the pilot sends a new one.
CREATE TABLE lobby_key_claim (
    claim_id   bigserial   PRIMARY KEY,
    player_id  uuid        NOT NULL,
    lobby_key  bytea       NOT NULL CHECK (octet_length(lobby_key) = 16 AND lobby_key <> '\x00000000000000000000000000000000'::bytea),
    at         timestamptz NOT NULL DEFAULT now(),
    -- W920: one row per pilot and key; a repeat only renews `at`.
    UNIQUE (player_id, lobby_key)
);
CREATE INDEX lobby_key_claim_player_idx ON lobby_key_claim (player_id, at DESC);

-- Scored battles, the interface of the campaign rules:
--   battle_scored / battle_scored_pilot: scored battles with a human on both
--     sides (awards, round rank, claims, underdog, farm brake);
--   battle_counted_pilot: also the bot-only battles up to the cap (battle
--     count of the purchase limits);
--   the Elo reads the battle tables itself.
-- battle_scored_pilot: one row per pilot (the pilot's user_points report);
-- side = the side the pilot fought for (JAR: resolved side, NULL if the
-- pairing could not tell); won = the battle result for that side.
CREATE VIEW battle_scored AS
SELECT b.battle_id, b.round, b.turn, b."map", b.opened_at, b.settled_at, b.winner, b.draw, b.note
FROM battle b
WHERE b.outcome = 'scored' AND b.ranked AND NOT b.bot_only;

CREATE VIEW battle_scored_pilot AS
SELECT b.battle_id, b.round, b.turn, b."map", b.settled_at,
       g.result_id, g.player_id, g.identity_id, g.faction, g.side,
       CASE WHEN b.draw THEN NULL ELSE g.side = b.winner END AS won,
       v.vt_type, g.points
FROM battle b
JOIN gateway_result g ON g.battle_id = b.battle_id AND g.kind = 'user_points' AND g.annulled_at IS NULL
LEFT JOIN battle_vt v ON v.result_id = g.result_id
WHERE b.outcome = 'scored' AND b.ranked AND NOT b.bot_only;

CREATE VIEW battle_counted_pilot AS
SELECT b.battle_id, b.round, b.turn, b."map", b.settled_at, b.bot_only,
       g.result_id, g.player_id, g.identity_id, g.faction, g.side
FROM battle b
JOIN gateway_result g ON g.battle_id = b.battle_id AND g.kind = 'user_points' AND g.annulled_at IS NULL
WHERE b.outcome = 'scored' AND b.ranked;

-- K02 (W820): supply point account, the server's upper bound of a pilot's
-- supply points (Pilot+0x464), see src/campaign_core/checks.rs.
CREATE TABLE sp_account (
    player_id        uuid        PRIMARY KEY,
    -- Upper bound of the pilot's supply points now.
    bound            bigint      NOT NULL,
    -- Last reported value (pilot save) that is not checked yet because a
    -- battle of the pilot was not settled yet; NULL = nothing waiting.
    pending_reported bigint,
    -- Purchases since that save (they are already taken off bound).
    pending_spent    bigint      NOT NULL DEFAULT 0,
    -- Last round whose round-end bonus (SupplyPoint) was credited.
    bonus_round      smallint,
    updated_at       timestamptz NOT NULL DEFAULT now(),
    -- W862: a later save before the settlement replaces pending_reported;
    -- the strongest of the replaced saves stays here and is compared too
    -- (audit sp_over_bound) when the newest one is: the earlier unchecked
    -- save with the highest value after its purchases; NULL = none.
    pending_peak       bigint,
    -- Purchases since that save (they are already taken off bound).
    pending_peak_spent bigint NOT NULL DEFAULT 0,
    -- W919: time of the last VtSortie the gateway saw of the pilot, also one
    -- with VTs the server does not know in his garage (battle_vt keeps only
    -- owned VTs). A save after such a sortie waits for the settlement like
    -- one after a recorded sortie (checks.rs, battle_pending); only the
    -- oldest sortie without a result counts within the window. NULL = none.
    sortie_at          timestamptz
);

-- ===========================================================================
-- public: campaign rules ([campaign] steelbound_rules = true)
-- ===========================================================================

-- K05 (W821): campaign clock Season -> Round -> Turn. A round has 8 turns of
-- 7 days; the turn changes on Monday 06:00 UTC, a round ends on Sunday (with
-- that change) and the next round starts at once. settings (round, turn,
-- period) stays the clock the game reads; these tables add what the game
-- does not know (src/campaign_core/takt.rs).
CREATE TABLE season (
    season_id  integer     GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Number of the season in this campaign, 1, 2, ...
    number     smallint    NOT NULL UNIQUE CHECK (number >= 1),
    started_at timestamptz NOT NULL,
    ended_at   timestamptz,
    status     text        NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'done')),
    CHECK ((status = 'done') = (ended_at IS NOT NULL))
);
-- At most one running season.
CREATE UNIQUE INDEX season_one_running ON season ((true)) WHERE status = 'running';

CREATE TABLE "round" (
    -- The game's round number (settings.round).
    round        smallint    PRIMARY KEY,
    season_id    integer     NOT NULL REFERENCES season (season_id),
    -- Number of the round inside its season, 1 .. 5.
    season_round smallint    NOT NULL CHECK (season_round >= 1),
    starts_at    timestamptz NOT NULL,
    -- End of turn 8 (planned; with a short test turn length the same rule in minutes).
    ends_at      timestamptz NOT NULL,
    status       text        NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'done')),
    UNIQUE (season_id, season_round),
    CHECK (ends_at > starts_at)
);
-- At most one running round.
CREATE UNIQUE INDEX round_one_running ON "round" ((true)) WHERE status = 'running';

-- Journal of the turn change: one row per finished step of the change at the
-- end of (round, turn). A step and its row are written in one transaction, so
-- a restart in the middle of a change skips what is done and repeats nothing.
CREATE TABLE takt_step (
    round   smallint    NOT NULL,
    turn    smallint    NOT NULL,
    step    text        NOT NULL,
    done_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (round, turn, step)
);

-- K07 (W821): purchases per pilot, side, turn and limited class. Written in
-- the same transaction as the garage rows of the purchase.
CREATE TABLE purchase_count (
    player_id uuid     NOT NULL,
    faction   faction  NOT NULL,
    round     smallint NOT NULL,
    turn      smallint NOT NULL,
    class     text     NOT NULL CHECK (class IN ('gen2_weak', 'jar_n')),
    bought    integer  NOT NULL DEFAULT 0 CHECK (bought >= 0),
    PRIMARY KEY (player_id, faction, round, turn, class)
);

-- K13 (W821): underdog factor per side for a turn, from the rated battles of
-- the turn before (written by the turn change). Only HSD, PRF and RB; JAR is
-- always 1 and has no row.
CREATE TABLE underdog (
    round    smallint         NOT NULL,
    turn     smallint         NOT NULL,
    faction  faction          NOT NULL CHECK (faction IN ('hsd', 'prf', 'rb')),
    -- Rated battles of the side in the turn before (pilot battles).
    activity integer          NOT NULL CHECK (activity >= 0),
    factor   double precision NOT NULL CHECK (factor >= 1 AND factor <= 1.2),
    PRIMARY KEY (round, turn, faction)
);

-- K16 (W823): bot plans of campaign battles (campaign concept §2.1, §12.2,
-- §12.3). The host asks when the mission starts (bot_plan_req over the
-- extension channel); the server picks the bot VTs and the bot strength per
-- side and answers with the plan and its id. The plan is a pure function of
-- input and plan id, so the server can recompute every plan
-- (src/campaign_core/bot_plan.rs). The input holds players' Elo: admin data,
-- never exported.
CREATE TABLE battle_plan (
    plan_id         uuid             PRIMARY KEY,
    created_at      timestamptz      NOT NULL DEFAULT now(),
    -- The player whose host asked for the plan.
    host_player_id  uuid,
    round           smallint         NOT NULL,
    turn            smallint         NOT NULL,
    table_version   text             NOT NULL CHECK (char_length(table_version) BETWEEN 1 AND 64),
    -- Predicted win chance of side 0 (the first side of the request).
    win_chance      double precision NOT NULL CHECK (win_chance BETWEEN 0 AND 1),
    -- A side with bots sits at an end of the strength scale (0 or 300).
    at_limit        boolean          NOT NULL,
    input           jsonb            NOT NULL,
    plan            jsonb            NOT NULL,
    -- K17: the plan id on the wire (u64 as bigint): the low 64 bits of the
    -- random (v4) plan_id, never 0, unique. The server always looks a plan up
    -- by wire_id AND host_player_id (the identity of the ticket), so a
    -- guessed id of another host finds nothing.
    wire_id         bigint           CHECK (wire_id <> 0),
    -- K17: hash of the host and the lobby's shape (sides, slots, host's VT;
    -- the other humans are unconfirmed claims and do not count): the same
    -- shape gets the same plan while it is open (no re-rolling of bot VTs).
    request_key     text             CHECK (char_length(request_key) BETWEEN 1 AND 64),
    -- K17: the map of the request (the host's view; 0 = not known).
    "map"           smallint,
    -- K17: at most ONE open plan per host and turn: a request for another
    -- shape supersedes the open one; a superseded plan takes no result (it
    -- comes back if its shape is asked again).
    superseded_at   timestamptz
);
CREATE INDEX battle_plan_created_idx ON battle_plan (created_at);
CREATE UNIQUE INDEX battle_plan_wire_idx ON battle_plan (wire_id) WHERE wire_id IS NOT NULL;
CREATE INDEX battle_plan_request_idx ON battle_plan (host_player_id, round, turn, request_key) WHERE request_key IS NOT NULL;

-- K17 (W835): results of the bots of a campaign battle, one row per plan
-- (every result is taken once). Round, turn, sides and the plan's bot
-- strength are copied from the plan, never from the report. 'pending' until
-- the battle of the host's report is settled (src/campaign_core/battle.rs);
-- then 'counted' (the bots count in that battle: pairing, war points, Elo
-- anchors) or 'rejected' (cross-check with the humans' reports failed; audit
-- row), 'unmatched' when no battle of the host came in time; 'annulled'
-- when the host's results were annulled. Results without a plan are refused
-- at the gateway and never stored.
CREATE TABLE bot_result (
    result_id       bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    plan_id         uuid        NOT NULL UNIQUE REFERENCES battle_plan (plan_id) ON DELETE CASCADE,
    host_player_id  uuid        NOT NULL,
    identity_id     uuid        NOT NULL,
    received_at     timestamptz NOT NULL,
    -- From the plan.
    round           smallint    NOT NULL,
    turn            smallint    NOT NULL,
    "map"           smallint,
    side0           faction     NOT NULL,
    side1           faction     NOT NULL,
    humans0         smallint    NOT NULL,
    humans1         smallint    NOT NULL,
    strength0       smallint,
    strength1       smallint,
    -- From the report: 0 draw (also the time end, code 6), 1 side 0, 2 side 1.
    winner          smallint    NOT NULL CHECK (winner IN (0, 1, 2)),
    -- No human opponent reported (the bots were a party of the pairing).
    bot_only        boolean     NOT NULL DEFAULT false,
    status          text        NOT NULL DEFAULT 'pending'
                                CHECK (status IN ('pending', 'counted', 'rejected', 'unmatched', 'annulled')),
    battle_id       bigint      REFERENCES battle (battle_id) ON DELETE SET NULL,
    -- Short reason code of 'rejected' / 'unmatched'.
    note            text,
    settled_at      timestamptz,
    CHECK ((status = 'pending') = (settled_at IS NULL))
);
CREATE INDEX bot_result_pending_idx ON bot_result (host_player_id, round, turn, received_at) WHERE status = 'pending';
CREATE INDEX bot_result_battle_idx ON bot_result (battle_id);

CREATE TABLE bot_result_bot (
    result_id   bigint   NOT NULL REFERENCES bot_result (result_id) ON DELETE CASCADE,
    idx         smallint NOT NULL,
    side        smallint NOT NULL CHECK (side IN (0, 1)),
    vt_type     smallint NOT NULL,
    kills       smallint NOT NULL CHECK (kills >= 0),
    losses      smallint NOT NULL CHECK (losses >= 0),
    bases       smallint NOT NULL CHECK (bases >= 0),
    -- War points applied for this bot (counted results, after the farm brake).
    war_points  integer,
    PRIMARY KEY (result_id, idx)
);

-- K08/K09 (W830): circulation limit, claims, vouchers, convoys and Time of
-- Death (campaign concept §3.3, §3.4, §8; src/campaign_core/supply.rs).

-- Claim ("Dienstzeit") per pilot, side and tier in a round: +1 per active
-- turn, split by the pilot's rated battles per side, x underdog factor.
-- A purchase with a voucher sets it to 0.
CREATE TABLE claim (
    round      smallint         NOT NULL,
    player_id  uuid             NOT NULL,
    faction    faction          NOT NULL CHECK (faction <> 'none'),
    tier       text             NOT NULL CHECK (tier IN ('gen2_strong', 'gen3')),
    value      double precision NOT NULL DEFAULT 0 CHECK (value >= 0),
    updated_at timestamptz      NOT NULL DEFAULT now(),
    PRIMARY KEY (round, player_id, faction, tier)
);

-- Circulation per side and tier: the fraction carried over between top-ups
-- (econ_sim.py "carry") and the last computed limit (for the launcher).
CREATE TABLE circulation (
    round      smallint         NOT NULL,
    faction    faction          NOT NULL CHECK (faction <> 'none'),
    tier       text             NOT NULL CHECK (tier IN ('gen2_strong', 'gen3')),
    carry      double precision NOT NULL DEFAULT 0 CHECK (carry >= 0 AND carry < 1),
    "limit"    double precision NOT NULL DEFAULT 0 CHECK ("limit" >= 0),
    active     integer          NOT NULL DEFAULT 0 CHECK (active >= 0),
    underdog   double precision NOT NULL DEFAULT 1 CHECK (underdog >= 1 AND underdog <= 1.2),
    updated_at timestamptz      NOT NULL DEFAULT now(),
    PRIMARY KEY (round, faction, tier)
);

-- Voucher (Bezugsschein) for one VT of a tier of a side. Issued by a convoy
-- or a Time of Death return, held by the pilot with the highest claim, valid
-- at least 72 h, moves on after 96 h (scaled with the turn length).
CREATE TABLE voucher (
    voucher_id   bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    round        smallint    NOT NULL,
    turn         smallint    NOT NULL,
    faction      faction     NOT NULL CHECK (faction <> 'none'),
    tier         text        NOT NULL CHECK (tier IN ('gen2_strong', 'gen3')),
    source       text        NOT NULL CHECK (source IN ('convoy', 'time_of_death')),
    issued_at    timestamptz NOT NULL,
    -- Current holder; NULL while nobody can take it.
    holder       uuid,
    holder_since timestamptz,
    expires_at   timestamptz,
    -- Earlier holders who let it expire (it never comes back to them).
    passed       uuid[]      NOT NULL DEFAULT '{}',
    -- open: waiting or held; used: bought with; lapsed: expired with nobody
    -- left to take it; void: round over.
    state        text        NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'used', 'lapsed', 'void')),
    closed_at    timestamptz,
    used_type    smallint,
    CHECK ((holder IS NULL) = (holder_since IS NULL) AND (holder IS NULL) = (expires_at IS NULL)),
    CHECK ((state = 'open') = (closed_at IS NULL)),
    CHECK ((state = 'used') = (used_type IS NOT NULL))
);
-- A pilot holds at most one open voucher per side and tier.
CREATE UNIQUE INDEX voucher_one_per_holder ON voucher (round, faction, tier, holder)
    WHERE state = 'open' AND holder IS NOT NULL;
CREATE INDEX voucher_open ON voucher (round, faction, tier) WHERE state = 'open';

-- Secret start value of the convoy times of a round. The schedule of a turn
-- is derived from it and the turn (deterministic); the turn's seed may be
-- published after the turn, the secret never.
CREATE TABLE convoy_seed (
    round  smallint PRIMARY KEY,
    secret text     NOT NULL CHECK (length(secret) >= 32)
);

-- Convoy schedule of a turn: 2-3 arrivals, rolled at the start of the turn,
-- secret until arrival (never in the public export before arrived_at).
CREATE TABLE convoy (
    round      smallint    NOT NULL,
    turn       smallint    NOT NULL,
    n          smallint    NOT NULL CHECK (n BETWEEN 1 AND 3),
    arrives_at timestamptz NOT NULL,
    arrived_at timestamptz,
    -- Vouchers issued at the arrival (all sides and tiers).
    issued     integer     NOT NULL DEFAULT 0 CHECK (issued >= 0),
    PRIMARY KEY (round, turn, n)
);

-- Time of Death: a destroyed strong Gen 2 / Gen 3 comes back 24 h later at
-- the full hour as a voucher of its side. Cancelled when the VT was captured.
CREATE TABLE time_of_death (
    "type"       smallint    NOT NULL,
    "serial"     bigint      NOT NULL,
    round        smallint    NOT NULL,
    faction      faction     NOT NULL CHECK (faction <> 'none'),
    tier         text        NOT NULL CHECK (tier IN ('gen2_strong', 'gen3')),
    destroyed_at timestamptz NOT NULL,
    due_at       timestamptz NOT NULL CHECK (due_at > destroyed_at),
    state        text        NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'returned', 'captured', 'void')),
    done_at      timestamptz,
    CHECK ((state = 'pending') = (done_at IS NULL)),
    PRIMARY KEY ("type", "serial")
);
CREATE INDEX time_of_death_pending ON time_of_death (due_at) WHERE state = 'pending';

-- K10 (W830): directed trade offers (campaign concept §3.3): only VT for VT,
-- values at most 30 % apart, by offer and acceptance, so the two pilots need
-- not be online at the same time. The hangar (600 per pilot and side, space
-- = the game's VT value +0xA0) needs no table: the values come from the
-- server configuration (src/campaign_core/hangar.rs).
CREATE TABLE trade_offer (
    offer_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    round       smallint    NOT NULL,
    -- The pilot who offers `give` and wants `want` of `to_player`.
    from_player uuid        NOT NULL,
    to_player   uuid        NOT NULL CHECK (to_player <> from_player),
    give_type   smallint    NOT NULL,
    give_serial bigint      NOT NULL,
    want_type   smallint    NOT NULL,
    want_serial bigint      NOT NULL,
    created_at  timestamptz NOT NULL,
    expires_at  timestamptz NOT NULL CHECK (expires_at > created_at),
    state       text        NOT NULL DEFAULT 'open'
                CHECK (state IN ('open', 'accepted', 'declined', 'cancelled', 'expired', 'failed')),
    closed_at   timestamptz,
    -- Why an acceptance failed (VT gone, values, hangar).
    reason      text,
    CHECK ((state = 'open') = (closed_at IS NULL)),
    CHECK ((state = 'failed') = (reason IS NOT NULL))
);
-- One open offer per pair of VTs.
CREATE UNIQUE INDEX trade_offer_one_open ON trade_offer (give_type, give_serial, want_type, want_serial)
    WHERE state = 'open';
CREATE INDEX trade_offer_to ON trade_offer (to_player) WHERE state = 'open';

-- W850: trade market of a side (launcher page "Trade"). A pilot offers one of
-- his VTs on his side and names the VT type he wants for it; any other pilot
-- of the same side may accept by giving a VT of that type. Only VT for VT,
-- values at most 30 % apart, both hangars within 600 afterwards, only in the
-- running turn of the offer's round (src/campaign_core/trade_market.rs).
CREATE TABLE trade_market (
    offer_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Public handle of the offer (random, the only id in an answer).
    handle      uuid        NOT NULL DEFAULT gen_random_uuid() UNIQUE,
    round       smallint    NOT NULL,
    side        faction     NOT NULL CHECK (side <> 'none'),
    from_player uuid        NOT NULL,
    give_type   smallint    NOT NULL,
    give_serial bigint      NOT NULL,
    want_type   smallint    NOT NULL,
    created_at  timestamptz NOT NULL,
    expires_at  timestamptz NOT NULL CHECK (expires_at > created_at),
    state       text        NOT NULL DEFAULT 'open'
                CHECK (state IN ('open', 'accepted', 'cancelled', 'expired', 'failed')),
    closed_at   timestamptz,
    -- Accepted: who took it and with which VT.
    taker       uuid        CHECK (taker IS NULL OR taker <> from_player),
    take_serial bigint,
    -- Why the offer failed (the offered VT gone, values, hangar).
    reason      text,
    CHECK ((state = 'open') = (closed_at IS NULL)),
    CHECK ((state = 'accepted') = (taker IS NOT NULL AND take_serial IS NOT NULL)),
    CHECK ((state = 'failed') = (reason IS NOT NULL))
);
-- One open offer per VT.
CREATE UNIQUE INDEX trade_market_one_open ON trade_market (give_type, give_serial) WHERE state = 'open';
CREATE INDEX trade_market_side ON trade_market (round, side) WHERE state = 'open';
CREATE INDEX trade_market_from ON trade_market (from_player, created_at);

-- W832 (K11, K12, K13 applied): turn awards from scored battles, round rank,
-- carry-over into the next round, JAR underdog bonus (FORK.md "Steelbound
-- awards and carry-over").

-- Supply points the server owes a pilot but cannot pay itself (the game
-- computes and stores supply points in the pilot record): JAR underdog bonus
-- per won battle, carry-over of 10 % of the supply points, winner side bonus.
-- delivered_at stays NULL until a delivery path to the game exists.
CREATE TABLE sp_credit (
    credit_id    bigserial   PRIMARY KEY,
    player_id    uuid        NOT NULL,
    round        smallint    NOT NULL,
    turn         smallint    NOT NULL,
    reason       text        NOT NULL CHECK (reason IN ('jar_underdog', 'carryover_sp', 'winner_side')),
    amount       integer     NOT NULL CHECK (amount > 0),
    -- jar_underdog: the pilot's result of the won battle (once per result).
    result_id    bigint      UNIQUE,
    created_at   timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz,
    CHECK ((reason = 'jar_underdog') = (result_id IS NOT NULL))
);
-- Carry-over credits once per pilot and round.
CREATE UNIQUE INDEX sp_credit_round_once ON sp_credit (player_id, round, reason) WHERE reason <> 'jar_underdog';
CREATE INDEX sp_credit_open ON sp_credit (player_id) WHERE delivered_at IS NULL;

-- Places of the turn awards (category 1 accuracy, 2 kill points, 3 win rate,
-- 4 base captures; the order of awards.rank1..rank4). Kept after the claim
-- (the awards row is deleted then): the round rank reads them.
CREATE TABLE award_place (
    round     smallint         NOT NULL,
    turn      smallint         NOT NULL CHECK (turn >= 1),
    player_id uuid             NOT NULL,
    category  smallint         NOT NULL CHECK (category BETWEEN 1 AND 4),
    place     integer          NOT NULL CHECK (place >= 1),
    score     double precision NOT NULL,
    -- The side the pilot played most in the turn.
    faction   faction          NOT NULL,
    PRIMARY KEY (round, turn, player_id, category)
);

-- Round rank per pilot at the round end. place NULL = no rank (fewer than 3
-- active turns). prize: 'first' (round prize 1 of the side), 'top10' (round
-- prize 2-3), 'top30' (round prize 4-10); prize_type = the VT.
CREATE TABLE round_rank (
    round        smallint NOT NULL,
    player_id    uuid     NOT NULL,
    faction      faction  NOT NULL,
    active_turns smallint NOT NULL CHECK (active_turns >= 0),
    score        integer  NOT NULL,
    kill_points  bigint   NOT NULL,
    place        integer  CHECK (place >= 1),
    prize        text     CHECK (prize IN ('first', 'top10', 'top30')),
    prize_type   smallint,
    PRIMARY KEY (round, player_id)
);

-- K12 carry-over: one row per pilot with at least one active turn in the old
-- round; round = the new round. decided NULL: the pilot can still choose
-- (until the end of turn 1 of the new round), then 'pilot' or 'auto'.
CREATE TABLE carryover (
    round        smallint    NOT NULL,
    player_id    uuid        NOT NULL,
    ranked       boolean     NOT NULL,
    winner_side  boolean     NOT NULL,
    prize_type   smallint,
    prize_serial bigint,
    prize_faction faction,
    decided      text        CHECK (decided IN ('pilot', 'auto')),
    decided_at   timestamptz,
    PRIMARY KEY (round, player_id)
);

-- The pilot's VTs at the end of the old round that may be carried over
-- (Gen 1 and Gen 2); chosen = carried over into the garage of the new round.
CREATE TABLE carryover_vt (
    round      smallint NOT NULL,
    player_id  uuid     NOT NULL,
    faction    faction  NOT NULL,
    "type"     smallint NOT NULL,
    "serial"   bigint   NOT NULL,
    generation smallint NOT NULL CHECK (generation IN (1, 2)),
    -- Hangar value (K10) and Capcom price: the automatic choice takes the best.
    value      integer  NOT NULL DEFAULT 0,
    cost       integer  NOT NULL DEFAULT 0,
    chosen     boolean  NOT NULL DEFAULT false,
    PRIMARY KEY (round, "type", "serial")
);
CREATE INDEX carryover_vt_pilot ON carryover_vt (round, player_id);

-- W923: options of the running campaign that the operator sets on the admin
-- page (src/admin_http/). One row (fork/base_0100_data.sql); a season reset
-- empties it, so a new campaign starts with the defaults.
-- bot_fill: whether the server plans bots for the free places of a campaign
-- battle (bot_plan_req). false = the server answers every plan request with
-- "no bots" (extension channel error 6). Takes effect with the next plan
-- request. Every change writes an audit row (action admin_bot_fill).
CREATE TABLE campaign_option (
    -- Always true: at most one row.
    one        boolean     PRIMARY KEY DEFAULT true CHECK (one),
    bot_fill   boolean     NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- W924 (K22, #269): the original item drops of the campaign, rolled by the
-- server (src/campaign_core/items.rs). The game rolls once per battle after
-- a win (9 of 256) and, on a hit, gives every pilot of the winning side one
-- item from the pool of the current turn (Pilot+0x21C, 30 counters). Under
-- Steelbound the server rolls instead: at the end of his mission a pilot
-- asks over the extension channel with the lobby key of his mission, the
-- server rolls once per pilot and key and, on a hit, draws the pilot's item
-- ('rolled'). At the settlement of the battle with that key the drop is
-- confirmed for a pilot whose side won a scored battle and who reported the
-- win himself; every other drop of the key is refused, and the key never
-- rolls again. Confirmed drops raise the pilot's item account, the upper
-- bound of every item counter; a stored pilot record above it is corrected
-- ([item_drops] mode = "enforce") and audited.

-- One roll per pilot and key (security review W932 M1: a hit belongs to the
-- pilot and his battle, never to a key other pilots could use). Open while
-- the battle of the key is not settled and the roll not expired; a pilot has
-- at most one open roll.
CREATE TABLE item_roll (
    roll_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    player_id  uuid        NOT NULL,
    lobby_key  bytea       NOT NULL CHECK (octet_length(lobby_key) = 16),
    round      smallint    NOT NULL,
    turn       smallint    NOT NULL,
    -- Item tier of the roll: the turn, the last turn of a round 9.
    tier       smallint    NOT NULL,
    hit        boolean     NOT NULL,
    rolled_at  timestamptz NOT NULL,
    -- The battle of the key was settled, or the roll expired / was dropped
    -- (pilot deleted or new): closed, never rolls or drops again.
    closed_at  timestamptz,
    battle_id  bigint      REFERENCES battle (battle_id) ON DELETE SET NULL,
    UNIQUE (player_id, lobby_key)
);
CREATE INDEX item_roll_open_idx ON item_roll (player_id) WHERE closed_at IS NULL;
CREATE INDEX item_roll_key_idx ON item_roll (lobby_key) WHERE closed_at IS NULL;

CREATE TABLE item_drop (
    drop_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Season of the round (NULL without the K05 clock tables' row).
    season_id  integer,
    round      smallint    NOT NULL,
    turn       smallint    NOT NULL,
    tier       smallint    NOT NULL,
    lobby_key  bytea       NOT NULL,
    player_id  uuid        NOT NULL,
    item       smallint    NOT NULL CHECK (item >= 0 AND item < 30),
    -- rolled: drawn, battle not settled yet; confirmed: counted in the
    -- account; refused: the pilot did not win this battle (reason).
    state      text        NOT NULL DEFAULT 'rolled' CHECK (state IN ('rolled', 'confirmed', 'refused')),
    reason     text,
    battle_id  bigint      REFERENCES battle (battle_id) ON DELETE SET NULL,
    rolled_at  timestamptz NOT NULL,
    settled_at timestamptz,
    -- At most one item per pilot and battle (one key per mission).
    UNIQUE (player_id, lobby_key),
    FOREIGN KEY (player_id, lobby_key) REFERENCES item_roll (player_id, lobby_key) ON DELETE CASCADE
);
CREATE INDEX item_drop_key_idx ON item_drop (lobby_key) WHERE state = 'rolled';
CREATE INDEX item_drop_player_idx ON item_drop (player_id, rolled_at DESC);

-- The item account of a pilot: the most he can hold of each item (confirmed
-- drops, minus what his saves showed less of).
CREATE TABLE item_account (
    player_id  uuid        PRIMARY KEY,
    -- 30 counters, 0 .. 99, index = item (Pilot+0x21C + index).
    items      smallint[]  NOT NULL CHECK (cardinality(items) = 30),
    -- A save waits for the settlement of a battle of the pilot.
    pending    boolean     NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- I6 (K10): items handed over in the game's trade (ITEM TRADE, trade object
-- kind 2: the giver's counter -n, the receiver's +n; both records arrive
-- together in TradeUserInfo). Only a conserved hand-over between two pilots
-- of the same side moves on the item accounts, and only what the giver's
-- account covers. An item the giver holds from a drop of a battle not
-- settled yet waits ('pending') and moves when that drop is confirmed;
-- a refused drop refuses it ('refused'). One row per item and trade.
CREATE TABLE item_trade (
    trade_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    giver_id    uuid        NOT NULL,
    receiver_id uuid        NOT NULL CHECK (receiver_id <> giver_id),
    item        smallint    NOT NULL CHECK (item >= 0 AND item < 30),
    amount      smallint    NOT NULL CHECK (amount > 0 AND amount <= 99),
    -- applied: moved on the accounts; pending: waits for the giver's drop;
    -- refused: not moved (reason).
    state       text        NOT NULL CHECK (state IN ('applied', 'pending', 'refused')),
    reason      text,
    traded_at   timestamptz NOT NULL,
    settled_at  timestamptz
);
CREATE INDEX item_trade_giver_idx ON item_trade (giver_id) WHERE state = 'pending';
CREATE INDEX item_trade_receiver_idx ON item_trade (receiver_id) WHERE state = 'pending';

-- S1 (security review W932, PO 18.12.2026): the last real side of a pilot and
-- his last change between two real sides. Items stay with the pilot over a
-- side change (like the game), but he can neither give nor receive items in
-- a trade until the end of the turn after the change.
CREATE TABLE item_side (
    player_id     uuid        PRIMARY KEY,
    -- Faction as the game numbers it (1 HSD, 2 PRF, 3 RB, 4 JAR).
    faction       smallint    NOT NULL,
    changed_round smallint,
    changed_turn  smallint,
    changed_at    timestamptz
);

-- ===========================================================================
-- meta: the open war (W822, W880; KRIEG_UND_KAMPAGNE.md)
-- ===========================================================================
--
-- A war runs until one side holds every field, which can take more than a
-- year, so it lives in a schema of its own that the season reset leaves
-- alone. Turns are identified by their end (settings."period"), which only
-- grows; `season` counts the campaign seasons as the war sees them (a new
-- one whenever the round counter starts over). The rules live in the server
-- (src/campaign_core/meta_map.rs, meta_store.rs); the board is data
-- (meta_hai_shi_dao.json, meta_board.json). Every region (a zone of the
-- board) has 3 fields; its owner is the side with the most fields. When one
-- side holds every field the war is decided (rule b); the board freezes and
-- the war ends with the end of the round. Glory only: nothing here feeds
-- money, VTs or prices.
--
-- Left from the region model of the wars before W880 (the server writes
-- the defaults only): meta.war.model 'regions', the meta.turn.change_*
-- columns and meta.war_pilot_legacy (W937 report: proposals).

CREATE SCHEMA meta;

CREATE TABLE meta.war (
    war          integer     PRIMARY KEY CHECK (war > 0),
    map          text        NOT NULL DEFAULT 'hai-shi-dao',
    started_at   timestamptz NOT NULL DEFAULT now(),
    -- End of the turn that ended the war, and the side that won it.
    ended_at     timestamptz,
    winner       text        CHECK (winner IN ('hsd', 'prf', 'rb')),
    model        text        NOT NULL DEFAULT 'fields' CHECK (model IN ('regions', 'fields')),
    -- Rule b: the side that holds every field and the turn that decided it.
    decided_side     text    CHECK (decided_side IN ('hsd', 'prf', 'rb')),
    decided_turn_end timestamptz,
    decided_week     integer,
    decided_season   smallint,
    decided_round    smallint,
    decided_turn     smallint,
    CHECK ((ended_at IS NULL) = (winner IS NULL)),
    CONSTRAINT war_decided_complete CHECK (
        (decided_side IS NULL) = (decided_turn_end IS NULL)
        AND (decided_side IS NULL) = (decided_week IS NULL)
        AND (decided_side IS NULL) = (decided_season IS NULL)
        AND (decided_side IS NULL) = (decided_round IS NULL)
        AND (decided_side IS NULL) = (decided_turn IS NULL))
);

-- Ownership and fields now. since_turn_end = end of the turn after which the
-- owner holds the region (NULL = since the start of the war).
CREATE TABLE meta.region (
    war            integer     NOT NULL REFERENCES meta.war (war) ON DELETE CASCADE,
    region         text        NOT NULL,
    owner          text        CHECK (owner IN ('hsd', 'prf', 'rb')),
    since_turn_end timestamptz,
    hsd            smallint    NOT NULL,
    prf            smallint    NOT NULL,
    rb             smallint    NOT NULL,
    neutral        smallint    NOT NULL,
    PRIMARY KEY (war, region),
    CONSTRAINT region_fields CHECK (
        hsd >= 0 AND prf >= 0 AND rb >= 0 AND neutral >= 0 AND hsd + prf + rb + neutral = 3)
);

-- One decided turn: quotas (won / possible sectors), war points, placement of
-- the compared sides.
CREATE TABLE meta.turn (
    turn_end       timestamptz PRIMARY KEY,
    war            integer     NOT NULL REFERENCES meta.war (war) ON DELETE CASCADE,
    -- Turn of the war, 1, 2, ... ("week").
    week           integer     NOT NULL CHECK (week > 0),
    season         smallint    NOT NULL CHECK (season > 0),
    round          smallint    NOT NULL CHECK (round > 0),
    turn           smallint    NOT NULL CHECK (turn BETWEEN 1 AND 8),
    hsd_won        smallint    NOT NULL,
    hsd_possible   smallint    NOT NULL,
    prf_won        smallint    NOT NULL,
    prf_possible   smallint    NOT NULL,
    rb_won         smallint    NOT NULL,
    rb_possible    smallint    NOT NULL,
    hsd_points     bigint      NOT NULL,
    prf_points     bigint      NOT NULL,
    rb_points      bigint      NOT NULL,
    -- Compared sides, first to last (empty when no side was compared).
    placement      text[]      NOT NULL,
    change_region  text,
    change_from    text        CHECK (change_from IN ('hsd', 'prf', 'rb')),
    change_to      text        CHECK (change_to IN ('hsd', 'prf', 'rb')),
    change_hq      boolean     NOT NULL DEFAULT false,
    -- A side holds everything after this turn (the war was decided by it).
    war_won        boolean     NOT NULL DEFAULT false,
    battles        integer     NOT NULL DEFAULT 0,
    decided_at     timestamptz NOT NULL DEFAULT now(),
    -- Fields place 1 takes (k), the turns between decision and end (frozen)
    -- and the turn with which the war ended.
    fields_due     smallint    NOT NULL DEFAULT 0 CHECK (fields_due BETWEEN 0 AND 3),
    frozen         boolean     NOT NULL DEFAULT false,
    war_ended      boolean     NOT NULL DEFAULT false,
    -- The turn's sectors are stored (meta.turn_sector).
    sectors        boolean     NOT NULL DEFAULT false,
    -- The turn's pilots are stored (meta.turn_pilot), their revision (a turn
    -- computed again after an annulment), and computed once more after the
    -- turn grace (leaderboard::finalize).
    pilots         boolean     NOT NULL DEFAULT false,
    pilots_rev     integer     NOT NULL DEFAULT 0,
    finalized      boolean     NOT NULL DEFAULT false,
    UNIQUE (war, week),
    UNIQUE (season, round, turn),
    CHECK ((change_region IS NULL) = (change_to IS NULL)),
    CONSTRAINT turn_check2 CHECK (NOT change_hq OR change_from IS NOT NULL),
    CONSTRAINT turn_change_complete CHECK (
        change_region IS NOT NULL OR (change_from IS NULL AND NOT change_hq))
);

-- The fields that changed hands in a turn, in order.
CREATE TABLE meta.turn_take (
    turn_end   timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    -- Order of the fields within the turn, 1, 2, 3.
    seq        smallint    NOT NULL CHECK (seq BETWEEN 1 AND 3),
    region     text        NOT NULL,
    from_side  text        CHECK (from_side IN ('hsd', 'prf', 'rb')),
    to_side    text        NOT NULL CHECK (to_side IN ('hsd', 'prf', 'rb')),
    PRIMARY KEY (turn_end, seq),
    CHECK (from_side IS DISTINCT FROM to_side)
);

-- Island memory (KRIEG_UND_KAMPAGNE.md 8.5): the winner of every played
-- sector of a decided turn (sector index of the round 0..23, strict leader
-- from wartide as the turn's score; NULL: no strict leader). Orders and
-- stakes (8.2/8.3) are not stored: they follow from the board at the start
-- of a round.
CREATE TABLE meta.turn_sector (
    turn_end   timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    sector     smallint    NOT NULL CHECK (sector BETWEEN 0 AND 23),
    winner     text        CHECK (winner IN ('hsd', 'prf', 'rb')),
    PRIMARY KEY (turn_end, sector)
);

-- W880 addendum 6: leaderboard of every decided turn, the source of the
-- turn, round and war leaderboards of the export. One row per pilot and
-- decided turn, written with the turn (leaderboard::record) from the
-- verified results only: public.leaderboard (the ten sums), the booked war
-- points of the pilot's mission reports, the booked battles, their wins in
-- order (win streak as best / leading / trailing run, so turns combine
-- exactly) and the VTs of those battles. Hidden players are stored and left
-- out by the export.
CREATE TABLE meta.turn_pilot (
    turn_end     timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    player       uuid        NOT NULL,
    side         text        CHECK (side IN ('hsd', 'prf', 'rb')),
    -- stat1..stat10 of public.leaderboard (hits, shots, kills, kill points,
    -- deaths, mission victories, missions, base captures, captures, tip-overs).
    stats        bigint[]    NOT NULL CHECK (cardinality(stats) = 10),
    war_points   bigint      NOT NULL DEFAULT 0,
    battles      integer     NOT NULL DEFAULT 0 CHECK (battles >= 0),
    streak_best  integer     NOT NULL DEFAULT 0 CHECK (streak_best >= 0),
    streak_head  integer     NOT NULL DEFAULT 0 CHECK (streak_head >= 0),
    streak_tail  integer     NOT NULL DEFAULT 0 CHECK (streak_tail >= 0),
    -- Addendum 8: the pilot's war share of the turn (the leaderboard rows of
    -- the three sides: stat4, stat3, stat5, stat6, stat7); meta.war_pilot is
    -- the sum of these over the war's turns.
    war_side     text        CHECK (war_side IN ('hsd', 'prf', 'rb')),
    war_sums     bigint[]    NOT NULL DEFAULT '{0,0,0,0,0}' CHECK (cardinality(war_sums) = 5),
    PRIMARY KEY (turn_end, player),
    CHECK (streak_best <= battles AND streak_head <= streak_best AND streak_tail <= streak_best)
);

CREATE TABLE meta.turn_pilot_vt (
    turn_end     timestamptz NOT NULL,
    player       uuid        NOT NULL,
    vt_type      smallint    NOT NULL,
    battles      integer     NOT NULL CHECK (battles > 0),
    PRIMARY KEY (turn_end, player, vt_type),
    FOREIGN KEY (turn_end, player) REFERENCES meta.turn_pilot (turn_end, player) ON DELETE CASCADE
);

-- Addendum 7: the annulled ledger rows already reflected in a decided turn.
-- The turn change claims the annulled rows of its turn before it reads the
-- results; a row annulled later is claimed by the turn job
-- (leaderboard::refresh_annulled), which computes the turn's pilots again.
CREATE TABLE meta.turn_annulled (
    turn_end   timestamptz NOT NULL REFERENCES meta.turn (turn_end) ON DELETE CASCADE,
    result_id  bigint      NOT NULL,
    PRIMARY KEY (turn_end, result_id)
);

-- Pilot sums of a war: the war shares of its stored turns
-- (meta.turn_pilot.war_side / war_sums), set by leaderboard::war_sums.
-- side = the side of the pilot's latest turn. Names are read from the core
-- when exporting.
CREATE TABLE meta.war_pilot (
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

-- The legacy base of the war sums before addendum 8 (always empty since the
-- restart; see the note above).
CREATE TABLE meta.war_pilot_legacy (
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

-- VTs driven in a war per side (battle_vt of its decided turns).
CREATE TABLE meta.war_vt (
    war      integer  NOT NULL REFERENCES meta.war (war) ON DELETE CASCADE,
    side     text     NOT NULL CHECK (side IN ('hsd', 'prf', 'rb')),
    vt_type  smallint NOT NULL,
    battles  bigint   NOT NULL DEFAULT 0,
    PRIMARY KEY (war, side, vt_type)
);

-- Addendum 7: per written file below war/ of the public export (path
-- relative to war/) the players it contains and the decided turns it covers
-- with their revision (meta.turn.pilots_rev) when it was written. The export
-- writes a file again when one of its players is hidden now or one of its
-- turns was computed again since (docs/SCHEMA2.md "Rewritten files"). It is
-- the only table the export writes.
CREATE TABLE meta.public_file (
    path        text        PRIMARY KEY CHECK (path <> '' AND length(path) <= 200),
    players     uuid[]      NOT NULL,
    turns       timestamptz[] NOT NULL,
    revs        integer[]   NOT NULL CHECK (cardinality(revs) = cardinality(turns)),
    written_at  timestamptz NOT NULL
);
