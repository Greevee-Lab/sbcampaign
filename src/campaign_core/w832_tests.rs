// SPDX-License-Identifier: AGPL-3.0-only
//! W832 tests (K11 turn awards and round rank, K12 carry-over, K13 farm brake
//! and JAR bonus applied). Rules: KONZEPT_KAMPAGNE.md §3.5, §2, §4, §10.

use super::awards::{self, Prize, RoundEntry, TurnStats};
use super::carryover::{self, Candidate, ChooseError};
use super::checks::{self, ServerChecks};
use super::economy::SteelboundRules;
use super::scoring;
use super::takt::{self, ChangeOutcome, ServerHooks};
use super::takt_tests::{W821_DB, isolate, set_turn, utc};
use super::tests::test_pool;
use super::{battle, battle_tests::own_round};
use crate::client::Faction;
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

fn uid() -> Uuid {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    Uuid::from_u64_pair(0x5738_3332_0000_0000 | (nanos & 0xFFFF_FFFF), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

fn ts(player: Uuid, hits: i64, shots: i64, kp: i64, caps: i64, battles: i64, wins: i64) -> TurnStats {
    TurnStats { player, faction: Faction::Hsd, hits, shots, kill_points: kp, base_captures: caps, battles, wins }
}

fn of(places: &[(Uuid, u8, u32, f64)], category: u8) -> Vec<(Uuid, u32)> {
    places.iter().filter(|p| p.1 == category).map(|p| (p.0, p.2)).collect()
}

fn rules() -> ServerChecks {
    ServerChecks { paired_results: true, rules: SteelboundRules { enabled: true }, ..Default::default() }
}

/// The ten stats of one report: hits 10, shots 20, kills, kill points
/// (kills x 100), won, one mission, base captures, captures.
fn stats(won: bool, kills: i64, caps: i64, captured: i64) -> Vec<i64> {
    vec![10, 20, kills, kills * 100, 1, i64::from(won), 1, caps, captured, 2]
}

/// A ledger row like the gateway writes it under the campaign rules (user
/// points wait for the settlement), assigned to its battle.
async fn report(c: &mut PgConnection, key: (i16, i16, i16), player: Uuid, faction: &str, kind: &str, points: Vec<i64>, at: DateTime<Utc>) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at, lobby_key)
         VALUES ($1, $1, $2, $3, $4, $5, $6::faction, $7, $8, decode(repeat('5a', 16), 'hex')) RETURNING result_id",
    )
    .bind(player)
    .bind(kind)
    .bind(key.0)
    .bind(key.1)
    .bind(key.2)
    .bind(faction)
    .bind(points)
    .bind(at)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    let mut tx = c.begin().await.unwrap();
    battle::assign(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    id
}

/// One battle: winners (side, pilots, kills) against losers; the winners
/// report `war` war points for `war_side` (JAR: the side they fought for).
#[allow(clippy::too_many_arguments)]
async fn fight(
    c: &mut PgConnection,
    key: (i16, i16, i16),
    winners: (&str, &[Uuid]),
    losers: (&str, &[Uuid]),
    war_side: &str,
    war: i64,
    kills: i64,
    at: DateTime<Utc>,
) -> Vec<i64> {
    let mut ids = Vec::new();
    for &p in winners.1 {
        ids.push(report(c, key, p, winners.0, "user_points", stats(true, kills, 1, 1), at).await);
        report(c, key, p, war_side, "mission_points", vec![war], at).await;
    }
    for &p in losers.1 {
        ids.push(report(c, key, p, losers.0, "user_points", stats(false, 0, 0, 0), at + Duration::seconds(5)).await);
    }
    ids
}

