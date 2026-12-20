<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# How this fork works

This repository is a fork of [Quantx/sbcampaign](https://github.com/Quantx/sbcampaign),
the Line of Contact campaign server written by QuantX. It is the implementation
of the campaign core of [steelcore](https://github.com/Greevee-Lab/steelcore).

## License

**Upstream license pending; permission to fork and develop granted by the author.**

- The upstream code has no license file yet. This fork does not add one for
  the upstream code and does not relicense it.
- New files written for this fork carry an
  `SPDX-License-Identifier: AGPL-3.0-only` header, the license of steelcore.
- Once upstream adds a license, this section is updated.

## Rules

1. **Add, don't rewrite.** New features go into new modules or crates and new
   SQL files (`sql/fork/` and later migrations). Upstream files are changed
   only where a hook is unavoidable, and as little as possible, so that
   merging upstream stays easy.
2. **Stay in sync with upstream.** Upstream's default branch is `master`.

   ```sh
   git remote add upstream https://github.com/Quantx/sbcampaign   # once
   git fetch upstream
   git merge upstream/master
   ```

3. **Give back.** General fixes and improvements that are useful upstream are
   prepared on their own branch, based on `upstream/master`, and offered to
   QuantX as a pull request. Nothing is ever pushed to the upstream repository
   directly.
4. **Synthetic data only.** Tests, seeds and examples never contain real
   player data (XUIDs, gamertags, pilot data, IP addresses).
5. **The live Insignia campaign is not affected.** It keeps running on the
   original server from the upstream code.

## Changes compared to upstream

File names in the rows below are those of their time. The `once` schema
files of `sql/fork/` named there (`base_schema.sql`, `identity.sql`,
`core_api.sql`, `gateway.sql`, `shop_catalog.sql`, `core_split.sql`, ...,
`k22_item_drops.sql`) are one base schema since W937, see the W937 row and
"Base schema (W937)".

| Change | Files | Upstream PR candidate |
|---|---|---|
| Optional systemd: Cargo feature `journal` (default on). `--no-default-features` logs to stderr, skips sd_notify, stops on Ctrl+C where Unix signals are missing | `Cargo.toml`, `src/main.rs`, `src/client.rs` | yes, branch `optional-systemd` |
| Optional PostgreSQL connection over TCP (`database.host`, `database.port`, `database.password`); Unix socket stays the default | `src/main.rs` | yes, branch `optional-systemd` |
| Fix: decoder waited for `length` instead of `4 + length` bytes, so a frame split across reads could panic the client task; with unit test | `src/command/rx.rs` | yes, branch `fix-partial-frame` |
| Reconstructed base schema and synthetic seed for local tests and CI | `sql/fork/` | possibly (an official schema dump would replace it) |
| Handshake test client | `tools/handshake_client.py` | possibly |
| CI: build, test, handshake test, artifact | `.github/workflows/ci.yml` | no |
| Fork documentation | `README.md`, `FORK.md` | no |
| Players and identities: tables `provider`, `player`, `identity`, `audit_log`; backfill of existing accounts (ADR-0002) | `sql/fork/identity.sql`, `sql/fork/migrations.list` | no |
| Core boundary: trait `CampaignCore` with every campaign operation, dispatcher for the original protocol, no database access outside the core (ADR-0001, enforced by a test) | `src/core_api/` | no |
| Campaign core: adapter that puts the upstream commands behind `CampaignCore`, identity resolution | `src/campaign_core/` | no |
| Hook: the client stream is boxed (`BoxedTransport`) so the protocol code also runs over TLS or in tests; `codec`/`session_id` visible in the crate; module declarations | `src/client.rs`, `src/main.rs` | no |
| CI: database tests against a migrated test database, identity backfill check | `.github/workflows/ci.yml` | no |
| Core API `steelcore.v1`: Protobuf contract, gRPC and Connect-JSON bindings on one mutual-TLS listener (`[core_api]`), provider accesses with scopes, rate limit, idempotency keys, write audit; display names (gamertag rules, look-alike check, blocklist, change limit, reservation); identity suspension; `ProfileCore` boundary with PostgreSQL store | `proto/`, `build.rs`, `src/core_api/names.rs`, `src/core_api/profile.rs`, `src/core_api/net/`, `src/campaign_core/profile.rs`, `sql/fork/core_api.sql`, `tools/steelcore-ca.sh`, `tools/core_api_client.py`, `src/main.rs` (start the listener), `Cargo.toml` | no |
| Sign-in tickets: verification of Ed25519 tickets from an identity provider (signature, issuer, campaign, lifetime, key rotation), `[ticket]` configuration section, shared test vectors from the issuer | `src/ticket/`, `testdata/`, `deploy/config/*.example`, `Cargo.toml` (`ed25519-dalek`) | no |
| Steelbound gateway: public TLS listener (`[gateway_steelbound]`), prelude with the sign-in ticket, then the unchanged original protocol for the identity from the ticket (reported `qwUserID` ignored); rate limits per source and identity, connection and time limits, plausibility bounds for results, audit row per write, results ledger and annulment per identity; `GatewayCore` boundary; suspended identities refused in `open_session` | `src/gateway_steelbound/`, `src/core_api/gateway.rs`, `src/campaign_core/gateway.rs`, `src/campaign_core/identity.rs`, `sql/fork/gateway.sql`, `sql/fork/gateway_annul.sql`, `deploy/server/annul.sh`, `deploy/units/steelcore-annul.service`, `tools/gateway_client.py`, `tools/gateway-cert.sh`, `src/main.rs` (start the listener) | no |
| Admin page (W923): loopback-only web page with token sign-in, sessions, CSRF, CSP; pilots, inventory, bot fill switch per campaign (`campaign_option`), extension channel error 6 "no bots" | `src/admin_http/`, `src/core_api/admin.rs`, `src/campaign_core/admin_view.rs`, `src/campaign_core/bot_plan.rs`, `src/core_api/ext.rs`, `src/gateway_steelbound/ext*.rs`, `sql/fork/w923_admin.sql`, `deploy/server/status.sh`, `deploy/config/*.example`, `src/main.rs`, `Cargo.toml` (`getrandom`) | no |
| Shop catalog: the 31 VT types of the reinforcement shop (faction, cost, limit, turn of release) as a `once` migration with full stock and serials from 1; without it a new pilot cannot buy a VT and MISSION SELECT stays disabled. Upstream fills `shop` with a one-off import from its old database (`sql/shop_migration.sql`) | `sql/fork/shop_catalog.sql`, `sql/fork/migrations.list`, `src/campaign_core/shop_tests.rs` | maybe: a seed file for new installs (see below) |
| Optional short turns: `[campaign] turn_minutes` (at least 10) replaces the fixed one-week turn and scales the shop drops; at start the running turn is shortened to at most one turn from now. Without the key nothing changes. Meant for the test campaign | `src/campaign_core/turn.rs`, `src/service.rs` (turn length), `src/main.rs` (config field), `deploy/config/steelcore-test.toml.example` | maybe (configurable turn length) |
| Fix: buying an unlimited VT (`vtstock` NULL) set its stock to 0 (`GREATEST(NULL - n, 0)` is 0 in PostgreSQL), so the VT vanished from every shop until the next restock | `src/command.rs` (`vt_add`) | **yes** (see below) |
| Changing sides at any time: `SetUserFaction` answers status 0 (the game stays in the campaign, no sign-out), faction rankings count one statistic per player over all sides; `[campaign] transfer_in_place` / `rank_per_player` (default `true`, `false` = upstream) | `src/campaign_core/faction_swap.rs`, `src/campaign_core/faction_swap_tests.rs`, `src/command.rs` (`set_user_faction`, `rank_values`, `rank_count_internal`), `src/main.rs` (config field), `deploy/config/*.example` | maybe (as an option) |
| Public campaign data: `sbcampaign <config> --public-export` writes a read-only, privacy-filtered JSON snapshot (period, war tide per sector, side summaries, rankings with display names only, latest battles; schema 1) for the steelcore web page; unit `steelcore-public` + timer | `src/campaign_core/public.rs`, `src/campaign_core/public_tests.rs`, `src/main.rs` (switch), `deploy/units/steelcore-public.*`, `deploy/caddy-api.core.example`, `deploy/README.md` ("Public campaign data") | no (fork infrastructure) |
| Core split: players, identities, display names, accesses, idempotency keys and the Core API audit move into schema `core` (takeover with row count and md5 check, own connection pool with `search_path = core`); the campaign keeps schema `public` and refers to the core by value only | `sql/fork/core_split.sql`, `sql/fork/gateway_annul.sql` (schema-qualified), `src/campaign_core/mod.rs` (`connect_core`), `src/campaign_core/identity.rs`, `src/campaign_core/profile.rs`, `src/main.rs` (open the core pool), `tools/test_maint.sh` | no |
| Season reset that keeps the core: `campaign_reset()` empties every campaign table, refills the shop, starts round 1 / turn 1 and checks that the core did not change; maintenance units with backup first; restore keeps the core unless asked; test-first deploy (`releases/test`, `deploy.sh --test`) | `sql/fork/season_reset.sql`, `deploy/server/maint.sh`, `deploy/server/restore.sh`, `deploy/server/activate.sh`, `deploy/deploy.sh`, `deploy/units/steelcore-maint.service`, `deploy/units/steelcore-test-*.service`, `src/campaign_core/reset_tests.rs`, `tools/test_activate.sh` | no |
| Fix: rank awards could not be claimed. `AwardAvailable` took the best place with `Option::min` over the four categories, which is `None` as soon as one category has no place (`None` orders before `Some`), so the game got an empty list ("No top-rank player awards can be received.") unless a pilot was placed in all four categories; now the best set place counts, like the original C server. `AwardRanks` reports the kill-points place as category 3 (kill points, as ranked by `give_turn_award`) instead of 2 (kill count) and answers an empty list instead of a database error when the award is gone; `AwardClaim` hands out nothing (status 1) without an open award or for a VT the award does not offer (the game claims with an empty list or exactly the offered VT) | `src/command.rs` (`best_award_rank`, `award_vt`, `award_available`, `award_ranks`, `award_claim`), `src/command/tx.rs` (log text), `src/campaign_core/award_tests.rs` | **yes** (the first two are upstream bugs of the Rust port) |
| Trades in the chat room: the token is bound to the identity that asked for it and to the named partner pilot, expires, is used once per command and is never 0; exactly the issuer and the partner meet; VTs move only if both report the same swap and the giver owns every VT, both sides in one transaction (upstream paired the commands with a barrier only) | `src/command.rs`, `src/campaign_core/trade_tests.rs` | yes, after review (see "Trades") |
| W820 battles and pairing (#205): every gateway result is assigned to a battle (same round, turn and map within 120 s, the W529 grouping), settled after the window: paired only when two parties reported, conflicts by majority of the reports, a tie annuls the battle (audit row); with `[server_checks] paired_results` war points (AddMissionPoint) wait for their battle and count only for scored battles and agreeing reporters; views `battle_scored` / `battle_scored_pilot` for the meta map and Elo; annulment subtracts only applied war points | `sql/fork/w820_fundament.sql`, `sql/fork/gateway_annul.sql`, `src/campaign_core/battle.rs`, `src/campaign_core/battle_tests.rs`, `src/campaign_core/gateway.rs`, `src/core_api/gateway.rs` (`ResultRecord.applied`), `src/gateway_steelbound/session.rs`, `src/main.rs` (settle loop) | no |
| W820 server checks (#207), `[server_checks] mode = observe/enforce` (W919: per check, `modes`): supply point account (`sp_account`, upper bound of `Pilot+0x464` from start value, game mission pay per battle, awards, round bonus, purchases; a save above it is corrected and audited), new pilots start with 5 000, purchases checked against catalog, campaign rules (`checks::purchase_rules`, filled by W821) and the account, captures only of enemy VTs sortied in the same battle | `src/campaign_core/checks.rs`, `src/campaign_core/checks_tests.rs`, `src/campaign_core/mod.rs` (hooks), `deploy/config/*.example` | no |
| W820 JAR war points: with `[server_checks] jar_war_points` the gateway accepts AddMissionPoint for JAR, the points count for the side the mercenary fought for (named by the game, or the side of his team mates in the pairing) | `src/gateway_steelbound/limits.rs`, `src/gateway_steelbound/mod.rs`, `src/campaign_core/battle.rs` | no |
| Fix: `shop_drop` got `1 / drops` instead of the number of drops (original C server: `CALL shop_drop(turn, DROP_COUNT)`), so `random() * 1/28 < missing` was always true and every drop refilled a missing VT; now a missing VT comes back with chance missing / 28 per drop (W829: only with `[campaign] steelbound_rules`, the running season keeps the upstream argument) | `src/service.rs`, test in `src/campaign_core/battle_tests.rs` | **yes** (upstream bug of the Rust port) |
| Steelbound campaign rules (W821, K05–K07, K13), switch `[campaign] steelbound_rules` (default `false` = upstream): clock Season → Round → Turn (turn change Monday 06:00 UTC, 8 turns; W835: no fixed number of rounds per season, tables `season`, `round`), idempotent turn-change job with a journal (`takt_step`) and named hooks (turn awards, carry-over, hall of fame, round awards, meta map); catalog classes and Capcom prices (`shop.class`, `shop.capcom_cost`), release by turn, round prizes never sold; purchase limits weak Gen 2 / Jaralaccs N per pilot, side and turn (`purchase_count`), VtAdd refuses with status 2; underdog factor per side and turn (`underdog`), JAR underdog bonus, farm brake. Test fix: `trade_tests` buys a PRF VT without a stock limit (it raced with the stock check of `shop_tests`) | `src/campaign_core/takt.rs`, `src/campaign_core/economy.rs`, `src/campaign_core/takt_tests.rs`, `src/campaign_core/economy_tests.rs`, `src/campaign_core/trade_tests.rs`, `src/campaign_core/mod.rs`, `src/service.rs` (`steelbound_inner`), `src/command.rs` (`vt_add`, `shop_list`), `src/main.rs` (config field), `sql/fork/k05_takt.sql`, `sql/fork/k06_economy.sql`, `deploy/config/*.example` | no (Steelbound rules) |
| Internal Elo and bot plans (K15, K16, K18, K19): internal Elo per player in the core (`core.rating`, `core.rating_event`, never public), bot strength table as versioned data loaded at start (`data/bot_strength_table.toml`, `[bots] strength_table`), bot plan per battle (bot VTs and bot strength per side, plan id, stored in `battle_plan`, recomputable), weekly calibration report for admins (`--calibration-report`, unit `steelcore-calibration`) | `src/campaign_core/rating.rs`, `src/campaign_core/bot_strength.rs`, `src/campaign_core/bot_plan.rs`, `src/campaign_core/calibration.rs`, `src/campaign_core/rating_tests.rs`, `src/campaign_core/bot_plan_tests.rs`, `src/campaign_core/mod.rs` (modules, `SbCampaignCore::bot_plan`), `src/main.rs` (load the table, switch), `sql/fork/k15_rating.sql`, `sql/fork/k16_battle_plan.sql`, `sql/fork/migrations.list`, `data/bot_strength_table.toml`, `deploy/units/steelcore-calibration.*` | no |
| W829 integration of W820, W821 and W823 (wiring): the purchase check asks the campaign rules (`checks::purchase_rules` -> `economy::preview_purchase`, the decision of `economy::authorize_purchase` without booking; refusals audited as `purchase_refused`, Capcom prices); rated battles, underdog activity and farm brake numbers read the scored battles (`battle_scored_pilot`); a scored battle is marked for the Elo (`battle.elo = 'due'`) and `battle::rate_due` applies it on the core pool after the settlement (`rating::apply_rated_battle`, once per battle, in time order; battles that cannot be rated are `skipped` with an audit row); the bot plan's catalog uses the release by turn (`economy::release_turn`); the turn change settles the due battles first and runs `takt::CHANGE_DELAY_SECS` (130 s) after the end of the turn, so the underdog step and the round-end hooks see every battle of the turn. All of it only with `[campaign] steelbound_rules` (copied into `ServerChecks::rules`) | `src/campaign_core/checks.rs`, `src/campaign_core/economy.rs`, `src/campaign_core/battle.rs`, `src/campaign_core/bot_plan.rs`, `src/campaign_core/takt.rs`, `src/campaign_core/mod.rs` (`add_vts`, test module), `src/service.rs`, `src/main.rs` (settle loop with the core pool), `sql/fork/w829_battle_elo.sql`, `src/campaign_core/integration_tests.rs`, `src/campaign_core/economy_tests.rs` (rated battles are scored battles) | no |
| W829 fixes in the integration: a purchase refused by the server checks in `enforce` is answered with VtAdd status 2 and an empty list (the game refunds and stays in the campaign) instead of an error that signed the player out; prices of the server check in supply points (`shop.cost` x 100, the game charges ShopList cost x 100; W820 compared hundreds with supply points); every purchase that went through is taken off the account (also in `observe`); the `shop_drop` fix (W820 K03) only with `[campaign] steelbound_rules`, the running season keeps the upstream argument | `src/campaign_core/checks.rs` (`add_vts`, `check_purchase_in`, `price_of`), `src/service.rs` (`shop_drop_interval_arg`), `src/campaign_core/checks_tests.rs`, `src/campaign_core/battle_tests.rs` | no |
| W829 configuration: complete example of the campaign rule sections (`[campaign] steelbound_rules`, `[server_checks]` with `mode = "observe"`, `[bots] strength_table`), and a tool that prints the `[server_checks] vt` line from the VT table of the Steelbound documentation (game data stay out of the repository) | `deploy/config/steelbound-rules.toml.example`, `deploy/config/*.toml.example`, `tools/server_checks_vt.py` | no |
| Steelbound supply, hangar and trade (W830, K08–K10), behind `[campaign] steelbound_rules`: circulation limit per side and tier (rate x active pilots x turn factor x underdog, fraction carried), claims per pilot/side/tier (+1 per active turn, split by battles, x underdog), vouchers to the highest claim (valid >= 72 h, moved on after 96 h, a purchase sets the claim to 0; strong Gen 2 / Gen 3 only with a voucher, the upstream stock is no longer used for them), 2–3 convoys per turn at secret, deterministic times, Time of Death (a destroyed strong Gen 2 / Gen 3 returns as a voucher 24 h later at the full hour, not when captured), hangar 600 per pilot and side (place = VT value from `[server_checks] vt`), trade VT for VT with values at most 30 % apart (offer/acceptance, and the game's TradeVT), capture only with hangar place. Turn-change step `supply`. Test fix: `isolate` locks `accounts` before `shop` (deadlock with the award claim) | `src/campaign_core/supply.rs`, `src/campaign_core/hangar.rs`, `src/campaign_core/supply_tests.rs`, `src/campaign_core/hangar_tests.rs`, `src/campaign_core/economy.rs` (`authorize_purchase`, `shop_offer`, `buy`, `rated_battles_by_pilot`), `src/campaign_core/economy_tests.rs`, `src/campaign_core/takt.rs` (step `supply`), `src/campaign_core/takt_tests.rs`, `src/campaign_core/mod.rs`, `src/command.rs` (`vt_del`, `vt_capture`, `trade_vt`), `src/service.rs` (`steelbound_inner`), `src/main.rs` (`hangar::init`), `sql/fork/k08_supply.sql`, `sql/fork/k10_hangar.sql`, `deploy/config/*.example` | no (Steelbound rules) |
| Meta campaign "Feldzug um Regionen" as an open war (W822, K20; KONZEPT 11.4/11.5): map Hai Shi Dao as data (11 regions, neighbours, start 3/3/3 + 2 neutral); after every turn the compared sides are placed by the turn's quota (won / possible sectors, RB from turn 3; equal quotas: war points, then side order), place 1 takes a border region of the last place (else neutral, else place 2); an HQ falls when its side holds nothing else, is last and the winner borders it (side out); the war ends when one side holds all 11 regions and the next war starts on the start map. Schema `meta` (`war`, `region`, `turn`, `war_pilot`, `war_vt`), untouched by the season reset; turns keyed by their end. Turn-end hook `meta_store::turn_hook` / `turn_end` (idempotent, inside the turn-change step) and `open_war`; the tests replay `take_open` / `war_open` of `meta_karte_sim.py` exactly. Glory only, no effect on money, VTs or prices | `src/campaign_core/meta_map.rs`, `src/campaign_core/meta_hai_shi_dao.json`, `src/campaign_core/meta_store.rs`, `src/campaign_core/meta_map_tests.rs`, `src/campaign_core/meta_export_tests.rs`, `src/campaign_core/reset_tests.rs` (meta survives the reset), `deploy/server/restore.sh` (a full restore drops schema meta too; a campaign-only restore keeps it), `sql/fork/w822_meta_map.sql`, `sql/fork/migrations.list`, `src/campaign_core/mod.rs` | no |
| Public export schema 2 (W822, K21): next to the schema 1 file `--public-export` writes `<campaign>/war/index.json`, `war/<n>/war.json` (regions, owners, sides in/out, chronicle per turn, rounds as sections, live turn with every possible placement, war leaderboards, VT mix) and an immutable `war/rounds/season-<s>-round-<r>.json` per finished round; 256 KiB limit and the privacy rules of schema 1; layout in `docs/SCHEMA2.md`, examples in `testdata/schema2/` | `src/campaign_core/meta_export.rs`, `src/campaign_core/public.rs` (`run` calls it; `HIDDEN`, `clean_name` crate-visible, `vt_display_name`), `src/campaign_core/public_tests.rs` (helpers crate-visible), `docs/SCHEMA2.md`, `testdata/schema2/` | no |
| W824 (K04) extension channel: prelude flag bit 0 opens a separate connection with `SBXF` frames (`bot_plan_req/resp`, `bot_result`, `side_counts`) instead of the original protocol; version byte, payload limit 256 B checked on the header, strict fixed layouts, unknown types refused, rate limit per identity and frames per connection, audit row per write, switch `limits.ext_channel`; core trait `ExtCore` (side counts from the write audit; bot plan and bot result are stubs until W823/K16 and K17) | `src/gateway_steelbound/ext.rs`, `ext_session.rs`, `ext_tests.rs`, `prelude.rs`, `limits.rs`, `mod.rs`, `session.rs` (`current_period` visible), `src/core_api/ext.rs`, `src/core_api/mod.rs`, `src/campaign_core/ext.rs`, `ext_tests.rs`, `gateway_tests.rs` (helpers `pub(super)`), `src/campaign_core/mod.rs`, `deploy/README.md` | no |
| W835 integration 2 (W822 open war + W824 extension channel into W829/W830/W832): the turn change decides the open war after **every** turn (step `war` -> `meta_store::turn_hook` with `[public] map_base`, idempotent in the step's transaction) and opens war 1 when the campaign starts (`TaktHooks::war_open`, one `EXISTS` read when a war exists); the 5-round season war of W821 (round-end step `meta_map`, season end after 5 rounds) is removed: KONZEPT 11.5 replaces it, the war runs across rounds and season resets (schema `meta`), and the campaign season (economy wipe) ends only with `campaign_reset`. Tests with the server hooks hold `META_DB` and empty schema `meta` in their transaction | `src/campaign_core/takt.rs`, `src/campaign_core/meta_store.rs` (`ensure_war`, `init`, `map_base`), `src/campaign_core/public.rs` (`parse_map_base`), `src/main.rs` (`meta_store::init`), `src/campaign_core/takt_tests.rs`, `src/campaign_core/economy_tests.rs`, `src/campaign_core/integration_tests.rs`, `src/campaign_core/w832_tests.rs`, `src/campaign_core/meta_export_tests.rs` (`META_DB`, `isolate_meta`), `deploy/config/steelbound-rules.toml.example` | no (Steelbound rules) |
| Bot results (W835, K17) and the wired extension channel: `ExtCore::bot_plan` -> `bot_plan::bot_plan_linked` (host's Elo only, other accounts as placeholders; wire id, table tag, reuse of the same request, cleanup of unused plans), `ExtCore::bot_result` -> `bot_result::take` (plan by wire id and host, once, turn/map/sides from the plan, bots = plan VTs, time window, never a fallback; audit `bot_result_refused`); settlement with the W820 pairing (bot side as a party, cross-check with the humans' reports, war points per bot with the host's farm brake, enemy bot VTs in the pay check, audit `bot_result_rejected`), Elo with the plan's bot anchors and plan id; `[campaign] bot_win_war_points` / `bot_loss_war_points` / `bot_min_battle_secs` / `bot_only_battles_per_turn` (follow-up review: fixed bot war points, minimum mission time, cap of bot-only battles per host and turn, bot side a party only when the plan had no human there; request key = lobby shape, one open plan per host and turn). Review of the extension channel: side counts without `Ext*` audit rows, cached 45 s per gateway, partial index on `audit_log`; plan requests limited per identity (`identity_plan_rate`/`_burst`, 1/30 s, 3); 4 frames per connection; no audit row per throttled frame. All behind `[campaign] steelbound_rules` | `src/campaign_core/bot_result.rs`, `src/campaign_core/bot_result_tests.rs`, `src/campaign_core/ext.rs`, `src/campaign_core/ext_tests.rs`, `src/campaign_core/bot_plan.rs` (`bot_plan_linked`, `PlanLink`, `wire_id_of`), `src/campaign_core/battle.rs` (`settle_one`, `settle_due_on`, `rated_battle`, `rate_due_on`), `src/campaign_core/checks.rs` (`bot_win_war_points`), `src/campaign_core/mod.rs` (`SbCampaignCore::with_checks`, side counts cache, modules), `src/campaign_core/gateway_tests.rs` (`generous_limits`), `src/campaign_core/integration_tests.rs`, `src/gateway_steelbound/ext_session.rs`, `src/gateway_steelbound/limits.rs`, `src/gateway_steelbound/mod.rs`, `sql/fork/k17_bot_result.sql`, `sql/fork/migrations.list`, `deploy/config/steelbound-rules.toml.example` | no (Steelbound rules) |
| W837: the map is part of the plan's request key (`ext::request_key(host, map, req)`). A plan reused across a map change in the lobby kept its old map, and the result was refused (`map`); now another map is another shape: a new plan that supersedes the open one (asking for the old map again reopens the old plan). No new re-roll: the map is bounded by `max_map` (0..=3), plan requests stay limited per identity (1/30 s, burst 3), one open plan per host and turn, the minimum mission time per plan. Plans opened before the update are not found under the new key (one new plan per open lobby). The bot part of the war point trend in the public export leaves out suspended reporting identities like `{open}` does for the reports | `src/campaign_core/ext.rs`, `src/campaign_core/ext_tests.rs`, `src/campaign_core/bot_plan.rs` (doc), `src/campaign_core/public.rs`, `src/campaign_core/public_tests.rs` | no (Steelbound rules) |
| W838: the pilot's own campaign data over the Core API, `steelcore.v1.CampaignService`: `GetPilotCampaign` (scope `campaign:read`; claims with place, open vouchers with expiry, hangar per side, carry-over with deadline, purchase states per side and class; read only, never creates a player) and `ChooseCarryover` (scope `campaign:write`, idempotency key; `carryover::choose` in one transaction, refusal = status word). The player is named by (provider of the access, external id); both scopes need a provider. Core boundary trait `PilotCampaignCore` (`CoreStore` = `ProfileCore` + it) | `proto/steelcore/v1/campaign.proto`, `proto/README.md`, `build.rs`, `src/core_api/pilot.rs`, `src/core_api/mod.rs` (module), `src/core_api/net/access.rs` (scopes), `src/core_api/net/service.rs`, `src/core_api/net/grpc.rs`, `src/core_api/net/json.rs`, `src/core_api/net/server.rs` (bound), `src/core_api/net/tests.rs`, `src/campaign_core/pilot_view.rs`, `src/campaign_core/pilot_view_tests.rs`, `src/campaign_core/mod.rs` (modules), `deploy/config/steelcore.toml.example` | no (Steelbound rules) |
| W850: trade market of a side over the Core API (KONZEPT 3.3, launcher page "Trade"): a pilot offers one of his VTs on his current side for a VT type, any other pilot of that side accepts by giving a VT of that type; VT for VT, values at most 30 % apart, both hangars within 600, only in the running turn of the offer's round, at most 5 open offers per pilot, one per VT, 7 days. `CampaignService` `GetTradeBoard` (scope `campaign:read`, read only: others' open offers of the side by random handle and display name or "Pilot", own offers with result, own VTs of the side, VT values) and `CreateTradeOffer` / `WithdrawTradeOffer` / `AcceptTradeOffer` (scope `campaign:write`, idempotency key, audit with the status word). Races: pilot locks (sorted) -> offer row `FOR UPDATE` -> garage rows; two acceptances of one offer swap once, the other gets `no_offer`. Table `trade_market` (the directed offers of W830 stay). Core boundary trait `TradeCore` (`CoreStore` = `ProfileCore` + `PilotCampaignCore` + `TradeCore`) | `sql/fork/w850_trade_market.sql`, `sql/fork/migrations.list`, `src/campaign_core/trade_market.rs`, `src/campaign_core/trade_view.rs`, `src/campaign_core/trade_market_tests.rs`, `src/campaign_core/pilot_view.rs` (`lookup`/`banned` shared), `src/campaign_core/mod.rs` (modules), `proto/steelcore/v1/campaign.proto`, `proto/README.md`, `src/core_api/pilot.rs`, `src/core_api/net/service.rs`, `src/core_api/net/grpc.rs`, `src/core_api/net/json.rs`, `src/core_api/net/tests.rs`, `deploy/config/steelcore.toml.example` | no (Steelbound rules) |
| W840 (K83 into K15/K16/K18): VT factor `c` = 3.5 from the bot lab (W828, mean of the measurement, linear ML estimate 3.35), table version `w738-pw8-w828-2026-12-12`, strength curve unchanged. New table field `vt_diff_cap` = 50 (default `VT_DIFF_CAP_DEFAULT` = 50 when a table has none, must be finite and >= 0): the VT difference per member that enters the expectation, (VT sum 0 - VT sum 1) / team size, is limited to +-50 value points (measured up to 48; not extrapolated). One place `rating::vt_term`, used by the Elo update (K15) and the bot strength of the plan (K16). The concept's §12.2 table (c = 0) is tested with a c = 0 copy of the table; with c = 3.5 the same lobbies stay at 50 % with other strengths | `data/bot_strength_table.toml`, `src/campaign_core/bot_strength.rs` (`vt_diff_cap`, `VT_DIFF_CAP_DEFAULT`), `src/campaign_core/rating.rs` (`vt_term`, `expectation`), `src/campaign_core/bot_plan.rs` (`choose_strength`), `src/campaign_core/rating_tests.rs`, `src/campaign_core/bot_plan_tests.rs`, `src/campaign_core/bot_result_tests.rs` | no (Steelbound rules) |
| W841 (K16/K18, §12.2): plan tolerance. New table field `plan_tolerance_pp` = 0.5 (default `PLAN_TOLERANCE_PP_DEFAULT` = 0.5 when a table has none, must be finite and in 0..5), table version `w738-pw8-w828-w841-2026-12-12` (same table, other plans). `choose_strength`: a win chance within the tolerance of 50 % counts as exact, beyond it the excess counts to 0.1 percentage points, then the bots nearest the players' Elo mean; tolerance 0 = the rule before W841. Reason (W840): with c = 3.5 nearly every lobby has some strength pair at 50.0 %, so the nearness rule hardly applied (turn 1, two veterans: 50 against 20; now 130 against 100 at 49.9 %). The concept's §12.2 table (c = 0, equal VT sums) changes in one row: 2 x 1 550 + 1 bot against 3 bots gets 90 against 300 (49.8 %) instead of 50 against 110 | `data/bot_strength_table.toml`, `src/campaign_core/bot_strength.rs` (`plan_tolerance_pp`, `PLAN_TOLERANCE_PP_DEFAULT`, `PLAN_TOLERANCE_PP_MAX`), `src/campaign_core/bot_plan.rs` (`choose_strength`), `src/campaign_core/bot_plan_tests.rs` | no (Steelbound rules) |
| W845 (K34) test only: a side change under the campaign rules as the game reloads after the transfer (W515 client patch): a connection of the new side gets the shop offer, the purchase limits and the VtAdd refusal (status 2) of that side, the old side keeps its garage and its used limit; the client shows a hint for a refused purchase (status 2, shorter list) and a shorter VtCapture answer, the protocol is unchanged | `src/campaign_core/w845_swap_tests.rs`, `src/campaign_core/mod.rs` (test module) | no |
| W849 (K02, K17, K32; RE W848): war points and mission pay like the game. War points: the game sends ⌊60/n⌋ for a win (n = humans of the side), 0 otherwise, so a side gets at most 60 per battle: `max_mission_points` 60 (was 10 000); in the settlement a report above 0 counts only with the same pilot's own win (`war_points_dropped ... not_won`), at most 60 per side and battle (`battle::SIDE_WAR_POINTS_MAX`, in the order of arrival, `war_points_capped`); bots: a plan side **without humans** that wins gets `bot_win_war_points` (60, at most 60) once, bots on a side with humans 0 (was 60 per winning bot); in a bot-only battle each human of the winning side gets ⌊60/n⌋ (was 60 each); `bot_loss_war_points` removed (only 0 accepted). Time end: decided by points like the game (K32 client, W849), no longer assumed a draw. Mission pay bound (`checks::mission_pay_max`): damage share and item bonus (150 %) added, opponents with their lives (`battle::Enemy`), no known opponent = unbounded; supply points handed over in a trade move on the accounts (`checks::credit_trade`). See "Mission pay and war points (W849)" | `src/campaign_core/battle.rs`, `src/campaign_core/bot_result.rs`, `src/campaign_core/checks.rs`, `src/command.rs` (`trade_user_info`), `src/gateway_steelbound/limits.rs`, `src/campaign_core/w849_points_tests.rs`, `src/campaign_core/mod.rs` (test module), tests adjusted to the game values (`battle_tests`, `bot_result_tests`, `checks_tests`, `gateway_tests`, `integration_tests`, `w832_tests`, `gateway_steelbound/tests.rs`), `deploy/README.md`, `deploy/config/*.example` | no (game rule; the side limit needs `paired_results`) |
| W843 (K81): time lapse of a season against a local server. One command builds a throw-away PostgreSQL cluster on 127.0.0.1, the migrations, test keys and a configuration with every campaign rule, starts the release binary and plays 20 to 40 synthetic pilots through the gateway (pilots, purchases, results, captures), the extension channel (bot plans and results) and the Core API (vouchers, carry-over), with a bot farmer and a cheater; checks after every turn (turn-change steps, settlement and Elo, war recounted and replayed with `meta_karte_sim.take_open`, purchase limits, vouchers and circulation, claims, awards, bot cap, export schema 1 and 2) and at the end; per-turn figures and the database statements of every turn change; GREEN / RED. Python (like the other test clients), standard library + `cryptography` + the PostgreSQL programs. No server change | `tools/timelapse.py`, `deploy/README.md` ("Time lapse of a season") | no |
| W862 (fixes from the time lapse W843): (1) **map 0**: the gateway (`limits::Plausibility::map_ok`, results and bot plans) and the core (`gateway::record_result`, audit `result_refused ... bad_map`) take only the turn's maps `[public] map_base ..= map_base + 2` (map 0 with base 1 was stored as `0 + (turn - 1) x 3`, the last sector of the turn before, after it was decided); `limits.max_map` is accepted only with the same last map. Defense in depth: a battle of a turn whose war step ran (`takt_step` 'war') or on another map never reaches the war tide (`battle::war_tide_closed`, audits `war_tide_closed` and `war_points_dropped ... turn_decided`/`bad_map`; the battle is still scored for pay and Elo); the war step holds an exclusive turn lock (`battle::lock_turn_for_war`) that the settlement shares, so a battle counts before the decision or not at all. Before, reports of the previous turn (`turn_grace`) settled after the change still went into the war tide. (2) **Supply points**: unknown mission pay gets `checks::mission_pay_unknown_max` (12 000 / 9 000 + margins), never `SP_CAP`; a later save no longer hides an earlier unchecked one (`pending_peak`, `checks::keep_peak`, `compare`). (3) **Bot results**: bound to the battle by the plan, not by map and time window. A battle knows the plan of its host (`battle.plan_id`, migration `w862_battle_plan_link.sql`): `battle::assign` puts the host's own report into the battle of his open plan (`bot_result::open_plan_of_host`), and any other report joins a plan's battle only while the reporters fit the plan's humans per side (`bot_result::fits_plan`; the other accounts of a lobby are unconfirmed claims of the host, so only counts are used); `bot_result::pending_for` takes the pending result of the battle's plan (one per plan). Before, two lobbies on one map within 120 s were one battle, a valid result of a host alone with bots was rejected there (`more_humans_than_plan`, `side_not_in_plan`; time lapse run 2), and a plan with map 0 matched every map. `bot_min_battle_secs` at least the battle window `bot_result::MATCH_SPAN_SECS` (250 s) at start. (4) The export key (`public::load_or_create_key`) comes from the OS generator through the `ring` provider of rustls (Windows had no `/dev/urandom`), created only if missing, 0600 on Unix. Time lapse: `bot_min_battle_secs` 250, `bot_only_battles_per_turn` 1 (`--bot-cap`), the farm plays 2 battles beside a whole turn (it used to have the turn to itself), 12-minute turns | `src/gateway_steelbound/limits.rs`, `mod.rs`, `ext_session.rs`, `tests.rs`, `src/campaign_core/gateway.rs`, `battle.rs` (`assign`, `settle_one`), `takt.rs` (war step lock), `checks.rs`, `bot_result.rs`, `public.rs`, `mod.rs` (test module), `w862_fix_tests.rs`, `battle_tests.rs`/`checks_tests.rs` (maps of the turn), `ext_tests.rs` (battle with its plan), `public_tests.rs`, `sql/fork/w862_sp_pending_peak.sql`, `sql/fork/w862_battle_plan_link.sql`, `sql/fork/migrations.list`, `tools/timelapse.py`, `deploy/README.md`, `deploy/config/*.example` | no (Steelbound rules; the map range also upstream behind the gateway) |
| W852 (user decisions 12.12.2026; §2.1, §3.3, §12): **combat value per VT type** ("Kampfwert", Elo-like, never public): start values per class in the strength table (`[vt_combat]`, provisional from W828: lineup values x 5/4 = weak Gen 2 -458.75, strong Gen 2 +192.5, Gen 3 +213.75, Gen 1 0), tracked in every rated battle in the Elo transaction (`core.vt_rating` per start value version and type, `core.vt_rating_event`; rate 8 x (result - expectation) per side, each type by its share of the side's members, at most 400 from the start value). With `[vt_combat]` the expectation uses the combat value difference per member instead of `c` x value (players' Elo and bot plan alike). **Efficient bot VT choice**: VTs and strengths together; the lineups that reach 50 % within the plan tolerance, then the fewest Gen 3, then the smallest bot value sum (then the side's weights, bots nearest the players, plan id); the cap "no bot above the strongest player VT" is gone (the cheapest lineup keeps the bots below unless the strength needs more); the plan stores the combat values it used. **Claims from bot battles**: the claim step counts the battles against a bot party up to the cap (`battle_counted_pilot`, 6 per host and turn, 300 s, one open plan); active pilots and underdog activity unchanged. **Faction per side in the plan**: extension frame version 2 (`bot_plan_resp` with `u8 faction` per side), the server answers in the request's version (version 1 clients unchanged). Table version `w738-pw8-w828-w841-w852-2026-12-12`. See "Combat values and the efficient bot VT choice (W852)" | `src/campaign_core/vt_combat.rs`, `src/campaign_core/bot_plan.rs`, `src/campaign_core/rating.rs` (`vt_part`, `battle_expectation`, `RatedSide::vt_types`, tracking in `apply_rated_battle`), `src/campaign_core/bot_strength.rs` (`vt_combat`), `src/campaign_core/battle.rs`, `src/campaign_core/bot_result.rs` (`BattleBots::vt_types`), `src/campaign_core/economy.rs` (`claim_battles_by_pilot`), `src/campaign_core/supply.rs`, `src/campaign_core/ext.rs`, `src/core_api/ext.rs` (`PlanSide::faction`), `src/gateway_steelbound/ext.rs`, `src/gateway_steelbound/ext_session.rs`, `src/campaign_core/mod.rs` (modules), `data/bot_strength_table.toml`, `sql/fork/w852_vt_rating.sql`, `sql/fork/migrations.list`, `src/campaign_core/w852_tests.rs`, tests adjusted (`bot_plan_tests`, `rating_tests`, `bot_result_tests`, `ext_tests`, `gateway_steelbound/ext_tests.rs`, `integration_tests`, `w849_points_tests`) | no (Steelbound rules) |
| W865 (integration 3b; §2.1, §12.3, K02): **W852 on integration 3** (W862's binding of a bot result by `battle.plan_id` and W852's claims from bot battles hold together; test). **Measured combat values** (W853 bot lab, `[vt_combat]` version `w853-w865-2026-12-12`): `measured = [type, value, sd]` shrunk to the mean of the type's generation by its sd (normal prior, `prior_tau` 420 + `<class>_sd`; `vt_combat::shrink`), every start and tracked value within `cap` +-600; each type tracked with its own rate `rate` x sd / `rate_sd_ref` (8 x sd / 300; Vitzh, the reference, stays 0); the W852 format still parses (uniform rate). **VT choice without unneeded Gen 3**: table field `vt_tolerance_pp` (2; missing = `plan_tolerance_pp`, the W852 rule): order (beyond the VT tolerance, Gen 3, beyond the plan tolerance, value sum, ...); 3 players at 1 550 no longer get a Quasar. **Rules only with the pairing**: `[campaign] steelbound_rules` without `[server_checks] paired_results = true` stops the start (`ServerChecks::from_toml`). **Kills bounded in the pay check**: `checks::kills_max` (lives of the known opponents, each at most 1 + time / 30 s, plus the lives by time of every opponent place without a report) instead of the pilot's own report up to `max_user_stat`; the damage share takes the same per-opponent bound. `serde_json` `float_roundtrip`: stored plan inputs (combat values) read back bit-exact. Table version `w738-pw8-w828-w841-w853-w865-2026-12-12`. Time lapse: the claim checks follow W852 (claims only for pilots with a counted battle, `battle_counted_pilot`; the farm counts at most the cap), and the honest pilots report war points like the game (floor(60 / n) for a win, 0 otherwise; since W849 the gateway refused their former 100 + 10 x kills, so only bot battles fed the war tide). See "Combat values and the efficient bot VT choice (W852)" and "Mission pay and war points (W849)" | `data/bot_strength_table.toml`, `src/campaign_core/vt_combat.rs` (`shrink`, `rate_of`, `cap`, `sds`), `src/campaign_core/bot_strength.rs` (`vt_tolerance_pp`), `src/campaign_core/bot_plan.rs` (`best_off`, `choose`), `src/campaign_core/checks.rs` (`kills_max`, `lives_by_time`, `OPPONENTS_MAX`, `LIFE_SECS_MIN`, `FOUGHT_SECS_MAX`, `paired_for_the_rules`), `src/campaign_core/battle.rs` (`SettledPilot::unseen_opponents`, `fought_secs`), `Cargo.toml`, `deploy/config/*.example`, `testdata/bot_strength_w852.toml` (the W852 table for the W852 tests), `tools/timelapse.py` (claim checks), `deploy/README.md`, `src/campaign_core/w865_tests.rs`, `src/campaign_core/mod.rs` (test module), tests adjusted (`bot_plan_tests`, `bot_result_tests`, `checks_tests`, `integration_tests`, `w852_tests`, `w862_fix_tests`) | no (Steelbound rules) |
| Security review 13.12.2026 (M1, N1, H1): **Combat values only from paired human battles** (M1): `core.vt_rating` follows a rated battle only when it is paired between humans (`RatedBattle::human_paired`, set by `battle::rated_battle`: no bot party, `bot_result.bot_only` false, humans on both sides; `RatedBattle::tracks_combat_values`); a bot battle rests on the host's report alone and the values are global (every player's bot plan and expectation). Bot battles (also over the cap) and unpaired results never move them; the players' Elo, claims and war points of bot battles stay as decided (user 12.12.2026). Second barrier against two humans who arrange their results: per turn (Monday 06:00 UTC to Monday 06:00 UTC) and type at most `turn_drift` (10, new key of `[vt_combat]`, default 10) away from the value before the turn's first tracked battle (`vt_combat::bound_turn`, base from `core.vt_rating_event`, `load_turn_base`). **Trade: the offerer is checked at the acceptance** (N1): under the pilot locks, not banned, no suspended identity, still on the offer's side; otherwise the offer is closed as `failed` (`suspended` / `wrong_side`) and the acceptor gets `no_offer`; the board leaves such offers out; SetUserFaction and DelUserInfo close the pilot's offers of the old side in their transaction (`trade_market::close_off_side`). **Time lapse** (H1): no connection before the own cluster runs (a failed `pg_ctl start`, port taken, never drops a database on another server), `--db` only `[a-z0-9_]{1,40}` and quoted. See "Combat values and the efficient bot VT choice (W852)" and "Trade market (W850)" | `src/campaign_core/rating.rs` (`human_paired`, `tracks_combat_values`, `apply_rated_battle`), `src/campaign_core/vt_combat.rs` (`turn_drift`, `TURN_DRIFT_DEFAULT`, `turn_window`, `bound_turn`, `load_turn_base`), `src/campaign_core/battle.rs` (`rated_battle`), `src/campaign_core/bot_result.rs` (`BattleBots::bot_only`), `data/bot_strength_table.toml` (`turn_drift`), `src/campaign_core/trade_market.rs` (`offerer_blocked`, `close_off_side`, board), `src/command.rs` (`set_user_faction`, `del_user_info`), `tools/timelapse.py`, `deploy/README.md`, `src/campaign_core/secrev_1213_tests.rs`, `src/campaign_core/mod.rs` (test module), tests adjusted (`trade_market_tests`, `bot_result_tests`, `w852_tests`, `w865_tests`, `rating_tests`, `bot_plan_tests`) | no (Steelbound rules) |
| W875 (preview 13.12.2026): **Pilot profiles over the change of the round.** Before, only the pilots of the round's full ranking list (`pilots[]`) had a pilot file, so right after a round change every profile was "not found" and the names of the Hall of Fame (war leaderboards, round archives) lost their links. Now the export also writes a pilot file for every other pilot of the current season (`leaderboard`, any round, values not all zero) and for every pilot a war leaderboard names (overall and per side, the same selection as `war.json`: `meta_export::board_players`); schema 1, additive: the main document lists them in `profiles[]` (name and slug only). Same fields as before (no new pilot data); empty round values (`round` all zero, `turn` null, empty history/battles/VTs/awards) when the pilot has not played in the round; a pilot of the round beyond `ranking_pilots` keeps the round values. Privacy as schema 1: display name or `Pilot #NNNN`, banned accounts and suspended identities never (`HIDDEN` on both new queries, also on the war sums), files of pilots no longer listed are removed after the main document is written (`publish`). Size: at most `MAX_PROFILES` (500) outside the list, ordered pilots of the round, season (kill points), war leaderboards (latest war first); `profiles[]` gives way (least relevant first, with the files) after `matches[]` is down to `FIT_MIN_MATCHES` (5), so the 256 KiB limit always holds (worst case with the default list lengths: 224 KiB, 27.5 KiB of it `profiles[]`). Estimate after one year (52 weekly turns, 6.5 rounds, the season resets the leaderboard): profiles = pilots of the season plus at most 4 x `leaderboard_size` (25) per war; with 100 to 300 active pilots 100 to 400 files of 0.4 to 11 KiB each (a profile without a round about 0.4 KiB; on disk at most 4.5 MiB, typically about 1 MiB) and 5 to 20 KiB `profiles[]`; the hard limits (500 profiles, 64 KiB per file, 256 KiB main document) hold for any number of pilots. **Security review W875 (13.12.2026):** (1) *Profile of the right person:* a war pilot gets a profile only under the own name the war's file shows: never under a placeholder (a `Pilot #NNNN` of an ended war is a number of its own season and document; today it may be someone else's), and for an ended war only when the display name was set before the war ended (`WarEntry::name_held`: `display_name.changed_at <= war.ended_at`; an ended war's `war.json` is written once after the end and then never again, names are unique at any moment and every change moves `changed_at`, so the frozen file shows exactly this name for this pilot). A running war's file is rewritten on every export (always the names of now). A war pilot that is also a pilot of the round or the season keeps that profile. *Not preventable in the export alone:* a name the frozen file shows for pilot A that A gave up after the war and B took after the reservation (`display_name_reservation.until`): the export has no name history (the reservation row is gone by then), and the page links by name, so the Hall of Fame (frozen `war.json`, round archives) may link that name to B's profile, and B's profile may count A's war rows in its war career. Clean fix needs data the page can check per file, e.g. the time the current holder took the name (`changed_at`, coarse) next to each profile, or a vouched list (war, name, slug) from the export; both put new data into the public document and are a user decision; open. The website (W875 web) links no placeholder in the Hall of Fame and gives a placeholder no war career. (2) *Side only with a mission in the round:* a profile without a mission in the current round has `side` null (the account's side chosen since stays private; the war side is in `war.json`); the queries no longer read `accounts.faction` for the season and war pilots. (3) *Round archives keep their matches:* `build_for_archive` (used by `meta_export` for the archive of a finished round) builds no `profiles[]`, so the matches never give way for profiles the archive does not keep (cut as before W875). (4) *Old pilot files go last:* `publish` writes the pilot files, then the main document atomically, then removes the files it no longer names (`write_pilot_files`, `remove_stale_pilot_files`); before, the first of two `sync_pilot_files` calls removed them before the document was written, so an error in between left the online document with dead profile links. (5) *Load:* the war rows are read pre-filtered in SQL to the places the leaderboards can name (`rank()` over points and kills <= `leaderboard_size` per war overall and per war and side, ties at the last place included; the exact order with the name follows in `board_players`); `collect` takes the `PublicConfig` (battles and leaderboard size). | `src/campaign_core/public.rs` (`SeasonPilot`, `WarEntry` (`name_held`), `collect`, `profile_selection`, `ProfileOnly`, `MAX_PROFILES`, `FIT_MIN_MATCHES`, `fit_list`, `build_all`, `build_for_archive`, `write_pilot_files`, `remove_stale_pilot_files`, `publish`), `src/campaign_core/meta_export.rs` (`ranked`, `board_rows`, `board_players`, archives through `build_for_archive`), `src/campaign_core/public_tests.rs` (`public_profiles_survive_the_round_change`, `public_profiles_order_and_limit`, `db_public_profiles_after_the_round_change`; security review: `secrev_war_profiles_only_under_held_own_names`, `secrev_profile_side_only_with_a_mission_in_the_round`, `secrev_round_archive_keeps_its_matches`, `secrev_publish_removes_old_pilot_files_last`, `db_secrev_war_rows_names_held_and_board_places`; size, sync and export tests adjusted), `src/campaign_core/rating_tests.rs` (`collect`), `docs/SCHEMA2.md` | no |
| W880 (user decisions 13.12.2026, KRIEG_UND_KAMPAGNE.md 2.4/7.1): **The war on a board of fields, rule b, operation names.** Every region of the map (in the interface a **zone** of the strategic board; name, lore line and kind from `meta_board.json`, region ids unchanged) has 3 fields; its owner is the side with the most fields (tie: the old owner stays). After every turn place 1 takes **k fields** from the last place, k = 1, +1 per quota step (whole numbers: quota units x 100 against percent; last place with quota 0: 3; steps see the addenda). Fields only at the front (the tool's `take`: a region where place 1 stands or which it borders; started regions first; fixed map order), then neutral fields, then fields of place 2 (W822 fallback). HQ fields protected while the side has fields elsewhere; a side without fields is out. **Rule b:** a side that holds all 33 fields decides the war (`meta.war.decided_*`); later turns are stored frozen; the war ends with turn 8 of that round and the next round starts the next war on the start board; no soft end. Should the round counter start over before that turn 8, the war ends at its last decided turn. **Operation names** per round (`operation.rs`: Ashfall ... Zephyr, Ullage instead of Umber, then "II", "III"; numbering see the addenda), in schema 1 (`period.operation`) and schema 2 (chronicle sections, live, archive, decision). Migration `w880_war_fields.sql` (idempotent): the running war goes on in the field model, every region 3 fields of its owner; ended wars stay `model = regions` and readable (old turns replay as "the region with all 3 fields"). Export: `fields`, `takes`, `k`, `war.decided` (`ends_with`, `turns_left`, `ends_at`), `last_week`, `board.zones`, events `war_decided`/`fields_taken`/`frozen`, compact chronicle takes `[zone, from, to]` (docs/SCHEMA2.md). No new client input: everything follows from the stored sector wins of the turn. Cross-check against the tool: `testdata/w880/hex_trace.json` (16 campaigns x 10 rounds through the server rules, from `meta_karte_hex_sim.py trace`) and the tool's war statistics (port of CPython's random). **Addenda 1-3 (13.12.):** operation fields carry the **code word only** (`"Cobalt"`; Kittiwake/Yardarm instead of Kestrel/Yarrow), numbered over **all rounds of the instance across seasons** (`operation::Operations` from the distinct (season, round) of `meta.turn` plus the running round; earlier rounds count), zone names from W881 (`meta_board.json`, with the website slug `zone`); k steps **1.5 / 2.5** (with 3 sectors: 1:1 -> 1, 2:1 -> 2, x:0 -> 3); **orders** (KRIEG_UND_KAMPAGNE.md 8.2: per round and side one attack on a front zone from the board alone, the leading opponent first, RB from turn 3, `consolidate` after a decision; not stored, derived from the board at the round start), **stakes** (8.3: sector j of turn t -> active order (j + t) mod n, display only), the fields of a turn fall **in the order zone of place 1 first**; **island memory** (8.5: winner of every played sector of every decided turn in `meta.turn_sector`, filled at the turn change, the running season's earlier turns filled in from `wartide`; schema 1 `island` with `landings` and per sector `fought`/`wins`/`last`/`streak`); export 8.7: `operation{name, number, orders}`, `live.stakes`, `rounds[].orders`/`turns[].stakes`/`moves`, archive `orders`/`stakes`/`moves`; `live.change`/`options[].change` removed (SCHEMA2.md); the oldest round details give way when `war.json` would pass 256 KiB. Cross-check: the tool's trace now includes orders and stakes. Glory only | `src/campaign_core/meta_map.rs` (`Fields`, `Board`, `Take`, `k_of`, `take_turn`, `play_turn`, `TurnOption`, `MetaBoard`, `Order`, `orders`, `Stake`, `stakes`), `src/campaign_core/meta_board.json`, `src/campaign_core/operation.rs` (`Operations`, `running_season`), `src/campaign_core/meta_store.rs` (`board`, `boards_after`, `war_row`, `end_war`, `Decision`, `WarModel`, rule b in `decide_turn`, `round_orders`, `record_sectors`, `island`, `operations`), `src/campaign_core/meta_export.rs`, `src/campaign_core/public.rs` (`period.operation`), `sql/fork/w880_war_fields.sql`, `sql/fork/migrations.list`, `docs/SCHEMA2.md`, `testdata/schema2/` (new `war-decided.json`), `testdata/w880/hex_trace.json`, `tools/timelapse.py`, tests (`meta_map_tests`, `meta_export_tests`, `bot_result_tests`, `public_tests`) | no |
| W880 security review 13.12.2026 (no high/medium findings; fixed before the merge): **no panic, no lost export.** Decision of a war in a round archive without index into the placement (`build_round`); the end time of a decided war overflow safe (`decided_ends_at`, `checked_mul`/`checked_add_signed`, an absurd `turn_length` gives `ends_at` null); a failure of the meta level leaves `period.operation`/`island` of the schema 1 export null and is logged instead of failing the whole export (`public::meta_extras`, savepoint); `war.json` of a war of decades drops its oldest `chronicle[]` entries after the round details (`chronicle_omitted`), and a war whose file cannot be written is logged and counted (`ExportStats::war_errors`) without stopping the other wars and `index.json`; deploy/README "War on fields (W880)": the migration is not backwards compatible, back up `pg_dump -n meta` before the deploy, way back only with that dump | `src/campaign_core/meta_export.rs`, `src/campaign_core/public.rs`, `src/campaign_core/meta_export_tests.rs`, `docs/SCHEMA2.md`, `deploy/README.md` | no (Steelbound rules) |
| W880 addendum 5 (user decision 13.12.2026: the server hands out the theatre fields): **theatre map and forecast.** The public export computes the owner of each of the 103 fields of the theatre map ("War situation" screen) from the war influence (`sides[].influence`, `turns[].influence`) with the game's priority lists and swaps, the RB stand-in field and the base fields, the same result as `forceOwners` of the web page (checked locally against it for every time-lapse state); schema 1 `theatre {owners[103]}` and `turns[].theatre`. The game's tables are **not** in the repository: `[public] theatre_tables` (default `/var/lib/steelcore/theatre-tables.bin`), a 0x488-byte block checked by length and SHA-256 at every export run; missing or wrong: logged, `theatre` null, nothing else changes. `tools/theatre_tables.py` writes the file from the operator's `loc.xbe` (read only, checksum, no game bytes in the tool). Forecast "If the turn ended now" = `live` of `war.json` (same `play_turn`, nothing written), new `live.separated_by` (`quota`/`points`/`order` per two neighbouring places: ties visible). Tests with synthetic tables only (`theatre_tests`), `w880_separated_by_shows_ties`, `db_meta_forecast_equals_the_turn_end`; time lapse `--theatre-tables`. No new client input | `src/campaign_core/theatre.rs`, `src/campaign_core/theatre_tests.rs`, `src/campaign_core/public.rs` (`theatre_tables`, `load_theatre`, `theatre_json`), `src/campaign_core/meta_map.rs` (`separated_by`), `src/campaign_core/meta_export.rs`, `tools/theatre_tables.py`, `tools/timelapse.py`, `docs/SCHEMA2.md`, `deploy/README.md` ("Theatre tables (W880)") | no |
| W880 addendum 6 (14.12.2026, website leaderboards W888): **leaderboards per war, round and turn.** At every turn change one row per pilot of the decided turn in `meta.turn_pilot` (+ `meta.turn_pilot_vt`): the ten ranking sums of `public.leaderboard`, the booked war points of the pilot's mission reports, the booked battles with their win streak (best, leading and trailing run, so turns combine exactly across turn boundaries) and their VTs; verified results only, hidden pilots stored and left out on export; the running season's earlier turns are filled in at the next turn change (`leaderboard::record`, like `record_sectors`). Export (schema 2, docs/SCHEMA2.md "Leaderboards"): one file format on every level with the same columns (kill points, kills, deaths, missions, wins, hits/shots, base captures, captures, tip-overs, war points, battles, best streak, most driven VT, turn awards summed per category and first places): immutable `rounds/season-<s>-round-<r>/turn-<t>.json` and `.../leaderboard.json`, the full war list `<n>/leaderboard.json` (all pilots instead of the top N), `live/round.json` and `live/turn.json`; pages of 300 pilots instead of cutting; links in `index.json` (`wars[].leaderboard`, `rounds[]`, `live`). Schema 1 unchanged (its size budget). No new client input | `src/campaign_core/leaderboard.rs`, `src/campaign_core/leaderboard_tests.rs`, `src/campaign_core/meta_store.rs` (`decide_turn`), `src/campaign_core/meta_export.rs` (`add_leaderboard_links`, `write_pages`, `export`), `sql/fork/w880_leaderboards.sql`, `sql/fork/migrations.list`, `docs/SCHEMA2.md`, `deploy/README.md`, `tools/timelapse.py`, tests (`meta_export_tests::db_leaderboards_turn_round_war`) | no |
| W880 addendum 7 (14.12.2026, independent review of addenda 5/6): **hidden pilots and annulments reach the immutable files; ranks.** Per written file below `war/` the export keeps its players, turns and their revision (`meta.public_file`, the only table the export writes): a file is written again when one of its pilots is hidden now or one of its turns was computed again after an annulment (docs/SCHEMA2.md "Rewritten files"); an archive of an earlier season that cannot be built again has its pilot parts withdrawn (`pilots_withdrawn`). The turn job (`TaktHooks::war_refresh`, every run) computes the stored pilots of turns with results annulled after the turn change again and takes the annulled stats off `meta.war_pilot` (`leaderboard::refresh_annulled`, `meta.turn_annulled`, `meta.turn.pilots_rev`). Live files are removed without a running turn. Leaderboards: competition ranks (1, 1, 3) by kill points and kills, ties in player order (never the name), win streaks end at weeks without stored pilots, award places only on request of the caller; one `INSERT ... unnest` per table at the turn change, `live()` in a read-only snapshot with a statement timeout; the theatre table file is checked and read on its open handle (at most one byte past the block), the tool writes it 0640. Not corrected after an annulment: `meta.war_vt` (side totals) | `src/campaign_core/leaderboard.rs`, `src/campaign_core/meta_export.rs` (`Files`, `withdraw_pilots`, `write_pages`, `remove_pages`, `export`), `src/campaign_core/takt.rs`, `src/campaign_core/public.rs` (`snapshot_players`), `src/campaign_core/theatre.rs`, `tools/theatre_tables.py`, `sql/fork/w880_public_files.sql`, `sql/fork/migrations.list`, `docs/SCHEMA2.md`, `deploy/README.md`, tests (`meta_export_tests::db_hidden_pilot_and_annulment_rewrite_files`, `leaderboard_tests::streak_breaks_at_a_gap`, `equal_values_share_the_rank_and_names_do_not_order`) | no |
| W880 addendum 8 (14.12.2026, second review, numbers after annulments): **war sums derived, claims before reads.** `meta.war_pilot` is no longer added up and corrected by subtraction: it is the legacy base `meta.war_pilot_legacy` (turns decided before the migration whose pilots are not stored) plus the war shares of the war's stored turns (`meta.turn_pilot.war_side`/`war_sums`, the three sides' leaderboard rows as the war step always summed them), set again absolutely for the pilots of a turn whenever its pilots are stored or computed again (`leaderboard::war_sums`); the war step writes them only through `leaderboard::record`. The turn change claims a turn's annulled ledger rows before it reads its results; the turn job (`refresh_annulled`) claims with `INSERT ... ON CONFLICT DO NOTHING RETURNING`, computes only the turns it claimed, sorted, under the war lock of the turn change (`LOCK TABLE meta.war IN SHARE ROW EXCLUSIVE MODE`, taken only when something is pending). So a late result of a turn booked during the next one and annulled, an annulment between read and mark, or two job runs at once count nothing twice or never. The running season also follows `public.season.started_at` (`meta_store::running_season_of`, `operation::running_season_at`): after a season reset with exactly one decided turn the old R1T1 is not the new one. Live files are removed when writing them fails; the theatre table path must be a regular file before it is opened (`symlink_metadata`). Migration `w880_public_files.sql` (not deployed before) sets the running season's war sums once from the leaderboard. Still not corrected after an annulment: `meta.war_vt` | `src/campaign_core/leaderboard.rs` (`record`, `war_sums`, `refresh_annulled`, `pause` test hook), `src/campaign_core/meta_store.rs` (`decide_turn`, `running_season_of`), `src/campaign_core/operation.rs`, `src/campaign_core/meta_export.rs` (`remove_live`), `src/campaign_core/theatre.rs`, `sql/fork/w880_public_files.sql`, `docs/SCHEMA2.md`, `deploy/README.md`, tests (`meta_export_tests::db_n8_annulment_in_every_window`, `db_n8_late_result_annulled`, `db_n8_season_reset_after_one_decided_turn`, `db_n8_migration_sets_war_sums_again`, `meta_map_tests::operation_numbers_count_over_seasons`, `theatre_tests::theatre_file_missing_or_wrong_is_no_crash`) | no |
| W880 addendum 9 (14.12.2026, review W898 of addendum 8): **late results count once the turn grace is over; legacy base as added.** Every decided turn is computed once more, finally, when its turn grace is over (`leaderboard::finalize`, in the war step of turn T + grace + 1 or the first turn of a later round; grace = `[gateway_steelbound.limits] turn_grace`, read at start by `meta_store::init`; new column `meta.turn.finalized`): late results then always count and a turn's numbers no longer depend on whether something in it was annulled. Turn computations share `recompute` (claim annulled rows before reading, as before); `pilots_rev` grows only when the stored pilots changed (md5 of the rows), so unchanged turns keep their files. The turn job commits or rolls back explicitly (war lock never left to a dropped transaction). A new campaign season when the round counter **or** the season start says so (`operation::running_season_at`, `season_of_turn`, also in `decide_turn`). Migration `w880_public_files.sql` (not deployed before): the legacy base of a war over a season reset takes the running season off as the old war step added it (results annulled after a decision added back, late results taken off, from the ledger), no all-zero base rows; the data part runs only on the first run. Read-only pre-deploy check `deploy/check_w880_legacy.sql` (counts only). The war share test is `any != 0` in code and migration (no overflowing sum). No new client input | `src/campaign_core/leaderboard.rs` (`finalize`, `recompute`, `fingerprint`, `refresh_annulled`), `src/campaign_core/meta_store.rs` (`init`, `turn_grace`, `decide_turn`), `src/campaign_core/operation.rs`, `sql/fork/w880_public_files.sql`, `deploy/check_w880_legacy.sql`, `docs/SCHEMA2.md`, `deploy/README.md`, tests (`meta_export_tests::db_n9_late_results_count_when_grace_over`, `db_n9_migration_legacy_over_reset`, `db_n9_season_reset_start_before_last_old_turn`, `db_n9_refresh_window_and_side_change`, `meta_map_tests::operation_numbers_count_over_seasons`) | no |
| W902 (15.12.2026, review of W880 addendum 9, before the deploy): **one season filter.** `leaderboard::record` and `finalize` take only the turns of the running season that ended after `public.season.started_at`, the same filter as the turn job (`leaderboard::RUNNING_TURNS`, one constant; `decide_turn` passes the start). `refresh_annulled` logs a failed rollback and returns the error that made it fail. `meta_store::init` reads `Settings` (map base, turn grace; same parser as the gateway) and warns at start when `turn_grace` is longer than a round (still valid). `deploy/check_w880_legacy.sql` (read only, counts only) also counts the last season's turns that ended at or before the start (expected 0) and the pilots whose legacy base would be cut at zero (leaderboard writes without a ledger row). No schema change, no new client input | `src/campaign_core/leaderboard.rs`, `src/campaign_core/meta_store.rs`, `deploy/check_w880_legacy.sql`, `deploy/README.md`, tests (`meta_export_tests::db_w902_turn_before_season_start_not_computed`, `db_w902_annulment_while_finalizing`, `db_w902_migration_late_then_annulled_and_annulled_before_decision`, `db_w902_turn_grace_from_the_configuration`, `meta_store_turn_grace_longer_than_a_round_warns`) | no |
| W902 R1 (15.12.2026, independent review of W902): **unstored turns said in the log; the check checked.** `decide_turn` asks after `leaderboard::record` whether the turn just decided got its pilots (`leaderboard::unrecorded_turn`); a turn that ended at or before `public.season.started_at` (outside `RUNNING_TURNS`, e.g. a reset whose start lies after a turn decided late) is not stored, and the turn change warns in the server log (stderr, as the turn job in `takt.rs`; the failed rollback of `refresh_annulled` now uses the same path). `deploy/check_w880_legacy.sql` sets `SET LOCAL statement_timeout = '30s'` after BEGIN; a test checks the file itself (starts with `BEGIN TRANSACTION READ ONLY;`, ends with `ROLLBACK;`, no writing word outside comments). No schema change, no new client input | `src/campaign_core/leaderboard.rs`, `src/campaign_core/meta_store.rs`, `deploy/check_w880_legacy.sql`, `deploy/README.md`, tests (`meta_export_tests::db_w902_r1_turn_decided_before_season_start_warns`, `w902_r1_legacy_check_file_is_read_only`) | no |
| W910 (15.12.2026, before the deploy): **known limit: parallel battles on the same map.** The reports carry no key of the lobby they come from (the original protocol has none), so `battle::assign` puts every report of the same round, turn and map within 120 s of a battle's first report into that battle. Two lobbies on the same map at the same time become ONE battle, in any order of their reports: opposite winners are a conflict (equal support: annulled, both lobbies lost; otherwise the majority decides against one lobby's pilots, their war points are dropped), equal winners share the side cap of one battle (60 war points instead of 120) and are rated as one larger battle; an unpaired report is paired by the other lobby. Other maps, other turns, reports more than 120 s apart, a rematch of the same pilots and a server restart between the reports are correct. No behaviour change; tests pin it down, `db_w910_same_map_parallel_lobbies_wanted` (ignored) states the wanted behaviour. Proposed fix (user decision): a match key of the lobby sent by each pilot's own client over the extension channel (see the W910 report) | `src/campaign_core/w910_tests.rs`, `src/campaign_core/mod.rs` (test module) | no |
| W911 (15.12.2026, user decision: in 0.10.0, beta without migration): **battles by lobby key** (fixes the W910 limit). The Steelbound host draws 16 random bytes per mission and hands them to the members over the lobby's encrypted rule channel; every pilot sends them over **his own** extension connection (`lobby_key`, `0x04`, answer `0x84`; bound to the ticket identity, only pilots with a side, `ExtLobbyKey` audit rows, the usual extension limits). They land in `lobby_key_claim`. **The key is mandatory:** the gateway looks up the pilot's newest claim inside the sortie window (120 min, `GatewayCore::lobby_key_of`) before a result (`AddUserPoint`, `AddMissionPoint`) is applied; without one the result is refused (answered like every refused result, nothing applied or recorded, audit outcome `no_lobby_key`, journal line). The checked key goes with the record (`ResultRecord::lobby_key`) into `gateway_result.lobby_key`, and `battle::assign` only ever groups reports of the same key (`battle.lobby_key`). Both columns are `NOT NULL` in the base schema (`w820_fundament.sql`, together with `lobby_key_claim`); **no migration**: the changed `once` file makes `migrate.sh` stop on an existing database, the deploy starts from a new database (deploy/README.md "Lobby keys"). The key is no proof: a pilot can only file his own reports under it; a wrong key separates only his own reports (unpaired, as if he had not reported), a guessed one reaches nobody (128 bits), a known foreign key still meets the majority and once-per-battle rules. Random, not personal, never exported (export schemas unchanged). `db_w910_same_map_parallel_lobbies_wanted` is on and passes; the other W910 tests now show reports that share one key (rules unchanged); W911 tests for every report order, wrong/foreign/missing key, rematch, restart, the claim link, and the refusal over the gateway protocol (`gateway_tests`); the time lapse sends keys, checks one battle per key and no `no_lobby_key` refusal. **Active pilots** (user decision on W910 finding 2): `sides[].active` counts the pilots of this or the last turn, in turn 1 including the last turn of the round before (`public::active_by_side`; before, every round started with 0/0/0) | `sql/fork/w820_fundament.sql`, `src/campaign_core/battle.rs` (`assign`, `LOBBY_KEY_WINDOW_MINUTES`), `src/campaign_core/gateway.rs` (`lobby_key_of`), `src/core_api/gateway.rs` (`ResultRecord::lobby_key`, `GatewayCore::lobby_key_of`), `src/gateway_steelbound/session.rs`, `src/campaign_core/ext.rs` (`record_lobby_key`), `src/core_api/ext.rs` (`LobbyKeyClaim`, `LobbyKeyOutcome`, `ExtCore::lobby_key`), `src/gateway_steelbound/ext.rs`, `src/gateway_steelbound/ext_session.rs`, `src/campaign_core/public.rs` (`active_by_side`), tests (`w910_tests`, `w911_tests`, `gateway_tests`, fixtures with the shared test key), `tools/timelapse.py`, `tools/public_demo_seed.sql`, `deploy/README.md` | no (Steelbound rules) |
| W920 (16.12.2026, review of W911 before the deploy): lobby keys get their own slow limit per identity (`identity_key_rate`/`identity_key_burst`, 1/min, burst 4; honest use is one to three per mission, retries included), `lobby_key_claim` holds one row per pilot and key (`UNIQUE (player_id, lobby_key)`, a repeat only renews `at` and stays the newest claim, `LobbyKeyOutcome::Repeated`, answered as 0 recorded, **no audit row**), `LobbyKeyClaim` prints only a 32-bit tag in `Debug`, never the key; `gateway_result.lobby_key` is `NOT NULL` from the start (the W911 transition `UPDATE ... md5(...)` / `SET NOT NULL` removed, the schema needs a new database anyway). Tests in `w911_tests` (repeat writes no row, limit and honest use) | `sql/fork/w820_fundament.sql`, `src/campaign_core/ext.rs` (`record_lobby_key`), `src/core_api/ext.rs`, `src/gateway_steelbound/ext.rs`, `src/gateway_steelbound/ext_session.rs`, `src/gateway_steelbound/limits.rs`, `src/gateway_steelbound/mod.rs`, `src/campaign_core/w911_tests.rs` | no (Steelbound rules) |
| W920 addendum 1 (16.12.2026, review of W920): (1) only a repeat of the pilot's **newest** claim is silent (`record_lobby_key` reads the newest claim under a per-pilot advisory lock); a switch back to an older key (A, B, A) changes the battle of his next result, so it is recorded with an audit row and its row becomes the newest again (fresh `claim_id`). (2) A plan or lobby key frame that the general extension limit refuses gives its token of the own limit back (`KeyedLimiter::refund`), so a refusal costs no token. (3) Every `*_burst` of `[gateway_steelbound.limits]` must be at least 1 (`Limits::check_bursts`, config error at start; a smaller burst never lets a request through) | `src/campaign_core/ext.rs`, `src/gateway_steelbound/ext_session.rs`, `limits.rs`, `tests.rs`, `src/campaign_core/ext_tests.rs`, `w911_tests.rs` | no (Steelbound rules) |
| W919 (16.12.2026, campaign restart with 0.10.0, #207): **mode per server check**. `[server_checks] mode` is the default, `modes = { start_sp, save, purchase, capture }` sets single checks (`checks::Modes`, `checks::Check`); an unknown key in `[server_checks]` or `modes`, an unknown check or value stops the start (before, unknown keys were ignored). Each check refuses, corrects and audits by its own mode (audit `outcome` = that mode, no row in `off`); the supply point account is kept while `start_sp`, `save` or `purchase` is not `off` (`Modes::account`), a purchase is taken off it then also with `purchase = "off"`. Example configuration of the restart: `start_sp` and `purchase` `enforce`, `save` (mission pay, awards, trades) and `capture` `observe`. No migration (beta, wiped). **Reset with the accounts:** `deploy/server/reset_campaign.sh` fills a new database (full schema, pre-season seed) and copies only the core account tables from the old one (`pg_dump --data-only`, sequences, checks), the old database is only read. See "Modes per check (W919)" and deploy/README.md "Campaign restart with a new database" | `src/campaign_core/checks.rs`, `src/campaign_core/w919_tests.rs`, `src/campaign_core/checks_tests.rs` (W916 test `db_capture_once_through_the_hangar`), tests adjusted (`battle_tests`, `integration_tests`, `w845_swap_tests`, `w865_tests`), `deploy/config/steelbound-rules.toml.example`, `deploy/server/reset_campaign.sh`, `deploy/README.md`, `tools/timelapse.py` (`--checks-mode restart`, `--pgdata`) | no (Steelbound rules) |
| W935 (18.12.2026, finding of the W934 test): **a refused trade keeps the session.** The game ends the campaign connection on any status other than 0 (and the delay status 4) of TradeUserInfo and TradeVT (`FUN_0011FAA0`); only a failed TradeToken ends cleanly. A trade refused for its **content** (items across the sides, after a side change, over the account; VTs not owned, VT for nothing, values apart, hangar full, unknown value; a partner that left or never answered within 10 s) is now answered in-band with status 1 (`command::TRADE_REFUSED`) on both sides instead of `Reject`; nothing is stored (as before), the item audit stays, the gateway audit says `refused`. The Steelbound client (W935, `loc_trade.c`) turns status 1 into the game's own failure path ("Trade failed.", both stay in the chat room / debriefing); older clients end the session as before. Protocol violations an honest client cannot cause (unknown or spent token, a party that is not the issuer or the named partner, the same identity twice, sides that name others, different swaps, a VT twice, more than 16 VTs, no pilot, a database error) still reject and end the session. W941 (review): both sides always get the same result (timeout vs. booking decided under the pending lock, booking in its own task), a protocol violation rejects only its author (the other side gets status 1), and a trade is booked whole or not at all (the VT part is seen in the traded pilot records at TradeUserInfo: refused whole at once, or the pilot part is held and booked with TradeVT); audit `refused:<reason>`. W935 Nachtrag 4: the client announces the VT part with TradeUserInfo (`rx::TRADE_ANNOUNCE_MAGIC`); none or contradicting announcements refuse the trade, an announced VT part holds the pilot part for TradeVT, otherwise it is booked at once (no waiting time). W935 Nachtrag 5: the token is bound to the two identities of TradeUserInfo, a command of a party ending without a booking ends the token's trade (held part dropped, further commands `trade_ended`, status 1), a new token of the issuer ends the old one in-band. See "Trades" → "Refused trades (W935)" | `src/command.rs` (`TRADE_REFUSED`, `trade_refusal_in_band`, `trade_run`, `trade_status`, `trade_user_info`, `trade_vt_part_announced`, `trade_vt`), `src/command/rx.rs` (`decode_trade_announce`), `src/gateway_steelbound/session.rs` (audit `refused`), `src/campaign_core/trade_tests.rs` (`db_w935_partner_timeout_is_answered_in_band`, theft in-band), `command::trade_tests::w935_refusals_in_band_or_reject` | no (needs the Steelbound client) |
| W937 (18.12.2026, cleanup before the 0.10.0 restart): compatibility with old campaign states and old clients removed (region model of the wars before W880, way back before the core split, bot plan frame version 1, transition tests), one audit writer (`campaign_core/audit.rs`) and one pilot lock helper (`hangar::lock_pilots`), dead code; `restore.sh` takes only a dump with the database's schema files, `limits.ext_channel = false` stops the start. Block 2: **one base schema** instead of the 28 `once` migrations (the restart builds a new database), schema-identical to the old line (`pg_dump --schema-only`), seeded rows in their own file; `migrate.sh` refuses a database built by the old files; advisory lock keys as named constants; test-only functions behind `cfg(test)`; unread gateway counters and `public_demo` removed. See "Base schema (W937)". Block 3 (review W945): `restore.sh` restores into a database made with `createdb` under `RESTORE_CORE` (the database's schema files are only read without it), keeps the plain dump when a restore is refused or fails, warns about a dump from before 0.10.0; the leftovers of the old models dropped by the first `once` file after the base (`w937_drop_leftovers.sql`). Block 4 (review W950): `restore.sh` reads the whole dump before any change (a truncated dump or one without `fork_migrations` is refused) and restores in one transaction (drops and `pg_restore` output, `COMMIT` only after the whole dump; refuses another open session or a `systemctl` without answer), the confirmation files go on every exit; `reset_campaign.sh` names the SQLSTATE in any server language | `sql/fork/base_0100.sql`, `sql/fork/base_0100_data.sql`, `sql/fork/migrations.list`, `deploy/server/migrate.sh`, `deploy/server/reset_campaign.sh`, `tools/test_reset_campaign.sh` (`OLD_RELEASE`), `tools/test_maint.sh`, tests (`bot_plan_tests::shop_rows`, `w852_tests`, `w923_tests`) | no |
| W959 (19.12.2026, player report of 0.10.0, deploy with 0.10.1): **bot VTs cannot be captured.** In a campaign bot battle a pilot captured a bot's VT: `capture = "observe"` only audited (`capture_refused`) and the upstream capture created the VT in her garage. A **hard capture rule** now holds in every mode but `off` (`checks::capture_hard`): a VT is captured only when it has a row in `garage`, belongs to another pilot of another side and is `sortied` (the game keeps a destroyed VT sortied: no VtReturn, no VtDel after the mission, LOC_CAMPAIGN.md "VT je Gefecht"). Refused: bot VTs and made-up VTs (`no_garage`), the captor's own VTs (`own_vt`), the own side's (`own_side`) and VTs in a hangar (`not_sortied`; before, a bot VT with the (type, serial) of a human's hangar VT would have moved it through `ON CONFLICT ... DO UPDATE`). A refused VT is not in the answer (status 0; the game writes the answer's list into the pilot's VT slots, static RE W943 Nachtrag 3: `FUN_001207B0`, probably VtCapture, then `FUN_000E5840`, Steelbound LOC_CAMPAIGN.md; the Steelbound client notes a shorter answer, W845; whether the game shows the requested VT for a moment before is not RE-checked, the next VtOwned lists the server's garage); audit `capture_refused_hard` with the reason, outcome `enforce` in both modes, at most one row per pilot, reason and turn (`audit_once`, K2). The battle window (W820) is unchanged and follows `modes.capture` for the VTs that pass the rule; `capture_refused` counts only those. Check and capture run in **one transaction** (`SbCampaignCore::capture_vts`: `checks::check_capture_in`, then `command::vt_capture_in`, with and without the campaign rules); the rows checked are locked (`FOR UPDATE`) until the capture moved them. The original-protocol listener (`client.rs`, no server checks, loopback only when the gateway runs) is not changed. No migration, no configuration change: a new release is enough. The VT already captured stays (PO decision) | `src/campaign_core/checks.rs` (`CaptureRefusal`, `capture_hard`, `check_capture_in`), `src/campaign_core/mod.rs` (`capture_vts`), `src/command.rs` (`vt_capture_in`), `tools/timelapse.py` (cheater's hangar captures refused in every mode, honest pilots without `capture_refused_hard`), tests (`w959_tests`: table, rules and upstream path in observe and enforce, `off`, row lock; `checks_tests::db_capture_checks`, `db_capture_once_through_the_hangar` adjusted) | no |
| W959 Nachtrag 2 (19.12.2026, admin page in a real browser): **sign-in no longer refused as cross-site.** Every answer had `Referrer-Policy: no-referrer`; under it a browser sends `Origin: null` with the page's own POSTs (Fetch, "append a request Origin header"), and `cross_site()` took `Origin: null` as another site: sign-in, sign-out and bot fill all answered 403 "Cross-site request.". Now `Referrer-Policy: same-origin` (other sites still get no referrer), and `cross_site()` reads `Sec-Fetch-Site` first: only `same-origin` and `none` are the page, `same-site`, `cross-site` and any other value are refused; `Origin: null` counts only without `Sec-Fetch-Site`. Still checked as before: the session cookie (`__Host-` prefix, `Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/`, no `Domain`), the session's CSRF token for sign-out and bot fill, the admin token at sign-in. Nothing compares `Origin` or `Host` with the listener, so the HTTPS proxy in front of the loopback listener changes nothing | `src/admin_http/mod.rs` (`cross_site`, `security_headers`), `src/admin_http/tests.rs` (`browser_posts_with_fetch_metadata`, header test), `deploy/README.md` | no |
| W959 Nachtrag 3 (19.12.2026, security review of W959 and Nachtrag 2): **capture check hardened.** S2: the list is sorted by (type, serial) and each VT counted once; all garage rows are locked in one query in that order (`... IN (SELECT * FROM unnest(...)) ORDER BY 1, 2 FOR UPDATE`), so two captures lock in the same order; `command::vt_capture_in` answers each VT once in both paths (with and without the campaign rules, also with `capture = "off"`). S3: a captor with side `none` is refused (`no_side`); JAR stays a known limit (side `jar` in the sortie, see "Missing before capture goes to enforce"), the hard rule never refuses a JAR capture for the side. S1: the captor needs a sortie of his own in the sortie window (`no_sortie`; the owner's sortie in the same battle stays with `modes.capture`). Hint 2: a type that is no playable VT (`core_api::ext::vt_playable`, also above `i16`) is refused (`bad_type`) instead of cast. Hint 4: `capture_refused` goes through `audit_once` (reason `outside_window`). Admin: tests for `Sec-Fetch-Site: none` and for a foreign `Origin` without `Sec-Fetch-Site` and without a token. No migration | `src/campaign_core/checks.rs` (`capture_captor`, `capture_keys`, `check_capture_in`), `src/command.rs` (`vt_capture_in`), `tools/timelapse.py`, tests (`w959_tests`: duplicates and order, bad types, no side, no sortie, JAR, rollback after an error, `off` answer once; `admin_http::tests::browser_posts_with_fetch_metadata`) | no |
| W977 + W977b (20.12.2026, hotfix 0.10.2, user decisions and security review W977b): **bot plans under the request limit, one plan per mission, independent of the VT.** (1) Limits: plan requests 1/s, burst 10 (was 1/30 s, 3; user: about one request per lobby change), counted only against their own limit (the general extension limit 0.2/s would cap them); start quota `identity_plan_start_rate`/`_burst` (1/min, 3): a `bot_plan_req` with the **start flag** (byte 3 of the payload, before reserved 0; other bits malformed) is a start request only with a token of the start quota (without one it is a lobby request: plan limit and new-plan limit, no priority, delta review); a **new** plan (a new lobby shape) also needs a token of `identity_new_plan_rate`/`_burst` (1 per 6 s, burst 5; the same shape again and start requests do not, a request that made no new plan gives it back, review). (2) The lobby shape (`request_key`) no longer contains any VT, not even the host's: a VT change keeps the open plan (the request still carries the VTs; `compute_plan` may use them until W984). (3) Cost bounded: the open plan of the same shape comes back from its stored row (`plan_from_json`, `PlanAnswer::Again`, no audit row); one planning per host at a time (`host_planning`: a request the host gave up on finishes before his next one, which then gets its plan again instead of being superseded by it, review S1; a lobby request taken before the host's start request was served never replaces the start plan, `BotPlanError::Stale`); reuse window 2 h (was 3 h, the result window); a new plan (reads, computation, row) one at a time per server (`new_plan_slot`, waits at most 3 s, else unavailable; the slot travels with the computation on the blocking pool, review S2); at most 16 plan rows per host and turn (`drop_old_plans`). (4) Journal and audit: refused frames and plan requests without a new plan (refused, error, no bots) write a line/row at most once a minute per identity (burst 3); no plan now (busy, fallback) writes nothing; the core's "no bot plan" line at most once a minute (review S3). See "Bot plan limits (W977b)" | `src/gateway_steelbound/limits.rs`, `mod.rs`, `ext.rs` (`PLAN_FLAG_START`, `plan_req_is_start`), `ext_session.rs` (`admit_frame`, `plan_note`), `ext_tests.rs`, `tests.rs`, `src/core_api/ext.rs` (`PlanAnswer::Again`), `src/campaign_core/bot_plan.rs` (`bot_plan_linked_again`, `open_plan_again`, `plan_input`, `store_plan`, `plan_from_json`, `host_planning`, `new_plan_slot`, `compute_with_slot`, `drop_old_plans`), `ext.rs` (`request_key`, `no_plan_log_due`), `w977b_tests.rs`, `ext_tests.rs`, `deploy/README.md` | no (Steelbound rules; the start flag is a Steelbound frame) |
| W978 (20.12.2026, user decision on the W973 finding): **bots against players at least veteran.** New table field `min_strength_vs_humans` (u16, a multiple of `STRENGTH_STEP` up to `STRENGTH_MAX`; missing = 0, the rule before W978), built-in table 100, table version `w738-pw8-w828-w841-w853-w865-w978-2026-12-20` (same curve, other plans). Reason: below veteran the bots lack the defender and escort roles (W973), and PRF hosts often got opposing bots at strength 10. The grid of a bot side starts at the minimum when the **opposing** side has players; a player's own bots against a side of bots only keep the grid from 0 (they may go down to balance a strong player). One helper `side_grids` gives the grids to the VT choice (`strength_differences`) and to `choose_strength`, so both see the same pairs; expectation, team strengths and tolerance follow the chosen strength. `at_limit`: a bot side at 0 or 300, or at the minimum against players while the plan stays beyond the plan tolerance (security review W978: a fair plan at 100 is the usual choice against unrated players, not a limit); the calibration report says "bots at 0 or 300, or held at their floor". Lobbies the minimum cannot balance (e.g. a weak player with Gen-1 own bots in turn 1, or players on both sides where the stronger side's bots already sit at 100) now end at the limit and further from 50 % than before. The concept's §12.2 table is tested with a c = 0 copy with minimum 0 (unchanged) and minimum 100 (never below 100 against players); the W865 §2.1 rows keep their numbers with minimum 0. No migration, no configuration change | `data/bot_strength_table.toml`, `src/campaign_core/bot_strength.rs` (`min_strength_vs_humans`, `grid_from`, `floor`), `src/campaign_core/bot_plan.rs` (`side_floor`, `side_grids`, `strength_differences`, `choose_strength`, `compute_plan`), `src/campaign_core/calibration.rs`, `deploy/README.md`, tests (`bot_plan_tests`: `w978_min_strength_vs_humans_parses`, `w978_concept_table_never_below_the_minimum_against_players`, `w978_prf_player_against_bots_no_longer_gets_strength_10`, `w978_own_bots_against_a_bot_side_may_stay_below_the_minimum`, `w978_at_limit_at_the_floor_of_the_side`; adjusted `strength_table_is_the_w738_curve`, `db_bot_plan_is_stored_and_recomputed`, `w865_tests::bot_vt_table_of_the_concept_w865`, the oracles of `w852_tests` and `w865_tests`) | no (Steelbound rules) |
| W983 (20.12.2026, #284, user wish: leaderboard switch "vs. players / vs. bots"): **leaderboards vs. bots, a part of their own.** Every leaderboard level (turn, round, war, live round and turn) gets a second file of the same format below `war/vs-bots/` (links `leaderboard_vs_bots` in `index.json`, `live.round_vs_bots`/`turn_vs_bots`). Source: the scored bot-only battles with a counted bot result within the cap (`leaderboard::VS_BOTS`: `outcome = 'scored' AND bot_only AND ranked`, bot result `counted`); a fallback, rejected or unmatched bot result, an unpaired or annulled battle and a battle above the cap (Elo only, `ranked = false`: decision W983, so the unchecked numbers per host stay bounded like the war points) count nowhere; battles with humans on both sides stay vs. players only. Checked by the server: battles, `wins` (the settlement's winner, not the reported flag), missions (= battles; security review W983: the rates cannot be steered), streak, VTs, war points (booked); the pilot's own report, not cross-checked: kill points, kills, deaths, hits, shots, base captures, captures, tip-overs (header `versus: "bots"`, `host_reported`). Ranked by wins, then war points (product decision 20.12.: the server's numbers only; `rank_order_part`). No awards. Stored with the turn in `meta.turn_pilot_bots`/`_vt` (`sql/fork/w983_vs_bots.sql`; the season reset empties the ledger, so recomputing from the battles would lose earlier seasons), computed again with annulments and at the end of the turn grace (own revision `meta.turn.bots_rev`, so only its files are written again). Never mixed into `meta.turn_pilot`, the war sums or the rankings; the part vs. players only takes the **side**: a pilot whose leaderboard rows have no side gets the side of his battles against bots (no more "–"). Turns stored before (`meta.turn.bots = false`) are computed again (both parts) at the next turn change of the running season. Schema 1 (additive): battle entries (`battles[]`, pilot files) and `matches[]` of a battle against bots only get `"vs_bots": true` (a match only when every report in it is one), so the website can mark them; the mark says what the battle was (`battle.bot_only`), not whether it counts (security review W983: a battle above the cap is marked too). The migration waits at most 5 s for its locks (`lock_timeout`); rollback see deploy/README.md. Schema 2 stays (additive: new files and links, the files vs. players unchanged). Serving: steelnet's whitelist (`public_api.py`) must learn the `vs-bots/` paths and the two header keys before the files are reachable | `src/campaign_core/leaderboard.rs`, `src/campaign_core/meta_export.rs`, `src/campaign_core/public.rs` (`Battle::vs_bots`), `src/campaign_core/meta_export_tests.rs` (tests `db_w983_vs_bots_turn_round_war_live`, `db_w983_turns_before_the_migration_get_both_parts`, `w983_vs_bots_pages_stay_under_the_limit`, `meta_export_example_leaderboard_vs_bots`), `src/campaign_core/public_tests.rs` (truncate lists, keys), `sql/fork/w983_vs_bots.sql`, `sql/fork/migrations.list`, `docs/SCHEMA2.md`, `deploy/README.md`, `testdata/schema2/leaderboard-vs-bots-turn.json` | no |

## Base schema (W937)

The campaign restart with 0.10.0 builds a new database
(`deploy/server/reset_campaign.sh`), so the `once` migrations of the time
before are one file, `sql/fork/base_0100.sql`: every table, index, view and
constraint as the 28 old files left them (same names, same column order),
with the data migrations dropped (nothing to convert in a new database).
The seeded rows (identity providers, display name blocklist, shop catalog,
default campaign options) are `sql/fork/base_0100_data.sql`. The repeatable
procedure files (`set_award_rank.sql`, ..., `fork/gateway_annul.sql`,
`fork/season_reset.sql`) follow unchanged in kind.

- **Same schema.** A database from the base and one from all old migrations
  give the same `pg_dump --schema-only` (with the pre-season and the test
  seed; W937 report). The leftovers of the old models stayed in the base so
  the schema is the same; the first `once` file after it,
  `sql/fork/w937_drop_leftovers.sql` (Block 3, review W945 K3), drops them:
  `meta.war.model` (with its CHECK `'regions', 'fields'`), the
  `meta.turn.change_*` columns, `meta.war_pilot_legacy`,
  `core.split_report`. The public export keeps its format (`"model":
  "fields"`, `"change": null` as constants).
- **Further changes** are new `once` files at the end of
  `sql/fork/migrations.list`; the base files are never edited (`migrate.sh`
  refuses a changed `once` file).
- **Old databases.** `migrate.sh` stops before applying anything when the
  database records a `once` file the list no longer has (a database of the
  old line); it goes over with `reset_campaign.sh`, which copies the account
  tables (same columns in both lines). `tools/test_reset_campaign.sh` with
  `OLD_RELEASE=<old release>` checks exactly that.
- **Accounts.** The account database of steelnet is a different system and
  not touched; the core tables of the campaign database keep their columns.

## Players, identities and the core boundary

Following the [steelcore concept](https://github.com/Greevee-Lab/steelcore/blob/main/docs/concept.md):

- **Player and identity** ([ADR-0002](https://github.com/Greevee-Lab/steelcore/blob/main/docs/adr/0002-player-id-from-existing-uuid.md)).
  A player owns pilot, garage, awards and leaderboard rows. An identity is one
  provider account, `(provider, external_id)`, unique. The `player_id` is the
  existing account UUID, so no campaign row changes:
  - `insignia`: the XUID as UUID, exactly as the handshake derives it
    (`Uuid::from_u64_pair(0, xuid)`, in SQL `lpad(to_hex(xuid), 32, '0')::uuid`).
    Prepared, disabled until a gateway uses it.
  - `steelbound`: the account id `n` becomes the pseudo-XUID `0x53424C01_nnnnnnnn`
    ("SBL", version 1), then the same derivation. Real XUIDs start with
    `0x0009` or `0xE000`, so the ranges never overlap.
- **Core boundary** ([ADR-0001](https://github.com/Greevee-Lab/steelcore/blob/main/docs/adr/0001-core-api-only.md)).
  `src/core_api/` defines the trait `CampaignCore` with every campaign
  operation, grouped like the original protocol, and a dispatcher from
  received commands to core calls. `src/campaign_core/` implements it: the
  campaign commands delegate to the unchanged upstream code; identity
  resolution (`resolve_identity`, which creates player and identity on first
  contact and writes an audit row) is new. In this version the boundary is an
  in-process Rust trait; a network API can expose the same calls later.
- **Rule:** new code outside `src/campaign_core/` never touches the database.
  The test `core_api::rules::new_code_has_no_sql` fails on database access in
  any source file that is neither upstream nor part of the core. When upstream
  adds a source file, add it to the list in `src/core_api/rules.rs`.

## Sign-in tickets

The campaign server does not believe the XUID a game reports, and it has no
access to the account database of an identity provider. A provider vouches
for a player with a **ticket** instead (steelcore concept, trust model):

- After its own sign-in the provider (steelnet, for Steelbound players)
  issues a short-lived ticket signed with **Ed25519**: issuer, provider,
  account id, pseudo-XUID, display name, campaign id, issue and expiry time
  (default lifetime 30 minutes), random ticket id, key id. No password,
  e-mail or address. The binary format is documented in `src/ticket/mod.rs`.
- `src/ticket/` checks structure, version, key, signature (strict RFC 8032
  verification: no malleable signatures, no weak keys), issuer, provider,
  campaign, identity and lifetime with a small clock tolerance. The result is
  `(provider, external_id)` for `CampaignCore::resolve_identity`.
- A ticket may be used several times while it is valid: every campaign
  transaction of the game is a separate short connection.
- **Configuration:** section `[ticket]` in `/etc/steelcore/steelcore.toml`
  with the issuer name, the campaign id of this instance and the issuer's
  public keys. Only public keys ever reach this server.
- **Key rotation:** the key id (first 8 bytes of the public key) is part of
  each ticket, and the verifier holds a list of keys. Add the new key, switch
  the issuer to it, remove the old key once the last ticket signed with it
  has expired. Removing a key stops its tickets at once (key loss).
- **Shared test vectors:** `testdata/campaign_ticket_vectors.toml` is
  generated by the issuer from test keys and kept byte-identical in both
  projects; `ticket::tests::shared_vectors` must accept and refuse exactly
  the listed cases.
- **Crate:** `ed25519-dalek` 2.x (pure Rust, part of the widely reviewed
  dalek-cryptography project, `verify_strict`, no OpenSSL or C toolchain
  needed on Linux or Windows).

## Core API (steelcore.v1)

Every provider – Steelbound's steelnet today, other clients later – reaches
players, identities and display names only through one versioned network API
(steelcore ADR-0001, ADR-0007). Nobody gets a database login or a private
shortcut.

- **Contract:** `proto/steelcore/v1/*.proto` is the single source of truth
  (`IdentityService`, `PlayerService`, `AdminService`, see `proto/README.md`).
  Campaign commands stay in-process for now (`CampaignCore`) and can be added
  later as further services in the same package. `build.rs` generates the
  code with `protox` (no `protoc` needed), `tonic`/`prost` and `pbjson`.
- **Two bindings, one listener:** gRPC (HTTP/2) and Connect-JSON
  (`POST /steelcore.v1.<Service>/<Method>`, `application/json`, proto3 JSON
  mapping). Both call the same functions in `src/core_api/net/service.rs`;
  a test runs the same call sequence through both and requires identical
  results. Clients that should stay dependency-free (Python standard
  library) use Connect-JSON.
- **Mutual TLS 1.3:** the server only accepts client certificates of its own
  CA (`tools/steelcore-ca.sh`), and the certificate's SHA-256 fingerprint
  must be listed as an access in `[core_api]`. An access has a provider (or
  none, for read-only or admin tools), scopes (`identity:write`,
  `profile:write`, `read:public`, `admin`) and a rate limit. The provider
  of an identity always comes from the access, never from the request.
- **Writes** carry an idempotency key (required for `SetDisplayName` and
  admin calls, optional for the naturally idempotent `ResolveIdentity`); a
  repeated key returns the first response, a reused key with another
  request is refused. Every write of a known access, refused or not, leaves
  one audit row (access, provider, method, identity/player, outcome) – never
  request contents.
- **Display names** belong to the player, not to a provider: unique across
  providers, classic gamertag rules (1–15 characters, letters, digits,
  single spaces, starting with a letter), look-alike check (case, I/l/1,
  O/0, rn/m, vv/w, spaces), blocklist table, one change per 7 days, the old
  name stays reserved for its owner for 30 days (both configurable).
  A provider may only rename players it has an identity for.
- **Operation:** `deploy/README.md`, section "Core API".

## Core and campaign

A season ends; players and their display names stay. The data of one
instance is therefore split into parts (schemas of `sql/fork/base_0100.sql`):

| Part | Schema | Tables | Emptied by a season reset |
|---|---|---|---|
| Core | `core` | `provider`, `player`, `identity`, `display_name`, `display_name_reservation`, `display_name_blocklist`, `api_access`, `api_idempotency`, `audit_log` (identity and Core API rows) | never |
| Campaign | `public` | `accounts`, `settings`, `shop`, `garage`, `graveyard`, `leaderboard`, `wartide`, `awards`, `gateway_result`, `audit_log` (game writes, annulments, reset) | yes (`shop` is refilled) |
| Meta war (W822, W880) | `meta` | `war`, `region` (owner and fields), `turn`, `turn_take` (fields of a turn), `turn_sector` (island memory), `turn_pilot`, `turn_pilot_vt` (leaderboards, W880 addendum 6), `war_pilot`, `war_vt` (a war outlasts the season, KONZEPT 11.5) | never |

- **No foreign key between the parts.** The campaign refers to the core by
  value: `accounts.xuid` = `player_id`, `gateway_result.identity_id`. Either
  part can be emptied or restored on its own, and the core could later move
  to a database of its own without a schema change.
- **Two pools.** `SbCampaignCore` holds the campaign pool (the server's
  global pool) and a core pool on the same database with `search_path = core`
  (`campaign_core::connect_core`, at most 4 connections). Core code
  (`identity.rs`, `profile.rs`) uses the core pool, so an unqualified table
  name there can only be a core table, and the campaign pool cannot see core
  tables by accident. `resolve_identity` now only touches the core; the
  account row (the player's campaign record) is created by `open_session`
  when the player plays, e.g. for the first time after a reset.
- **Why a schema and not a database of its own:** the service role may not
  create databases or roles, and both instances run as the same operating
  system user with peer authentication, so a second role would not separate
  anything. In one database the takeover runs in one transaction (copy,
  compare, drop) and a backup is one consistent snapshot of both parts. A
  season reset no longer needs a database restore.
- **One core per instance.** The test instance has its own core in its own
  database: test players and names can never change production names.
- **Takeover** (2026, `core_split.sql`, part of the base schema since
  W937): copied the core tables of a running instance into schema `core`
  with a row count and md5 comparison; its report table `core.split_report`
  is dropped since W937 Block 3 (`sql/fork/w937_drop_leftovers.sql`).
- **Way back:** removed with the campaign restart with 0.10.0 (W937: no
  release before the split runs on the new database).
- **Season reset:** `campaign_reset(apply, turn1_end, source)` in
  `sql/fork/season_reset.sql` empties every table in `public` except
  `fork_migrations`, refills the shop (stock = limit, serials from 1), starts
  round 1 / turn 1 and writes one `campaign_reset` audit row; it fingerprints
  every core table before and after and aborts on any difference, and it
  refuses to run on a database without schema `core`. A campaign ban
  (`accounts.banned`) goes with the reset; a ban that must outlast a season
  is an identity suspension (core). Operation: `deploy/README.md`, "Season
  reset".
- **Annulment** stays one SQL function, now schema-qualified: the identity in
  `core`, ledger, leaderboard and war tide in `public`. It works on the open
  ledger rows it locked at the start; a suspension also writes a core audit
  row (`identity_suspended`).
- **Tests:** `db_core_survives_season_reset` (own database
  `SBCAMPAIGN_TEST_RESET_DATABASE_URL`: names, 7-day limit, 30-day
  reservation and identities unchanged after a reset, a new account on the
  next session), `tools/test_maint.sh` (W937, replaces
  `tools/test_core_split.sh`: synthetic season data on a fresh database,
  second run, annulment, reset through `maint.sh` with backup, restore of the
  campaign only, refusal of a dump with other schema files, restore of
  everything with `RESTORE_CORE`), `tools/test_activate.sh` (test-first
  deploy). All other tests run unchanged against the split schema.

## Pilot campaign data (W838)

The launcher shows a pilot's own campaign state (KONZEPT 3.3, 3.4, 8, K12,
K40). steelnet signs the player in and asks the Core API for exactly that
account; there is no other way to this data.

- **Contract:** `proto/steelcore/v1/campaign.proto`, service
  `CampaignService`. The request names the user by `external_id` at the
  calling provider; the provider comes from the client certificate, so an
  access only reaches its own users. Both new scopes (`campaign:read`,
  `campaign:write`) are refused in the configuration for an access without a
  provider.
- **`GetPilotCampaign`** (read only, no audit row): the identity is looked up
  without creating anything (`NO_PLAYER` otherwise); a suspended identity or
  a campaign ban answers `SUSPENDED`, a campaign without
  `[campaign] steelbound_rules` `RULES_OFF`. The data is read in one
  `REPEATABLE READ, READ ONLY` transaction: claims of the round (value,
  place and length of the side's list, `supply::claim_place`), open vouchers
  held (expiry), garage per side (`hangar` value, capacity 600, at most 64
  VTs listed), the carry-over offer into the running round
  (`carryover::offer`, deadline = end of turn 1) and the purchase state per
  side and class (`economy::release_turn`, `limit_state`/`remaining`,
  vouchers held: `open`, `limit`, `locked`, `voucher`, `no_voucher`).
  Never in the answer: player, identity or account ids, Elo, audit details,
  other pilots' rows (the only number about others is the claim list
  length).
- **`ChooseCarryover`** (write, idempotency key required, audit row with the
  status word as outcome): picks checked before the store (at most 4, VT
  type 0..31 without 4, serial 1..2^31-1, no VT twice, round >= 1), then
  `carryover::choose` (own candidates only, before the deadline, once,
  Gen 1/Gen 2 limits, hangar) in one transaction; a refusal is a status
  (`no_carryover`, `decided`, `too_late`, `not_candidate`, `too_many_gen1`,
  `too_many_gen2`, `hangar`, `no_player`, `suspended`, `rules_off`) and
  changes nothing.
- **Core boundary:** trait `core_api::pilot::PilotCampaignCore`
  (implemented in `campaign_core::pilot_view`); the network API needs
  `CoreStore` = `ProfileCore` + `PilotCampaignCore`. No SQL outside
  `campaign_core` (rule test).
- **steelnet side:** account API actions `campaign_pilot` and
  `campaign_carryover` (Steelbound repo, `PROTOKOLL.md` W838), which pass on
  only a fixed field list.

Tests: `core_api::net::tests` (both bindings alike, only own users, no
identity created by a read or a choice, scopes, picks, key, audit),
`access` (scopes need a provider), `campaign_core::pilot_view_tests`
(purchase state table; own rows only with place, expiry, hangar, carry-over
and purchases; lookup read only, rules off, suspended).

## Trade market (W850)

The launcher page "Trade" (KONZEPT 3.3: VT for VT, values at most 30 %
apart, offer and acceptance, the two pilots need not be online at the same
time). steelnet signs the player in and asks the Core API for exactly that
account (Steelbound repo, `PROTOKOLL.md` W850, actions `campaign_trade`,
`campaign_trade_offer`, `campaign_trade_withdraw`, `campaign_trade_accept`).

- **Model:** a side-wide board. An offer names one VT of the offering pilot
  (in his garage on his current side, not sortied) and the VT **type** he
  wants for it. Any other pilot of the same side accepts by giving one of his
  VTs of that type. Both VTs stay on the side and change owner. The directed
  offers of W830 (`trade_offer`, one named partner VT) stay for the game's own
  trade; the launcher uses the board (`trade_market`).
- **Rules** (`campaign_core::trade_market`, checked at the offer and again at
  the acceptance): values from `[server_checks] vt` at most 30 % apart
  (`hangar::values_close`, unknown value refuses), both hangars within 600
  afterwards, only the pilot's current side (`accounts.faction`), only while
  the latest turn runs (`settings.period` ahead) and only in the offer's
  round, at most 5 open offers per pilot, one open offer per VT (unique
  index), 7 days. A refusal on the acceptor's side changes nothing; an offer
  that cannot work any more (offerer banned, with a suspended identity or no
  longer on the offer's side, offered VT gone, values, offerer's hangar) is
  closed as `failed` with the reason (`suspended`, `wrong_side`,
  `vt_not_owned`, ...) and the acceptor gets `no_offer` (why is the offerer's
  business). Security review 13.12.2026 (N1): the offerer is checked under the
  pilot locks at every acceptance, so a handle passed on to an accomplice
  after a ban or a side change swaps nothing; a side change in the game
  (SetUserFaction, DelUserInfo) closes the pilot's offers of the old side in
  the same transaction (`trade_market::close_off_side`; a ban is set by an
  admin and has no server path, the check at the acceptance holds it). An
  accepted swap closes the other open offers of both VTs. An offer whose VT
  left the offering pilot by another way (the game's trade, a capture, a
  loss) reads `failed` / `vt_not_owned` in his list and is closed when the
  VT is offered again, so it never blocks the VT's slot.
- **Races:** locks are always taken pilot(s) first (advisory lock of
  `hangar::lock_pilot`, sorted) -> the offer row (`FOR UPDATE`, state checked
  again) -> the garage rows (`FOR UPDATE`). Two acceptances of one offer: one
  swap, the other `no_offer`; one VT given for two offers at once: one swap,
  the other `vt_not_owned`. Tested on separate connections
  (`trade_market_tests::db_market_races_have_one_winner`, 8 rounds each).
- **Privacy:** an offer is named by a random handle (`gen_random_uuid`, 32 hex
  digits in the API), its pilot by the display name (core) or "Pilot". Never
  in an answer: player, identity or account ids, Elo, audit details, serials
  of other pilots' VTs. Offers of banned pilots, of pilots with a suspended
  identity or who left the offer's side, and offers whose VT left the garage
  are not on the board. The board also lists the VT values per type
  (game data of the configuration) so the launcher offers only types within
  30 %.
- **Core API:** `GetTradeBoard` (scope `campaign:read`, one
  `REPEATABLE READ, READ ONLY` transaction, no audit row), `CreateTradeOffer`,
  `WithdrawTradeOffer`, `AcceptTradeOffer` (scope `campaign:write`,
  idempotency key required, arguments checked before the store: type 0..31
  without 4, serial 1..2^31-1, handle exactly 32 lowercase hex digits; audit
  row with the status word only). Status words: `ok`, `no_player`,
  `suspended`, `rules_off`, `no_turn`, `wrong_side`, `vt_not_owned`,
  `vt_busy`, `value_unknown`, `values_apart`, `hangar_full`,
  `too_many_offers`, `already_offered`, `no_offer`, `offer_expired`,
  `own_offer`, `not_wanted`. Core boundary trait `core_api::pilot::TradeCore`
  (implemented in `campaign_core::trade_view`).
- **Table:** `sql/fork/w850_trade_market.sql` (additive); the season reset
  empties it with the campaign.

Tests: `campaign_core::trade_market_tests` (offer and acceptance rules as
tables, swap and what it closes, expiry by time and round, withdraw only
one's own, board of the own side only, races on separate connections, lookup
read only / suspended / rules off), `core_api::net::tests` (both bindings,
arguments, key and replay, scopes, no ids in the board, audit).

## Steelbound gateway

The upstream listener trusts the XUID the game reports in `0x2020`; it is
meant for a trusted service in front of it and stays on loopback here. Public
access for Steelbound players goes through a second listener,
`src/gateway_steelbound/`:

1. **TLS only** (rustls; TLS 1.2 with ECDHE + AEAD, or 1.3 only with
   `tls_min = "1.3"`). Players have no client certificates. The client pins
   the server key: SHA-256 of the certificate's DER `SubjectPublicKeyInfo`,
   logged at startup (`tools/gateway-cert.sh pin <cert>` prints it too). The
   certificate may be self-signed; renewing it with the same key keeps the pin.
2. **Prelude** before the original protocol, big-endian:
   `"SBGW"`, version `1`, flags `0`, `u16` ticket length, ticket (format v1 of
   `src/ticket/`). The server answers 6 bytes `"SBGW"`, `1`, status:
   `0` ok (the original protocol follows), `1` refused, `2` busy (rate
   limit), `3` unsupported. Every ticket problem (missing, malformed,
   expired, forged, wrong campaign) is the same `1`: no oracle. The reason is
   logged on the server only.
3. The gateway resolves `(steelbound, <account id>)` through
   `CampaignCore::resolve_identity` and `open_session` (banned players and
   **suspended identities** are rejected with `0x3014`), then serves the
   **unchanged original protocol** through `core_api::dispatch`. The
   `qwUserID` of `0x2020` is read and ignored. When a pilot is registered
   (`0x5022`), the stored Xbox Live name is the display name from the ticket,
   not the one the game sends.
4. **No database code** in the gateway: everything goes through
   `CampaignCore` and the new `GatewayCore` (`src/core_api/gateway.rs`:
   audit, results ledger, annulment); `core_api::rules` enforces it.

**Protection** (`[gateway_steelbound.limits]`, defaults in `deploy/README.md`):

- Before TLS: total connections, open connections per source, new
  connections per source (token bucket), and a lockout after too many
  refused tickets. A source is an IPv4 address or an IPv6 /64. Addresses are
  kept in memory only, never logged or stored.
- Per identity: accepted connections, commands, reported results (token
  buckets); commands per connection; timeouts for the TLS handshake, the
  prelude and the whole connection.
- **Plausibility** of reported results: `AddUserPoint` and `AddMissionPoint`
  must name the current round and the current or previous turn, one of the
  turn's three maps (`[public] map_base ..= map_base + 2`, W862; the former
  `max_map` is accepted only with the same last map), at most `max_user_stat` per stat and `max_mission_points` per
  report (60, W849: the game sends ⌊60/n⌋ for a win), mission points only for HSD/PRF/RB; VT lists at most `max_vt_list`
  entries. An implausible result is answered like a success (the game cannot
  tell) but not applied; other implausible commands are rejected.
- **Audit:** one row in `audit_log` per write command (source
  `gateway-steelbound`, identity, player, command, outcome `ok`, `error`,
  `implausible` or `rate_limited`, time). No pilot data, names or points.
- **Results ledger** `gateway_result`: every applied result with its
  identity, because leaderboard and war tide only hold sums.
- **Annulment** `annul_identity_results()` (`sql/fork/gateway_annul.sql`):
  subtracts an identity's ledger rows from leaderboard and war tide (never
  below zero), marks them annulled, optionally suspends the identity, writes
  an audit row; dry run possible. Awards already handed out at a turn or
  round end are not recomputed. Operation: `deploy/README.md`, "Annul results".

**Hooks in upstream files:** `src/main.rs` starts the listener (one module
line, starting and awaiting the listener in `main`). Nothing else upstream
changes.

**Tests:** prelude, tickets (valid, expired, forged, tampered, missing),
admission and rate limits, plausibility, configuration (the gateway refuses
to start unless `[network] bind_ip` is loopback), TLS end to end with pin,
and with a database: pilot register/load/save and faction through the
gateway with a foreign `qwUserID`, audit rows, results ledger, annulment and
the suspended identity being refused. `tools/gateway_client.py` runs the same
cases against a running server (CI does this against the release binary).

## Extension channel (W824, K04)

The Steelbound host needs three things the original protocol has no command
for. They travel on **their own connection** through the same gateway (TLS
with pin, ticket, identity known), never mixed into the original protocol:

- **Prelude** as usual, but flags = `0x01`. A server without the channel (or
  with `limits.ext_channel = false`) answers `3` unsupported; the client then
  knows it talks to an older server and uses its fallback. Other flag bits
  are still refused.
- **Frames** (both directions, big-endian): `"SBXF"`, version `1` or `2`
  (W852; the server answers in the version of the request; the bot plan only
  in version 2 since W937, a version 1 `bot_plan_req` is refused), `u8`
  type, `u32` request id (echoed), `u16` payload length (at most 256), payload.
  The header is checked before any payload byte is read; nothing is allocated
  from a length above the limit. Every payload has a fixed layout, is parsed
  completely (counts bounded, trailing bytes refused) and has exactly one
  encoding. `SBXF` read as an original frame is a length of `0x4253`
  (> `0x1400`) and no command, so both the server's codec and the game's
  frame check refuse it; an original frame fails the magic.

| Type | Direction | Payload |
|---|---|---|
| `0x01` bot_plan_req | C→S | `u16 turn, u8 map, u8 0`, 2 x side: `u8 faction (1 HSD, 2 PRF, 3 RB), u8 bot_slots, u8 n_humans, n x (u32 account, u16 vt_type)`; side 0 = host's side |
| `0x81` bot_plan_resp | S→C | version 2 (W852): `u64 plan_id (≠ 0), u16 table_version`, 2 x side: `u8 faction (1 HSD, 2 PRF, 3 RB), u16 power 0..300, u8 n, n x u16 vt_type` (n = bot_slots); the layout of W824 without the faction (version 1) is gone since W937 |
| `0x02` bot_result | C→S | `u64 plan_id, u8 flags (bit 0 fallback ⇔ plan_id 0), u8 winner (0 draw, 1 side 0, 2 side 1), u16 turn, u8 map, u8 faction side 0, u8 faction side 1, u8 n ≤ 9`, n x `u8 side, u16 vt_type, u16 kills ≤ 200, u16 losses ≤ 200, u8 bases ≤ 16` |
| `0x82` bot_result_ack | S→C | `u8` 0 recorded, 1 not counted |
| `0x03` side_counts_req | C→S | empty |
| `0x83` side_counts_resp | S→C | `u16 season (0 = unknown), u16 round, u16 turn`, HSD/PRF/RB x `u16 last 15 min, u16 today (UTC), u16 this turn` |
| `0x04` lobby_key | C→S | W911: the 16-byte lobby key of the pilot's current mission (never all zero); refused without a side |
| `0x84` lobby_key_ack | S→C | `u8` 0 recorded (W920: also for a repeat of the pilot's newest key, which only renews its time) |
| `0x05` item_roll | C→S | W924: the 16-byte lobby key (as `lobby_key`), sent at the mission end; one roll per pilot and key (W932); refused without a side |
| `0x85` item_roll_resp | S→C | `u8 hit (0/1), u16 item (0xFFFF without a hit, else 0..29), u8 item tier`; error 4 without `[item_drops]`, 5 refused (`not_claimed`, `too_early`, `settled`, `stale`, `open_roll`, FORK.md "Item drops") |
| `0xFF` error | S→C | `u8` 1 malformed, 2 unknown type, 3 rate limited, 4 unavailable, 5 refused, 6 no bots (W923: answer to `bot_plan_req` when the campaign's bot fill is off; the host starts without bots) |

Rules per lobby: 1..3 factions, different per side, humans + bots ≤ 5 per
side, bots ≤ 9, at least one human, playable VT types (0..31 without 4),
known accounts
unique (account 0 = a human without a known identity, e.g. a System Link
player without steelnet account; the host itself must be listed with its
account). The gateway also refuses (error 5, audit `implausible`) a plan or
result whose side 0 is not the host's faction (JAR may fight for either
side), a plan whose side 0 does not list the host's account, a turn outside
the current turn and `turn_grace`, or a map that is not one of the turn's
(`[public] map_base ..= map_base + 2`, W862). Malformed
payloads, unknown or server-only types end the connection after the error
frame. Limits: `identity_ext_rate`/`identity_ext_burst` (0.2/s, 12) per
identity for every frame but plan requests; plan requests only
`identity_plan_rate`/`identity_plan_burst` (W977b: 1/s, 10; W835: 1/30 s, 3),
a start request (flag `0x01` in byte 3, W977b) first the start quota
`identity_plan_start_rate`/`_burst` (1/min, 3); lobby keys in addition
`identity_key_rate`/`identity_key_burst` (1/min, 4; W920),
`max_ext_frames_per_connection` (4; W835, was 16), the connection lifetime as
for the original protocol. Audit rows
`ExtBotPlan`/`ExtBotResult` with the usual outcomes; a throttled frame writes
no audit row (W835) and costs no token of the other limit (W920), nor does a
repeat of the pilot's newest lobby key (W920; a switch back to an older key is
audited); every burst at least 1 (W920); side counts are read only.

Core boundary: trait `ExtCore` (`src/core_api/ext.rs`), implemented in
`src/campaign_core/ext.rs`:

- `side_counts()`: distinct pilots with an accepted game write (audit rows,
  without the extension channel's own `Ext*` rows, W835) in the window, by
  their current faction. Counts only. One answer per gateway for 45 s, one
  database read at a time (single flight); a
  partial index `audit_log (at) WHERE action = 'game_write' AND outcome =
  'ok'` (W835).
- `bot_plan(host, request) -> Option<BotPlan>` (W835): without `[campaign]
  steelbound_rules` `None` (error 4, the host uses its fallback "Veteran,
  Gen 1 of the side"). With them the plan module of W823
  (`bot_plan::bot_plan_linked`): **only the host** (the identity of the
  ticket, listed on side 0) enters with his player id and Elo; every other
  account of the lobby is an unconfirmed claim of the host and enters as a
  placeholder (veteran) flying the Gen-1 VT of its side, so the answer tells
  nothing about foreign accounts (no Elo oracle, no existence check) and
  their claimed VTs cannot steer the plan. Wire mapping: plan id = low 64 bits of
  the random (v4) plan uuid (`battle_plan.wire_id`, unique, never 0), table
  version = first 16 bits of SHA-256 of the version string (never 0), power
  of a side without bots = 100. Request key = the lobby's shape (host, map
  (W837, the result must name it), per side faction, number of humans and
  bot slots, the host's VT; not the other accounts or their VTs): the same
  shape in the same turn gets the
  same plan while it is open (3 h), so bot VTs cannot be re-rolled. At most
  one open plan per host and turn: another shape supersedes it
  (`battle_plan.superseded_at`, a superseded plan takes no result until its
  shape is asked again). Plans without a result are deleted after 35 days. A lobby the plan module does not plan (side size,
  turn) is `None`. The gateway checks that a plan matches the request.
  W923: the answer is `PlanAnswer` (`Plan`, `Fallback` = error 4, `NoBots` =
  error 6). With bot fill switched off on the admin page the plan module
  refuses before it reads or stores anything (`BotPlanError::BotFillOff`), also
  for a shape with an open plan; the audit outcome is `no_bots`. Results of
  plans made before the switch still count; fallback results never count.
- `bot_result(host, report) -> BotResultOutcome` (W835, K17): see "Bot
  results (W835, K17)"; without the rules "not counted", nothing stored.

Tests: frame layout, header checks (refused before the payload is read),
payload rules and truncation, distinction from the original protocol, a
200 000-case fuzz of every decoder (whatever parses re-encodes to the same
bytes) and a stream fuzz of `read_frame`; through the gateway: older server
/ switched off / unknown flag → `3`, refused ticket, storage unreachable;
with a database: plan, refusals, result, side counts, malformed and
server-only frames, rate limits, audit rows. W835: plan -> stored plan
(reuse, host binding) -> result (once, not by another host) -> scored
battle -> Elo with the plan's anchors; no Elo oracle; plan limit; no audit
row for throttled frames; side counts without `Ext*` rows and cached.

## Bot results (W835, K17)

`src/campaign_core/bot_result.rs`, migration `sql/fork/k17_bot_result.sql`,
only with `[campaign] steelbound_rules`.

**Taking the report** (`bot_result::take`). The plan is looked up by its wire
id **and** the host's player id; another host's plan is never found. A
fallback result (`plan_id` 0 / flag) is never taken. One result per plan
(`bot_result.plan_id` unique). Turn, map and the two sides must be the
plan's (they are stored from the plan, not from the report); the bots of
each side are exactly the plan's VTs (any order); the plan is the host's
open one (`superseded`); the report comes no sooner than `[campaign]
bot_min_battle_secs` (default 300, at least 250 = the window that assigns a
result to its battle, W862: a mission takes a few minutes at least,
the rules menu offers 10 min and more of play time; live data 26.11.2026:
matches 11 to 16 minutes apart) and within 3 h of the plan. Refused: answer
"not counted", audit row `bot-result` / `bot_result_refused` with the reason
(`fallback`, `unknown_plan`, `superseded`, `too_soon`, `expired`, `turn`,
`map`, `sides`, `vts_not_plan`, `bot_side`, `duplicate`). Taken: `pending`.

**Settlement** (in `battle::settle_one`, W820 pairing). A pending result
belongs to the battle of its plan (W862: `battle.plan_id`, set by the
host's own report; other reports join that battle only while they fit the
plan's humans per side, so a second lobby on the same map at the same time
stays a battle of its own; before, the result was matched by map, 0 = any,
and a window of 120 s before / 130 s after the battle opened). Checks against the humans' reports: the host's own result
agrees with the bots' winner (`host_disagrees`), every human fought for one
of the plan's sides (`side_not_in_plan`), no side has more reporting humans
than the plan (`more_humans_than_plan`); when every human of the plan
reported, the kills of both sides together (humans' stat 3 + bots) are at
most their losses (stat 5 + bots; `kills_exceed_losses`: every kill is a
loss of someone, losses without a killer exist). Then the humans' reports
decide as before; a scored decision must agree with the bots
(`disagrees`), an annulled one stays annulled (`annulled`); when only one
side reported, a plan side **the plan had no human on** and with bots is one
more party with the bots' result (one report per side, so the host cannot
outvote humans with his bots); a side whose planned humans do not report
leaves the battle unpaired (`unpaired`: the host cannot turn an abort into a
win). Rejected: status `rejected`, audit row
`bot_result_rejected`, the battle is settled as without it. No battle in
time: `unmatched` (audit row).

**A counted result:** the battle is scored with the bots. What it does
depends on whether a human fought on the other side (third review, decision
of the coordinator 12.12.: nobody checks the humans' own stats in a battle
without a human opponent, so they count for nothing that rests on them):

| Effect | Bots and humans on both sides | Bot-only (no human opponent), up to the cap | Bot-only above the cap |
|---|---|---|---|
| Pairing / outcome of the battle | yes | yes (bot side is a party) | yes |
| War points (war tide, sector wins, meta map) | humans as reported (W849: above 0 only with a win, at most 60 per side), bots 0 | fixed (W849): winning bot side without humans `bot_win_war_points` (60) once, humans of the winning side ⌊60/n⌋ each, else 0 | none |
| Internal Elo (bot anchors of the plan) | yes | yes | yes |
| Battle count of the purchase limits (K07) | yes | yes (`battle_counted_pilot`) | no |
| Ranking / statistics points (leaderboard, war leaderboard) | yes | no | no |
| Public leaderboards "vs. bots" (W983, files below `war/vs-bots/`) | no (counts vs. players) | yes: battles, wins (settlement), streak, VTs, war points checked; the other stats as the pilot reported them, marked `host_reported` | no |
| Turn awards, round rank, round prizes | yes | no | no |
| Claims (W852, user decision 12.12.2026: active turn and split by side) | yes | yes (`battle_counted_pilot`) | no |
| Active pilots, underdog activity | yes | no | no |
| Farm brake count | yes | no (the cap of 6 ends before the brake at 7) | no |
| Mission pay check (K02): enemy bot VTs | yes | yes | yes |
| Public export schema 1 | booked stats | entry marked `"unrated": true`, raw numbers, not in the VT statistics | as bot-only |
| Annulment of the host (`annul_identity_results`) | takes back what was booked | his fixed war points and his bots' war points; bot result `annulled` | nothing was booked |

Views: `battle_scored` / `battle_scored_pilot` hold the scored battles with a
human on both sides (`NOT bot_only AND ranked`); `battle_counted_pilot` also
the bot-only battles up to the cap (`ranked`); the Elo reads the battle
tables. The purchase limits count bot-only battles because they are real
missions of at least 5 minutes: six of them alone never lift the weak Gen 2
limit above its floor ((6 + 1) / 3 = 2, at most 2 owned) and add at most 3
Jaralaccs N purchases per turn, each paid with supply points. **Decision
(coordinator 12.12.):** the purchase limits add bot-only and human battles
on purpose; bot battles are play, the cap and the 5-minute minimum bound
them.

**Annulment** takes back exactly what was booked: `applied_points` of every
war point report is the booked value (after the farm brake, or the fixed
value of a bot-only battle; W835: also without a farm brake number, before
it stayed NULL and the raw report was subtracted), reports that were never
booked (unpaired, over the cap) are not subtracted, a JAR mercenary's war
points are subtracted from the side he fought for (W835 fix: before, they
were not subtracted at all), and the war points of the bots of the
identity's counted bot results are subtracted too (`bot_result_bot.war_points`).

**Public export schema 1 (additive):** battle entries (`battles[]`, pilot
files) show the booked stats (`applied_points`) where there are booked ones;
an entry whose stats were never booked (unpaired, annulled battle, bot-only)
gets `"unrated": true` (the key is absent otherwise, so the files of a
campaign without the pairing do not change). W983: an entry of a battle
against bots only (`battle.bot_only`) also gets `"vs_bots": true`, a
`matches[]` entry when all its reports are such (what the battle was; within
the cap its numbers count in the leaderboards vs. bots, schema 2
`war/vs-bots/`). The war point trend
(`last_24h`/`prev_24h`) counts booked war points plus the bots' war points;
the VT statistics per pilot read booked results only.

War points of bots are fixed, never derived from the host's report, and
follow the game (W849, RE W848 §3: each of the n humans of the winning side
gets ⌊60/n⌋, so a side gets at most 60 per battle; the coordinator's
decision 12.12.: "siegt die Bot-Seite, bekommt sie die Kriegspunkte"): a plan
side **without humans** that wins gets `[campaign] bot_win_war_points` once
(default 60, at most 60; live data 26.11.2026, every won match brought its
side 60), bots on a side with humans get 0, a side that does not win gets 0
(`bot_loss_war_points` was removed; only 0 is accepted); with the farm brake
of the host's battle number in the sector and turn (the same factor for both
sides). Before W849 every winning bot got 60, so a host with 4 bots brought
his side 300. In a battle without a human opponent (the bots were a party)
the humans' own war point reports are fixed the same way: each human of the
winning side ⌊`bot_win_war_points` / n⌋ (n = humans of the side in the
battle), otherwise 0; nobody pairs their number. With human opponents the
humans' reports count as reported (pairing, gateway bound
`max_mission_points` 60, above 0 only with a win, at most 60 per side).
**Cap:** bot-only battles (no human opponent) count fully up to `[campaign]
bot_only_battles_per_turn` (default 6) per host and turn; above it the
battle is scored for the Elo only (`battle.ranked = false`, audit
`battle_unranked`, `bot_result.note = over_cap`): no war points at all (audit
`war_points_dropped ... bot_cap`), no ranking points, and it is not in the
views `battle_scored` / `battle_scored_pilot` (no awards, claims, underdog
activity). The cap holds under a per-host advisory lock in the settlement
(two settlements at once count one after the other). **On purpose, the Elo
goes on above the cap** (bot anchors): the rating is only an estimate for
the bot strength, never public, and more battles make it better; a host who
loses on purpose to get weaker bots is the audit case of §12.1.

**Known limit (re-rolling by shape):** the plan is fixed per lobby shape
(host, per side faction, humans and slots, host's VT). A host can still get
a different plan by changing the shape, e.g. his own VT or the number of bot
slots; every such plan is a real different battle (the result must match
it), at most one plan is open per host and turn, and results come no sooner
than 5 minutes after the plan. So the choice is among a few real line-ups,
not free re-rolling. The bots' VTs are enemy
VTs of the mission pay check (K02). The Elo update gets the bots of each
side as fixed anchors with the plan's strength, their VT values in the VT
sum, and the plan id in `core.rating_event`.

**Time end (W849):** the game decides the time end (end code 6) by the side
points (RE W848 §1.1, `FUN_000F3200`): more points win, equal points are a
draw (result code 2), fewer lose; the host's client reports it the same way
(K32, `lce_winner_of_code` with the side points). The report is checked
against the humans' win flags like every result; only a real draw (nobody
reports a win) gives 0 war points and 0.5 in the Elo. The assumption of W835
(every time end is a draw) is gone: with it a host who won on points
contradicted his own report and the result was rejected (`host_disagrees`).

**Assumptions:** captured bases of bots are stored but do not
count (the host sends 0 until the game has a source). Two battles in the
same sector that end within 120 s are one battle for the pairing (W529);
a bot result in such a merged battle is rejected (`more_humans_than_plan`).

## Mission pay and war points (W849)

From the game code (RE `orchestra/kampagne/RE_LOHN_PUNKTE.md` in the
Steelbound repository, W848). Only `[server_checks]`; the mode of `save` stays `observe` (W919: per check).

**War points** (AddMissionPoint, `FUN_0005C870` case 2): ⌊60/n⌋ for a win
(result code 0/1), n = occupied places of the pilot's side including
himself (Steelbound bots have none), otherwise 0; the report is sent in any
case. So a report is 60, 30, 20, 15 or 12 (n = 1..5) or 0, and a side gets
at most 60 per battle (pilots who leave early make n smaller for the
others; the sum stays at most 60). The server: gateway bound
`max_mission_points` = 60; settlement (`paired_results`): above 0 only when
the same pilot reported a win (AddUserPoint stat 6), at most
`battle::SIDE_WAR_POINTS_MAX` (60) per side and battle in the order the
reports arrived (raw values, before the farm brake; bots of a side without
humans included). The exact value ⌊60/n⌋ is not checked: n counts only who
is still there at the end, the limit per side is the bound.

**Mission pay bound** (`checks::mission_pay_max`, per pilot and battle,
replaces the W820 formula; k = 50 for a win, otherwise 10; g = 1 +
generation gap when the enemy is of a higher generation; V = VT value):

```
B      = max over enemy VTs ⌊V²·k / V_own⌋·g        (per kill)
B'     = max over enemy VTs ⌈V²·k / V_own⌉·g        (per life, the game's float)
T_max  = 5000 + (win ? 3000 : 1000) + bases × (win ? 500 : 100)
         + kills × B + B' × (lives of the opponents + opponents)
SP_max = max(5000, ⌊T_max × 150 / 100⌋)  (+ pay_margin_pct / pay_margin_abs)
```

W865: `kills` is at most `checks::kills_max` (before: the pilot's own report
up to `max_user_stat`, 100 000). A kill destroys one VT of an opponent, so
the kills are at most the lives the opponents lost while the pilot fought:
each known opponent with its lives (below), but at most `lives_by_time` =
1 + t / 30 s (t = the pilot's time from his sortie to his report, at most
the sortie window of 120 min; unknown: 120 min); plus `lives_by_time` for
every opponent place without a report (`SettledPilot::unseen_opponents`:
with a counted bot plan the plan's humans of the other side that did not
report, the bots are all known; without a plan 5 minus the known opponents,
because the server knows no lobby). The lives in the damage share take the
same per-opponent bound. The 30 s are an assumption on the safe side (one VT
from its start to its destruction; open, RE W848 §4.4 `LOCPAY`). The bound
is tight in planned battles; in battles without a plan the unseen places
keep it wide (a lobby id from the client, K32 extension, would close it).

The damage share of the game (one item, Σ_j ⌊V_j²·k/V_own · D_j/LP_j⌋·g_j)
is at most one VT value per life of opponent j (damage per hit is at most
the target's remaining life points); "+ opponents" covers the 500 of the
special weapon case (type `0x16`). Lives: a human opponent's sortied VTs
(`battle_vt`, at least his reported losses), a bot's losses + 1. Item: the
largest supply point item is 150 % (table `0x2860A8`, type 6). The
deduction for damage to own objects only lowers the pay. **Pay unknown**
(`sp_pay_unknown`): no opponent known (an unpaired battle, bots without a
counted bot result), an opponent's VTs or the own VT unknown, a VT value
missing in `vt`. W862: the bound then grows only by the posts that need no
opponent (`checks::mission_pay_unknown_max`: (5 000 + 3 000 for a win,
1 000 otherwise) x 150 %, at least 5 000, plus the margins: 12 000 or
9 000), never to `SP_CAP` as before (the pilot could cause it himself and
then store any value). Kills, damage share and base captures of such a
battle are not credited; an honest pilot's next save above the bound is
corrected in `enforce` (`pay_margin_abs` widens it).

**Saves while a battle is open** (`check_save`): the save waits for the
settlement (`pending_reported`). W862: a later save before the settlement
no longer replaces it unseen; the strongest earlier one (value after its
purchases) stays as `pending_peak` (migration `w862_sp_pending_peak.sql`)
and is compared with the bound together with the newest one (audit
`sp_over_bound ... earlier_save`; the stored record is the newest save, so
only that is corrected). The same when the waiting save never gets a
settlement (a sortie without a result): the next save checks it.

**Trade** (`checks::credit_trade`, in the transaction of TradeUserInfo):
the supply points one side lost and the other gained (the smaller of the
two, at most the giver's bound) move from the giver's account to the
receiver's (audit `sp_trade`). A trade that is not conserved moves nothing.

**Conditions for `enforce`** (still open after W849):
1. `observe` over 1 to 2 turns with this bound: 0 `sp_over_bound` in battles
   with kills and after trades.
2. Battles without a known opponent (`sp_pay_unknown`) get only the pay
   without kills (W862, 12 000 at most with a win): honest pilots of such
   battles lose the kill part in `enforce`. A source for the opponents of
   such battles (e.g. the fallback bots of the host, K32 reports only
   planned bots) would bound them exactly.
3. The 500 of the special weapon case (`0x16`, target lock 0xE10 ticks) can
   repeat within one life; its size is open (RE W848 §4.4). The bound
   counts it once per opponent.
4. Items: the bound always assumes 150 %. Reading the equipped items from
   the stored record (`Pilot+0x2BC`/`+0x2BE`) would be tighter but is
   unproven (are items used up at the end of the mission?).
5. Battles without AddUserPoint (connection lost after the save, 0x5024):
   the pay is in the saved record but never credited (`pay_margin_*` or a
   rule for it).
6. TradeUserInfo stores both records without the save check; a trade
   record above the bound is only caught at the next save.
7. A draw and a loss look the same to the server against bots only
   (AddUserPoint has a win flag only): a host can report a draw for a loss
   (the bot side gets 0 instead of 60, the Elo 0.5 instead of 0).
8. No measurement of the game's pay yet (proposal W848: a `LOCPAY` counter
   line at `FUN_000FED60` and a solo battle with bots).
9. W865: the kill bound assumes at least 30 s per life and, without a bot
   plan, up to 5 opponents per side; the damage share of an opponent without
   a report is not in the bound (as in W849). Both would be exact with a
   lobby id from the client (K32 extension).

## Modes per check (W919)

`[server_checks] mode` is the default of every check; `modes` sets single
checks. The campaign restart with 0.10.0 (data wiped, beta) starts with
(Nachtrag 3: `save` enforced as well, see below):

```toml
[server_checks]
mode = "observe"
modes = { start_sp = "enforce", save = "enforce", purchase = "enforce" }
```

| Check (`modes` key) | What `enforce` does | `observe` | Audit actions |
|---|---|---|---|
| `start_sp` | NewUserInfo: a new pilot's supply points become `START_SP` (5 000), the account starts there; a first SetUserInfo without NewUserInfo above 5 000 is corrected to 5 000 (Nachtrag 1, S1); NewUserInfo over a living pilot does not raise his account; the start value is 5 000 only without any VT on any side, else 0 (delete/create loop, side change) | the game's value is stored and becomes the account (NewUserInfo); audited | `sp_new_pilot`, `sp_new_pilot_living`, `sp_new_pilot_garage` |
| `save` | SetUserInfo / AwardClaim: a stored value above the account (start value + mission pay bound + awards + round bonus + trades − purchases, at least 5 000 while the pilot has no VT on any side) is corrected to the bound; the first save is compared with the start value; the round bonus is credited only for the round just closed, once (other rounds: 0 points) | audited, the stored value stays and becomes the account (calibration) | `sp_over_bound`, `sp_pay_unknown`, `sp_trade`, `round_bonus_refused` |
| `purchase` | VtAdd: outside the catalog (without the campaign rules) or not covered by the account: status 2, empty list, nothing handed out; a missing account is opened with the start value first; during an unsettled battle at most the account plus one battle's pay without an opponent | audited, handed out | `purchase_refused` (`price_not_covered`, `not_in_catalog`, refusals of the rules), `sp_account_missing` |
| `capture` | VtCapture: only enemy VTs sortied and lost in the same battle | the hard rule (W959) refuses, the battle window is audited | `capture_refused` (window), `capture_refused_hard` (W959: `no_side`, `no_sortie`, `bad_type`, `no_garage`, `own_vt`, `own_side`, `not_sortied`, refused in both modes; `capture_refused` once per pilot and turn since Nachtrag 3) |

- The mission pay has no key of its own: its bound only raises the account,
  it acts through `save` (like awards, round bonus and trades).
- Refusals of the campaign rules (release, limits, round prizes, hangar,
  vouchers) are status 2 in every mode (`economy::buy`); `purchase` adds
  the catalog without the rules and the price against the account.
- The account (`sp_account`) is kept while `start_sp`, `save` or `purchase`
  is not `off` (`Modes::account`); a purchase that went through is taken off
  it in every mode then. With all three `off` nothing is kept, as before.
- A check in `off` neither audits nor corrects nor refuses. The audit
  `outcome` is the mode of the check that wrote the row.
- An unknown key in `[server_checks]` or `modes`, an unknown check or value
  stops the start (before W919 unknown keys in `[server_checks]` were
  ignored, so `mode_purchase = "enforce"` would have changed nothing).

**What the restart setting protects, and what not yet.** `start_sp`: no
pilot starts above 5 000, also not by skipping, repeating or redoing
NewUserInfo. `purchase`: no VT outside the catalog, no purchase above the
account. `save` (Nachtrag 3, PO decision 16.12.): with `save = "observe"`
the account followed every stored value, so SetUserInfo with 10^9 and a
purchase afterwards made `purchase = "enforce"` void. The full time lapse
with `save = "enforce"` (`--checks-mode restart`) corrects or refuses no
honest pilot (check "honest pilots: no supply point correction or
refusal"), so the restart enforces `save` too. Honest situations the bound
still corrects (the time lapse does not model them; they cost an honest
pilot part of one battle's pay, against unlimited inflation in `observe`):
- a battle without a known opponent with kills (`sp_pay_unknown`: the pay
  without the kill part, "Conditions for `enforce`" item 2),
- a battle whose AddUserPoint never arrived (connection lost after the
  save: the pay is in the record, never credited, item 5),
- the pay formula itself is not measured against the game yet (item 8),
- a defector who moves to a side without VTs while he owns VTs on another
  side does not keep the game's 5 000 floor there (Nachtrag 3 M1).
`pay_margin_*` widens the first three without a code change. Test
`w919_tests::db_w919_restart_manipulated_pilot` pins the restart setting.

**Review fixes (Nachtrag 1, 16.12.).** Paths that went around `start_sp`
and `purchase` since W820:
- *VtAdd without an account* (NewUserInfo skipped): the purchase was not
  compared, not audited, not booked. Now the account is opened with
  `START_SP` (all the server can have credited such a pilot), audited
  `sp_account_missing` in the mode of `purchase`, then checked and booked
  as usual (`checks::purchase_account`).
- *SetUserInfo without NewUserInfo*: the first save became the account
  (`sp_baseline`, removed). Now every account starts at `START_SP`; a
  higher first value is the case of `start_sp` (corrected in `enforce`),
  then the save check compares as usual.
- *Floor per purchase*: the account was raised to 5 000 before every
  purchase, so VtAdd in a loop got 5 000 each time. The game raises only
  while the pilot has no VT (`0x117EA0`: on entering the HQ, garage value
  `0x127A10` = 0 and below 5 000). The server applies the floor only when
  the pilot's garage on his side is empty (`checks::floor`), at the
  purchase (raised and stored before it) and at the save check. The
  settlement keeps it unconditional (the game may have raised at an HQ
  visit the server does not see; once per settled battle).
- *NewUserInfo again over a living pilot* (own finding): reset the account
  to 5 000 while the garage stayed. Now such an account is never raised by
  it (`sp_new_pilot_living`); after DelUserInfo a new pilot starts at 5 000.
- *Delete/create loop* (Nachtrag 2): DelUserInfo keeps the garage
  (upstream), so DelUserInfo + NewUserInfo gave a new pilot 5 000 next to
  the old VTs, again and again. The game creates a pilot with 5 000 and an
  empty VT list (`0x126E30`, record zeroed, no remainder); 5 000 is the
  floor of an empty garage. So every account the server opens (NewUserInfo,
  first save, purchase without an account) starts at 5 000 only with an
  empty garage on the pilot's side, otherwise at 0 (`checks::start_value`);
  NewUserInfo next to VTs is audited `sp_new_pilot_garage` and in
  `enforce` the record is corrected to 0. "Empty" = garage value 0 as in
  the game; every VT type 0..34 has a value above 0 (eng_data `+0xA0`), so
  no VT = value 0. (Nachtrag 3: counted over all sides.)

**Review fixes (Nachtrag 3, 16.12., security review of `27130f8..ea2620d`):**
- *Side change* (M1): the floor and the start value counted only the
  garage of the requested side; DelUserInfo + NewUserInfo on an empty side,
  or SetUserFaction to an empty side and a save of 5 000, carried 5 000
  back to the side with the VTs. Now both count the garage over all sides
  (one pilot, one account; `checks::floor`, `checks::start_value`).
- *Round bonus again* (M2): NewUserInfo stored a fresh account and dropped
  `bonus_round`; now only the bound is new, `bonus_round` and saves waiting
  for a settlement stay.
- *Round bonus for any round* (M3, from W820): the client names the round.
  Only the round just closed (latest `settings` round − 1, what the game
  sends on its first HQ visit) is credited, once per pilot; any other round
  is answered with status 0 and 0 points (the game then stores the round as
  claimed), audited `round_bonus_refused`.
- *Parallel sessions* (S1): check, purchase and booking were three
  transactions; two sessions of one player could both pass the check.
  Now `add_vts` runs them in one transaction under the pilot's lock
  (`hangar::lock_pilot`, the hangar's lock), every account change takes
  that lock, a missing account is opened with `INSERT … ON CONFLICT DO
  NOTHING` and read `FOR UPDATE`, and a debt is no longer raised to 0.
- *Open battle* (S2, from W820): a purchase during an unsettled battle was
  checked against the saved value (a sortie the pilot starts himself).
  Now at most the account plus one battle's pay without an opponent
  (`checks::open_battle_pay_max`), never more than the saved value.
- *Settlement floor* (S3): the settlement raised every account to 5 000;
  now only without any VT. Before an award hands out VTs, the account of a
  pilot without any VT is raised to the floor the game gave him at the HQ
  (`checks::raise_to_floor`), so that honest save is not corrected.
- K2: refusals a client can repeat (purchase, NewUserInfo, round bonus)
  write at most one audit row per pilot, action, detail and turn.
- *Sortie with an unknown VT* (found by the time lapse with `save =
  "enforce"`): a VT taken from a pilot by a capture the server let through
  (`capture = "observe"`) is still in his game; his next sortie with it was
  not recorded (`battle_vt` keeps only owned VTs, for the capture check),
  so his save with the pay, sent before the report, was compared at once
  and corrected by that battle's pay. Now the gateway marks every VtSortie
  (`sp_account.sortie_at`, migration `fork/w919_sortie_seen.sql`); a save
  after it waits for the settlement until a result arrives or the sortie
  window ends (`checks::battle_pending`). The marker gives no purchasing
  power (an open battle counts at most one battle's pay, S2).

**Re-review fixes (Nachtrag 4, 17.12.):**
- *New pilot clears a debt* (MUSS 1): since the debt is no longer raised
  to 0, NewUserInfo after DelUserInfo set the bound to the start value and
  dropped it (purchases over the account during an open battle, delete,
  create, again: a VT farm). Now an existing account keeps a debt (`start +
  min(old bound, 0)`; a living pilot `min(old bound, start)`), the record is
  set to at most the bound. A floor of 0 (the pilot has a VT) no longer
  lifts a debt either (`checks::raised`; `max(floor)` did that at the
  purchase, the save check, the settlement and before an award).
- *Audit dedup by reason* (SOLL 1): the key of `audit_once` is action,
  outcome and reason; values from the client (price, type, reported supply
  points, round) are only in the first row of the turn.
- *Sortie marker* (SOLL 2): one open sortie per window. A sortie without a
  result inside the window does not move the marker, so a waiting save is
  compared once the window of the first sortie has ended (earlier peaks
  audited, pending values cleared). The marker stays set for sorties with
  VTs the server does not know: requiring an owned VT would bring back the
  honest correction the time lapse found (the pilot whose only VT was
  captured has none left).
- K1: no round bonus for round 0; K2: TradeUserInfo takes both pilots'
  locks before the records; K4: the migration uses `ADD COLUMN IF NOT
  EXISTS`; K5: `reset_campaign.sh` passes the old database name as a psql
  variable, `rmdir` on exit cannot fail the exit.

**Floor money is not transferable (Nachtrag 5, PO decision 17.12.):** a
pilot without any VT holds the 5 000 floor again at every HQ visit. Handing
them over by TradeUserInfo and being raised again was an endless source of
supply points for the receiver (a second account or a partner), also with
`save` and `purchase` enforced. `checks::credit_trade` moves only what lies
above the giver's floor (`checks::floor`, over all sides; 0 with a VT); a
cut or refused hand-over is audited `sp_trade_refused` (reason
`trade_floor`, once per turn). **Rule:** the receiver's save with the part
that did not move is corrected in `enforce` (intended). Other transfers:
awards and the round bonus are credited to the pilot himself only; the
trade market and TradeVT under the campaign rules are VT for VT (both sides
give at least one VT, `hangar::swap_check`), so no hand-over empties a
garage. **Known limit (documented, not built):** a capture by an
accomplice empties the victim's garage, and his floor lives again; that
needs a battle per cycle, is audited with `capture = "observe"`
(`capture_refused` outside the battle) and is the same in the original game.
Since W959 only a VT out on a sortie can be taken this way; one in the
victim's hangar is refused in every mode (`capture_refused_hard`).

**Missing before `capture` goes to `enforce` (and what `save` still needs):**
- `save` (enforced since Nachtrag 3): the conditions of "Conditions for
  `enforce`" above (W849) remain the calibration list; watch every
  `sp_over_bound` of a pilot without other signs of cheating in the first
  turns, earlier: one to two turns of `observe` with 0 `sp_over_bound` for honest pilots in battles
  with kills and after trades; `sp_pay_unknown` battles lose the kill part;
  the special weapon case, items, battles without AddUserPoint and trade
  records are open points. Measure in production:
  `SELECT action, count(*) FROM audit_log WHERE source = 'server-checks' AND outcome = 'observe' GROUP BY 1;`
  and look at every `sp_over_bound` of a pilot without other signs of
  cheating. Raise `pay_margin_*` rather than switch with false positives.
- `capture`: 0 `capture_refused` of honest pilots over one to two turns
  (the same battle = sorties at most `MATCH_WINDOW_SECS` apart; a capture
  through the hangar counts once, W916 test
  `db_capture_once_through_the_hangar`). With the lobby key (W911) a battle
  is known exactly; the capture check still uses the sortie window and
  could use the key later.
- W959 (in every mode but `off`, no switch): the **hard capture rule**
  refuses before the window what can never be a capture: a captor without
  a side (`no_side`) or without a sortie of his own in the sortie window
  (`no_sortie`, Nachtrag 3), a type that is no playable VT (`bad_type`), a
  VT without a garage row (bots, made-up VTs; only that VT is left out, older
  clients name bot VTs honestly), the captor's own VT, a VT of his side, a
  VT in a hangar (not sortied). `capture_refused` therefore counts only real
  enemy VTs out on a sortie outside the window, which makes the measurement
  above cleaner. Also watch `capture_refused_hard` of honest pilots (expected
  0; a `no_garage` or `not_sortied` of an honest capture would mean the game
  sends VtCapture after the loser's VtDel or VtReturn, against the RE):
  `SELECT split_part(detail, ' ', 1), count(*) FROM audit_log WHERE action = 'capture_refused_hard' GROUP BY 1;`
  **Deploy:** only the new release, no migration and no configuration
  change; `modes.capture` stays as it is.
- **Known limit while `capture = "observe"` (W959 Nachtrag 3, review S1):**
  the hard rule asks for a sortie of the captor, not for the owner's sortie
  in the same battle. An enemy VT out on a sortie of another battle is still
  captured in observe (audited `capture_refused`, reason `outside_window`,
  once per pilot and turn). Serials are consecutive and can be guessed, so a
  pilot right after any battle of his can name the VTs other pilots fly at
  the same time. `capture = "enforce"`, or matching captor and owner by the
  lobby key (W911) instead of the sortie window, closes this.
- **Known limit JAR (W959 Nachtrag 3, review S3):** a JAR pilot keeps the
  side `jar` in his account, garage and sortie (`battle_vt.faction` is the
  account side, `gateway::record_sortie`); the side he fought for is known
  only from the results after the battle (`battle::decide`). The hard rule
  therefore checks `own_side` for HSD, PRF and RB only: a JAR captor may
  take a VT of the side he fought for, and JAR against JAR (possible on
  opposite sides) is left to the battle window (which refuses JAR against
  JAR in `enforce`, as before). Closing it needs the side of the battle at
  capture time, e.g. from the lobby key's battle.

## Item drops (W924, K22, #269)

The game (LoC 1.0) rolls after a **campaign battle won** (result code 0/1):
`rand() & 0xFF <= 8` (9 of 256), and on a hit every pilot of the winning
side gets one item, drawn by weight from the pool of the current turn (an
item is in the pool from its first turn on). The item adds 1 to its counter
in the pilot record (`Pilot+0x21C + item`, 30 counters, at most 99), which
travels with every save; there is no item command in the protocol.

Under Steelbound **the server rolls** (`src/campaign_core/items.rs`,
`sql/fork/k22_item_drops.sql`), so neither the roll nor the item can be
chosen by a client:

1. At the **end of its mission** (the game's mission-end flag, before the
   debriefing credits) the Steelbound client sends `item_roll` with the
   lobby key of the mission (W911), the key its result report will carry.
2. The server rolls **once per pilot and key** (`item_roll`, security review
   W932 M1: a hit belongs to the pilot and his battle, never to a key other
   pilots could use) and on a hit draws his item from the pool of the tier
   (`item_drop`, state `rolled`). Tier = the turn of the round; the last turn
   (`TURNS_PER_ROUND`) rolls with tier 9, so the two tier-9 items are
   reachable (PO decision 17.12.2026). While the roll is open, asking again
   returns the stored answer. **Refused** (error `refused`, no item in this
   mission; gateway log names the reason):
   - `not_claimed`: the key is not the pilot's newest claim within the sortie
     window;
   - `too_early`: the claim is younger than `ROLL_MIN_CLAIM_AGE_SECS` (60 s;
     the game claims at the mission start, so a roll right after the claim
     cannot be a mission end);
   - `settled`: a battle with the key is settled already, or the pilot's
     roll of it is closed or expired; a key never carries a drop again;
   - `stale`: the pilot's roll of the key, or a battle of the key, belongs to
     another turn (a last-turn roll never gives tier 9 later);
   - `open_roll`: the pilot has another open roll. A roll is open until the
     battle of its key is settled, `ROLL_OPEN_SECS` (15 min) passed, or the
     pilot reported his result with its key (review W933 N2: a quick
     follow-up mission gets its roll), so a lost or refused roll is not
     replaced by claiming a new key.
3. The game credits exactly that item, and only after its own win check.
   Without an answer (no channel, a server without item drops, a refusal)
   the game credits nothing.
4. At the **settlement** of the battle with that key every roll of the key is
   closed, and a drop is `confirmed` for a pilot who reported a win himself
   and whose side won the **scored** battle (K01 pairing; bots count as a
   party like for the war points), rolled in the battle's turn and less than
   `ROLL_OPEN_SECS` ago, whose own report arrived at most `ROLL_REPORT_SECS`
   (120 s) after the roll (review W933 N1; the game reports about 3 s after
   it), and no other battle of the key is settled already (N3). Every other
   drop is `refused` (`not_won`, `not_scored` = unpaired or annulled,
   `no_report`, `late_report`, `key_settled`, `stale_roll`, `expired`,
   `pilot_deleted`, `new_pilot`; `late`/`expired` by the sweep). Empty places
   and bots never ask, so they never get an item. Known limit: a win against
   an opponent who quits (no loss report) is unpaired and gives no item, like
   it gives no war points.

**Why the roll comes at the mission end, not at the settlement.** The game
credits the item in its debriefing (`FUN_000F3C00` -> `FUN_000FFAF0`, the same
frame) and saves the pilot record right after; its result reports (0x5027,
0x5026) go out only after that, and the battle settles a match window
(120 s + grace) after the first report. A roll at the settlement would need
the server to write the item into a stored record the game holds and saves
itself (lost at its next save, or a second, invisible path). So the server
rolls when the game needs the answer and decides at the settlement whether
the drop counts. The server cannot see the mission end itself (no report
exists yet); a modified client can therefore ask early, but it gains at most
knowledge of its own upcoming battle: one roll per pilot and key, no new key
while a roll is open, no roll on a settled key or in another turn, the drop
only with a scored win of that battle whose own report came at most 120 s
after the roll (review W933 N1: "roll early, abort on a miss, play out only
the hits" needs a won battle within 120 s of each roll).

**Item account** (`item_account`, the shadow stock): per pilot the most he
can hold of each item. A confirmed drop raises it by 1; a save that holds less
lowers it (the game used or lost the item; consumption, RE W924 §5, is not
modelled further); a new pilot (NewUserInfo) and a deleted one (DelUserInfo,
death: items are lost like in the game) start at 0. A stored record (SetUserInfo,
AwardClaim) above the account is audited (`item_over_account`, `audit_once`
with reason `over_account`, values only in the first row of the turn) and in
`enforce` corrected to the account; a new pilot with items is audited
(`item_new_pilot`) and stored with 0 in `enforce`. Like the supply points, a
save while a battle of the pilot is not settled yet waits for the settlement
(the game saves before it reports).

**Trade** (I6, `item_trade`): the game hands items over in its trade (ITEM
TRADE, trade object kind 2: `FUN_00109610` takes n from the giver's counter,
`FUN_00109680` adds n to the receiver's); both records arrive together in
TradeUserInfo. The server moves on the item accounts only what one side lost
and the other gained (`handed_over`), only between two pilots of the **same
side** (PO decision 17.12.2026), and only as far as the giver's account
covers it. An item the giver holds from a drop of a battle not settled yet
(the debriefing trade right after the battle) waits (`pending`) and moves
when the drop is confirmed; a refused drop refuses it (`drop_refused`), and
the receiver's item is taken back at his next save. While it waits, exactly
that amount of that item counts as held (the receiver's record may show it on
top of his account, the giver's account keeps it although his record no
longer shows it); the rest of both records is checked as usual, so a waiting
trade never holds a whole record. A drop that can no
longer be confirmed (older than `ROLL_OPEN_SECS`) resolves a waiting trade
at the next save of either pilot or in the sweep. In `enforce` a
trade across sides (`item_other_side`) or beyond the giver's account
(`item_not_owned`) is **refused as a whole** (nothing stored; the audit row
`item_trade_refused` is written in its own transaction); in `observe` it is
audited and goes through without moving the accounts. Afterwards both stored
records are checked like a save. A repeated command cannot double a trade:
the token admits one TradeUserInfo, and the same records again hand nothing
over. The receiver's audit row `item_trade` names item and amount.

**Side change** (security review W932 S1, PO decision 18.12.2026): items
stay with the pilot over a side change (like the game), but a trade that
moves items to or from a pilot who changed between two real sides in the
running or the last turn is refused as a whole in `enforce`
(`item_side_change`, audit `item_trade_refused` reason `side_change`;
`observe`: audited only). `item_side` keeps the last real side, so choosing a
side again after the round start (every side cleared) counts as a change only
when it differs. A trade without items is not affected; a new pilot starts
without a lock.

**Lock order** (security review W932 S2): every change of a pilot's items
runs under his pilot lock (`hangar::lock_pilot`), several sorted. The
settlement locks its reporters and only **tries** a receiver's lock for a
waiting hand-over (`try_lock_pilot`); a busy receiver leaves it open for the
next save or the sweep. DelUserInfo takes the pilot lock first and clears
his items, open rolls, drops and waiting hand-overs in its own transaction
(`items::pilot_deleted_in`); NewUserInfo refuses what the old pilot left open
(K1). One battle's error no longer stops the settlement of the battles after
it (logged, next tick). The item account row is created before it is locked
(K3).

**Sweep** (settlement loop, every 15 s, `items::sweep_on`): closes expired
rolls and rolls whose key's battle settled before them (drops `expired` /
`late`), resolves waiting hand-overs left open, and checks stored records
that waited for a settlement once nothing holds them (K4: no further save of
the pilot needed). At most 200 rows per step and tick.

**Known limit** (K2, pre-existing): pilot death is enforced by the client
(DelUserInfo); a client that skips it keeps the pilot and his items, as it
keeps his VTs and supply points.

**View** (`GetPilotCampaign`, W924): `items` lists the held items of the
stored pilot record (`PilotItem { item, count }`), for the launcher's
campaign tab.

Configuration (without the section: no rolls, no item check, `item_roll`
answers unavailable):

```toml
[item_drops]
mode = "enforce"   # "off" | "observe" | "enforce" (default "observe")
chance = 9         # hits per 256 battles (game: 9); 256 only in test campaigns
# Item index -> [drop weight, first turn 1..9]. Game data (table 0x2860A8 of
# the game, Steelbound docs/loc/LOC_ITEMS.tsv): server configuration only.
items = { "0" = [200, 1], "1" = [100, 4] }
```

**Deploy checklist** (campaign restart 0.10.0, K5): the default mode is
`observe`; the restart configuration sets `[item_drops] mode = "enforce"`
(with the season wipe, ENH_ITEM_DROPS §8) and `chance = 9`, and the `items`
line from the game data (Steelbound `docs/loc/LOC_ITEMS.tsv`: index ->
[weight, first turn]); the migration `k22_item_drops.sql` is in the list;
the client of the release asks at the mission end (older clients get no
items: the minimum client version keeps them out). After the start, check
the gateway log for `item roll refused` reasons and the audit rows
`item_over_account` / `item_trade_refused` of the first days.

A season reset empties `item_roll`, `item_drop`, `item_account`,
`item_trade` and `item_side` (all tables of schema public; test `db_core_survives_season_reset`).
The round end of the server (carry-over, K12) does not touch them or the
pilot record: items stay with the pilot (PO decision 17.12.2026; test in
`db_carry_over_choice_and_automatic`). The game itself does not reset them
either (I7, RE): the only writers of `Pilot+0x21C` are the drop credit
(`FUN_000FEDC0`), a new pilot (`FUN_00126E30`, 99 each only outside the
campaign), the consumption after a battle (`FUN_00127460`) and the trade
(`FUN_00109610`/`FUN_00109680`); the round of the campaign status
(`FUN_000DEC20`/`FUN_0010D590`) only sets the clock.

## Shop catalog

A fresh database has an empty `shop` table, because upstream imports the
catalog once from its old MySQL database (`sql/shop_migration.sql`, not in
the migration list). The game then receives an empty ShopList (0x2041): a
new pilot owns no VT and cannot buy one, so MISSION SELECT stays disabled.
With an empty garage *and* an empty shop the game also loops forever when
the player moves the cursor in the Reinforcements screen (it searches the
next set bit of an empty selection mask).

`sql/fork/base_0100_data.sql` inserts the same 31 rows (`ON CONFLICT DO
NOTHING`) with `vtstock = vtlimit` and serial numbers from 1 (with the
campaign rules' class, Capcom price and claim tier per type). A new pilot
starts with VT points from the pilot data and buys the first VTs in the
shop; in turn 1 HSD gets Vitzh and Vortex, PRF Decider (unlimited) and
Falchion (limited). Guerrilla (RB) and Jaralaccs VTs are released from turn 3
and 5, so pilots of those factions have nothing to buy before that.

Wire format checked by `db_new_pilot_can_buy_a_starting_vt`: `u8 status,
u16 count`, then per entry `u16 type, u32 limit, u16 cost, u8 pad`
(limit `0xFFFFFFFF` = unlimited; the game hides entries with limit 0).

Note for upstream: a new installation needs this catalog as a seed; a
small `sql/shop_seed.sql` would let others run the server from scratch.

## Turn length

Upstream ends every turn one week after the previous one. `[campaign]
turn_minutes = N` (optional, at least 10) uses N minutes instead; the shop
drops are spread over that length. When the service starts with a short
turn length and the running turn ends later than one turn from now, the
running turn is shortened (a seeded test database would otherwise wait a
week). A round still has 8 turns; factions are reset at turns 3 and 5 and
at the start of a round (upstream rules). The production season does not
set the key. Use at least 120 minutes: the game does not apply combat results
to the force map in the last hour of a turn (its news text says so), so with
one-hour turns no result would count.

## Changing sides at any time

With few players a campaign evening is only balanced when pilots can move to
the other side whenever they like. The game transfers a pilot in the
Enlistment Office (`SetUserFaction`, `0x5025`), but it opens that office for a
pilot with a side only in turns 3 to 6. The Steelbound client keeps the office
open in every turn and, after a transfer, opens the campaign menu instead of
the main menu; that menu loads the pilot and the garage of the new side from
the server again (`VtOwned` + `GetUserInfo`, the same way as after signing in).
Two small patches, switch `loc_camp_faction_swap`, on by default. There is no
cooldown and no limit. Module `src/campaign_core/faction_swap.rs`, two
optional `[campaign]` keys:

| Key | Default | Meaning |
|---|---|---|
| `transfer_in_place` | `true` | The answer to `SetUserFaction` is status 0, the game's own success path: it stores the new side in the pilot, saves the pilot (`0x5024`), shows "Pilot transferred to the ..." and leaves the Enlistment Office (Steelbound client: to the campaign menu, which reloads pilot and garage). `false` = upstream: status 1, which the game treats as an error and signs the player out (the garage then reloads at the next sign-in). An unpatched game returns to the main menu with the old garage still in its pilot record until a garage screen asks for `VtOwned` again. |
| `rank_per_player` | `true` | One statistic per player over all sides. A faction ranking (`RankValues`, `RankCountFaction` with a faction) lists the pilots who are in that faction now, each with the sum of all their leaderboard rows. The global ranking and the awards already sum per player. `false` = upstream: a faction ranking counts only the points scored for that faction. |

What stays per side: the garage (`garage.faction`; every side keeps its own
VTs, a transfer moves nothing) and the shop. A battle counts for the side it
was fought for: the leaderboard row keeps the faction of the result
(`AddUserPoint` uses the faction at the time of the result) and the war tide
uses the faction the game reports (`AddMissionPoint`). The pilot record
(name, rank, combat points, decorations) is one per player anyway.

How the game answers `0x6025` (read from the Line of Contact XBE, function
`0x112C70` and `0x11FF70`): status 0 = success, 2/3/4 = "could not be
transferred" messages (limit of transfers reached, transfer period ended,
force not recruiting), 5 = another message, anything else = campaign error
with sign-out. Upstream answers 1 on purpose ("to kick the user out of
Campaign so that their garage reloads correctly"). The tests in
`src/campaign_core/faction_swap_tests.rs` check the garages per side over
two transfers, the status, one statistic per player and the points per side.

## Steelbound campaign rules (W821)

`[campaign] steelbound_rules = true` switches the campaign to the rules of
the Steelbound campaign (orchestra `KONZEPT_KAMPAGNE.md`). Without the key
everything behaves like upstream; the running season keeps upstream rules
until a new season starts with the switch.

**Clock** (`src/campaign_core/takt.rs`, `sql/fork/k05_takt.sql`). A round
has 8 turns; a turn ends on Monday 06:00 UTC (no daylight saving time in
UTC: 07:00 CET, 08:00 CEST; Sunday evening in America), so a round ends in
the night from Sunday to Monday and the next round starts at once. With
`turn_minutes` a turn is that many minutes long instead (test campaign).
W835: a season has no fixed number of rounds; it is the economy between two
wipes and ends only with `campaign_reset` (the 5-round season war of
KONZEPT 11.4 is replaced by the open war of 11.5). `settings` stays the clock of the game; `season` and
`round` (number, start, end, status) are created by the service, also after
a season reset. The service runs the turn change when the latest turn has
ended. Steps, in order: `restock`, `turn_awards`, `underdog`, `supply`
(W830), `war` (W835, every turn), at a round end
`carryover`, `hall_of_fame`, `round_awards`, `round_close`, then
`faction_reset` (turns 3 and 5 and a new round, as upstream) and
`next_turn`. Each step runs in its own transaction together with its row in
`takt_step`, so a restart in the middle of a change runs only the missing
steps. Hook points (`TaktHooks`): `turn_awards` (K11), `carryover` (K12),
`war_turn` (W822 `meta_store::turn_hook`) and `war_open` (open war 1 when the
campaign starts; asked on every run, one indexed read when a war exists);
`hall_of_fame` is still empty. A turn that ended off the grid is
followed by the next Monday 06:00 UTC.

**Catalog and release** (`src/campaign_core/economy.rs`,
`sql/fork/k06_economy.sql`). `shop.class` (gen1, gen2_weak, gen2_strong,
gen3, prize, jar_n, jar_claim) and `shop.capcom_cost`: the price from the
game's own VT table (`eng_data.eng` +0xAC). `shop.cost` keeps the upstream
catalog (QuantX), which is 2x or more for 20 types. ShopList sends
`capcom_cost / 100` (the game charges cost x 100). A VT is sold from its
catalog turn (`shop.turn`), never before its class (Gen 1 1, weak Gen 2 4,
strong Gen 2 5, Gen 3 7) and its side (RB 3, JAR 5); Juggernaut and Earth
Shaker never.

**Purchase limits.** Weak Gen 2: at most 2 in the garage of a side and
`max(2, (battles + 1) / 3)` purchases per turn; Jaralaccs N: `3 + battles /
2` per turn ("battles" = rated battles of the pilot on that side in the
turn, counted like the simulation). Counters per pilot, side, turn
(`purchase_count`), booked in the purchase transaction. Gen 1 is unlimited;
strong Gen 2, Gen 3 and Jaralaccs C/NS-R/Macabre are sold only with a
voucher (W830, below). ShopList shows each pilot what
is left for them (limit 0 = not listed). `authorize_purchase` is the one
purchase check (also for the server check of K02).

**VtAdd status.** Read from the Line of Contact XBE (`FUN_001185a0`,
`FUN_001204b0`): the game takes `count x price` off the pilot before it
asks, accepts status 0 and 2, and when fewer VTs come back it books the
missing ones back. Any other status signs the player out. A refused
purchase is answered with status 2 and the VTs that were granted (possibly
none); the game shows no message of its own.

**Underdog and farm brake.** Underdog factor per side for the next turn
from the rated battles of the turn that ended: `min(1.2, sqrt(biggest side
/ own side))`, only HSD, PRF and RB (RB from turn 3), JAR always 1; stored
in `underdog` by the turn change. JAR underdog bonus 2 000 SP for a won
battle for a side with a factor above 1 (`jar_underdog_bonus`). Farm brake
`farm_divisor`: battles 1–6 of a pilot in one sector and turn count fully,
7–12 half, from 13 a quarter; only for war and ranking points, never for
the mission pay. Underdog payout, bonus payout and the farm brake on the
points are applied where results are paired and paid (K01/K02); this
module provides the numbers.

"Rated battles" come from the result pairing (K01). Until it exists,
`rated_battles`/`rated_battles_by_side`/`farm_battle_number` count
non-annulled `user_points` results.

## Steelbound supply, hangar and trade (W830)

Also behind `[campaign] steelbound_rules` (orchestra `KONZEPT_KAMPAGNE.md`
§3.3, §3.4, §8; simulation `econ_sim.py`). Code: `src/campaign_core/supply.rs`
(K08, K09), `src/campaign_core/hangar.rs` (K10); tables in
`sql/fork/k08_supply.sql` and `sql/fork/k10_hangar.sql`.

**Tiers and vouchers.** Strong Gen 2 (with Jaralaccs C and NS-R) and Gen 3
(with Jaralaccs Macabre) are bought only with a voucher of the tier and side
(`shop.claim_tier`); the holder chooses the model from the released catalog.
`authorize_purchase` uses the voucher up and sets the pilot's claim of that
tier to 0. ShopList lists a claim model only for a voucher holder.

**Circulation.** Limit per side and tier = rate x active pilots x turn
factor x underdog (rates strong Gen 2 0.25, Gen 3 0.16, RB strong Gen 2
0.40; turn factor strong Gen 2 0.8/1.0/1.1/1.2 in turns 5–8, Gen 3 0.8/1.0
in turns 7–8). In circulation: the tier's VTs in the side's garages, open
vouchers and pending Time of Death returns. A top-up issues
`floor(limit + carry - circulation)` vouchers and keeps the fraction in
`circulation.carry`. Active pilots: pilots with a rated battle on the side,
the larger number of the previous and the running turn.

**Claims.** The turn-change step `supply` credits +1 per active turn, split
by the pilot's rated battles per side, x the side's underdog factor (`claim`,
per round). A new voucher goes to the highest claim of the side and tier
among pilots without an open voucher of that tier (tie: fixed lot). It is
valid until the end of the turn, at least 3/7 of a turn (72 h); after 4/7
(96 h) unused it moves on to the next pilot, never back to an earlier one;
with nobody left it lapses. Open vouchers and returns of an earlier round are
closed when the next round starts.

**Convoys and Time of Death.** The step `supply` also rolls the 2–3 convoy
times of the next turn (>= 12 h apart, not in the last hour), deterministic
from the round's secret (`convoy_seed`, never exported) and the turn. They
stay on the server until they arrive (`arrived_convoys` is the only reader
for anything public; `published_turn_seed` gives the turn's seed after the
turn). VtDel notes a destroyed strong Gen 2 / Gen 3; 24 h later at the full
hour it returns and the side is topped up. A capture before that cancels the
return. All periods scale with the turn length (`turn_minutes`). The service
runs `supply::tick` before the turn change and wakes at the next due time.

**Hangar.** 600 per pilot and side; a VT takes its value from the game's VT
table (`+0xA0`). Game data stays out of the repository: the values come from
`[server_checks] vt = { "<type>" = [value, generation] }` (the table of the
server check, W820). Without the table the hangar is not checked and trades
are refused. Checked for purchases, captures (a VT without place is lost; a
strong Gen 2 / Gen 3 goes back by Time of Death) and trades.

**Trade.** Only VT for VT, value sums at most 30 % apart (on the larger
value), both hangars within 600 afterwards. Offers (`trade_offer`) are made
and accepted at different times (`hangar::offer`, `accept`, `withdraw`,
`open_offers`, 7 days or until the round ends) and checked again at the
acceptance; the game's own `TradeVT` follows the same rule. The launcher
frames for offers come with the launcher package.

## Note for upstream: unlimited VT stock

`vt_add` updated the stock with `vtstock = GREATEST(vtstock - $3, 0)`. For an
unlimited VT (`vtstock IS NULL`) PostgreSQL's `GREATEST` ignores the NULL
and returns 0, so after the first purchase the VT disappears from every
shop (`COALESCE(vtstock, 1) > 0`) until the turn restock. MySQL returns
NULL there, which is probably why it worked before the port. The fix is
`vtstock = vtstock - LEAST(vtstock, $3)` (NULL stays NULL, otherwise the
same as before). Candidate for a small pull request.

## Trades

The game trades in a chat room of the Neutral Zone. The two players agree over
their peer-to-peer link. Then the side with the lower player index sends
TradeToken (`0x104A`) with the partner's **pilot name** and passes the token
to the partner over the same link (a token of 0 means "no token yet" to the
game). Both sides send TradeUserInfo (`0x104B`: partner name, token, their
pilot data after the trade) and TradeVT (`0x1045`: token, partner name, VTs
received, VTs given).

Upstream paired the two commands of a trade with a barrier only. Any client
could claim any VT by type and serial (the partner did not have to own or give
it), a client could pair a trade with itself over two connections, and the
first token was 0. The fork keeps the protocol and adds the checks:

- A token is bound to the identity that asked for it and to the named partner
  pilot. The pilot name comes from the stored pilot data (offset 0x28, compared
  without case and trailing padding), not from `xname`, which holds the
  gamertag. Tokens expire after 180 s, are used once per command, are never 0;
  one open token per identity, at most 4096 at once.
- Exactly the issuer and the named partner meet: two different identities with
  a faction that name each other. The first side waits up to 10 s.
- TradeVT: both sides must report the same swap (what one gives, the other
  receives), no VT twice, at most 16 per side, and the giver must own every VT
  it gives (not sortied). The second side applies both directions in one
  transaction; any failure rolls everything back and both sides get an error
  ("Trade failed." in the game).
- TradeUserInfo: paired the same way; both pilot records are written in one
  transaction.

### Refused trades (W935)

The game's answer handling (LoC `FUN_0005B920`, RE in the Steelbound repo,
`docs/loc/LOC_CAMPAIGN.md` "Abgelehnter Handel (W935)"): TradeToken status
!= 0 is a clean failure (both players see "Trade failed.", the partner gets
token 0 over the peer link). TradeUserInfo: 0 booked, 4 = wait the `delay`
and confirm with `0x304B`; TradeVT: 0 booked, 4 treated as booked; **any other
status of these write commands ends the campaign connection** ("The Campaign
mode cannot be played at this point."), like `Reject` did. The game's own
failure path behind them (TradeUserInfo: the pilot is not taken over, "Trade
failed."; TradeVT: VT part failed, the VT list is fetched again) is reached
only by the Steelbound client, which maps status 1 there.

The server therefore answers a refusal by **content** with status 1
(`TRADE_REFUSED`) on both sides and keeps the connection:

| Reason | Command | Answer |
|---|---|---|
| `item_other_side`, `item_side_change`, `item_not_owned` | TradeUserInfo | status 1, nothing stored, audit `item_trade_refused` |
| `vt_not_owned`, `vt_for_vt_only`, `values_apart`, `hangar_full`, `value_unknown` | TradeUserInfo (VT part seen in the records, W941) or TradeVT | status 1, nothing stored: neither the pilot part nor a VT moves |
| `vt_announce_missing`, `vt_announce_mismatch` (W935 Nachtrag 4) | TradeUserInfo | status 1, nothing stored: a side sent no announcement of the VT part (a game without the Steelbound client), the two announcements differ, or both announced none while a traded record received a VT |
| `vt_part_mismatch`, `vt_after_pilot_part` (W941) | TradeVT | status 1: the VT lists do not contain the VTs seen in the traded records, or a VT part follows a pilot part already booked on its own |
| `partner_gone`, `partner_timeout` (10 s) | both | status 1 to the waiting side (only while nothing was booked, W941) |
| `partner_refused` (W941) | both | status 1 to the side whose partner broke the protocol (that partner gets `Reject`) |
| `trade_ended` (W935 Nachtrag 5) | both | status 1: a command of a party on a token whose trade ended without a booking (a refused or timed-out command of a party, or the issuer asked for a new token since) |
| `unknown_token`, `token_used`, `not_a_party`, `same_identity`, `no_faction`, `partner_mismatch`, `swap_mismatch`, `duplicate_vt`, `too_many_vts`, `no_pilot`, `database` | both | `Reject` of the side that caused it (W941: the side without a faction, the sender of a broken list, otherwise the side arriving with data contradicting the waiting side's), session ends; a database error rejects both (an honest client never sends these; the database error is the server's) |

Status 1 is not 0 and not 4 (the game's delay); the TradeVT answer of a
refusal carries an empty VT list. The gateway audits the command as
`refused:<reason>` (W941; the reason stays in the server, the wire carries
the status only). Older clients still end the session on status 1 (no change
for them; the campaign server only admits the current client).

**Whole or nothing, the same result on both sides (W941, review of W935).**

- *The same result.* The side arriving second books in a task of its own
  (a connection dropped meanwhile cannot stop it between the commit and the
  report to the waiting side). The waiting side gives up at the end of its
  wait only while its entry is still pending, under the lock where the
  partner takes it; otherwise it waits for the partner's booking and reports
  its result. Before, a partner arriving just before the end of the wait
  booked (status 0) while the waiting side answered status 1 and later lost
  what it received with its next save.
- *Whole or nothing.* The game books in two commands (TradeUserInfo: both
  pilot records with items and supply points; TradeVT: the VTs), but its
  pilot record already carries the VT part: the VT list at `Pilot+0x3C`
  (60 slots of 8 bytes, flag 1, type, serial u32 LE; filled from the VT list,
  `FUN_000E5840`) is changed by the trade objects of kind 1 like the items
  (`FUN_00109610` clears given VTs, `FUN_00109680` puts each received VT
  into the first free slot). At TradeUserInfo the server takes as received
  every VT that occurs in a side's traded record more often than in its
  garage, duplicates included (W935 Nachtrag 3, N1: the stored record is not
  consulted any more - a VT carrying the id of one there, e.g. one handed
  over by market or hangar since the last save, hid the VT part). The honest
  receiver's game puts a received VT there; a VT the game lists but the
  garage no longer holds counts as received too, which can only refuse. With a VT part the VT rules are checked
  at once (Steelbound rules: VT for VT, values, hangars, ownership; without
  them ownership) and a refusal refuses the whole trade before anything is
  stored; otherwise the pilot part is **held** with the token and booked in
  TradeVT's transaction together with the VTs. If TradeVT is refused or does
  not come (the partner stays away), nothing is stored. Without a VT part the
  pilot part is booked at once only when both sides announced no VT part.
- *Announced VT part (W935 Nachtrag 4).* A VT part can stay unseen in the
  records: the giving side also gives a VT and "receives" one with the same
  id while the other side hides the VT it receives (the giving side's list
  is unchanged), or a receiver's VT list has no free slot. The Steelbound
  client therefore appends an announcement to TradeUserInfo, behind the
  pilot data (`rx::TRADE_ANNOUNCE_MAGIC`: `SBVA`, version 1, flags; bit 0 =
  VTs are among the trade objects of either side, exactly the condition on
  which the game sends TradeVT). It travels in the frame that carries the
  token, so it is bound to this trade and sent once; anything else behind
  the pilot data is a broken frame. Both games list the same trade objects
  (the offers are exchanged before TradeUserInfo), so honest clients announce
  the same, and a cheater cannot suppress his victim's announcement:
  - no announcement on a side, or two different ones: refused whole
    (`vt_announce_missing` / `vt_announce_mismatch`, status 1 on both
    sides, nothing stored);
  - both announce a VT part: the pilot part is held (checked at once when
    the VT part is seen in the records) and booked with TradeVT, whole or
    not at all; a VT part not seen in the records is decided by TradeVT
    alone (VT rules, ownership, garage space);
  - both announce none: refused when a traded record received a VT
    (`vt_announce_mismatch`; a stale VT list of an honest game lands here
    too, the safe side), otherwise booked at once - no waiting time.

  A TradeVT moving VTs after a pilot part booked on its own is refused
  (`vt_after_pilot_part`). A swap that moves one VT id both ways is refused
  (ids are unique, an honest swap never does; moved one after the other it
  would return to its owner). (W935 Nachtrag 3 held such pilot parts 5 s
  for a TradeVT instead and refused items given with a full VT list; both
  are replaced by the announcement.)
- *The announcement is required in every campaign mode (W935 Nachtrag 4,
  K-NEU1 of review W944).* The server refuses a TradeUserInfo without it
  (`vt_announce_missing`) whether the Steelbound campaign rules are on or
  off, so a game without the Steelbound client (0.10.0 or later) cannot
  trade on a campaign server of this fork at all, also not under upstream
  rules. Online play requires that client version anyway.
- *A held part belongs to its two players (W935 Nachtrag 5, M-NEU1 of
  review W944).* Pilot names are not unique (a second account can carry the
  victim's), so the token is bound to the two **identities** that met at
  TradeUserInfo; from then on any other identity is `not_a_party` (rejected,
  only its own session ends; the trade of the two is untouched). A command
  of a party that ends without a booking (refused, timed out, lists that
  disagree, the token expired) **ends the token's trade**: a held pilot part
  is dropped, and every further command of a party on that token is
  answered in-band with `trade_ended`; nothing of that trade can be booked
  any more. Without this a cheater let the victim's TradeVT run into the
  timeout ("Trade failed.") and booked the still-held part afterwards with
  his second account on the same token. A new token of the issuer ends his
  previous one the same way instead of dropping it (S-NEU1): the honest
  partner's TradeVT on it gets status 1 and stays in the session (before:
  `unknown_token`, `Reject`). At most one ended token per identity is kept
  until its TTL.
- *The client.* The game takes the pilot part over after TradeUserInfo
  status 0. The Steelbound client keeps a copy of the pilot from before and
  writes it back when TradeVT is then refused (status 1), so the game's
  pilot matches the server's stored one again.
- *Disagreements and late commands (W935 Nachtrag 3).* Two TradeVT lists
  that disagree (`swap_mismatch`) are answered in-band on both sides (N3):
  the side sending first can lie as well as the second, so neither is
  blamed. A list broken on its own (a VT twice, too many) still rejects its
  sender. A party's command on an expired token with nothing booked on it
  is answered in-band (`token_expired`, K2); a token already swept away
  cannot be told from a forged one and still rejects.
- *Test timing.* `SBCAMPAIGN_TEST_TRADE_WAIT_MS` (wait of the first side),
  `SBCAMPAIGN_TEST_TRADE_APPLY_DELAY_MS` (delay before the booking) force
  the races on a test instance (`SBCAMPAIGN_TEST_TRADE_DEFER_MS` of W935
  Nachtrag 3 went with the 5 s hold in Nachtrag 4). W935 Nachtrag 2: they exist only in a **test
  build** (Cargo feature `test-hooks`, `cargo build --release
  --no-default-features --features test-hooks`); a release build neither
  reads them nor contains their names. A test build logs "TEST BUILD" at
  start and a warning when they are set. There are no other test switches
  in the server (`SBCAMPAIGN_TEST_*_DATABASE_URL` are read by `cargo test`
  only).

Tests: `command::trade_tests` (token, names, pairing, swap check, rendezvous;
W941: `w941_violation_rejects_only_its_author`, `w941_pilot_vt_list`,
`w941_pilot_gives_items_or_sp`) and `campaign_core::trade_tests`
(`db_trade_swaps_owned_vts_and_refuses_theft`: a real swap, a refused theft
with an accomplice, a refused one-sided claim, a token used twice, a trade
with oneself; W941: `db_w941_timeout_race_reports_the_booking`,
`db_w941_partner_violation_rejects_only_the_partner`,
`db_w941_trade_whole_or_nothing`; W935 Nachtrag 3:
`w935_n1_vt_part_not_hidden_by_stored_serial`,
`w935_k2_expired_token_in_band_when_nothing_booked`,
`w935_swap_same_vt_both_ways_refused`, `db_w935_n1_vt_part_cannot_hide`,
`db_w935_n3_swap_mismatch_both_stay`; W935 Nachtrag 5:
`w935_n5_token_bound_to_the_parties`, `w935_n5_bind_and_end`,
`db_w944_held_part_rebooked_by_alt` (the reviewer's attack),
`db_w935_n5_held_part_bound_and_ended`). Verified with two game clients
against a local instance: a Vitzh traded for a Decider ("Trade successful."),
both VTs moved with their faction, two audit rows each for TradeUserInfo and
TradeVT.

## VT list bound: 60 per pilot and side (W935 Nachtrag 2)

The game keeps a pilot's VTs in 60 slots of its pilot record (`+0x3C`, 8 bytes
each, the item counters follow at `+0x21C`) and writes the server's VT list
into them without a bound (`FUN_000E5840`); the answer parsers unpack every
VT list into buffers for 60 entries. A 61st VT from the server would overwrite
game memory. So the server never lets a garage side grow over
`hangar::VT_SLOTS` (60), with or without the campaign rules, and counts
sortied VTs too (they come back):

| Way into a garage | Over 60 |
|---|---|
| VtAdd (rules: `economy::authorize_purchase`, refusal `Slots`, audit `garage_full`; upstream: whole purchase) | status 2 (`VT_ADD_REFUSED`), the game restores its pilot; ShopList offers only what fits |
| VtCapture (rules: `hangar::capture`; upstream too) | the VT without a slot is not captured (rules: lost like one without hangar place) |
| AwardClaim with a VT | status 1 like an invalid claim, the award stays open for a claim after a slot is free |
| TradeUserInfo/TradeVT (`hangar::swap_slots`, rules via `swap_check`) | in-band refusal `garage_full` (status 1, nothing stored); a side over 60 from before may still trade as long as its list does not grow |
| Trade market, hangar offers | one against one on one side: the count does not change |
| Carry-over | empty garages, at most 1 prize + `MAX_GEN1` + `MAX_GEN2` (compile-time check); the choice (open until the end of turn 1, also after purchases) checks the 60 per side too (W935 Nachtrag 3, K1: `ChooseError::Hangar`, the automatic choice drops picks until they fit) |

`VtOwned` lists 60 at most (ordered by type and serial) and logs a garage over
the bound. Every check runs under the pilot's lock (`hangar::lock_pilot`);
the server checks' purchase holds it already and calls the upstream purchase
as `vt_add_lock_held`. Tests: `campaign_core::vt_slots_tests` (rules: purchase,
shop offer, capture, trade; upstream: VtOwned, VtAdd also under a held lock,
VtCapture, AwardClaim). The Steelbound client cuts any longer list to the
game's slots as well (`harness/src/loc_trade.c`).

## Internal Elo and bot plans

Steelbound campaign concept §2.1 and §12 (packages K15, K16, K18, K19). A
campaign battle has at least 3 players per side; free places are bots. The
server picks once per battle which VTs the bots fly (coarse balance) and how
strong they play (fine balance), from an internal Elo of the players.

- **Bot strength table** (`bot_strength.rs`, K18): strength 0..300 -> Elo,
  measured by the Steelbound bot lab (W738, 128 mirrored bot runs, monotone
  curve; recruit 1000, veteran 1379, ace 1465, godlike 1475), linear between
  the points. Versioned data `data/bot_strength_table.toml`, written by
  `w738_lab.py elo --table` in the Steelbound repository and measured again
  whenever the bot AI changes. Loaded once at start (`[bots] strength_table`
  = path, otherwise the copy built into the binary); a broken table stops the
  start. The table also carries the VT factor `c` of the expectation and the
  limit of the VT difference per member (`vt_factor`, `vt_diff_cap`; W840:
  c = 3.5 from the bot lab W828, limit +-50 value points, measured up to 48).
  W852: with a `[vt_combat]` section the VT part of the expectation is the
  combat value per VT type instead (see "Combat values and the efficient bot
  VT choice (W852)"); `vt_factor`/`vt_diff_cap` then do not count.
  W978: `min_strength_vs_humans` (100; missing = 0, a multiple of 10 up to
  300) is the lowest strength of bots whose opposing side has players.
- **Internal Elo** (`rating.rs`, K15): `core.rating` (player_id, rating,
  games, provisional_left, updated_at = time of the newest rated battle) and
  `core.rating_event` (battle id + time, plan id, side, before, after,
  expectation, result, K) in the core: one career over all campaigns, it
  survives a season reset. Team strength = mean of players and bots (bots are
  fixed anchors from the table); K 40 for the first 10 battles, then 20; start
  at the veteran; after 8 weeks without a battle 5 battles are provisional
  again. Input: one `RatedBattle` per paired battle (the "rated battles" of
  the result pairing, K01), applied in time order and once each
  (`apply_rated_battles`, advisory lock, unique battle per player). **Never
  public**: the public export does not read the tables (guard test on
  `public.rs` and an export test with a distinctive rating).
- **Bot plan** (`bot_plan.rs`, K16): `bot_plan(campaign, core, table, host,
  request)` (or `SbCampaignCore::bot_plan`) takes the lobby (players per side
  with their VT, free places per side, turn), checks it (two different sides,
  3..5 members each, at least one player, each player once, known VTs, turn =
  campaign turn), picks the bot VTs and the bot strength per side together
  (W852, see below; candidates: own catalog of the side, released by the turn
  in `shop`, no round prizes, no Jaralaccs; strength §12.2: grid of 10, win
  chances within the table's `plan_tolerance_pp` (0.5, W841) of 50 % count as
  equal, beyond it the excess counts to 0.1 points; then bots closest to the
  players' mean Elo; weight = share of the type in the side's sorties of the
  last 7 days of this turn in `battle_vt`, Gen 1 at least 5 %, others at
  least 1 %, a tie-break between lineups of the same cost). The plan is a pure function of input and plan id; `battle_plan`
  stores input, plan, predicted win chance of side 0, "at the limit" (a bot
  side at 0 or 300, or held at the table's `min_strength_vs_humans`
  against players while the plan misses 50 % beyond the plan tolerance, W978) and the table version; `recompute_stored_plan` checks a
  stored plan. The transport (`bot_plan_req/resp`) is the extension channel
  (K04).
- **Calibration report** (`calibration.rs`, K19): `sbcampaign <config>
  --calibration-report` writes `calibration-<week>.md` into `[bots]
  report_dir` (default `/var/lib/steelcore/status`, mode 0640): predicted
  against real win rate of side 0 in bands of 5 %, win rate of the players per
  Elo fifth, share of plans at the limit; for the last week (Monday 06:00 UTC
  to Monday) and since the start. Unit `steelcore-calibration` + weekly timer.
- **Core and campaign**: no foreign key between the schemas (rating events
  name battles and plans by value).

Tests: `campaign_core::rating_tests` (the examples of §12.1: +-10 / +-20 at
50 %, 1450 against 1350 = 64 %, +7 / -13; bot anchors; provisional phase and
the return after 8 weeks; refused battles; applied once and in time order in
the database; no cross-schema keys; Elo not in the export) and
`campaign_core::bot_plan_tests` (the strength table; the six lobbies of the
§12.2 table; the seven lobbies of the §2.1 table; catalog rules; the weights
of §12.3; determinism from the plan id; refused requests; storage and
recomputation; calibration summary and report file).

## Combat values and the efficient bot VT choice (W852)

User decisions 12.12.2026 (Steelbound campaign concept §2.1, §3.3, §12.3).

**W865: measured start values and the VT tolerance.** The bot lab W853
measured every bot type (Conquest, bots veteran against veteran, Vitzh = 0)
with a large error (+-290 to +-690, median +-460, 4 to 8 runs per type). The
table takes value and error (`measured = [[type, value, sd], ...]`) and
shrinks each value to the mean of its generation (`vt_combat::shrink`,
normal prior: mean = class value, variance = `prior_tau`^2 + `<class>_sd`^2;
start = mu + w (x - mu), w = P / (P + sd^2), uncertainty sqrt(P sd^2 /
(P + sd^2))). `prior_tau` = 420 is the moment estimate of the spread of the
types around their generation (variance of the deviations 3.8e5 minus the
mean sd^2 2.1e5); the class values are W853's generation means (Gen 1 +11 +-
131, Gen 2 -165 +- 120, Gen 3 +76 +- 275): W853 found no grouping that
explains the data better than none, and the generation is the level the
server knows. Examples: Maelstrom 1 512 +- 566 -> 461, Prominence M2 783 +-
455 -> 290, Quasar 718 +- 492 -> 403, Colt 456 +- 316 -> 305. `cap` = 600
bounds every start and tracked value: 4 to 8 runs per type resolve about
15 : 1 (some 470 Elo), larger raw values are the calibration's
extrapolation, and more than 600 per member could not be balanced by the
bot strength (curve 0..475); after the shrinkage it only cuts Sheepdog
(-635 -> -600). Unmeasured types (Jaralaccs, round prizes; bots never fly
them) keep the class value with the prior uncertainty. Tracking moves each
type by `rate` x sd / `rate_sd_ref` (8 x sd / 300, at most `RATE_MAX`): an
uncertain type follows faster (Behemoth 9.9, Colt 6.8, an unmeasured Gen 3
13.4), the reference Vitzh (sd 0) never moves. Tables without `prior_tau`
(the W852 format) keep one rate for all and cap 2000.

The VT choice has a second, wider tolerance (`vt_tolerance_pp` = 2, user
wish "rather cheap, efficient models"): the order is (distance beyond the VT
tolerance, Gen 3, distance beyond the plan tolerance, value sum, weights,
nearness, draw), so a lineup with fewer Gen 3 that comes within 48..52 % is
taken before one with more Gen 3 that hits 49.5..50.5 %. Example of W852:
three players at 1 550 got a Quasar because two Prominence M2 stayed at
48.7 / 51.2 %; with the tolerance the W852 values give two Prominence M2 at
51.2 %, the W853 values two Decider Volcanic and a Prominence M1 at 50.2 %.

- **Combat value per VT type** (`vt_combat.rs`): an Elo-like number per VT
  type, Gen 1 = 0. The VT value `+0xA0` is a price (Conquest points, hangar
  place), not a strength: the bot lab (W828) measured a weak Gen 2 lineup
  (Blade, Prominence M1, Scare Face II, Yellow Jacket) 367 Elo **below** a
  Gen 1 lineup. Start values per class (`[vt_combat]` in the strength table,
  version `w828-vorlaeufig-2026-12-12`, until W853 measures them): the W828
  lineups were 4 VTs of the class + 1 Vitzh, one member moves the team mean
  by a fifth, so a VT is worth 5/4 of its lineup: weak Gen 2 -458.75, strong
  Gen 2 +192.5, Gen 3 +213.75 (classes as `sql/fork/k06_economy.sql`;
  unmeasured: Jaralaccs N 0, claim Jaralaccs as strong Gen 2, round prizes as
  Gen 3; single types can be set with `types = [[type, value]]`).
- **Expectation** (§12.1): D = team 0 - team 1 + (combat sum 0 - combat sum
  1) / team size, over every member with a known VT (players from
  `battle_vt`, bots from the plan); it replaces `c` x value
  (`rating::vt_part`). Without `[vt_combat]` the rule of W840 holds.
- **Tracking** like Elo, in the Elo transaction under the same lock and
  order (`rating::apply_rated_battle`), but (security review 13.12.2026, M1)
  **only from paired battles with humans on both sides**
  (`RatedBattle::tracks_combat_values`: `human_paired` from
  `battle::rated_battle`, no bot party, humans on both sides). A bot battle
  rests on the host's report alone; the values are global, so a single host
  farming bot wins would otherwise move every player's bot plan. Bot battles
  (under or over the cap) and unpaired results never move them; the players'
  Elo, claims and war points of bot battles stay as decided (user
  12.12.2026). Side i moves by `rate` (8) x (result - expectation); each VT
  type of the side gets its share (members of the type / members of the
  side, members without a known VT count); a tracked value stays within
  `max_drift` (400) of its start value. Pure function `vt_combat::track`,
  deterministic.
- **Bound per turn** (M1, second barrier against two humans who arrange
  their results): within one turn (Monday 06:00 UTC to Monday 06:00 UTC,
  `vt_combat::turn_window`; the core does not know a campaign's short test
  turns) a type ends at most `turn_drift` (10) away from its value before the
  turn's first tracked battle (`vt_combat::bound_turn`; the base is read from
  `core.vt_rating_event` in the order the battles were applied,
  `load_turn_base`). A value already outside the band (a late battle of an
  earlier turn) only moves back towards it. Why 10: one battle moves a type
  at most by its rate (8 at the reference uncertainty, about 13 for the most
  uncertain types), 10 Elo of a type move the win chance of a side made of it
  by at most 1.4 percentage points, and the full `max_drift` of 400 takes at
  least 40 turns, in plain sight of `core.vt_rating_event`. Table key
  `turn_drift` in `[vt_combat]` (0..1000, default 10). `core.vt_rating`
  (seed_version, vt_type, rating, games, updated_at) holds the values per
  start value version (a new version starts from its start values, the old
  rows stay as history), `core.vt_rating_event` one row per type and battle.
  **Never public** (not in the export; guard test).
- **Bot plan** (`bot_plan::choose`): every pair of lineups (multisets of the
  candidates, grouped by Gen-3 count, value sum and combat sum) is tried; a
  pair **reaches the strength** when some strength pair of the grid brings
  the win chance within the plan tolerance (found by a binary search over the
  sorted team differences). Order: distance beyond the tolerance, fewest
  Gen 3 (a Gen 3 only when nothing else reaches it), smallest **value sum of
  the bot VTs** (a cheap bot gives the enemy fewer points and costs its side
  less when it falls), the side's weights (§12.3), bots nearest the players'
  Elo, a draw from the plan id. A weak Gen 2 is weaker and dearer than a
  Gen 1, so it never comes as a reinforcement; it only comes where a side must
  be weaker than its strengths alone allow (players in weak Gen 2 on the other
  side). The cap "no bot above the strongest player VT" is gone. The combat
  values in use are part of the stored input (`vt_combat` in
  `battle_plan.input`), so a plan is recomputed exactly.
- **Faction per side**: the plan names each side's faction (side 0 the
  host's, side 1 its opponent, as paired in the request and checked by the
  gateway); frame version 2 carries it (`bot_plan_resp`), the gateway refuses
  a core answer whose factions differ from the request. A version 1 request
  (the layout of W824, clients before W863) is refused since W937.
- **Claims** (§3.3): `supply::credit_claims` counts the battles of
  `battle_counted_pilot` (`economy::claim_battles_by_pilot`): scored battles
  plus battles against a bot party up to the cap (6 per host and turn, at
  least `bot_min_battle_secs`, one open plan per host). A turn with only bot
  battles is an active turn. Active pilots of the circulation limit and the
  underdog activity still read the scored battles.

Tests: `campaign_core::w852_tests` (classes = shop migration; start values
give back the W828 lineup values; the `[vt_combat]` checks; expectation with
combat values; tracking: zero sum, damped, bounded, deterministic over 300
battles; tracking in the Elo transaction once per battle and per version;
brute force: in 29 lobbies the plan is the cheapest pair that reaches the
strength, with combat values and with `c`; Gen 3 only when needed (3 x 1 660:
three Prominence M2, 3 x 1 680: two Quasar); weak Gen 2 never a
reinforcement (turns 4..8, three sides); the faction of each side in the
plan and on the wire; stored combat values recompute the plan; claims count
6 of 7 bot battles of a host), frame version 2 in
`gateway_steelbound/ext_tests.rs` and `campaign_core/ext_tests.rs`.

## Integration of the campaign rules (W829)

One switch, `[campaign] steelbound_rules`, turns on the rules of W821 and the
parts of W820/W823 that change a season; `[server_checks]` stays the switch of
the pairing and of the checks (`off` / `observe` / `enforce`). Complete
example: `deploy/config/steelbound-rules.toml.example`.

- **Purchase (VtAdd).** `checks::add_vts`: the server check
  (`check_purchase_in`) asks the campaign rules without booking
  (`economy::preview_purchase`), audits every refused VT (`purchase_refused`,
  `not_released` / `limit` / `round_prize` / `no_stock` / `not_in_catalog`)
  and prices the rest at the Capcom price; then `economy::buy` decides again
  and books in the transaction of the garage rows. A VT the rules refuse is
  never handed out (status 2, shorter list), in every mode. `enforce` also
  refuses a purchase the supply point account cannot cover: status 2 with an
  empty list, never an error (an error signs the player out, W821 RE §9.2).
- **Rated battles.** Purchase limits, underdog activity and the farm brake
  number count the scored battles of the pairing (`battle_scored_pilot`),
  on the side the pilot played.
- **Elo.** The settlement marks a scored battle `elo = 'due'`
  (`sql/fork/w829_battle_elo.sql`); the settle loop then applies it on the
  core pool (`battle::rate_due`): two sides with players in the order HSD,
  PRF, RB, a JAR pilot on the side he fought for (without a known side left
  out), `fought_at` = the battle's first report, no bots and no plan id (the
  results do not carry the bot plan yet). Once per battle; a battle with not
  exactly two sides is `skipped` with an audit row `elo_skipped`.
- **Bot plan.** `bot_plan::load_catalog` takes the release by turn of the
  rules (`economy::release_turn`; round prizes never), otherwise `shop.turn`.
- **Turn change and settlement.** A battle is settled 130 s after its first
  report (window 120 s + grace 10 s). The service settles the due battles
  and runs the turn change `takt::CHANGE_DELAY_SECS` (130 s) after the end of
  the turn, so the underdog step, the war step and the round-end hooks see every
  battle that began in the turn. Reports that come later with the old turn
  (`limits.turn_grace`) still count for the war tide and the Elo, not for the
  underdog factor of the next turn.
- **shop_drop.** The fix of the argument (W820 K03) belongs to the rules: the
  running season keeps the upstream argument.
- **VT values** for the pay bound are game data: `tools/server_checks_vt.py`
  prints the `[server_checks] vt` line from the VT table of the Steelbound
  documentation.

Tests: `campaign_core::integration_tests` (paired battle -> war points and
Elo, and none with the rules off; purchases refused with status 2 and audited;
the bot plan's catalog by turn; VtAdd upstream with everything off; the
examples parse; one round in time lapse with purchases, pairing, Elo and the
turn change).

## Steelbound awards and carry-over (W832)

Only with `[campaign] steelbound_rules`; with the switch off the upstream
service (`give_turn_award`, `give_round_award`, ranking points on arrival)
runs unchanged. Schema: `sql/fork/w832_awards.sql`.

- **Turn awards (K11, #206).** Takt hook `turn_awards` ->
  `awards::turn_awards`: only scored battles (`battle_scored_pilot`, stats
  as booked after the farm brake). Categories accuracy (50+ shots), kill
  points (> 0), win rate (3+ scored battles, at least one win; the server's
  result, not the game's stat), base captures (> 0). Places: best 25 % of
  the rated pilots of the turn, at least 3, at most 10; ties share a place.
  Written to `awards` like upstream (AwardClaim offers turn points in turns
  1-5, from turn 6 a VT of the side) and kept in `award_place`.
- **Round rank and carry-over (K12).** Takt hook `carryover` ->
  `carryover::round_end`: rank per side (active turns + placement points
  4/3/2/1, at least 3 active turns; ties by kill points), round prizes
  straight into the hangar (place 1, top 10 %, top 30 %), the garage is
  emptied and its Gen 1/Gen 2 become candidates (`carryover_vt`); ranked
  pilots get 10 % of their supply points (max 20 000) and +5 000 on the
  winner side as credits (`sp_credit`). The upstream round awards are off
  under the rules (the prize is the carry-over). Until the end of turn 1 of
  the new round the pilot chooses up to 3 Gen 1 and, with a rank, 1 Gen 2
  (`carryover::offer`, `carryover::choose`; account API `GET carryover`,
  `POST carryover`, transport via the gateway later); then the step
  `carryover_auto` takes the best values (`carryover::auto_decide`).
- **Farm brake (K13).** With the rules and `[server_checks] paired_results`
  the gateway records `AddUserPoint` without booking it; the settlement of a
  scored battle books the leaderboard row and the war points with the brake
  (battles 1-6 full, 7-12 half, 13+ a quarter per pilot, sector and turn;
  kills, kill points, base captures, captures). `gateway_result.applied_points`
  holds what was booked, the annulment takes exactly that back.
- **JAR underdog bonus (K13).** 2 000 supply points for a JAR pilot who won
  a scored battle for a side with an underdog factor above 1, written once
  per result to `sp_credit`. The ledger is not delivered to the game yet
  (`delivered_at` stays NULL): see the W832 report for the open question.

Tests: `campaign_core::w832_tests` (categories with small numbers and ties,
round prizes, carry-over limits and automatic choice, farm brake on battles
6/7/12/13, JAR only on a win, awards only from scored battles, one round in
time lapse with the server's hooks).

## Admin page (W923)

A web page for the operator (`src/admin_http/`, `[admin]`): campaign overview,
pilot list with search, pilot detail with garage, vouchers, supply point
account, last sorties and audit rows, and the campaign's **bot fill** switch.
Operation: `deploy/README.md` "Admin page".

- **Boundary:** trait `core_api::admin::AdminStore`, implemented in
  `campaign_core::admin_view`; the HTTP module has no SQL (rule test). Core
  tables (display names, Elo, identity suspension) are read with the core
  pool.
- **Listener:** only with `[admin]`; `listen` must be a loopback address and
  `token_file` must exist with mode 0640/0600/0440/0400 and one token of
  32..256 printable characters, otherwise the service does not start. The
  server keeps only the SHA-256 of the token.
- **Sessions:** sign-in once with the token (constant-time compare of
  digests; failed attempts share one bucket: 5, then one per 12 s, then 429
  without looking at the token), then a random 256-bit session id in an
  `HttpOnly; SameSite=Strict; Path=/` cookie (`Secure` and `__Host-` unless
  `secure_cookie = false`); the server keeps only its digest. Idle 30 min
  (`idle_minutes`), at most 12 h, at most 8 sessions, all gone on restart.
- **Requests:** every path except `/login` and `/style.css` needs a session
  (GET/HEAD 303 to `/login`, others 401, unknown paths alike, so nothing can
  be probed). `POST /bot-fill` and `POST /logout` need the session's CSRF
  token; a POST the browser marks as from another site is refused
  (`Sec-Fetch-Site` other than `same-origin`/`none`; without that header
  `Origin: null`, W959 Nachtrag 2). Bodies up to 4 KiB; forms are parsed strictly (a field
  twice or a malformed escape refuses the form).
- **Answers:** server-rendered HTML without script; CSP `default-src 'none';
  style-src 'self'; img-src 'none'; form-action 'self'; frame-ancestors 'none';
  base-uri 'none'`, `X-Frame-Options: DENY`, `Cache-Control: no-store`,
  `Referrer-Policy: same-origin`, `X-Content-Type-Options: nosniff`,
  `Cross-Origin-Opener-Policy`/`-Resource-Policy: same-origin`. Every value
  from the database is HTML-escaped (control characters become U+FFFD,
  invisible format characters such as direction overrides and zero-width
  characters are shown as `[U+XXXX]`, Nachtrag 1, so one name cannot pass
  for another). Never shown: tickets, keys, tokens, IP addresses.
- **Connections (Nachtrag 1, review W926):** own accept loop
  (`admin_http::serve`, HTTP/1.1): at most 16 connections at once (more are
  closed right after the accept), request headers within 10 s (hyper timer,
  also between requests of a kept-alive connection), 120 s per connection at
  most, all closed on shutdown. Refused sign-ins and refused connections are
  logged at most once a minute with a count (`LogGate`). The units set
  `LimitNOFILE=4096`.
- **Bot fill:** `campaign_option.bot_fill` (`sql/fork/w923_admin.sql`, one
  row, default on = the behaviour before W923). The switch asks for a
  confirmation, then writes the option and one audit row in one transaction
  (`audit_log`: source `admin-page`, action `admin_bot_fill`, outcome `ok` or
  `unchanged`, detail `<admin session n (sign-in time)>: bot fill old -> new`).
  It applies to the next plan request (`bot_plan_linked` reads it first);
  plans already made keep counting. The option lives in the campaign part: a
  season reset (or a campaign restart with a new database) starts with bot
  fill on.
- **Client (Steelbound 0.10.0):** error 6 empties the host's bot list, stops
  the lobby fill to 3 against 3 and reports no bot result; after a "no bots"
  answer a later fallback reason (timeout, channel, rate limit) also sets no
  bots until the next plan arrives. Error 6 counts only with the id and
  version of the request.

Tests: `admin_http::tests` (loopback only, token file rules and start,
401/303 on every path, wrong token and the bucket, CSRF missing/wrong/of
another session/cross-site, confirmation, escaping of a hostile gamertag,
session limit, body limit; Nachtrag 1: connection limit, header and
connection timeout, cancel, log gate, sign-in flood, invisible characters),
`campaign_core::w923_tests` (migration twice,
switch with audit rows and its effect on `bot_plan`, pilot search and detail
with inventory), `ext_tests::db_w923_bot_fill_off_answers_no_bots` (error 6
through the gateway, nothing stored, audit `no_bots`, a plan made before the
switch still counts), `reset_tests::db_core_survives_season_reset` (Nachtrag 1:
bot fill off, season reset, on again).

## Bot plan limits (W977b)

The host asks for a bot plan after every lobby change that held for 1 s
(joins, leaves, side, map; since W977b no VT change: the lobby shape has no
VT) and, when the lobby has no final answer yet, once more as soon as the
game is on its start path (after BEGIN) with the start flag. Limits per
identity: `identity_plan_rate` 1/s, `identity_plan_burst` 10; start quota
`identity_plan_start_rate` 1/min, `identity_plan_start_burst` 3 (a start
request is one only with a token of the start quota; without one it is
a lobby request: plan limit, new-plan limit, no priority). The Steelbound client
mirrors the plan limit below it (8 at once, then one per 1.1 s; after
`rate_limited` 1.1 s, doubled up to 32 s, so an older server with 1/30 s is
not asked every second). **Deploy order:** server first. A server before
W977b refuses the start flag as malformed (the host then starts with its
fallback, unrated, as before W977b).

**Measured cost** (`cargo test --release --no-default-features
w977b_compute_plan_cost -- --ignored --nocapture`, desktop CPU, full shop
catalog of a late turn, combat values of the built-in table): host + 4 bots
against 5 bots about 100 ms per plan, 1 + 4 against 1 + 4 about 30 ms,
1 + 2 against 3 bots about 1 ms. On a single slower core assume two to three
times that.

**New plans per identity:** `identity_new_plan_rate` 1 per 6 s,
`identity_new_plan_burst` 5. A new plan costs up to ~100 ms (desktop) or
~200-300 ms (one small server core); 1 per 6 s keeps one identity at about
2-5 % of a core, the burst of 5 covers a lobby that changes quickly (joins,
a side switch, a map change). The same lobby shape again (a lookup) and the
start request (start quota) need no token.

**Deploy:** check the production TOML for explicitly set `identity_plan_*`
(an old `identity_plan_rate = 0.0333` / `identity_plan_burst = 3` there
overrides the new defaults); the new keys `identity_plan_start_*` and
`identity_new_plan_*` have defaults.

**Why that is safe:**
- the same lobby shape gets its open plan from the stored row (a lookup, no
  computation, no new row, no audit row);
- one planning per host at a time: a request the host gave up on (3 s
  without answer, or replaced at the start) runs to its end before his next
  request, which then finds its plan, so a late request never supersedes a
  plan the host was given meanwhile (security review S1; in-process, one
  host talks to one gateway);
- a new plan - its reads (catalog, sorties, ratings, combat values), its
  computation and its row - is made one at a time per server; it waits at
  most 3 s for its turn, then the host gets `unavailable` and asks again; the
  computation runs on the blocking pool, never on the gateway's async
  workers, and keeps its slot until it ends even when the session is gone
  (security review S2);
- at most 16 plan rows per host and turn (older superseded rows without a
  result or battle are deleted when a new plan is stored);
- refused frames and plan requests without a new plan write a journal line
  and an audit row at most once a minute per identity (burst 3); no plan now
  (busy, fallback) writes neither (security review S3);
- `max_ext_frames_per_connection` stays 4 and `identity_ext_*` stays
  0.2/s, 12 for results, keys, rolls and side counts; `identity_connect_*`
  (2/s, 30) covers one connection per second.
