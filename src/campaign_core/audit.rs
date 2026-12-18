// SPDX-License-Identifier: AGPL-3.0-only
//! Audit rows (W937: one writer instead of a copy per module). The row goes
//! to `audit_log` in the schema of the connection: the game audit
//! (`public.audit_log`) on the campaign pool, the core audit
//! (`core.audit_log`) on the core pool (identities).
//!
//! Not here: Core API writes with access and method (`profile.rs`), the game
//! writes of the gateway with provider and method (`gateway.rs`) and the
//! deduplicated rows of the server checks (`checks::audit_once`).

use sqlx::PgConnection;
use uuid::Uuid;

/// Source of the rows of the server checks (supply points, purchases,
/// captures, results, battles, war points).
pub(super) const SERVER_CHECKS: &str = "server-checks";

/// One audit row; identity, player and outcome are set by name, so the two
/// ids cannot be swapped.
#[must_use = "an audit row is written only by `write`"]
pub(super) struct Audit<'a> {
    source: &'a str,
    action: &'a str,
    identity: Option<Uuid>,
    player: Option<Uuid>,
    detail: String,
    outcome: Option<&'a str>,
}

impl<'a> Audit<'a> {
    pub(super) fn new(source: &'a str, action: &'a str, detail: String) -> Self {
        Self { source, action, identity: None, player: None, detail, outcome: None }
    }

    pub(super) fn identity(mut self, identity: Uuid) -> Self {
        self.identity = Some(identity);
        self
    }

    pub(super) fn player(mut self, player: Uuid) -> Self {
        self.player = Some(player);
        self
    }

    pub(super) fn outcome(mut self, outcome: &'a str) -> Self {
        self.outcome = Some(outcome);
        self
    }

    pub(super) async fn write(self, c: &mut PgConnection) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO audit_log (source, action, identity_id, player_id, detail, outcome) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(self.source)
        .bind(self.action)
        .bind(self.identity)
        .bind(self.player)
        .bind(self.detail)
        .bind(self.outcome)
        .execute(c)
        .await?;
        Ok(())
    }
}
