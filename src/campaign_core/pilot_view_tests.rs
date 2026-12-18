// SPDX-License-Identifier: AGPL-3.0-only
//! W838 tests: a pilot's own campaign data (claims with place, vouchers with
//! expiry, hangar per side, carry-over with deadline, purchases) and the
//! lookup of the Core API (read only, own data only, suspended, rules off).

use super::economy::{SteelboundRules, VtClass};
use super::pilot_view::{choose_error, purchase_state, read_at};
use super::takt_tests::{W821_DB, isolate, set_turn, utc};
use super::tests::{test_core, test_pool};
use super::{battle_tests::own_round, carryover::ChooseError, checks::ServerChecks, hangar};
use crate::core_api::{
    Provider,
    pilot::{PilotCampaignCore, PilotState},
    profile::ProfileCore,
};
use chrono::Duration;
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

fn uid() -> Uuid {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    Uuid::from_u64_pair(0x5738_3338_0000_0000 | (nanos & 0xFFFF_FFFF), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

/// Purchase state per class: table of the cases (pure).
#[test]
fn purchase_state_table() {
    use VtClass as C;
    // (class, from_turn, turn, left of the limits, vouchers held) -> (state, left)
    let cases: &[(C, i16, i16, Option<u32>, u32, (&str, i32))] = &[
        (C::Gen1, 1, 1, None, 0, ("open", -1)),
        (C::Gen2Weak, 4, 3, Some(2), 0, ("locked", 0)),
        (C::Gen2Weak, 4, 4, Some(2), 0, ("open", 2)),
        (C::Gen2Weak, 4, 6, Some(0), 0, ("limit", 0)),
        (C::JarN, 5, 5, Some(3), 0, ("open", 3)),
        (C::JarN, 5, 4, Some(3), 0, ("locked", 0)),
        (C::Gen2Strong, 5, 5, None, 0, ("no_voucher", 0)),
        (C::Gen2Strong, 5, 5, None, 1, ("voucher", 1)),
        (C::Gen3, 7, 6, None, 1, ("locked", 0)),
        (C::Gen3, 7, 8, None, 2, ("voucher", 2)),
        (C::JarClaim, 5, 5, None, 0, ("no_voucher", 0)),
    ];
    for &(class, from, turn, left, held, want) in cases {
        assert_eq!(purchase_state(class, from, turn, left, held), want, "{class:?} from {from} turn {turn}");
    }
}

#[test]
fn choose_errors_have_their_json_names() {
    for e in [
        ChooseError::NoCarryover,
        ChooseError::Decided,
        ChooseError::TooLate,
        ChooseError::NotCandidate,
        ChooseError::TooManyGen1,
        ChooseError::TooManyGen2,
        ChooseError::Hangar,
    ] {
        assert_eq!(serde_json::to_value(e).unwrap(), serde_json::json!(choose_error(e)));
    }
}

async fn give(c: &mut PgConnection, player: Uuid, t: i16, faction: &str) -> i64 {
    sqlx::query_scalar(
        "WITH s AS (UPDATE shop SET \"serial\" = \"serial\" + 1 WHERE \"type\" = $2 RETURNING \"serial\" - 1 AS serial)
         INSERT INTO garage (xuid, \"type\", \"serial\", faction) SELECT $1, $2, serial, $3::faction FROM s RETURNING \"serial\"",
    )
    .bind(player)
    .bind(t)
    .bind(faction)
    .fetch_one(c)
    .await
    .unwrap()
}

async fn type_of(c: &mut PgConnection, class: &str, faction: &str) -> i16 {
    sqlx::query_scalar("SELECT \"type\" FROM shop WHERE class = $1 AND faction = $2::faction ORDER BY \"type\" LIMIT 1")
        .bind(class)
        .bind(faction)
        .fetch_one(c)
        .await
        .unwrap()
}

async fn exec(c: &mut PgConnection, sql: &'static str, round: i16, player: Uuid) {
    sqlx::query(sql).bind(round).bind(player).execute(c).await.unwrap();
}

/// The view holds the pilot's own rows only, with the claim place, voucher
/// expiry, hangar per side, carry-over deadline and the purchase states.
#[tokio::test]
async fn db_pilot_view_shows_own_data_only() {
    let Some(pool) = test_pool().await else { return };
    hangar::init_with(super::hangar_tests::test_values());
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    let round = own_round();
    let (h, o1, o2) = (uid(), uid(), uid());
    for p in [h, o1, o2] {
        sqlx::query("INSERT INTO accounts (xuid, faction) VALUES ($1, 'hsd')").bind(p).execute(&mut *c).await.unwrap();
    }
    let t1 = utc(2027, 3, 1, 6, 0);
    let now_end = t1 + Duration::days(28);
    set_turn(c, round, 1, t1).await;
    set_turn(c, round, 5, now_end).await;

    // Claims: H is 2nd of 3 for strong Gen 2 on HSD, alone for Gen 3; a zero claim is not listed.
    for (p, f, tier, v) in [
        (h, "hsd", "gen2_strong", 2.5),
        (o1, "hsd", "gen2_strong", 3.0),
        (o2, "hsd", "gen2_strong", 1.0),
        (h, "hsd", "gen3", 0.4),
        (h, "prf", "gen3", 0.0),
        (o1, "prf", "gen3", 5.0),
    ] {
        sqlx::query("INSERT INTO claim (round, player_id, faction, tier, value) VALUES ($1, $2, $3::faction, $4, $5)")
            .bind(round)
            .bind(p)
            .bind(f)
            .bind(tier)
            .bind(v)
            .execute(&mut *c)
            .await
            .unwrap();
    }
    // Vouchers: H holds one strong Gen 2 voucher of HSD; O1 one for Gen 3 (not H's); an unheld one.
    let since = now_end - Duration::days(2);
    let until = since + Duration::hours(72);
    for (holder, tier) in [(Some(h), "gen2_strong"), (Some(o1), "gen3"), (None, "gen3")] {
        sqlx::query(
            "INSERT INTO voucher (round, turn, faction, tier, source, issued_at, holder, holder_since, expires_at)
             VALUES ($1, 5, 'hsd', $2, 'convoy', $3, $4, $5, $6)",
        )
        .bind(round)
        .bind(tier)
        .bind(since)
        .bind(holder)
        .bind(holder.map(|_| since))
        .bind(holder.map(|_| until))
        .execute(&mut *c)
        .await
        .unwrap();
    }
    // Garage: H one Gen 1 and one weak Gen 2 on HSD, one Gen 1 on PRF; O1 one on HSD.
    let (g1_hsd, g2w_hsd, g1_prf) = (type_of(c, "gen1", "hsd").await, type_of(c, "gen2_weak", "hsd").await, type_of(c, "gen1", "prf").await);
    let s1 = give(c, h, g1_hsd, "hsd").await;
    let s2 = give(c, h, g2w_hsd, "hsd").await;
    let s3 = give(c, h, g1_prf, "prf").await;
    let other_serial = give(c, o1, g1_hsd, "hsd").await;
    // Carry-over into this round: H ranked, two candidates and supply points; O2 has one too.
    exec(c, "INSERT INTO carryover (round, player_id, ranked, winner_side) VALUES ($1, $2, true, false)", round, h).await;
    exec(c, "INSERT INTO carryover (round, player_id, ranked, winner_side) VALUES ($1, $2, false, true)", round, o2).await;
    exec(c, "INSERT INTO sp_credit (player_id, round, turn, reason, amount) VALUES ($2, $1, 1, 'carryover_sp', 1234)", round, h).await;
    exec(c, "INSERT INTO sp_credit (player_id, round, turn, reason, amount) VALUES ($2, $1, 1, 'winner_side', 5000)", round, o2).await;
    for (p, t, s, g) in [(h, 1i16, 900_001i64, 1i16), (h, 24, 900_002, 2), (o2, 2, 900_003, 1)] {
        sqlx::query(
            "INSERT INTO carryover_vt (round, player_id, faction, \"type\", \"serial\", generation, value, cost)
             VALUES ($1, $2, 'hsd', $3, $4, $5, 10, 100)",
        )
        .bind(round)
        .bind(p)
        .bind(t)
        .bind(s)
        .bind(g)
        .execute(&mut *c)
        .await
        .unwrap();
    }

    // W924 (K22): items of the stored record, only held ones; none without a record.
    let v = read_at(c, h, round, 5, now_end).await.unwrap();
    assert!(v.items.is_empty(), "no record, no items");
    let mut record = vec![0u8; 1816];
    record[crate::campaign_core::items::ITEM_OFFSET] = 2;
    record[crate::campaign_core::items::ITEM_OFFSET + 15] = 1;
    record[crate::campaign_core::items::ITEM_OFFSET + 29] = 99;
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1").bind(h).bind(record).execute(&mut *c).await.unwrap();

    let v = read_at(c, h, round, 5, now_end).await.unwrap();
    assert_eq!(v.items, vec![(0, 2), (15, 1), (29, 99)]);
    assert_eq!(v.state, PilotState::Ok);
    assert_eq!((v.round, v.turn, v.turn_ends_at, v.side.as_str()), (i32::from(round), 5, now_end.timestamp(), "hsd"));
    let claims: Vec<(&str, &str, u32, u32)> = v.claims.iter().map(|x| (x.side.as_str(), x.tier.as_str(), x.place, x.of)).collect();
    assert_eq!(claims, vec![("hsd", "gen2_strong", 2, 3), ("hsd", "gen3", 1, 1)]);
    assert_eq!(v.vouchers.len(), 1);
    assert_eq!(
        (v.vouchers[0].side.as_str(), v.vouchers[0].tier.as_str(), v.vouchers[0].expires_at),
        ("hsd", "gen2_strong", until.timestamp())
    );
    let hsd = v.hangars.iter().find(|x| x.side == "hsd").unwrap();
    let used = hangar::space(g1_hsd).unwrap_or(0) + hangar::space(g2w_hsd).unwrap_or(0);
    assert_eq!((hsd.used, hsd.capacity, hsd.count), (used, 600, 2));
    let mut vts: Vec<(u32, i64)> = v.hangars.iter().flat_map(|x| x.vts.iter().map(|t| (t.vt_type, t.serial))).collect();
    vts.sort();
    let mut want = vec![(g1_hsd as u32, s1), (g2w_hsd as u32, s2), (g1_prf as u32, s3)];
    want.sort();
    assert_eq!(vts, want, "only own VTs");
    assert!(!vts.contains(&(g1_hsd as u32, other_serial)));
    assert_eq!(v.hangars.len(), 2, "hsd and prf");
    let co = v.carryover.as_ref().unwrap();
    assert_eq!((co.round, co.ranked, co.winner_side, co.deadline, co.max_gen2), (i32::from(round), true, false, t1.timestamp(), 1));
    assert_eq!(co.candidates.iter().map(|k| k.serial).collect::<Vec<_>>(), vec![900_001, 900_002]);
    assert_eq!(co.supply, vec![("carryover_sp".to_owned(), 1234)]);
    let p = |side: &str, class: &str| {
        v.purchases.iter().find(|x| x.side == side && x.class == class).map(|x| (x.state.clone(), x.left, x.from_turn)).unwrap()
    };
    assert_eq!(p("hsd", "gen1").0, "open");
    assert_eq!(p("hsd", "gen1").1, -1);
    assert_eq!((p("hsd", "gen2_weak").0.as_str(), p("hsd", "gen2_weak").1), ("open", 1), "2 per turn, 1 of 2 owned");
    assert_eq!((p("hsd", "gen2_strong").0.as_str(), p("hsd", "gen2_strong").1), ("voucher", 1));
    let gen3 = p("hsd", "gen3");
    assert_eq!(gen3.0, "locked");
    assert!(gen3.2 >= 7);
    assert_eq!(p("jar", "jar_n").0, "open");
    assert_eq!(p("jar", "jar_claim").0, "no_voucher");
    assert!(v.purchases.iter().all(|x| x.class != "prize"), "round prizes are never for sale");
    // Nothing of the other pilots: ids, their candidates, their supply points.
    let text = format!("{v:?}");
    for other in [o1, o2] {
        assert!(!text.contains(&other.to_string()), "foreign id in the view");
    }
    assert!(!text.contains("900003") && !text.contains("5000"), "foreign carry-over in the view: {text}");
    assert_eq!((v.identity_id, v.player_id), (None, None));
    tx.rollback().await.unwrap();
}

fn rules(on: bool) -> &'static ServerChecks {
    Box::leak(Box::new(ServerChecks { rules: SteelboundRules { enabled: on }, ..Default::default() }))
}

/// The lookup through the core: unknown user -> no player and nothing
/// created; rules off; suspended; a choice without a carry-over row.
#[tokio::test]
async fn db_pilot_lookup_read_only_suspended_and_rules() {
    let Some(pool) = test_pool().await else { return };
    let ext = format!("{}", 3_800_000_000u64 + (uid().as_u64_pair().1 % 90_000_000) + (std::process::id() as u64 % 1000) * 100_000);
    let on = test_core(&pool).await.with_checks(rules(true));
    let off = test_core(&pool).await.with_checks(rules(false));
    let count = |ext: String| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM core.identity WHERE provider_id = 'steelbound' AND external_id = $1")
                .bind(ext)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let v = on.pilot_campaign(Provider::Steelbound, &ext).await.unwrap();
    assert_eq!(v.state, PilotState::NoPlayer);
    let o = on.choose_carryover(Provider::Steelbound, &ext, 1, &[]).await.unwrap();
    assert_eq!(o.status, "no_player");
    assert_eq!(count(ext.clone()).await, 0, "reads and choices create no identity");
    assert!(on.pilot_campaign(Provider::Steelbound, "0042").await.is_err(), "external ids are canonical");

    on.resolve(Provider::Steelbound, &ext, "w838-test").await.unwrap();
    assert_eq!(off.pilot_campaign(Provider::Steelbound, &ext).await.unwrap().state, PilotState::RulesOff);
    assert_eq!(off.choose_carryover(Provider::Steelbound, &ext, 1, &[]).await.unwrap().status, "rules_off");
    let v = on.pilot_campaign(Provider::Steelbound, &ext).await.unwrap();
    assert_eq!(v.state, PilotState::Ok);
    assert!(v.claims.is_empty() && v.vouchers.is_empty() && v.hangars.is_empty() && v.carryover.is_none());
    assert!(v.player_id.is_some(), "the audit ids are known to the core (never sent)");
    let o = on.choose_carryover(Provider::Steelbound, &ext, 1, &[(0, 1)]).await.unwrap();
    assert_eq!(o.status, "no_carryover", "nothing to choose, nothing written");

    on.set_identity_suspended(Provider::Steelbound, &ext, true).await.unwrap();
    assert_eq!(on.pilot_campaign(Provider::Steelbound, &ext).await.unwrap().state, PilotState::Suspended);
    assert_eq!(on.choose_carryover(Provider::Steelbound, &ext, 1, &[]).await.unwrap().status, "suspended");
    assert_eq!(count(ext).await, 1);
}
