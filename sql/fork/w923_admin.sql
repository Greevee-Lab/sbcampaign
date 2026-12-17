-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W923: options of the running campaign that the operator sets on the admin
-- page (src/admin_http/). One row. Lives in the campaign part (schema public):
-- a season reset empties it, so a new campaign starts with the defaults.
--
-- bot_fill: whether the server plans bots for the free places of a campaign
-- battle (bot_plan_req, src/campaign_core/bot_plan.rs). true = the behaviour
-- before W923. false = the server answers every plan request with "no bots"
-- (extension channel error 6) and the host starts the battle without bots.
-- Takes effect with the next plan request; battles already planned keep
-- their plan. Every change writes an audit row (action admin_bot_fill).
--
-- Idempotent (IF NOT EXISTS, ON CONFLICT DO NOTHING).

CREATE TABLE IF NOT EXISTS campaign_option (
    -- Always true: at most one row.
    one        boolean     PRIMARY KEY DEFAULT true CHECK (one),
    bot_fill   boolean     NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO campaign_option (one) VALUES (true) ON CONFLICT (one) DO NOTHING;