async fn settle(c: &mut PgConnection, cfg: &ServerChecks, round: i16, after: DateTime<Utc>) -> usize {
    battle::settle_due_on(c, cfg, after + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap()
}

async fn leaderboard(c: &mut PgConnection, player: Uuid, round: i16) -> Vec<i64> {
    let row: Option<(i64, i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT sum(stat3)::bigint, sum(stat4)::bigint, sum(stat6)::bigint, sum(stat7)::bigint, sum(stat8)::bigint, sum(stat9)::bigint
         FROM leaderboard WHERE xuid = $1 AND round = $2 HAVING count(*) > 0",
    )
    .bind(player)
    .bind(round)
    .fetch_optional(&mut *c)
    .await
    .unwrap();
    row.map_or(vec![], |r| vec![r.0, r.1, r.2, r.3, r.4, r.5])
}

async fn war_tide(c: &mut PgConnection, round: i16) -> (i64, i64, i64) {
    sqlx::query_as("SELECT coalesce(sum(hsd), 0)::bigint, coalesce(sum(prf), 0)::bigint, coalesce(sum(rb), 0)::bigint FROM wartide WHERE round = $1")
        .bind(round)
        .fetch_one(c)
        .await
        .unwrap()
}

fn init_config() {
    let campaign: toml::Table = include_str!("../../loc.toml").parse::<toml::Table>().unwrap()["campaign"].as_table().unwrap().clone();
    let _ = crate::CONFIG.set(crate::CampaignConfig::new(&campaign));
}

// ---------------------------------------------------------------------------
// K13: farm brake and JAR bonus (pure)

#[test]
fn brake_reduces_only_the_ranking_points() {
    let p = vec![10, 20, 3, 301, 1, 1, 1, 2, 5, 7];
    assert_eq!(scoring::brake_stats(&p, 6), p);
    // 7-12 half (rounded down): kills, kill points, base captures, captures.
    assert_eq!(scoring::brake_stats(&p, 7), vec![10, 20, 1, 150, 1, 1, 1, 1, 2, 7]);
    assert_eq!(scoring::brake_stats(&p, 12), vec![10, 20, 1, 150, 1, 1, 1, 1, 2, 7]);
    // From 13 a quarter.
    assert_eq!(scoring::brake_stats(&p, 13), vec![10, 20, 0, 75, 1, 1, 1, 0, 1, 7]);
    assert_eq!(scoring::braked_war_points(100, 6), 100);
    assert_eq!(scoring::braked_war_points(100, 7), 50);
    assert_eq!(scoring::braked_war_points(101, 12), 50);
    assert_eq!(scoring::braked_war_points(100, 13), 25);
    // KONZEPT example: 20 battles in one sector are worth 6 + 3 + 2 = 11.
    let worth: i64 = (1..=20).map(|n| scoring::braked_war_points(4, n)).sum();
    assert_eq!(worth, 4 * 11);
    assert!(scoring::deferred(&rules()));
    assert!(!scoring::deferred(&ServerChecks { paired_results: true, ..Default::default() }));
    assert!(!scoring::deferred(&ServerChecks { rules: SteelboundRules { enabled: true }, ..Default::default() }));
}

// ---------------------------------------------------------------------------
// K11: turn awards (pure)

#[test]
fn places_are_25_percent_between_3_and_10() {
    assert_eq!(awards::places(1), 3);
    assert_eq!(awards::places(4), 3);
    assert_eq!(awards::places(12), 3);
    assert_eq!(awards::places(13), 4);
    assert_eq!(awards::places(16), 4);
    assert_eq!(awards::places(17), 5);
    assert_eq!(awards::places(40), 10);
    assert_eq!(awards::places(100), 10);
}

#[test]
fn turn_places_per_category_with_small_numbers() {
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    // Two pilots: both placed (at least 3 places, but only who qualifies).
    let p = awards::turn_places(&[ts(a, 30, 60, 500, 0, 3, 2), ts(b, 10, 40, 200, 1, 2, 2)]);
    // Accuracy: only a (b fired 40 < 50 shots).
    assert_eq!(of(&p, 1), vec![(a, 1)]);
    assert_eq!(of(&p, 2), vec![(a, 1), (b, 2)]);
    // Win rate: b has 2 battles < 3, a with exactly 3 qualifies.
    assert_eq!(of(&p, 3), vec![(a, 1)]);
    // Base captures: only above 0.
    assert_eq!(of(&p, 4), vec![(b, 1)]);
    // Win rate 0 (3 battles, no win): no place.
    let z = Uuid::from_u128(3);
    let p = awards::turn_places(&[ts(a, 0, 0, 0, 0, 3, 1), ts(z, 0, 0, 0, 0, 3, 0)]);
    assert_eq!(of(&p, 3), vec![(a, 1)]);
}

#[test]
fn turn_places_cut_at_25_percent_and_share_ties() {
    // 16 rated pilots -> 4 places; kill points 1600, 1500, ..., 100.
    let pilots: Vec<TurnStats> = (0..16).map(|i| ts(Uuid::from_u128(100 + i), 0, 0, 1600 - 100 * i as i64, 0, 1, 0)).collect();
    let kp = of(&awards::turn_places(&pilots), 2);
    assert_eq!(kp.iter().map(|x| x.1).collect::<Vec<_>>(), [1, 2, 3, 4]);
    assert_eq!(kp[0].0, Uuid::from_u128(100));
    // A tie on place 4: both get place 4; place 5 is out.
    let mut tied = pilots.clone();
    tied[4].kill_points = tied[3].kill_points;
    let kp = of(&awards::turn_places(&tied), 2);
    assert_eq!(kp.iter().map(|x| x.1).collect::<Vec<_>>(), [1, 2, 3, 4, 4]);
    // Ties at the top share place 1, the next is place 3.
    tied[1].kill_points = tied[0].kill_points;
    let kp = of(&awards::turn_places(&tied), 2);
    assert_eq!(kp.iter().map(|x| x.1).collect::<Vec<_>>(), [1, 1, 3, 4, 4]);
    // Win rate under 3 battles never counts, whatever the rate.
    let p = awards::turn_places(&[ts(Uuid::from_u128(7), 0, 0, 0, 0, 2, 2), ts(Uuid::from_u128(8), 0, 0, 0, 0, 3, 1)]);
    assert_eq!(of(&p, 3), vec![(Uuid::from_u128(8), 1)]);
    // Accuracy at exactly 50 shots qualifies.
    let p = awards::turn_places(&[ts(Uuid::from_u128(9), 25, 50, 0, 0, 1, 0)]);
    assert_eq!(of(&p, 1), vec![(Uuid::from_u128(9), 1)]);
}

// ---------------------------------------------------------------------------
// K11: round rank (pure)

fn entry(n: u128, active: i64, placement: i64, kp: i64) -> RoundEntry {
    RoundEntry { player: Uuid::from_u128(n), faction: Faction::Hsd, active_turns: active, placement_points: placement, kill_points: kp }
}

#[test]
fn round_prize_brackets() {
    use Prize::*;
    let br = |n: usize| (1..=n).map(|p| awards::prize_of(p, n)).collect::<Vec<_>>();
    assert_eq!(br(1), [Some(First)]);
    assert_eq!(br(2), [Some(First), Some(Top10)]);
    assert_eq!(br(3), [Some(First), Some(Top10), Some(Top30)]);
    // KONZEPT example: sides of 9 and 6 ranked pilots.
    assert_eq!(br(9), [Some(First), Some(Top10), Some(Top30), None, None, None, None, None, None]);
    assert_eq!(br(6), [Some(First), Some(Top10), Some(Top30), None, None, None]);
    // 20 ranked: top 10 % = places 1-2, top 30 % = 3-6.
    let b20 = br(20);
    assert_eq!(&b20[..7], [Some(First), Some(Top10), Some(Top30), Some(Top30), Some(Top30), Some(Top30), None]);
    // 40 ranked: top 10 % = 4 places.
    assert_eq!(&br(40)[..5], [Some(First), Some(Top10), Some(Top10), Some(Top10), Some(Top30)]);
    assert_eq!(awards::prize_of(0, 5), None);
    assert_eq!(awards::prize_of(6, 5), None);
    // Index into *_round_awards: 1 -> 0, top 10 % -> 1..2, top 30 % -> 3..9.
    assert_eq!(awards::prize_index(1, First), 0);
    assert_eq!(awards::prize_index(2, Top10), 1);
    assert_eq!(awards::prize_index(4, Top10), 2);
    assert_eq!(awards::prize_index(3, Top30), 3);
    assert_eq!(awards::prize_index(14, Top30), 9);
}

#[test]
fn side_ranking_needs_3_active_turns_and_breaks_ties() {
    let e = [entry(1, 2, 40, 0), entry(2, 3, 4, 100), entry(3, 8, 10, 0), entry(4, 5, 9, 900), entry(5, 6, 8, 50)];
    let r = awards::side_ranking(&e);
    // Pilot 1 (2 active turns) has no rank; scores: 3 -> 18, 4 -> 14, 5 -> 14, 2 -> 7.
    assert_eq!(r.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(), [
        (Uuid::from_u128(3), 1),
        (Uuid::from_u128(4), 2),
        (Uuid::from_u128(5), 3),
        (Uuid::from_u128(2), 4)
    ]);
    assert_eq!(awards::placement_points(1), 4);
    assert_eq!(awards::placement_points(3), 2);
    assert_eq!(awards::placement_points(10), 1);
}

// ---------------------------------------------------------------------------
// K12: carry-over (pure)

fn cand(t: i16, s: i64, generation: i16, value: i32, cost: i32) -> Candidate {
    Candidate { vt_type: t, serial: s, faction: "hsd".into(), generation, value, cost, chosen: false }
}

#[test]
fn carry_over_rules() {
    assert_eq!(carryover::sp_carry(0), 0);
    assert_eq!(carryover::sp_carry(-5), 0);
    assert_eq!(carryover::sp_carry(55_555), 5_555);
    assert_eq!(carryover::sp_carry(200_000), 20_000);
    assert_eq!(carryover::sp_carry(1_000_000), 20_000);
    assert_eq!(carryover::generation("gen1", None), Some(1));
    assert_eq!(carryover::generation("gen2_weak", None), Some(2));
    assert_eq!(carryover::generation("gen2_strong", Some("gen2_strong")), Some(2));
    assert_eq!(carryover::generation("jar_n", None), Some(2));
    assert_eq!(carryover::generation("jar_claim", Some("gen2_strong")), Some(2));
    assert_eq!(carryover::generation("jar_claim", Some("gen3")), None);
    assert_eq!(carryover::generation("gen3", Some("gen3")), None);
    assert_eq!(carryover::generation("prize", None), None);
    // Winner: most map wins; a tie names both; no win, nobody.
    assert!(matches!(carryover::round_winners(&[(3, 1, 0), (2, 1, 0), (0, 5, 0)])[..], [Faction::Hsd]));
    assert!(matches!(carryover::round_winners(&[(3, 1, 0), (0, 5, 0)])[..], [Faction::Hsd, Faction::Prf]));
    assert!(carryover::round_winners(&[(1, 1, 0)]).is_empty());
    assert!(carryover::round_winners(&[]).is_empty());
}

#[test]
fn automatic_choice_takes_the_best_values() {
    let c = [cand(1, 1, 1, 10, 1000), cand(2, 1, 1, 20, 2000), cand(3, 1, 1, 20, 3000), cand(4, 1, 1, 15, 0), cand(6, 1, 2, 30, 4500), cand(7, 1, 2, 45, 8000)];
    assert_eq!(carryover::auto_pick(&c, false), [(3, 1), (2, 1), (4, 1)]);
    assert_eq!(carryover::auto_pick(&c, true), [(3, 1), (2, 1), (4, 1), (7, 1)]);
    assert_eq!(carryover::auto_pick(&[], true), []);
}

// ---------------------------------------------------------------------------
// Database

/// K13: battles 1-6 of a pilot in a sector and turn count fully, 7-12 half,
/// from 13 a quarter, for the leaderboard and the war tide; another sector
/// starts again at 1; an unpaired battle adds nothing.
#[tokio::test]
async fn db_farm_brake_on_battles_6_7_12_13() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = own_round();
    let (h, p) = (uid(), uid());
    let t0 = utc(2027, 2, 1, 10, 0);
    let mut first = Vec::new();
    for i in 0..13 {
        let ids = fight(c, (round, 1, 1), ("hsd", &[h]), ("prf", &[p]), "hsd", 60, 1, t0 + Duration::minutes(10 * i)).await;
        first.push(ids[0]);
    }
    assert_eq!(settle(c, &cfg, round, t0 + Duration::minutes(130)).await, 13);
    // Before 13 battles of sector 2 the pilot's sector 1 count is not reset.
    fight(c, (round, 1, 2), ("hsd", &[h]), ("prf", &[p]), "hsd", 60, 1, t0 + Duration::minutes(200)).await;
    // Unpaired: only HSD reports.
    report(c, (round, 1, 3), h, "hsd", "user_points", stats(true, 1, 1, 1), t0 + Duration::minutes(300)).await;
    assert_eq!(settle(c, &cfg, round, t0 + Duration::minutes(300)).await, 2);

    let n: Vec<(i64, Option<i16>, Option<Vec<i64>>)> =
        sqlx::query_as("SELECT result_id, farm_n, applied_points FROM gateway_result WHERE result_id = ANY($1) ORDER BY result_id")
            .bind(&first)
            .fetch_all(&mut *c)
            .await
            .unwrap();
    let farm: Vec<i16> = n.iter().map(|r| r.1.unwrap()).collect();
    assert_eq!(farm, (1..=13).collect::<Vec<i16>>());
    let kp: Vec<i64> = n.iter().map(|r| r.2.as_ref().unwrap()[3]).collect();
    assert_eq!(kp[5], 100, "battle 6 full");
    assert_eq!(kp[6], 50, "battle 7 half");
    assert_eq!(kp[11], 50, "battle 12 half");
    assert_eq!(kp[12], 25, "battle 13 a quarter");
    // Leaderboard of H: kills 6 + 6 x 0 (half of 1) + 0, kill points
    // 6 x 100 + 6 x 50 + 25 + sector 2: 100; wins and missions unbraked.
    assert_eq!(leaderboard(c, h, round).await, vec![6 + 1, 600 + 300 + 25 + 100, 14, 14, 6 + 1, 6 + 1]);
    // War tide: the same brake on the war points (60 a win, W849).
    assert_eq!(war_tide(c, round).await, (6 * 60 + 6 * 30 + 15 + 60, 0, 0));
    // The unpaired report never reached the leaderboard.
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM gateway_result WHERE player_id = $1 AND round = $2 AND \"map\" = 3 AND applied_at IS NULL")
        .bind(h)
        .bind(round)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(open, 1);
    tx.rollback().await.unwrap();
}

