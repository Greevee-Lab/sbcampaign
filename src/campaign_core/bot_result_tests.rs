// SPDX-License-Identifier: AGPL-3.0-only
//! W835 tests: K17 bot results (taking, settlement with the pairing, war
//! points, Elo anchors), the review points of the extension channel, and a
//! time lapse over two rounds with the open war, awards, carry-over, supply
//! and bot battles. Synthetic data only.

use super::battle::{self, Report};
use super::bot_plan::{self, CatalogEntry, PlanHuman, PlanInput, PlanSide, PlanSideRequest};
use super::bot_result::{self, BattleBots, BotRow, BotRules, HumanFacts, PendingBots, PlanFacts, check_report, settle_decision};
use super::checks::{self, ServerChecks};
use super::economy::SteelboundRules;
use super::meta_map::{Board, MetaMap, play_turn, rank_turn};
use super::meta_store;
use super::rating::{self, PlayerRating};
use super::takt::{self, ChangeOutcome, ServerHooks};
use super::takt_tests::{W821_DB, isolate, set_turn, utc};
use super::tests::test_pool;
use crate::core_api::{
    Provider, ResolvedIdentity,
    ext::{BotOutcome, BotResultReport, ExtCore, SideFaction, Winner},
};
use chrono::{DateTime, Duration, Utc};
use sqlx::{Acquire, PgConnection};
use std::collections::HashMap;
use uuid::Uuid;

