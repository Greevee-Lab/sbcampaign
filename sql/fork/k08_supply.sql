-- SPDX-License-Identifier: AGPL-3.0-only
--
-- K08/K09 (W830): circulation limit, claims, vouchers, convoys and Time of
-- Death of the campaign rules (KONZEPT_KAMPAGNE.md §3.3, §3.4, §8).
--
-- Only used with [campaign] steelbound_rules = true (src/campaign_core/supply.rs).
-- A season reset (fork/season_reset.sql) empties these tables with the campaign.

-- Claim tier of the VT types handed out by voucher: strong Gen 2 and Gen 3,
-- Jaralaccs C and NS-R count as strong Gen 2, Jaralaccs Macabre as Gen 3
-- (faction_sim.py: JAR T2b = C/NS-R, T3 = Macabre). NULL for every other class.
ALTER TABLE shop ADD COLUMN claim_tier text CHECK (claim_tier IN ('gen2_strong', 'gen3'));
UPDATE shop SET claim_tier = CASE
    WHEN class = 'gen2_strong' THEN 'gen2_strong'
    WHEN class = 'gen3' THEN 'gen3'
    WHEN class = 'jar_claim' AND "type" = 28 THEN 'gen3'   -- Jaralaccs Macabre
    WHEN class = 'jar_claim' THEN 'gen2_strong'            -- Jaralaccs C, NS-R
END;
ALTER TABLE shop ADD CONSTRAINT shop_claim_tier_of_class
    CHECK ((claim_tier IS NOT NULL) = (class IN ('gen2_strong', 'gen3', 'jar_claim')));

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