/// K13 JAR: 2 000 only for a won battle for a side with an underdog factor
/// above 1, once per result.
#[tokio::test]
async fn db_jar_underdog_bonus_only_on_a_win() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = own_round();
    sqlx::query("INSERT INTO underdog (round, turn, faction, activity, factor) VALUES ($1, 5, 'prf', 3, 1.2), ($1, 5, 'hsd', 9, 1.0)")
        .bind(round)
        .execute(&mut *c)
        .await
        .unwrap();
    let (j, h, p) = (uid(), uid(), uid());
    let t0 = utc(2027, 2, 1, 10, 0);
    // 1: J wins for PRF (underdog) -> 2 000. 2: J loses for PRF -> none.
    // 3: J wins for HSD (factor 1) -> none.
    let won = fight(c, (round, 5, 1), ("jar", &[j]), ("hsd", &[h]), "prf", 100, 1, t0).await;
    report(c, (round, 5, 1), p, "prf", "user_points", stats(true, 0, 0, 0), t0 + Duration::seconds(3)).await;
    fight(c, (round, 5, 2), ("hsd", &[h]), ("prf", &[p]), "hsd", 100, 1, t0 + Duration::minutes(20)).await;
    report(c, (round, 5, 2), j, "jar", "user_points", stats(false, 0, 0, 0), t0 + Duration::minutes(20)).await;
    report(c, (round, 5, 2), j, "prf", "mission_points", vec![0], t0 + Duration::minutes(20)).await;
    fight(c, (round, 5, 3), ("jar", &[j]), ("prf", &[p]), "hsd", 100, 1, t0 + Duration::minutes(40)).await;
    report(c, (round, 5, 3), h, "hsd", "user_points", stats(true, 0, 0, 0), t0 + Duration::minutes(40)).await;
    assert_eq!(settle(c, &cfg, round, t0 + Duration::minutes(40)).await, 3);
    let credits: Vec<(Uuid, i32, Option<i64>)> =
        sqlx::query_as("SELECT player_id, amount, result_id FROM sp_credit WHERE round = $1 AND reason = 'jar_underdog'")
            .bind(round)
            .fetch_all(&mut *c)
            .await
            .unwrap();
    assert_eq!(credits, vec![(j, 2000, Some(won[0]))]);
    assert_eq!(scoring::open_credits(c, j).await.unwrap(), vec![("jar_underdog".to_owned(), round, 5, 2000)]);
    // Without the rules no bonus (and the reports were booked on arrival).
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM sp_credit WHERE player_id IN ($1, $2)")
        .bind(h)
        .bind(p)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(none, 0);
    tx.rollback().await.unwrap();
}

