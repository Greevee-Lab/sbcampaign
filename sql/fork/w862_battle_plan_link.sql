-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W862: a battle knows the bot plan of its host (src/campaign_core/battle.rs,
-- assign). The host's own report of a planned battle opens or joins the
-- battle of that plan, and other reports join it only while they fit the
-- plan's humans per side, so a bot result (one per plan) is bound to its
-- battle by the plan, not by map and time window: two lobbies on the same
-- map at the same time stay two battles. NULL = a battle without a plan.
-- No foreign key: plans without a result are deleted after 35 days.

ALTER TABLE battle ADD COLUMN plan_id uuid;
CREATE INDEX battle_plan_link_idx ON battle (plan_id) WHERE plan_id IS NOT NULL;
