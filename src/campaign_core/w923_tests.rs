// SPDX-License-Identifier: AGPL-3.0-only
//! W923: admin page data and the bot fill switch against the test database.
//! Synthetic data only. The gateway path (error 6) is in `ext_tests`, the
//! HTTP side in `crate::admin_http::tests`.

use super::{
    admin_view::{self, pilot_name_of},
    bot_plan::{BotPlanError, BotPlanRequest, PlanHuman, PlanSide, PlanSideRequest, bot_plan, current_turn},
    bot_plan_tests::{PLAN_DB, vt},
    bot_strength::table,
    tests::{core_pool, test_core, test_pool},
};
use crate::core_api::admin::{AdminStore, PilotQuery};
use uuid::Uuid;

fn unique() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64
}

#[test]
fn pilot_name_is_read_from_the_record() {
    let mut rec = vec![0u8; 1816];
    assert_eq!(pilot_name_of(&rec), None);
    rec[40..45].copy_from_slice(b"Ghost");
    assert_eq!(pilot_name_of(&rec).as_deref(), Some("Ghost"));
    rec[40..56].copy_from_slice(b"SixteenCharsLong");
    assert_eq!(pilot_name_of(&rec).as_deref(), Some("SixteenCharsLong"), "no NUL inside the field");
    assert_eq!(pilot_name_of(&rec[..50]), None, "short record");
    rec[40] = 0xFF;
    assert!(pilot_name_of(&rec).unwrap().starts_with('\u{FFFD}'));
}