/// K11: awards only from scored battles: a pilot whose battles were not
/// paired gets nothing, the places go to `awards` and `award_place`.
#[tokio::test]
async fn db_turn_awards_only_from_scored_battles() {
    let Some(pool) = test_pool().await else { return };
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = own_round();
    let (a, b, x, lone) = (uid(), uid(), uid(), uid());
    let t0 = utc(2027, 2, 1, 10, 0);
    for i in 0..3 {
        fight(c, (round, 2, 1), ("hsd", &[a]), ("prf", &[b, x]), "hsd", 100, 2, t0 + Duration::minutes(20 * i)).await;
    }
    // Lone pilot: many kills, but never paired.
    for i in 0..3 {
        report(c, (round, 2, 2), lone, "rb", "user_points", stats(true, 9, 3, 0), t0 + Duration::minutes(20 * i)).await;
    }
    settle(c, &cfg, round, t0 + Duration::minutes(60)).await;
    assert_eq!(awards::turn_awards(c, round, 2).await.unwrap(), 3 + 1 + 1 + 1, "accuracy: a, b, x; kp: a; win rate: a (b, x 0 wins); caps: a");
    let rows: Vec<(Uuid, Option<i32>, Option<i32>, Option<i32>, Option<i32>)> =
        sqlx::query_as("SELECT xuid, rank1, rank2, rank3, rank4 FROM awards WHERE round = $1 AND turn = 2 ORDER BY xuid")
            .bind(round)
            .fetch_all(&mut *c)
            .await
            .unwrap();
    let get = |p: Uuid| rows.iter().find(|r| r.0 == p).map(|r| (r.1, r.2, r.3, r.4));
    // 3 rated pilots -> 3 places. Accuracy: 60 shots each -> 10/20 = 0.5, all tie.
    assert_eq!(get(a), Some((Some(1), Some(1), Some(1), Some(1))));
    assert_eq!(get(b), Some((Some(1), None, None, None)));
    assert_eq!(get(x), Some((Some(1), None, None, None)));
    assert_eq!(get(lone), None);
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM award_place WHERE round = $1").bind(round).fetch_one(&mut *c).await.unwrap();
    assert_eq!(kept, 4 + 1 + 1);
    tx.rollback().await.unwrap();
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

async fn account(c: &mut PgConnection, player: Uuid, sp: i64) {
    let mut pilot = vec![0u8; checks::SP_OFFSET + 8];
    checks::set_sp(&mut pilot, sp);
    sqlx::query("INSERT INTO accounts (xuid, faction, pilot) VALUES ($1, 'hsd', $2)").bind(player).bind(pilot).execute(c).await.unwrap();
}

/// K12: round end -> candidates, reset, prizes, supply points; choice with
/// every refusal; the automatic choice after turn 1.
#[tokio::test]
async fn db_carry_over_choice_and_automatic() {
    let Some(pool) = test_pool().await else { return };
    init_config();
    let _g = W821_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    let cfg = rules();
    let round = own_round();
    // H1 ranked HSD (4 active turns), H2 (3), P ranked PRF (3), Q one active turn.
    let (h1, h2, p, q) = (uid(), uid(), uid(), uid());
    for (pl, sp) in [(h1, 300_000), (h2, 55_555), (p, 8_000), (q, 50_000)] {
        account(c, pl, sp).await;
    }
    let t0 = utc(2027, 2, 1, 10, 0);
    for turn in 1..=3 {
        let at = t0 + Duration::hours(turn as i64);
        fight(c, (round, turn, 1), ("hsd", &[h1, h2]), ("prf", &[p]), "hsd", 100, 3 - (turn % 2) as i64, at).await;
    }
    fight(c, (round, 4, 1), ("prf", &[q]), ("hsd", &[h1]), "prf", 10, 1, t0 + Duration::hours(5)).await;
    settle(c, &cfg, round, t0 + Duration::hours(6)).await;
    for turn in 1..=4 {
        awards::turn_awards(c, round, turn).await.unwrap();
    }
    // Garage: H1 four Gen 1 (types 0, 1, 2, 8) and two Gen 2, Q one Gen 2 and one Gen 1.
    let mut h1_vts = Vec::new();
    for t in [0i16, 1, 2, 8] {
        h1_vts.push((t, give(c, h1, t, "hsd").await));
    }
    let g2a = give(c, h1, 24, "hsd").await; // Gen 2 (strong)
    let g2b = give(c, h1, 21, "hsd").await; // Gen 2 (strong, lower value)
    let q_vt = give(c, q, 12, "prf").await; // Prominence M2 (Gen 2)
    let q_g1 = give(c, q, 5, "prf").await; // PRF Gen 1

    // W924 I7: items stay with the pilot over the round change (ENH §7.6):
    // neither his record nor his item account is touched.
    sqlx::query("UPDATE accounts SET pilot = overlay(pilot PLACING $3 FROM $2) WHERE xuid = $1")
        .bind(h1)
        .bind(crate::campaign_core::items::ITEM_OFFSET as i32 + 1)
        .bind(vec![3u8, 0, 0, 0, 2])
        .execute(&mut *c)
        .await
        .unwrap();
    let mut h1_items = vec![0i16; crate::campaign_core::items::ITEM_COUNT];
    h1_items[0] = 3;
    h1_items[4] = 2;
    sqlx::query("INSERT INTO item_account (player_id, items) VALUES ($1, $2)").bind(h1).bind(&h1_items).execute(&mut *c).await.unwrap();

    let sum = carryover::round_end(c, crate::get_config(), round).await.unwrap();
    assert_eq!((sum.pilots, sum.ranked), (4, 3));
    let h1_pilot: Vec<u8> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1").bind(h1).fetch_one(&mut *c).await.unwrap();
    let kept = crate::campaign_core::items::items_of(&h1_pilot).unwrap();
    assert_eq!((kept[0], kept[4]), (3, 2), "the record keeps its items over the round change");
    let acct: Vec<i16> = sqlx::query_scalar("SELECT items FROM item_account WHERE player_id = $1").bind(h1).fetch_one(&mut *c).await.unwrap();
    assert_eq!(acct, h1_items, "the item account is kept over the round change");
    let new = round + 1;
    // The garage is empty except the round prizes: H1 place 1 HSD ->
    // Juggernaut (3), H2 place 2 -> round prize 2 (20); P place 1 PRF -> Quasar (15).
    let garage: Vec<(Uuid, i16)> = sqlx::query_as("SELECT xuid, \"type\" FROM garage WHERE xuid IN ($1, $2, $3, $4) ORDER BY \"type\"")
        .bind(h1)
        .bind(h2)
        .bind(p)
        .bind(q)
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(garage, vec![(h1, 3), (p, 15), (h2, 20)]);
    let rank: Vec<(Uuid, Option<i32>, Option<String>)> =
        sqlx::query_as("SELECT player_id, place, prize FROM round_rank WHERE round = $1 ORDER BY faction, place NULLS LAST")
            .bind(round)
            .fetch_all(&mut *c)
            .await
            .unwrap();
    assert_eq!(rank, vec![
        (h1, Some(1), Some("first".into())),
        (h2, Some(2), Some("top10".into())),
        (p, Some(1), Some("first".into())),
        (q, None, None)
    ]);
    // Supply points: 10 % (cap 20 000), HSD won the war tide: +5 000.
    let credits: Vec<(Uuid, String, i32)> =
        sqlx::query_as("SELECT player_id, reason, amount FROM sp_credit WHERE round = $1 ORDER BY amount DESC, reason")
            .bind(new)
            .fetch_all(&mut *c)
            .await
            .unwrap();
    assert_eq!(credits, vec![
        (h1, "carryover_sp".into(), 20_000),
        (h2, "carryover_sp".into(), 5_555),
        (h1, "winner_side".into(), 5_000),
        (h2, "winner_side".into(), 5_000),
        (p, "carryover_sp".into(), 800)
    ]);

    // Turn 1 of the new round ends at t1.
    let t1 = t0 + Duration::days(7);
    set_turn(c, new, 1, t1).await;
    let o = carryover::offer(c, h1, new).await.unwrap().unwrap();
    assert_eq!((o.ranked, o.winner_side, o.max_gen1, o.max_gen2, o.deadline), (true, true, 3, 1, Some(t1)));
    assert_eq!(o.candidates.len(), 6);
    assert_eq!(o.prize.as_ref().map(|x| x.0), Some(3));
    let json = serde_json::to_value(&o).unwrap();
    assert_eq!(json["candidates"][0]["type"], 8); // Gen 1 first, the highest value first
    assert_eq!(json["deadline"], t1.to_rfc3339());

    // Refusals change nothing.
    let now = t1 - Duration::hours(1);
    let four: Vec<(i16, i64)> = h1_vts.clone();
    assert_eq!(carryover::choose(c, h1, new, &four, now).await.unwrap(), Err(ChooseError::TooManyGen1));
    assert_eq!(carryover::choose(c, h1, new, &[(24, g2a), (21, g2b)], now).await.unwrap(), Err(ChooseError::TooManyGen2));
    assert_eq!(carryover::choose(c, h1, new, &[(12, q_vt)], now).await.unwrap(), Err(ChooseError::NotCandidate));
    assert_eq!(carryover::choose(c, h1, new, &[h1_vts[0], h1_vts[0]], now).await.unwrap(), Err(ChooseError::NotCandidate));
    assert_eq!(carryover::choose(c, h1, new, &[h1_vts[0]], t1).await.unwrap(), Err(ChooseError::TooLate));
    // Q has no rank: no Gen 2.
    assert_eq!(carryover::choose(c, q, new, &[(12, q_vt)], now).await.unwrap(), Err(ChooseError::TooManyGen2));
    assert_eq!(carryover::choose(c, uid(), new, &[], now).await.unwrap(), Err(ChooseError::NoCarryover));
    // H1 chooses 3 Gen 1 + Behemoth: in the garage at once, final.
    let pick = [h1_vts[0], h1_vts[1], h1_vts[3], (21, g2b)];
    assert_eq!(carryover::choose(c, h1, new, &pick, now).await.unwrap(), Ok(()));
    assert_eq!(carryover::choose(c, h1, new, &[], now).await.unwrap(), Err(ChooseError::Decided));
    let h1_garage: i64 = sqlx::query_scalar("SELECT count(*) FROM garage WHERE xuid = $1").bind(h1).fetch_one(&mut *c).await.unwrap();
    assert_eq!(h1_garage, 1 + 4);

    // End of turn 1: the change chooses for H2 (nothing to carry), Q (best Gen 1 only).
    assert_eq!(carryover::auto_decide(c, new, t1).await.unwrap(), 3);
    let decided: Vec<(Uuid, Option<String>)> =
        sqlx::query_as("SELECT player_id, decided FROM carryover WHERE round = $1 ORDER BY decided, player_id")
            .bind(new)
            .fetch_all(&mut *c)
            .await
            .unwrap();
    assert_eq!(decided.len(), 4);
    assert_eq!(decided.iter().filter(|d| d.1.as_deref() == Some("auto")).count(), 3);
    let q_garage: Vec<(i16, i64)> =
        sqlx::query_as("SELECT \"type\", \"serial\" FROM garage WHERE xuid = $1").bind(q).fetch_all(&mut *c).await.unwrap();
    assert_eq!(q_garage, vec![(5, q_g1)]);
    tx.rollback().await.unwrap();
}

/// One round in time lapse under the rules with the server's hooks: turn
/// awards every turn, round end with rank, prizes and carry-over, the
/// automatic choice at the end of turn 1 of the next round.
#[tokio::test]
async fn db_time_lapse_round_with_awards_and_carry_over() {
    let Some(pool) = test_pool().await else { return };
    init_config();
    let _g = W821_DB.lock().await;
    // W835: the server hooks run the war step (schema meta).
    let _m = super::meta_export_tests::META_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    super::meta_export_tests::isolate_meta(c).await;
    let cfg = rules();
    let round: i16 = 9832;
    let minutes = Some(10);
    let (h1, h2, p1, p2) = (uid(), uid(), uid(), uid());
    for pl in [h1, h2, p1, p2] {
        account(c, pl, 40_000).await;
    }
    let t0 = utc(2027, 3, 1, 6, 0);
    set_turn(c, round, 1, t0).await;
    for turn in 1..=8i16 {
        let period = takt::latest_period(c).await.unwrap().unwrap();
        assert_eq!((period.round, period.turn), (round, turn));
        let start = period.period - Duration::minutes(10);
        // HSD wins sector 1 every turn, PRF sector 2 from turn 5; 8 battles
        // of H1 in sector 1 in turn 8 (farm brake from the 7th).
        let n = if turn == 8 { 8 } else { 1 };
        for i in 0..n {
            fight(c, (round, turn, 1), ("hsd", &[h1, h2]), ("prf", &[p1, p2]), "hsd", 100, 2, start + Duration::seconds(30 + 50 * i)).await;
        }
        if turn >= 5 {
            fight(c, (round, turn, 2), ("prf", &[p1]), ("hsd", &[h2]), "prf", 100, 1, start + Duration::minutes(8)).await;
        }
        if turn == 3 {
            give(c, h1, 0, "hsd").await;
            give(c, p2, 5, "prf").await;
        }
        settle(c, &cfg, round, period.period).await;
        let r = takt::run_change(c, &ServerHooks, minutes, period.period).await.unwrap();
        assert!(matches!(r, ChangeOutcome::Changed { .. }), "turn {turn}: {r:?}");
        let awarded: i64 = sqlx::query_scalar("SELECT count(DISTINCT player_id) FROM award_place WHERE round = $1 AND turn = $2")
            .bind(round)
            .bind(turn)
            .fetch_one(&mut *c)
            .await
            .unwrap();
        // Losers without kills place nowhere; from turn 5 P1 wins sector 2, in
        // turn 8 everybody has 50+ shots (accuracy, all tied).
        let expected = [2, 2, 2, 2, 3, 3, 3, 4][usize::from(turn as u16 - 1)];
        assert_eq!(awarded, expected, "turn {turn}");
    }
    // Farm brake in turn 8: H1's kill points in sector 1 = 6 x 200 + 2 x 100.
    let kp: i64 = sqlx::query_scalar("SELECT stat4::bigint FROM leaderboard WHERE xuid = $1 AND round = $2 AND turn = 8 AND \"map\" = 1")
        .bind(h1)
        .bind(round)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(kp, 6 * 200 + 2 * 100);
    // Round end: all ranked (8 active turns), HSD won the war tide.
    let p = takt::latest_period(c).await.unwrap().unwrap();
    assert_eq!((p.round, p.turn), (round + 1, 1));
    let ranks: i64 = sqlx::query_scalar("SELECT count(*) FROM round_rank WHERE round = $1 AND place IS NOT NULL")
        .bind(round)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(ranks, 4);
    let prizes: Vec<i16> = sqlx::query_scalar("SELECT \"type\" FROM garage WHERE xuid IN ($1, $2, $3, $4) ORDER BY \"type\"")
        .bind(h1)
        .bind(h2)
        .bind(p1)
        .bind(p2)
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(prizes, vec![3, 12, 15, 20], "HSD Juggernaut + prize 2, PRF Quasar + prize 2");
    let winners: i64 = sqlx::query_scalar("SELECT count(*) FROM sp_credit WHERE round = $1 AND reason = 'winner_side'")
        .bind(round + 1)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(winners, 2);
    // Nobody chose: the change at the end of turn 1 carries the best over.
    let r = takt::run_change(c, &ServerHooks, minutes, p.period).await.unwrap();
    assert!(matches!(&r, ChangeOutcome::Changed { ran, .. } if ran.contains(&"carryover_auto")), "{r:?}");
    let carried: Vec<(Uuid, i16)> = sqlx::query_as(
        "SELECT player_id, \"type\" FROM carryover_vt WHERE round = $1 AND chosen ORDER BY \"type\"",
    )
    .bind(round + 1)
    .fetch_all(&mut *c)
    .await
    .unwrap();
    assert_eq!(carried, vec![(h1, 0), (p2, 5)]);
    tx.rollback().await.unwrap();
}
