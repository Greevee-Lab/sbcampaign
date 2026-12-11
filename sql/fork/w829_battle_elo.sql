-- SPDX-License-Identifier: AGPL-3.0-only
--
-- W829 (integration of W820 and W823): Elo update of scored battles.
--
-- With [campaign] steelbound_rules a scored battle is marked 'due' in the
-- transaction that settles it (campaign_core/battle.rs). The internal Elo
-- lives in the core (core.rating, k15_rating.sql) and is written on the core
-- pool, so it cannot share that transaction: battle::rate_due applies every
-- due battle in time order (rating::apply_rated_battles, once per battle by
-- the unique key of core.rating_event) and then marks it 'done'. A crash
-- between the two only repeats a battle that is already rated, which changes
-- nothing. 'skipped': the battle cannot be rated (not exactly two sides with
-- players); an audit row says why. NULL: not rated (steelbound_rules off,
-- unpaired or annulled battles, battles before this release).
--
-- Campaign data: a season reset empties battle with every campaign table.

ALTER TABLE battle ADD COLUMN elo text CHECK (elo IN ('due', 'done', 'skipped'));

CREATE INDEX battle_elo_due_idx ON battle (opened_at, battle_id) WHERE elo = 'due';
