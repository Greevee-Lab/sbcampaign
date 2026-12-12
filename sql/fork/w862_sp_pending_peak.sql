-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W862: supply point account (sp_account, W820) keeps an earlier unchecked
-- save. A pilot save during an open battle waits for the settlement
-- (pending_reported). A later save before the settlement used to replace it,
-- so a save with absurd supply points followed by a normal one was never
-- compared with the bound (src/campaign_core/checks.rs, check_save). Now the
-- strongest of the replaced saves stays here and is compared too
-- (audit sp_over_bound) when the newest one is.

ALTER TABLE sp_account
    -- The earlier unchecked save with the highest value after its purchases
    -- (reported - purchases since it); NULL = none.
    ADD COLUMN pending_peak       bigint,
    -- Purchases since that save (they are already taken off bound).
    ADD COLUMN pending_peak_spent bigint NOT NULL DEFAULT 0;