/// The base data (W937: with the default campaign options) runs twice
/// without error and keeps one option row and its value.
#[tokio::test]
async fn db_w923_base_data_is_idempotent() {
    let Some(pool) = test_pool().await else { return };
    let before = admin_view::bot_fill(&pool).await.unwrap().0;
    for _ in 0..2 {
        sqlx::raw_sql(include_str!("../../sql/fork/base_0100_data.sql")).execute(&pool).await.unwrap();
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM campaign_option").fetch_one(&pool).await.unwrap();
    assert_eq!(rows, 1);
    assert_eq!(admin_view::bot_fill(&pool).await.unwrap().0, before);
}

/// Off: no plan (BotFillOff), nothing stored; the switch writes one audit row
/// per press with old and new value; on again: a plan.
#[tokio::test]
async fn db_w923_switch_writes_audit_and_controls_the_plan() {
    let Some(pool) = test_pool().await else { return };
    let _p = PLAN_DB.lock().await;
    let core = core_pool(&pool).await;
    let (_, turn, _) = current_turn(&pool).await.unwrap();
    let tag = unique();
    let a = PlanHuman { player_id: Uuid::from_u64_pair(0x7E57_0923, tag), vt_type: vt("Vitzh") };
    let b = PlanHuman { player_id: Uuid::from_u64_pair(0x7E57_0924, tag), vt_type: vt("Falchion") };
    let req = BotPlanRequest {
        turn: u16::try_from(turn).unwrap(),
        sides: [
            PlanSideRequest { side: PlanSide::Hsd, humans: vec![a], bot_slots: 2 },
            PlanSideRequest { side: PlanSide::Prf, humans: vec![b], bot_slots: 2 },
        ],
    };
    let who = format!("w923 switch test {tag}");
    admin_view::set_bot_fill(&pool, true, &who).await.unwrap();
    let off = admin_view::set_bot_fill(&pool, false, &who).await.unwrap();
    let again = admin_view::set_bot_fill(&pool, false, &who).await.unwrap();
    let refused = bot_plan(&pool, &core, table(), Some(a.player_id), &req).await;
    let state_off = admin_view::bot_fill(&pool).await.unwrap();
    let on = admin_view::set_bot_fill(&pool, true, &who).await.unwrap();
    let planned = bot_plan(&pool, &core, table(), Some(a.player_id), &req).await;

    assert_eq!((off.old, off.new, again.old, again.new, on.old, on.new), (true, false, false, false, false, true));
    assert_eq!(refused.unwrap_err(), BotPlanError::BotFillOff);
    assert!(!state_off.0 && state_off.1.is_some());
    let plan = planned.expect("on again: a plan");
    let stored: Vec<Uuid> = sqlx::query_scalar("SELECT plan_id FROM battle_plan WHERE host_player_id = $1")
        .bind(a.player_id)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(stored, vec![plan.plan_id], "nothing stored while off");
    let rows: Vec<(String, String, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT source, outcome, detail, player_id FROM audit_log WHERE action = 'admin_bot_fill' AND detail LIKE $1
         ORDER BY audit_id",
    )
    .bind(format!("{who}:%"))
    .fetch_all(&pool)
    .await
    .unwrap();
    let row = |outcome: &str, change: &str| ("admin-page".to_owned(), outcome.to_owned(), format!("{who}: bot fill {change}"), None);
    assert_eq!(rows[1..], [row("ok", "on -> off"), row("unchanged", "off -> off"), row("ok", "off -> on")]);
}

/// The admin store finds a pilot by gamertag and pilot name, filters by
/// side, and shows his garage, account and audit rows as stored (foreign text
/// unchanged here; the page escapes it, checked on the rendered page).
#[tokio::test]
async fn db_w923_admin_store_reads_pilot_and_inventory() {
    let Some(pool) = test_pool().await else { return };
    let core = test_core(&pool).await;
    let tag = unique();
    let player = Uuid::from_u64_pair(0x7E57_0925, tag);
    let gamertag = format!("<b>'w9{}\"", tag % 1000);
    let mut record = vec![0u8; 1816];
    record[40..51].copy_from_slice(b"<i>P923</i>");
    record[super::checks::SP_OFFSET..super::checks::SP_OFFSET + 4].copy_from_slice(&777u32.to_le_bytes());
    sqlx::query("INSERT INTO accounts (xuid, xname, faction, pilot) VALUES ($1, $2, 'hsd', $3)")
        .bind(player)
        .bind(&gamertag)
        .bind(&record)
        .execute(&pool)
        .await
        .unwrap();
    let serial = (tag % 1_000_000_000) as i64 + 5_000_000_000;
    sqlx::query("INSERT INTO garage (\"type\", \"serial\", xuid, faction) VALUES (0, $1, $2, 'hsd')")
        .bind(serial)
        .bind(player)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sp_account (player_id, bound, pending_reported) VALUES ($1, 4242, 4000)")
        .bind(player)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO audit_log (source, action, player_id, detail) VALUES ('w923-test', 'probe', $1, '<script>x</script>')")
        .bind(player)
        .execute(&pool)
        .await
        .unwrap();

    let by_tag = core.pilots(&PilotQuery { text: format!("W9{}", tag % 1000), side: None }).await.unwrap();
    let by_name = core.pilots(&PilotQuery { text: "p923</".into(), side: Some("hsd".into()) }).await.unwrap();
    let other_side = core.pilots(&PilotQuery { text: format!("w9{}", tag % 1000), side: Some("prf".into()) }).await.unwrap();
    let detail = core.pilot(player).await.unwrap();
    let none = core.pilot(Uuid::from_u64_pair(0x7E57_0926, tag)).await.unwrap();
    let overview = core.overview().await.unwrap();
    let page = detail.as_ref().map(|d| crate::admin_http::html::pilot(d, &"0".repeat(64)));

    // Clean up before any assertion.
    sqlx::query("DELETE FROM garage WHERE xuid = $1").bind(player).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM sp_account WHERE player_id = $1").bind(player).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM audit_log WHERE player_id = $1 AND source = 'w923-test'").bind(player).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM accounts WHERE xuid = $1").bind(player).execute(&pool).await.unwrap();

    assert!(by_tag.rows.iter().any(|r| r.player_id == player), "found by gamertag, case-insensitive");
    assert!(by_name.rows.iter().any(|r| r.player_id == player), "found by pilot name");
    assert!(!other_side.rows.iter().any(|r| r.player_id == player), "side filter");
    assert!(none.is_none());
    assert!(overview.sides.iter().any(|s| s.side == "hsd" && s.pilots >= 1));
    let d = detail.expect("detail");
    assert_eq!(d.row.gamertag.as_deref(), Some(gamertag.as_str()));
    assert_eq!(d.row.pilot_name.as_deref(), Some("<i>P923</i>"));
    assert_eq!((d.row.side.as_str(), d.row.vts, d.row.sp_bound, d.sp_saved), ("hsd", 1, Some(4242), Some(777)));
    let acc = d.account.as_ref().unwrap();
    assert_eq!((acc.bound, acc.pending_reported, acc.pending_spent), (4242, Some(4000), 0));
    assert_eq!(d.garage.len(), 1);
    assert_eq!((d.garage[0].vt_type, d.garage[0].serial, d.garage[0].sortied), (0, serial, false));
    assert!(d.garage[0].name.is_some(), "VT name from the shop");
    assert_eq!(d.audit.len(), 1);
    assert_eq!(d.audit[0].detail.as_deref(), Some("<script>x</script>"));
    let page = page.unwrap();
    assert!(!page.contains("<script") && !page.contains("<i>") && !page.contains("<b>"), "{page}");
    assert!(page.contains("&lt;script&gt;x&lt;/script&gt;") && page.contains("&lt;i&gt;P923&lt;/i&gt;"));
}