pub(super) fn uid() -> Uuid {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    Uuid::from_u64_pair(0x5738_3335_0000_0000 | (nanos & 0xFFFF_FFFF), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

pub(super) fn rules() -> ServerChecks {
    ServerChecks { paired_results: true, rules: SteelboundRules { enabled: true }, ..Default::default() }
}

pub(super) fn identity(player: Uuid) -> ResolvedIdentity {
    ResolvedIdentity { identity_id: player, player_id: player, provider: Provider::Steelbound, external_id: "1".into(), created: false }
}

// ---- Pure: taking a report ---------------------------------------------------

fn facts(created: DateTime<Utc>) -> PlanFacts {
    PlanFacts {
        plan_id: Uuid::from_u128(7),
        host: Uuid::from_u128(1),
        created_at: created,
        round: 5,
        turn: 3,
        map: 0,
        sides: ["hsd", "prf"],
        humans: [1, 0],
        bot_vts: [vec![0, 1], vec![7, 7, 8]],
        strength: [Some(100), Some(110)],
        superseded: false,
    }
}

pub(super) fn bot(side: u8, vt: u16, kills: u16, losses: u16) -> BotOutcome {
    BotOutcome { side, vt_type: vt, kills, losses, bases: 0 }
}

fn report_for(f: &PlanFacts) -> BotResultReport {
    BotResultReport {
        plan_id: 0x55,
        fallback: false,
        winner: Winner::Side1,
        turn: f.turn,
        map: f.map as u8,
        factions: [SideFaction::Hsd, SideFaction::Prf],
        bots: vec![bot(0, 1, 0, 2), bot(1, 8, 1, 0), bot(0, 0, 0, 2), bot(1, 7, 1, 0), bot(1, 7, 1, 0)],
    }
}

/// H2: fallback never counts, the time window, turn/map/sides from the plan,
/// the bots of each side are exactly the plan's VTs (any order).
#[test]
fn bot_result_check_report_table() {
    let t = utc(2027, 2, 1, 12, 0);
    let f = facts(t);
    let ok = report_for(&f);
    let now = t + Duration::minutes(40);
    let rules = BotRules::default();
    assert_eq!(check_report(&f, &ok, now, &rules), Ok(()));
    let case = |change: &dyn Fn(&mut BotResultReport), at: DateTime<Utc>| {
        let mut r = ok.clone();
        change(&mut r);
        check_report(&f, &r, at, &rules)
    };
    // Follow-up review 1b: no result sooner than a plausible mission (5 min).
    assert_eq!(rules.min_battle_secs, 300);
    assert_eq!(case(&|_| {}, t + Duration::seconds(1)), Err("too_soon"));
    assert_eq!(case(&|_| {}, t + Duration::seconds(299)), Err("too_soon"));
    assert_eq!(case(&|_| {}, t + Duration::seconds(300)), Ok(()));
    // Follow-up review 2: a superseded plan takes no result.
    assert_eq!(check_report(&PlanFacts { superseded: true, ..f.clone() }, &ok, now, &rules), Err("superseded"));
    assert_eq!(case(&|r| r.fallback = true, now), Err("fallback"));
    assert_eq!(case(&|r| r.plan_id = 0, now), Err("fallback"));
    assert_eq!(case(&|_| {}, t + Duration::seconds(bot_result::RESULT_WINDOW_SECS + 1)), Err("expired"));
    assert_eq!(case(&|_| {}, t - Duration::seconds(1)), Err("expired"));
    assert_eq!(case(&|_| {}, t + Duration::seconds(bot_result::RESULT_WINDOW_SECS)), Ok(()));
    assert_eq!(case(&|r| r.turn = 4, now), Err("turn"));
    assert_eq!(case(&|r| r.map = 2, now), Err("map"));
    assert_eq!(case(&|r| r.factions = [SideFaction::Prf, SideFaction::Hsd], now), Err("sides"));
    assert_eq!(case(&|r| r.factions[1] = SideFaction::Rb, now), Err("sides"));
    assert_eq!(case(&|r| r.bots[1].vt_type = 9, now), Err("vts_not_plan"));
    assert_eq!(case(&|r| { r.bots.pop(); }, now), Err("vts_not_plan"), "a bot missing");
    assert_eq!(case(&|r| r.bots.push(bot(0, 0, 0, 0)), now), Err("vts_not_plan"), "a bot too many");
    assert_eq!(case(&|r| r.bots.push(bot(2, 0, 0, 0)), now), Err("bot_side"));
    assert_eq!(case(&|r| r.winner = Winner::Draw, now), Ok(()), "a draw (time end with equal points) is taken");
}

// ---- Pure: settlement ----------------------------------------------------------

const HOST: Uuid = Uuid::from_u64_pair(0, 0xA1);

fn pending(winner: i16, humans: [usize; 2], bots: &[(usize, i64, i64)]) -> PendingBots {
    PendingBots {
        result_id: 1,
        plan_id: Uuid::from_u128(9),
        host: HOST,
        winner,
        sides: ["hsd", "prf"],
        humans,
        bots: bots
            .iter()
            .enumerate()
            .map(|(i, &(side, kills, losses))| BotRow { idx: i as i16, side, vt_type: if side == 0 { 0 } else { 7 }, kills, losses })
            .collect(),
    }
}

fn human(player: Uuid, faction: &str, won: bool, kills: i64, losses: i64) -> (Report, HumanFacts) {
    (Report { faction: faction.into(), won: Some(won), declared_side: None }, HumanFacts { player_id: player, won: Some(won), kills, losses })
}

fn split(v: Vec<(Report, HumanFacts)>) -> (Vec<Report>, Vec<HumanFacts>) {
    v.into_iter().unzip()
}

/// 1 human + 2 bots against 3 bots: the bots' side becomes the second party
/// (one report for the side); win, loss and draw (time end) as the bots say.
#[test]
fn bot_result_settle_one_human_against_bots() {
    let bots_lose = [(0, 1, 0), (0, 1, 0), (1, 0, 2), (1, 0, 2), (1, 0, 1)];
    let (r, h) = split(vec![human(HOST, "hsd", true, 2, 1)]);
    let d = settle_decision(&pending(1, [1, 0], &bots_lose), &r, &h).unwrap();
    assert_eq!((d.decision.outcome, d.decision.winner, d.decision.draw), (battle::Outcome::Scored, Some("hsd"), false));
    assert_eq!(d.bot_parties, vec![1]);
    assert_eq!(d.decision.agrees[0], true);

    let bots_win = [(0, 0, 2), (0, 0, 2), (1, 1, 0), (1, 1, 0), (1, 1, 0)];
    let (r, h) = split(vec![human(HOST, "hsd", false, 0, 1)]);
    let d = settle_decision(&pending(2, [1, 0], &bots_win), &r, &h).unwrap();
    assert_eq!((d.decision.outcome, d.decision.winner), (battle::Outcome::Scored, Some("prf")));

    // W849: a draw is a time end with equal points (result code 2); the
    // host reports no win.
    let d = settle_decision(&pending(0, [1, 0], &bots_win), &r, &h).unwrap();
    assert_eq!((d.decision.outcome, d.decision.winner, d.decision.draw), (battle::Outcome::Scored, None, true));
}

/// Cross-checks with the humans' reports: every refusal reason.
#[test]
fn bot_result_settle_refusals() {
    let bots = [(0, 1, 0), (0, 1, 0), (1, 0, 2), (1, 0, 2), (1, 0, 1)];
    let p = pending(1, [1, 0], &bots);
    // The host's own report contradicts his bot result.
    let (r, h) = split(vec![human(HOST, "hsd", false, 0, 1)]);
    assert_eq!(settle_decision(&p, &r, &h), Err("host_disagrees"));
    // No report of the host in the battle.
    let (r, h) = split(vec![human(Uuid::from_u128(5), "hsd", true, 0, 1)]);
    assert_eq!(settle_decision(&p, &r, &h), Err("no_host_report"));
    // Host without the ten stats.
    let r = vec![Report { faction: "hsd".into(), won: None, declared_side: None }];
    let h = vec![HumanFacts { player_id: HOST, won: None, kills: 0, losses: 0 }];
    assert_eq!(settle_decision(&p, &r, &h), Err("host_no_result"));
    // A pilot of a side that is not in the plan.
    let (r, h) = split(vec![human(HOST, "hsd", true, 0, 1), human(Uuid::from_u128(6), "rb", false, 0, 1)]);
    assert_eq!(settle_decision(&p, &r, &h), Err("side_not_in_plan"));
    // More reporting humans than the plan had.
    let (r, h) = split(vec![human(HOST, "hsd", true, 0, 1), human(Uuid::from_u128(6), "hsd", true, 0, 1)]);
    assert_eq!(settle_decision(&p, &r, &h), Err("more_humans_than_plan"));
    // Every human reported: kills of both sides above their losses.
    let (r, h) = split(vec![human(HOST, "hsd", true, 4, 0)]);
    assert_eq!(settle_decision(&p, &r, &h), Err("kills_exceed_losses"), "4 + 2 kills, 0 + 5 losses");
    // Not every human of the plan reported: the sums are incomplete, no check.
    let p2 = pending(1, [2, 0], &[(0, 1, 0), (1, 0, 2), (1, 0, 2), (1, 0, 1)]);
    assert!(settle_decision(&p2, &r, &h).is_ok());
}

/// Humans on both sides decide; the bots must agree. Annulled stays
/// annulled; an unpaired battle without bots on the silent side stays
/// unpaired.
#[test]
fn bot_result_settle_with_humans_on_both_sides() {
    let q = Uuid::from_u128(6);
    let both = pending(1, [1, 1], &[(0, 1, 0), (0, 1, 0), (1, 0, 2), (1, 0, 2)]);
    let (r, h) = split(vec![human(HOST, "hsd", true, 1, 1), human(q, "prf", false, 0, 1)]);
    let d = settle_decision(&both, &r, &h).unwrap();
    assert_eq!((d.decision.winner, d.bot_parties.len()), (Some("hsd"), 0), "the humans paired the battle");
    // Both humans lost (draw for the pairing), the bots say PRF won.
    let p = pending(2, [1, 1], &[(0, 1, 0), (0, 1, 0), (1, 0, 2), (1, 0, 2)]);
    let (r, h) = split(vec![human(HOST, "hsd", false, 0, 1), human(q, "prf", false, 0, 1)]);
    assert_eq!(settle_decision(&p, &r, &h), Err("disagrees"));
    // Both claim the win: tie, annulled.
    let (r, h) = split(vec![human(HOST, "hsd", true, 0, 1), human(q, "prf", true, 0, 1)]);
    assert_eq!(settle_decision(&both, &r, &h), Err("annulled"));
    // PRF's human did not report and PRF has no bots: nothing to pair with.
    let lone = pending(1, [1, 1], &[(0, 1, 0), (0, 1, 0)]);
    let (r, h) = split(vec![human(HOST, "hsd", true, 0, 1)]);
    assert_eq!(settle_decision(&lone, &r, &h), Err("unpaired"));
    // Follow-up review 1d: the plan had a PRF human who did not report (an
    // abort?); PRF's bots do not stand in for him, the battle stays unpaired.
    let silent = pending(1, [1, 1], &[(0, 1, 0), (0, 1, 0), (1, 0, 2), (1, 0, 2)]);
    assert_eq!(settle_decision(&silent, &r, &h), Err("unpaired"));
}

/// W849 (RE W848 §3): war points of bots like the game counts a side: a
/// plan side without humans that wins gets 60 once, bots on a side with
/// humans and losing or drawing sides get 0; never taken from what the host
/// reported (follow-up review 1a).
#[test]
fn bot_result_war_points_per_side() {
    let d = BotRules::default();
    assert_eq!((d.win_war_points, d.bot_only_per_turn), (60, 6));
    // Pure bot side (PRF, no humans in the plan) wins: 60 once, not per bot.
    let p = pending(2, [1, 0], &[(0, 0, 2), (0, 0, 2), (1, 1, 0), (1, 1, 0), (1, 1, 0)]);
    assert_eq!(bot_result::bot_war_points(&p, &d), vec![0, 0, 60, 0, 0]);
    assert_eq!(bot_result::bot_war_points(&p, &d).iter().sum::<i64>(), 60);
    let r = BotRules { win_war_points: 40, ..d };
    assert_eq!(bot_result::bot_war_points(&p, &r), vec![0, 0, 40, 0, 0]);
    // Mixed side wins (the host's HSD side: 1 human + 2 bots): bots 0, the
    // humans' own reports bring the side its points.
    let mixed = pending(1, [1, 0], &[(0, 1, 0), (0, 1, 0), (1, 0, 2), (1, 0, 2)]);
    assert_eq!(bot_result::bot_war_points(&mixed, &d), vec![0, 0, 0, 0]);
    // Humans on both sides: bots never get war points.
    let both = pending(2, [1, 1], &[(0, 0, 1), (1, 1, 0)]);
    assert_eq!(bot_result::bot_war_points(&both, &d), vec![0, 0]);
    // Draw (time end with equal points): nobody won, 0.
    let dr = pending(0, [1, 0], &[(0, 0, 1), (1, 0, 1)]);
    assert_eq!(bot_result::bot_war_points(&dr, &d), vec![0, 0]);
    // Configuration in [campaign], with bounds: at most 60 for a side;
    // bot_loss_war_points was removed (0 is still accepted).
    let t: toml::Table = "bot_win_war_points = 50\nbot_min_battle_secs = 600\nbot_only_battles_per_turn = 3\nbot_loss_war_points = 0".parse().unwrap();
    let c = BotRules::from_campaign(&t).unwrap();
    assert_eq!((c.win_war_points, c.min_battle_secs, c.bot_only_per_turn), (50, 600, 3));
    assert!(BotRules::from_campaign(&"bot_win_war_points = 61".parse().unwrap()).is_err());
    assert!(BotRules::from_campaign(&"bot_loss_war_points = 5".parse().unwrap()).is_err());
    assert!(BotRules::from_campaign(&"bot_min_battle_secs = -1".parse().unwrap()).is_err());
}

/// Elo with bot anchors (§12.1): a new player (1379) with two veteran bots
/// against three veteran bots: with c = 3.5 the VT sums count (W840); with
/// c = 0 it expects 50 %, a win is +20 (K 40), a draw 0.
#[test]
fn bot_result_elo_with_bot_anchors() {
    let table = super::bot_strength::table();
    let at = utc(2027, 2, 1, 12, 0);
    let pilots = [battle::ScoredPilot { player_id: HOST, side: Some("hsd".into()), vt_type: Some(0) }];
    let bots = BattleBots {
        plan_id: Uuid::from_u128(42),
        sides: ["prf".into(), "hsd".into()],
        count: [3, 2],
        strength: [Some(100), Some(100)],
        vt_sum: [60, 20],
        vt_types: [vec![7, 7, 7], vec![0, 0]],
        bot_only: true,
    };
    let b = battle::rated_battle(1, at, Some("hsd"), false, &pilots, Some(&bots)).unwrap();
    assert_eq!(b.plan_id, Some(Uuid::from_u128(42)));
    assert!(!b.human_paired && !b.tracks_combat_values(), "M1: a bot party never moves the combat values");
    // Sides in the order HSD, PRF whatever the plan's order.
    assert_eq!((b.sides[0].humans.clone(), b.sides[0].bots, b.sides[0].bot_strength), (vec![HOST], 2, Some(100)));
    assert_eq!((b.sides[1].humans.len(), b.sides[1].bots, b.sides[1].bot_strength), (0, 3, Some(100)));
    assert_eq!((b.sides[0].vt_sum, b.sides[1].vt_sum), (10 + 20, 60));
    // The rule of W840 (a table without `[vt_combat]`, W852): c x value.
    let ct = super::bot_strength::StrengthTable { vt_combat: None, ..table.clone() };
    let u = rating::rate_battle(&ct, &b, &HashMap::new(), None).unwrap();
    assert_eq!(u.len(), 1, "bots are anchors, never rated");
    // Equal teams; the VT sums 30 against 60 (3 per side) give c x (-10) =
    // -35 Elo with c = 3.5 (W840): E = 45.0 %, a win +22.0, a draw +2.0.
    let e = 1.0 / (1.0 + 10f64.powf(35.0 / 400.0));
    assert!((u[0].expected - e).abs() < 1e-9, "{}", u[0].expected);
    assert!((e - 0.4498).abs() < 1e-4, "{e}");
    assert!((u[0].after - (1379.0 + 40.0 * (1.0 - e))).abs() < 1e-9, "{}", u[0].after);
    let draw = battle::rated_battle(1, at, None, true, &pilots, Some(&bots)).unwrap();
    let u = rating::rate_battle(&ct, &draw, &HashMap::new(), None).unwrap();
    assert!((u[0].after - (1379.0 + 40.0 * (0.5 - e))).abs() < 1e-9);
    // Without c (the concept's example before the bot lab): 50 %, +20, draw 0.
    let c0 = super::bot_strength::StrengthTable { vt_factor: 0.0, ..ct.clone() };
    let u = rating::rate_battle(&c0, &b, &HashMap::new(), None).unwrap();
    assert!((u[0].expected - 0.5).abs() < 1e-9);
    assert!((u[0].after - (1379.0 + 20.0)).abs() < 1e-9, "{}", u[0].after);
    // A strong player (1600, not provisional) against the same bots: E > 50 %, a win brings less.
    let strong: HashMap<Uuid, PlayerRating> =
        [(HOST, PlayerRating { rating: 1600.0, games: 50, provisional_left: 0, updated_at: Some(at) })].into();
    let u = rating::rate_battle(&ct, &b, &strong, None).unwrap();
    assert!(u[0].expected > 0.5 && u[0].after - 1600.0 < 10.0, "{u:?}");
    // W852: with combat values the VT types count, not the values: in the
    // W852 table Vitzh + 2 Vitzh against 3 Decider are all Gen 1 (0) -> 50 %.
    assert_eq!((b.sides[0].vt_types.clone(), b.sides[1].vt_types.clone()), (vec![0, 0, 0], vec![7, 7, 7]));
    let u = rating::rate_battle(super::bot_plan_tests::w852_table(), &b, &HashMap::new(), None).unwrap();
    assert!((u[0].expected - 0.5).abs() < 1e-12, "{}", u[0].expected);
    // W865: measured values (built-in table): Decider -205.2 per member, so
    // the Vitzh side is the favourite, D = 205.2.
    let decider = table.vt_combat.as_ref().unwrap().seeds[7];
    assert!((decider + 205.17).abs() < 0.01, "{decider}");
    let u = rating::rate_battle(table, &b, &HashMap::new(), None).unwrap();
    assert!((u[0].expected - super::bot_strength::win_chance(-decider)).abs() < 1e-12, "{}", u[0].expected);
}

// ---- Database helpers ------------------------------------------------------------

pub(super) fn catalog() -> Vec<CatalogEntry> {
    let e = |t: u16, side: PlanSide| CatalogEntry { vt_type: t, side, release_turn: 1 };
    vec![e(0, PlanSide::Hsd), e(1, PlanSide::Hsd), e(2, PlanSide::Hsd), e(7, PlanSide::Prf), e(8, PlanSide::Prf), e(9, PlanSide::Prf), e(26, PlanSide::Rb), e(27, PlanSide::Rb)]
}

/// A stored plan in the caller's transaction (as `bot_plan_linked` stores
/// it): host alone on side 0 with `bots0` bots, `bots1` bots on side 1.
#[allow(clippy::too_many_arguments)]
pub(super) async fn store_plan(
    c: &mut PgConnection,
    host: Uuid,
    (round, turn, map): (i16, i16, i16),
    sides: [PlanSide; 2],
    host_vt: u16,
    bots: [u8; 2],
    created: DateTime<Utc>,
) -> (u64, bot_plan::BotPlan) {
    let request = bot_plan::BotPlanRequest {
        turn: turn as u16,
        sides: [
            PlanSideRequest { side: sides[0], humans: vec![PlanHuman { player_id: host, vt_type: host_vt }], bot_slots: bots[0] },
            PlanSideRequest { side: sides[1], humans: vec![], bot_slots: bots[1] },
        ],
    };
    let input = PlanInput { request, elo: HashMap::new(), catalog: catalog(), sorties: [HashMap::new(), HashMap::new()], combat: None };
    let plan_id = loop {
        let id: Uuid = sqlx::query_scalar("SELECT gen_random_uuid()").fetch_one(&mut *c).await.unwrap();
        if bot_plan::wire_id_of(id) != 0 {
            break id;
        }
    };
    let table = super::bot_strength::table();
    let plan = bot_plan::compute_plan(&input, table, plan_id).unwrap();
    sqlx::query(
        "INSERT INTO battle_plan (plan_id, created_at, host_player_id, round, turn, table_version, win_chance, at_limit,
                                  input, plan, wire_id, request_key, \"map\")
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::jsonb, $10::jsonb, $11, 'test', $12)",
    )
    .bind(plan_id)
    .bind(created)
    .bind(host)
    .bind(round)
    .bind(turn)
    .bind(&plan.table_version)
    .bind(plan.win_chance)
    .bind(plan.at_limit)
    .bind(bot_plan::input_to_json(&input).to_string())
    .bind(bot_plan::plan_to_json(&plan).to_string())
    .bind(bot_plan::wire_id_of(plan_id) as i64)
    .bind(map)
    .execute(&mut *c)
    .await
    .unwrap();
    (bot_plan::wire_id_of(plan_id), plan)
}

pub(super) fn side_faction(s: PlanSide) -> SideFaction {
    match s {
        PlanSide::Hsd => SideFaction::Hsd,
        PlanSide::Prf => SideFaction::Prf,
        PlanSide::Rb => SideFaction::Rb,
    }
}

/// The host's report of the plan's bots: winners kill one each, losers lose two each.
pub(super) fn bot_report(wire: u64, plan: &bot_plan::BotPlan, sides: [PlanSide; 2], map: i16, winner: Winner) -> BotResultReport {
    let won = |i: usize| matches!((winner, i), (Winner::Side0, 0) | (Winner::Side1, 1));
    let mut bots = Vec::new();
    for i in 0..2 {
        for &vt in &plan.sides[i].bot_vts {
            bots.push(if won(i) { bot(i as u8, vt, 1, 0) } else { bot(i as u8, vt, 0, 2) });
        }
    }
    BotResultReport { plan_id: wire, fallback: false, winner, turn: plan.turn, map: map as u8, factions: sides.map(side_faction), bots }
}

/// The ten stats of one report (kills at 2, losses at 4, win at 5, one mission at 6).
pub(super) fn stats(won: bool, kills: i64) -> Vec<i64> {
    vec![10, 20, kills, kills * 100, 1, i64::from(won), 1, 0, 0, 2]
}

pub(super) async fn report(c: &mut PgConnection, key: (i16, i16, i16), player: Uuid, faction: &str, kind: &str, points: Vec<i64>, at: DateTime<Utc>) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO gateway_result (identity_id, player_id, kind, round, turn, \"map\", faction, points, at)
         VALUES ($1, $1, $2, $3, $4, $5, $6::faction, $7, $8) RETURNING result_id",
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

pub(super) async fn account(c: &mut PgConnection, player: Uuid, faction: &str) {
    let mut pilot = vec![0u8; checks::SP_OFFSET + 8];
    checks::set_sp(&mut pilot, 40_000);
    sqlx::query("INSERT INTO accounts (xuid, faction, pilot) VALUES ($1, $2::faction, $3)")
        .bind(player)
        .bind(faction)
        .bind(pilot)
        .execute(c)
        .await
        .unwrap();
}

pub(super) async fn tide(c: &mut PgConnection, round: i16, wartide_map: i16) -> (i64, i64, i64) {
    sqlx::query_as("SELECT coalesce(sum(hsd), 0)::bigint, coalesce(sum(prf), 0)::bigint, coalesce(sum(rb), 0)::bigint FROM wartide WHERE round = $1 AND \"map\" = $2")
        .bind(round)
        .bind(wartide_map)
        .fetch_one(c)
        .await
        .unwrap()
}

async fn audit_details(c: &mut PgConnection, action: &str, player: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT detail FROM audit_log WHERE source = 'bot-result' AND action = $1 AND player_id = $2 ORDER BY audit_id")
        .bind(action)
        .bind(player)
        .fetch_all(c)
        .await
        .unwrap()
}

// ---- Database: taking and settlement ----------------------------------------------

/// H2 in the database: only the host's own plan (wire id AND host), once per
/// plan, fallback never; then the settlement counts the bots: the battle is
/// scored, the bots' war points go to the war tide, the plan is in the Elo
/// input; a contradicting report is rejected with an audit row.
#[tokio::test]
async fn db_bot_result_taken_once_and_counted() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = super::battle_tests::own_round();
    let (host, other) = (uid(), uid());
    let t0 = utc(2027, 4, 5, 6, 0);
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let (wire, plan) = store_plan(c, host, (round, 2, 1), sides, 0, [2, 3], t0).await;
    let now = t0 + Duration::minutes(30);
    let ok = bot_report(wire, &plan, sides, 1, Winner::Side1);

    async fn take(c: &mut PgConnection, who: Uuid, r: BotResultReport, now: DateTime<Utc>) -> Result<i64, &'static str> {
        bot_result::take_on(c, &identity(who), &r, now, &BotRules::default()).await.unwrap()
    }
    assert_eq!(take(c, other, ok.clone(), now).await, Err("unknown_plan"), "another host cannot use the plan id");
    assert_eq!(take(c, host, ok.clone(), t0 + Duration::seconds(1)).await, Err("too_soon"), "1 s after the plan");
    assert_eq!(take(c, host, BotResultReport { plan_id: wire ^ 1, ..ok.clone() }, now).await, Err("unknown_plan"));
    assert_eq!(take(c, host, BotResultReport { fallback: true, ..ok.clone() }, now).await, Err("fallback"));
    assert_eq!(take(c, host, BotResultReport { plan_id: 0, ..ok.clone() }, now).await, Err("fallback"));
    let mut wrong = ok.clone();
    wrong.bots[0].vt_type = 31;
    assert_eq!(take(c, host, wrong, now).await, Err("vts_not_plan"));
    assert!(take(c, host, ok.clone(), now).await.is_ok());
    assert_eq!(take(c, host, ok.clone(), now).await, Err("duplicate"), "one result per plan");
    let refused = audit_details(c, "bot_result_refused", host).await;
    assert_eq!(refused.len(), 6, "{refused:?}");
    assert!(refused.iter().any(|d| d.ends_with("vts_not_plan")) && refused.iter().any(|d| d.ends_with("duplicate")));
    assert_eq!(audit_details(c, "bot_result_refused", other).await.len(), 1);

    // The host's own report (he lost, 30 war points for HSD) 20 s later.
    let at = now + Duration::seconds(20);
    report(c, (round, 2, 1), host, "hsd", "user_points", stats(false, 0), at).await;
    report(c, (round, 2, 1), host, "hsd", "mission_points", vec![30], at).await;
    let before = tide(c, round, 1 + 3).await;
    let n = battle::settle_due_on(c, &cfg, at + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    assert_eq!(n, 1);
    let (outcome, winner, elo): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT outcome, winner::text, elo FROM battle WHERE round = $1").bind(round).fetch_one(&mut *c).await.unwrap();
    assert_eq!((outcome.as_str(), winner.as_deref(), elo.as_deref()), ("scored", Some("prf"), Some("due")), "bots paired the battle");
    let status: String = sqlx::query_scalar("SELECT status FROM bot_result WHERE host_player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    assert_eq!(status, "counted");
    // War points (no human opponent): the host's own report counts as fixed
    // 0 for a loss (not his 30), his bots 0 each; W849: the winning PRF side
    // without humans gets 60 once (not 60 per bot).
    let after = tide(c, round, 1 + 3).await;
    assert_eq!((after.0 - before.0, after.1 - before.1, after.2 - before.2), (0, 60, 0));
    let battle_id: i64 = sqlx::query_scalar("SELECT battle_id FROM battle WHERE round = $1").bind(round).fetch_one(&mut *c).await.unwrap();
    let bots = bot_result::counted_for(c, battle_id).await.unwrap().unwrap();
    assert_eq!((bots.count, bots.sides.clone()), ([2, 3], ["hsd".to_owned(), "prf".to_owned()]));
    assert_eq!(bots.strength, [plan.sides[0].bot_strength, plan.sides[1].bot_strength]);
    // A bot-only battle: counted for the purchase limits, not for awards or claims (third review).
    let rated: i64 = sqlx::query_scalar("SELECT count(*) FROM battle_scored_pilot WHERE player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    let counted: i64 = sqlx::query_scalar("SELECT count(*) FROM battle_counted_pilot WHERE player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    assert_eq!((rated, counted), (0, 1));

    // A second plan: the host claims the win in his report, the bots say PRF won.
    let (wire2, plan2) = store_plan(c, host, (round, 3, 2), sides, 0, [2, 3], t0 + Duration::hours(1)).await;
    let now2 = t0 + Duration::hours(1) + Duration::minutes(20);
    let r2 = bot_report(wire2, &plan2, sides, 2, Winner::Side1);
    assert!(bot_result::take_on(c, &identity(host), &r2, now2, &BotRules::default()).await.unwrap().is_ok());
    report(c, (round, 3, 2), host, "hsd", "user_points", stats(true, 2), now2).await;
    report(c, (round, 3, 2), host, "hsd", "mission_points", vec![100], now2).await;
    battle::settle_due_on(c, &cfg, now2 + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    let (outcome, note): (String, String) =
        sqlx::query_as("SELECT outcome, note FROM battle WHERE round = $1 AND turn = 3").bind(round).fetch_one(&mut *c).await.unwrap();
    assert_eq!((outcome.as_str(), note.as_str()), ("unpaired", "one_side"), "rejected bots do not pair the battle");
    let rejected = audit_details(c, "bot_result_rejected", host).await;
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].ends_with("host_disagrees"), "{rejected:?}");
    assert_eq!(tide(c, round, 2 + 6).await, (0, 0, 0), "no war points from an unpaired battle");

    // A result whose host never reports: unmatched after the window, audited.
    let (wire3, plan3) = store_plan(c, host, (round, 4, 3), sides, 0, [2, 3], t0 + Duration::hours(2)).await;
    let now3 = t0 + Duration::hours(2) + Duration::minutes(10);
    assert!(bot_result::take_on(c, &identity(host), &bot_report(wire3, &plan3, sides, 3, Winner::Side0), now3, &BotRules::default()).await.unwrap().is_ok());
    battle::settle_due_on(c, &cfg, now3 + Duration::seconds(300), Some(round)).await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM bot_result WHERE plan_id = $1").bind(plan3.plan_id).fetch_one(&mut *c).await.unwrap();
    assert_eq!(status, "unmatched");
    tx.rollback().await.unwrap();
}

/// Follow-up reviews 1 and 2 (the proof of the review): one host with 4 bots
/// against 5 bots. A result 1 s after the plan is refused; a real one counts
/// fixed 60 for the host (not his 10 000); W849: his bots on his side get 0
/// (a side gets at most 60). From the 7th bot-only battle of the turn on the
/// battle is scored for the Elo only: no war points, not ranked. At most
/// 6 x 60 per turn.
#[tokio::test]
async fn db_bot_result_single_host_cannot_farm() {
    let Some(pool) = test_pool().await else { return };
    let core = super::tests::core_pool(&pool).await;
    let host = uid();
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(host).execute(&core).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = super::battle_tests::own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = utc(2027, 4, 12, 6, 0);
    let mut ids = Vec::new();
    for i in 0..7i64 {
        let created = t0 + Duration::minutes(15 * i);
        let (wire, plan) = store_plan(c, host, (round, 2, 1), sides, 0, [4, 5], created).await;
        let r = bot_report(wire, &plan, sides, 1, Winner::Side0);
        if i == 0 {
            let soon = bot_result::take_on(c, &identity(host), &r, created + Duration::seconds(1), &BotRules::default()).await.unwrap();
            assert_eq!(soon, Err("too_soon"));
        }
        let at = created + Duration::minutes(6);
        assert!(bot_result::take_on(c, &identity(host), &r, at, &BotRules::default()).await.unwrap().is_ok());
        report(c, (round, 2, 1), host, "hsd", "user_points", stats(true, 2), at + Duration::seconds(2)).await;
        report(c, (round, 2, 1), host, "hsd", "mission_points", vec![10_000], at + Duration::seconds(2)).await;
        battle::settle_due_on(c, &cfg, at + Duration::seconds(2 + takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
        let (id, outcome, ranked): (i64, String, bool) =
            sqlx::query_as("SELECT battle_id, outcome, ranked FROM battle WHERE round = $1 ORDER BY opened_at DESC LIMIT 1")
                .bind(round)
                .fetch_one(&mut *c)
                .await
                .unwrap();
        assert_eq!((outcome.as_str(), ranked), ("scored", i < 6), "battle {i}");
        ids.push(id);
        let tide_now = tide(c, round, 1 + 3).await;
        let full = i.min(5) + 1;
        assert_eq!(tide_now, (full * 60, 0, 0), "battle {i}: host 60 (not 10 000), his 4 bots 0 (W849); nothing over the cap");
    }
    let scored: i64 = sqlx::query_scalar("SELECT count(*) FROM battle_scored_pilot WHERE player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    assert_eq!(scored, 0, "bot-only battles: no awards, round rank, underdog activity");
    let counted: i64 = sqlx::query_scalar("SELECT count(*) FROM battle_counted_pilot WHERE player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    assert_eq!(counted, 6, "purchase limits and (W852) claims count the battles up to the cap");
    let note: Option<String> = sqlx::query_scalar("SELECT note FROM bot_result WHERE battle_id = $1").bind(ids[6]).fetch_one(&mut *c).await.unwrap();
    assert_eq!(note.as_deref(), Some("over_cap"));
    let dropped: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'war_points_dropped' AND player_id = $1 AND detail LIKE '%bot_cap'",
    )
    .bind(host)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(dropped, 1);
    // Elo with bot anchors also over the cap.
    battle::rate_due_on(c, &core, super::bot_strength::table()).await.unwrap();
    let elo: String = sqlx::query_scalar("SELECT elo FROM battle WHERE battle_id = $1").bind(ids[6]).fetch_one(&mut *c).await.unwrap();
    assert_eq!(elo, "done");
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM rating_event WHERE player_id = $1 AND plan_id IS NOT NULL")
        .bind(host)
        .fetch_one(&core)
        .await
        .unwrap();
    assert_eq!(events, 7);
    // M1 (security review 13.12.2026): the bots had VT types, yet no battle of
    // the farm (neither under nor over the cap) moved the combat values.
    let bot_vts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM bot_result_bot b JOIN bot_result r ON r.result_id = b.result_id WHERE r.battle_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert!(bot_vts > 0, "the farm's bots have VT types");
    let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM vt_rating_event WHERE battle_id = ANY($1)")
        .bind(&ids)
        .fetch_one(&core)
        .await
        .unwrap();
    assert_eq!(moved, 0, "bot battles never move the combat values");
    tx.rollback().await.unwrap();
}

/// Third review: what a bot-only battle does (FORK.md "Bot results").
/// A solo host with 4 bots against 5 bots reports absurd stats and 10 000
/// war points and wins: fixed 60 war points for the side (W849: his bots 0), the Elo with bot
/// anchors, one battle for the purchase limits and (W852, user decision
/// 12.12.2026) for the claims; nothing in the ranking (leaderboard), turn
/// awards, round rank, active pilots or underdog activity.
#[tokio::test]
async fn db_bot_only_battle_effects() {
    use super::{awards, economy};
    let Some(pool) = test_pool().await else { return };
    let core = super::tests::core_pool(&pool).await;
    let host = uid();
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(host).execute(&core).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    account(c, host, "hsd").await;
    let cfg = rules();
    let round = super::battle_tests::own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = utc(2027, 4, 26, 6, 0);
    let (wire, plan) = store_plan(c, host, (round, 2, 1), sides, 0, [4, 5], t0).await;
    let at = t0 + Duration::minutes(8);
    assert!(bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, 1, Winner::Side0), at, &BotRules::default()).await.unwrap().is_ok());
    // hits, shots, kills, kill points, losses, win, mission, base captures, captures, last
    let absurd = vec![100_000, 100_000, 0, 100_000, 100_000, 1, 1, 50, 50, 100_000];
    report(c, (round, 2, 1), host, "hsd", "user_points", absurd, at).await;
    report(c, (round, 2, 1), host, "hsd", "mission_points", vec![10_000], at).await;
    battle::settle_due_on(c, &cfg, at + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    let (id, outcome, ranked, bot_only, elo): (i64, String, bool, bool, Option<String>) =
        sqlx::query_as("SELECT battle_id, outcome, ranked, bot_only, elo FROM battle WHERE round = $1").bind(round).fetch_one(&mut *c).await.unwrap();
    assert_eq!((outcome.as_str(), ranked, bot_only, elo.as_deref()), ("scored", true, true, Some("due")));
    // War: fixed 60 for the host (not 10 000); W849: his 4 bots 0 (a side gets at most 60).
    assert_eq!(tide(c, round, 1 + 3).await, (60, 0, 0));
    // Ranking/statistics: nothing booked.
    let lb: i64 = sqlx::query_scalar("SELECT count(*) FROM leaderboard WHERE xuid = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    assert_eq!(lb, 0, "no ranking points");
    // Turn awards, round rank, active pilots, underdog: the battle is not there.
    assert!(!awards::turn_stats(c, round, 2).await.unwrap().iter().any(|s| s.player == host));
    awards::turn_awards(c, round, 2).await.unwrap();
    let places: i64 = sqlx::query_scalar("SELECT count(*) FROM award_place WHERE player_id = $1").bind(host).fetch_one(&mut *c).await.unwrap();
    assert_eq!(places, 0);
    assert!(!awards::round_entries(c, round).await.unwrap().iter().any(|e| e.player == host));
    assert!(!economy::rated_battles_by_pilot(c, round, 2).await.unwrap().iter().any(|r| r.0 == host), "no active pilot");
    // W852: the claims count it (an active turn).
    assert!(economy::claim_battles_by_pilot(c, round, 2).await.unwrap().iter().any(|r| r.0 == host && r.2 == 1), "claim activity");
    assert!(economy::rated_battles_by_side(c, round, 2).await.unwrap().is_empty(), "no underdog activity");
    // Purchase limits: one battle.
    assert_eq!(economy::rated_battles(c, host, crate::client::Faction::Hsd, round, 2).await.unwrap(), 1);
    // Elo with bot anchors.
    battle::rate_due_on(c, &core, super::bot_strength::table()).await.unwrap();
    let ev: (Option<Uuid>, f64) = sqlx::query_as("SELECT plan_id, result FROM rating_event WHERE player_id = $1 AND battle_id = $2")
        .bind(host)
        .bind(id)
        .fetch_one(&core)
        .await
        .unwrap();
    assert_eq!(ev, (Some(plan.plan_id), 1.0));
    tx.rollback().await.unwrap();
}

/// Fourth review: an annulment takes back exactly what was booked. A mate
/// has 60 HSD war points in the sector; a farmer's bot-only battle there
/// (reported 10 000) booked 60 for him (W849: his bots on his side 0) = 120.
/// Annul the farmer: 60 again (not 0), his bot result is annulled.
#[tokio::test]
async fn db_bot_result_annulment_takes_back_what_was_booked() {
    let Some(pool) = test_pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let cfg = rules();
    let round = super::battle_tests::own_round();
    let (mate, foe, farmer) = (uid(), uid(), uid());
    let ext = (100_000_000 + (farmer.as_u64_pair().1 % 800_000_000)).to_string();
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(farmer).execute(&mut *c).await.unwrap();
    sqlx::query(
        "INSERT INTO core.identity (identity_id, provider_id, external_id, player_id, verified_by) VALUES ($1, 'steelbound', $2, $1, 'admin')",
    )
    .bind(farmer)
    .bind(&ext)
    .execute(&mut *c)
    .await
    .unwrap();
    let t0 = utc(2027, 5, 3, 6, 0);
    // The mate's real battle: 60 for HSD.
    report(c, (round, 2, 1), mate, "hsd", "user_points", stats(true, 1), t0).await;
    report(c, (round, 2, 1), mate, "hsd", "mission_points", vec![60], t0).await;
    report(c, (round, 2, 1), foe, "prf", "user_points", stats(false, 0), t0 + Duration::seconds(5)).await;
    battle::settle_due_on(c, &cfg, t0 + Duration::seconds(5 + takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    assert_eq!(tide(c, round, 1 + 3).await, (60, 0, 0));
    // The farmer's bot-only battle in the same sector, 20 minutes later.
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let created = t0 + Duration::minutes(10);
    let (wire, plan) = store_plan(c, farmer, (round, 2, 1), sides, 0, [4, 5], created).await;
    let at = created + Duration::minutes(10);
    assert!(bot_result::take_on(c, &identity(farmer), &bot_report(wire, &plan, sides, 1, Winner::Side0), at, &BotRules::default()).await.unwrap().is_ok());
    report(c, (round, 2, 1), farmer, "hsd", "user_points", stats(true, 2), at).await;
    let mission = report(c, (round, 2, 1), farmer, "hsd", "mission_points", vec![10_000], at).await;
    battle::settle_due_on(c, &cfg, at + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    assert_eq!(tide(c, round, 1 + 3).await, (120, 0, 0));
    let applied: Option<Vec<i64>> =
        sqlx::query_scalar("SELECT applied_points FROM gateway_result WHERE result_id = $1").bind(mission).fetch_one(&mut *c).await.unwrap();
    assert_eq!(applied, Some(vec![60]), "booked, not reported");
    // Annul the farmer.
    let (_, _, users, missions, _): (Uuid, Uuid, i64, i64, bool) =
        sqlx::query_as("SELECT * FROM annul_identity_results('steelbound', $1, false, false, 'test')").bind(&ext).fetch_one(&mut *c).await.unwrap();
    assert_eq!((users, missions), (1, 1));
    assert_eq!(tide(c, round, 1 + 3).await, (60, 0, 0), "the mate keeps his points");
    let status: String = sqlx::query_scalar("SELECT status FROM bot_result WHERE plan_id = $1").bind(plan.plan_id).fetch_one(&mut *c).await.unwrap();
    assert_eq!(status, "annulled");

    // Checked on the way: a JAR mercenary's war points (reported as JAR,
    // booked for the side he fought for) are taken back from that side.
    let (mate2, jar, foe2) = (uid(), uid(), uid());
    let jext = (100_000_000 + (jar.as_u64_pair().1 % 800_000_000)).to_string();
    sqlx::query("INSERT INTO core.player (player_id) VALUES ($1)").bind(jar).execute(&mut *c).await.unwrap();
    sqlx::query(
        "INSERT INTO core.identity (identity_id, provider_id, external_id, player_id, verified_by) VALUES ($1, 'steelbound', $2, $1, 'admin')",
    )
    .bind(jar)
    .bind(&jext)
    .execute(&mut *c)
    .await
    .unwrap();
    let t1 = t0 + Duration::hours(1);
    report(c, (round, 2, 2), mate2, "hsd", "user_points", stats(true, 1), t1).await;
    report(c, (round, 2, 2), mate2, "hsd", "mission_points", vec![30], t1).await;
    report(c, (round, 2, 2), jar, "jar", "user_points", stats(true, 1), t1).await;
    report(c, (round, 2, 2), jar, "jar", "mission_points", vec![30], t1).await;
    report(c, (round, 2, 2), foe2, "prf", "user_points", stats(false, 0), t1 + Duration::seconds(5)).await;
    battle::settle_due_on(c, &cfg, t1 + Duration::seconds(5 + takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    assert_eq!(tide(c, round, 2 + 3).await, (60, 0, 0), "JAR points count for HSD (2 humans: 30 each)");
    sqlx::query("SELECT * FROM annul_identity_results('steelbound', $1, false, false, 'test')").bind(&jext).execute(&mut *c).await.unwrap();
    assert_eq!(tide(c, round, 2 + 3).await, (30, 0, 0), "JAR points taken back from HSD");
    tx.rollback().await.unwrap();
}

/// Follow-up review 2: two settlements at the same time (the settle loop and
/// the turn change) must not both count the 6th bot-only battle of a host:
/// the cap holds under a per-host lock. Committed data (two connections),
/// removed at the end.
#[tokio::test]
async fn db_bot_result_cap_holds_with_parallel_settlements() {
    let Some(pool) = test_pool().await else { return };
    let _p = super::bot_plan_tests::PLAN_DB.lock().await;
    let cfg = rules();
    let round = super::battle_tests::own_round();
    let host = uid();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = utc(2027, 4, 19, 6, 0);
    let mut c = pool.acquire().await.unwrap();
    let mut last = t0;
    for i in 0..7i64 {
        let created = t0 + Duration::minutes(15 * i);
        let (wire, plan) = store_plan(&mut c, host, (round, 2, 1), sides, 0, [4, 5], created).await;
        let at = created + Duration::minutes(6);
        let r = bot_report(wire, &plan, sides, 1, Winner::Side0);
        assert!(bot_result::take_on(&mut c, &identity(host), &r, at, &BotRules::default()).await.unwrap().is_ok());
        report(&mut c, (round, 2, 1), host, "hsd", "user_points", stats(true, 2), at).await;
        last = at;
        if i == 4 {
            // Five battles settled one after the other.
            battle::settle_due_on(&mut c, &cfg, at + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
        }
    }
    // The last two at the same time on two connections.
    let now = last + Duration::seconds(takt::CHANGE_DELAY_SECS);
    let (mut a, mut b) = (pool.acquire().await.unwrap(), pool.acquire().await.unwrap());
    let (ra, rb) = tokio::join!(battle::settle_due_on(&mut a, &cfg, now, Some(round)), battle::settle_due_on(&mut b, &cfg, now, Some(round)));
    assert_eq!(ra.unwrap() + rb.unwrap(), 2);
    let ranked: Vec<bool> = sqlx::query_scalar("SELECT ranked FROM battle WHERE round = $1 AND outcome = 'scored' ORDER BY opened_at")
        .bind(round)
        .fetch_all(&mut *c)
        .await
        .unwrap();
    let counted: i64 = sqlx::query_scalar("SELECT count(*) FROM bot_result WHERE host_player_id = $1 AND status = 'counted'")
        .bind(host)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    // Clean up before the assertions can fail.
    for q in ["DELETE FROM bot_result WHERE host_player_id = $1", "DELETE FROM battle_plan WHERE host_player_id = $1"] {
        sqlx::query(q).bind(host).execute(&mut *c).await.unwrap();
    }
    for q in [
        "DELETE FROM gateway_result WHERE round = $1",
        "DELETE FROM battle WHERE round = $1",
        "DELETE FROM wartide WHERE round = $1",
        "DELETE FROM leaderboard WHERE round = $1",
    ] {
        sqlx::query(q).bind(round).execute(&mut *c).await.unwrap();
    }
    assert_eq!(counted, 7);
    assert_eq!(ranked.len(), 7);
    assert_eq!(ranked.iter().filter(|r| **r).count(), 6, "{ranked:?}");
}

/// With `[campaign] steelbound_rules` off everything is upstream: no plan,
/// results not counted and not stored, the settlement ignores bot results.
#[tokio::test]
async fn db_bot_result_rules_off_is_upstream() {
    let Some(pool) = test_pool().await else { return };
    let off: &'static ServerChecks = Box::leak(Box::new(ServerChecks::default()));
    let core = super::tests::test_core(&pool).await.with_checks(off);
    let host = uid();
    let req = crate::core_api::ext::BotPlanRequest {
        turn: 1,
        map: 1,
        sides: [
            crate::core_api::ext::PlanSideRequest {
                faction: SideFaction::Hsd,
                bot_slots: 2,
                humans: vec![crate::core_api::ext::PlanHuman { account: 1, vt_type: 0 }],
            },
            crate::core_api::ext::PlanSideRequest { faction: SideFaction::Prf, bot_slots: 3, humans: vec![] },
        ],
    };
    assert_eq!(ExtCore::bot_plan(&core, &identity(host), &req).await.unwrap(), None);
    let r = BotResultReport { plan_id: 5, fallback: false, winner: Winner::Side0, turn: 1, map: 1, factions: [SideFaction::Hsd, SideFaction::Prf], bots: vec![] };
    assert_eq!(core.bot_result(&identity(host), &r).await.unwrap(), crate::core_api::ext::BotResultOutcome::NotCounted);
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM bot_result WHERE host_player_id = $1").bind(host).fetch_one(&pool).await.unwrap();
    assert_eq!(stored, 0);
    let audits: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE source = 'bot-result' AND player_id = $1").bind(host).fetch_one(&pool).await.unwrap();
    assert_eq!(audits, 0);

    // A pending result (taken while the rules were on) is ignored by an upstream settlement.
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    let round = super::battle_tests::own_round();
    let sides = [PlanSide::Hsd, PlanSide::Prf];
    let t0 = utc(2027, 4, 5, 6, 0);
    let (wire, plan) = store_plan(c, host, (round, 2, 1), sides, 0, [2, 3], t0).await;
    let now = t0 + Duration::minutes(30);
    assert!(bot_result::take_on(c, &identity(host), &bot_report(wire, &plan, sides, 1, Winner::Side1), now, &BotRules::default()).await.unwrap().is_ok());
    report(c, (round, 2, 1), host, "hsd", "user_points", stats(false, 0), now).await;
    battle::settle_due_on(c, off, now + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
    let outcome: String = sqlx::query_scalar("SELECT outcome FROM battle WHERE round = $1").bind(round).fetch_one(&mut *c).await.unwrap();
    assert_eq!(outcome, "unpaired");
    let status: String = sqlx::query_scalar("SELECT status FROM bot_result WHERE plan_id = $1").bind(plan.plan_id).fetch_one(&mut *c).await.unwrap();
    assert_eq!(status, "pending");
    tx.rollback().await.unwrap();
}

// ---- Time lapse: two rounds -----------------------------------------------------------

/// Two rounds (16 turns of 10 minutes) with the server hooks: humans fight in
/// sector 1, one PRF pilot with bots against HSD bots in sector 2, from turn 3
/// one RB pilot with bots against PRF bots in sector 3. After every turn the
/// war decides the turn exactly like the rule (`play_turn` / `take_open` of
/// `meta_map.rs` on the stored score, which includes the bots' sector wins);
/// awards, supply (claims) and the carry-over run; the war goes on across the
/// round end; the export files of the war are built from the stored turns.
#[tokio::test]
async fn db_time_lapse_two_rounds_war_awards_supply_bots() {
    let Some(pool) = test_pool().await else { return };
    let campaign: toml::Table = include_str!("../../loc.toml").parse::<toml::Table>().unwrap()["campaign"].as_table().unwrap().clone();
    let _ = crate::CONFIG.set(crate::CampaignConfig::new(&campaign));
    let _g = W821_DB.lock().await;
    let _m = super::meta_export_tests::META_DB.lock().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let c: &mut PgConnection = &mut tx;
    isolate(c).await;
    super::meta_export_tests::isolate_meta(c).await;
    let cfg = rules();
    let r0: i16 = 9835;
    let minutes = Some(10);
    let (h1, h2, p1, p2, b1) = (uid(), uid(), uid(), uid(), uid());
    for (pl, f) in [(h1, "hsd"), (h2, "hsd"), (p1, "prf"), (p2, "prf"), (b1, "rb")] {
        account(c, pl, f).await;
    }
    let t0 = utc(2027, 6, 7, 6, 0);
    set_turn(c, r0, 1, t0).await;
    let map = MetaMap::hai_shi_dao();
    let mut board = Board::start(map);
    let mut decided: Option<usize> = None;
    let base = meta_store::map_base();
    let mut bot_wins = [0usize; 3];
    let mut wars_won: Vec<(i32, usize, i32)> = Vec::new();
    for k in 0..16i16 {
        let period = takt::latest_period(c).await.unwrap().unwrap();
        let (round, turn) = (period.round, period.turn);
        assert_eq!((round, turn), (r0 + k / 8, k % 8 + 1));
        let start = period.period - Duration::minutes(10);
        // Sector 1 (map 1): humans; HSD wins two of three turns.
        let (w, l) = if k % 3 == 2 { (("prf", [p1, p2]), ("hsd", [h1, h2])) } else { (("hsd", [h1, h2]), ("prf", [p1, p2])) };
        for p in w.1 {
            report(c, (round, turn, base), p, w.0, "user_points", stats(true, 1), start + Duration::seconds(30)).await;
            report(c, (round, turn, base), p, w.0, "mission_points", vec![100], start + Duration::seconds(30)).await;
        }
        for p in l.1 {
            report(c, (round, turn, base), p, l.0, "user_points", stats(false, 0), start + Duration::seconds(35)).await;
        }
        // Sector 2 (map 2): P1 + 2 bots against 3 HSD bots; the bots win every other turn.
        let bots_win = k % 2 == 0;
        let sides = [PlanSide::Prf, PlanSide::Hsd];
        let (wire, plan) = store_plan(c, p1, (round, turn, base + 1), sides, 7, [2, 3], start).await;
        let winner = if bots_win { Winner::Side1 } else { Winner::Side0 };
        let at = start + Duration::minutes(6);
        assert!(bot_result::take_on(c, &identity(p1), &bot_report(wire, &plan, sides, base + 1, winner), at, &BotRules::default()).await.unwrap().is_ok());
        report(c, (round, turn, base + 1), p1, "prf", "user_points", stats(!bots_win, 1), at + Duration::seconds(3)).await;
        if !bots_win {
            report(c, (round, turn, base + 1), p1, "prf", "mission_points", vec![100], at + Duration::seconds(3)).await;
        }
        bot_wins[0] += usize::from(bots_win);
        // Sector 3 (map 3), from turn 3: B1 (RB) + 2 bots against 3 PRF bots; RB wins every other turn.
        if turn >= 3 {
            let sides = [PlanSide::Rb, PlanSide::Prf];
            let (wire, plan) = store_plan(c, b1, (round, turn, base + 2), sides, 27, [2, 3], start + Duration::seconds(30)).await;
            let rb_wins = k % 2 == 1;
            let winner = if rb_wins { Winner::Side0 } else { Winner::Side1 };
            let at = start + Duration::minutes(7);
            assert!(bot_result::take_on(c, &identity(b1), &bot_report(wire, &plan, sides, base + 2, winner), at, &BotRules::default()).await.unwrap().is_ok());
            report(c, (round, turn, base + 2), b1, "rb", "user_points", stats(rb_wins, 1), at + Duration::seconds(3)).await;
            if rb_wins {
                report(c, (round, turn, base + 2), b1, "rb", "mission_points", vec![100], at + Duration::seconds(3)).await;
            } else {
                bot_wins[1] += 1;
            }
        }
        // The service: settle, then the turn change with the server hooks.
        battle::settle_due_on(c, &cfg, period.period + Duration::seconds(takt::CHANGE_DELAY_SECS), Some(round)).await.unwrap();
        let r = takt::run_change(c, &ServerHooks, minutes, period.period).await.unwrap();
        let ChangeOutcome::Changed { ran, .. } = &r else { panic!("turn {k}: {r:?}") };
        assert!(ran.contains(&"war") && ran.contains(&"turn_awards") && ran.contains(&"supply"), "{ran:?}");
        if turn == 8 {
            assert!(ran.contains(&"carryover") && ran.contains(&"round_close"), "{ran:?}");
        }

        // Every counted battle: bots counted, none rejected.
        let bad: i64 = sqlx::query_scalar("SELECT count(*) FROM bot_result WHERE round = $1 AND turn = $2 AND status <> 'counted'")
            .bind(round)
            .bind(turn)
            .fetch_one(&mut *c)
            .await
            .unwrap();
        assert_eq!(bad, 0, "turn {k}");
        // The war decided this turn exactly like the rule on its score.
        let war_no: i32 = sqlx::query_scalar("SELECT war FROM meta.turn ORDER BY turn_end DESC LIMIT 1").fetch_one(&mut *c).await.unwrap();
        let all = meta_store::turns_of(c, war_no).await.unwrap();
        let d = all.last().unwrap();
        assert_eq!((d.round, d.turn, d.turn_end), (round, turn, period.period));
        let want_won: [i16; 3] = {
            let mut w = [0i16; 3];
            w[if k % 3 == 2 { 1 } else { 0 }] += 1; // sector 1
            w[if bots_win { 0 } else { 1 }] += 1; // sector 2: HSD bots or P1
            if turn >= 3 {
                w[if k % 2 == 1 { 2 } else { 1 }] += 1; // sector 3: RB or PRF bots
            }
            w
        };
        assert_eq!(d.score.quotas.map(|q| q.won), want_won, "turn {k}: bots win sectors");
        assert_eq!(d.rank, rank_turn(&d.score, board.alive()), "turn {k}");
        // W880: fields and rule b, exactly like the rule on the stored score.
        let out = play_turn(map, &board, decided, d.turn, &d.score);
        assert_eq!((d.k, &d.takes, d.frozen, d.war_ended), (out.k, &out.takes, out.frozen, out.ends_war), "turn {k}");
        assert_eq!(d.change, None);
        assert_eq!(d.war_won, out.decided.is_some());
        decided = decided.or(out.decided);
        board = out.board_after.clone();
        assert_eq!(meta_store::board(c, war_no).await.unwrap(), board, "turn {k}");
        if out.ends_war {
            // Decided, and the round is over: the next war starts with the next round on the start board.
            wars_won.push((war_no, decided.unwrap(), d.week));
            assert_eq!(d.turn, 8);
            board = Board::start(map);
            decided = None;
            assert_eq!(meta_store::board(c, war_no + 1).await.unwrap(), board);
        }
        // Turn awards from the scored battles (with bots).
        let awarded: i64 = sqlx::query_scalar("SELECT count(DISTINCT player_id) FROM award_place WHERE round = $1 AND turn = $2")
            .bind(round)
            .bind(turn)
            .fetch_one(&mut *c)
            .await
            .unwrap();
        assert!(awarded >= 2, "turn {k}: {awarded}");
    }
    assert_eq!(bot_wins[..2], [8, 6], "bot sides won 8 of 16 in sector 2 and 6 of 12 in sector 3");
    // The war runs across the round end (turn 8 -> 9 is no break); one side
    // wins war 1 and war 2 starts on the start map.
    // 16 decided turns in all; two rounds closed by the clock, the season goes on.
    assert_eq!(wars_won.len(), 1, "{wars_won:?}");
    let (won_war, winner, weeks) = wars_won[0];
    assert_eq!(won_war, 1, "war 1 won by side {winner} (all 11 regions)");
    assert!(weeks > 8, "war 1 went on across the round end: {weeks} turns");
    let war = meta_store::open_war(c, t0).await.unwrap();
    assert_eq!(war.war, 2);
    let first = meta_store::turns_of(c, 1).await.unwrap();
    let all = meta_store::turns_of(c, 2).await.unwrap();
    assert_eq!(first.len() + all.len(), 16);
    assert_eq!(all.iter().map(|t| t.week).collect::<Vec<_>>(), (1..=all.len() as i32).collect::<Vec<_>>());
    let war1 = meta_store::war_row(c, 1).await.unwrap().unwrap();
    assert_eq!((war1.ended_at, war1.winner), (Some(first.last().unwrap().turn_end), Some(winner)));
    let p = takt::latest_period(c).await.unwrap().unwrap();
    assert_eq!((p.round, p.turn), (r0 + 2, 1));
    let seasons: Vec<String> = sqlx::query_scalar("SELECT s.status FROM season s JOIN \"round\" r USING (season_id) WHERE r.round = $1")
        .bind(r0)
        .fetch_all(&mut *c)
        .await
        .unwrap();
    assert_eq!(seasons, ["running"]);
    // Round end: ranks and carry-over offers; claims from the supply step.
    for r in [r0, r0 + 1] {
        let ranks: i64 = sqlx::query_scalar("SELECT count(*) FROM round_rank WHERE round = $1").bind(r).fetch_one(&mut *c).await.unwrap();
        assert!(ranks >= 4, "round {r}: {ranks}");
        let claims: i64 = sqlx::query_scalar("SELECT count(*) FROM claim WHERE round = $1 AND value > 0").bind(r).fetch_one(&mut *c).await.unwrap();
        assert!(claims > 0, "round {r}");
    }
    let carried: i64 = sqlx::query_scalar("SELECT count(*) FROM carryover WHERE round = $1").bind(r0 + 1).fetch_one(&mut *c).await.unwrap();
    assert!(carried > 0);
    // The export files of the war from the stored turns (schema 2).
    let names = ["HSD".to_owned(), "PRF".to_owned(), "RB".to_owned()];
    let h = super::meta_export::Header { campaign: "test", name: "Test", side_names: &names, now: p.period, turn_secs: None };
    let index = super::meta_export::build_index(&h, &[(war1.clone(), first.clone()), (war.clone(), all.clone())]);
    assert_eq!((index["wars"][0]["war"].clone(), index["wars"][1]["war"].clone()), (1.into(), 2.into()), "{index}");
    let stats = super::meta_export::WarStats { pilots: vec![], vts: vec![], battles: 0 };
    let mut ph = super::public::Placeholders::new(&[7u8; 32], "test");
    let doc = super::meta_export::build_war(&h, map, &war1, &first, None, &stats, &mut ph, 10);
    let chronicle = doc.to_string();
    assert!(super::meta_export::render(&doc).is_ok());
    let taken = first.iter().find_map(|t| t.takes.first()).expect("fields changed hands");
    assert!(chronicle.contains(&map.regions[taken.region].id));
    tx.rollback().await.unwrap();
}

/// Fourth review (export, schema 1 additive): an entry whose stats were not
/// booked (bot-only, unpaired) carries `"unrated": true`; booked entries are
/// unchanged (no new key).
#[test]
fn public_export_marks_unrated_battles() {
    use super::public::{Placeholders, build};
    let c = super::public_tests::cfg();
    let mut snap = super::public_tests::snapshot();
    assert!(snap.battles.len() >= 2);
    snap.battles[0].rated = false;
    let doc = build(&c, &snap, &mut Placeholders::new(&[7u8; 32], &c.season));
    let battles = doc["battles"].as_array().unwrap();
    let marked: Vec<bool> = battles.iter().map(|b| b.get("unrated").is_some()).collect();
    assert_eq!(marked.iter().filter(|m| **m).count(), 1, "{battles:?}");
    assert!(battles.iter().filter(|b| b.get("unrated").is_some()).all(|b| b["unrated"] == true));
}
