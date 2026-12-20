<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Public export, schema 2: the war on the strategic board (W822, K21; W880)

Schema 2 adds the meta campaign as an **open war** (concept sections 11.4
and 11.5) to the public export. **W880** changed the war to a **board of
fields** with **rule b** (a decided war ends with the round) and gave every
round an **operation name**; see "W880 in short" below. Every field of the
region model stays (additive); new fields are marked W880. It does **not**
replace schema 1: `<campaign>.json` (current round, sectors, rankings,
matches) and the pilot files stay as they are. `sbcampaign <config>
--public-export` writes the schema 2 files next to them:

```
<out_dir>/<campaign>.json                                   schema 1, current round (unchanged)
<out_dir>/<campaign>/pilots/<slug>.json                     schema 1, pilot files (W875: also for the pilots the war leaderboards name)
<out_dir>/<campaign>/war/index.json                         schema 2, list of the wars
<out_dir>/<campaign>/war/<n>/war.json                       schema 2, war n, rewritten on every export while it runs
<out_dir>/<campaign>/war/rounds/season-<s>-round-<r>.json   schema 2, one finished round, written once
<out_dir>/<campaign>/war/<n>/leaderboard[-<k>].json         W880 addendum 6: every pilot of war n, rewritten while it runs
<out_dir>/<campaign>/war/rounds/season-<s>-round-<r>/leaderboard[-<k>].json   every pilot of a finished round, written once
<out_dir>/<campaign>/war/rounds/season-<s>-round-<r>/turn-<t>[-<k>].json      every pilot of a decided turn, written once
<out_dir>/<campaign>/war/live/round[-<k>].json, live/turn[-<k>].json         the running round and turn, rewritten
```

- `<n>` is the war number (1, 2, ... - "War I", "War II"). A war runs until
  one side holds every field and the round of that decision is over, often
  for months; the next war starts with the next round on the start board.
- Wars do not depend on the campaign season (the economy wipe). `<s>` counts
  the campaign seasons as the meta map sees them: 1 at the start, +1 whenever
  the round counter starts over (season reset). `<r>` is the campaign round
  (`settings.round`, the round of schema 1).
- A round archive is written once, after its turn 8 is decided (or a later
  round has begun), and never changed afterwards (an existing file is never
  rewritten). An ended war's `war.json` is written one last time and then
  stays as it is.
- Every file is at most **256 KiB** (262 144 bytes); a larger result is an
  error and the previous file stays. Compact JSON, UTF-8, one trailing
  newline. A war of 15 years (780 turns, 3 fields taken every week) with full
  leaderboards stays below the limit (test
  `meta_export_long_war_stays_under_the_limit`).
- Privacy as in schema 1: pilots appear with their display name only, or the
  neutral placeholder `Pilot #NNNN`. Never XUIDs, player or identity ids,
  account names, Elo, hardware binding, audit details. Banned accounts,
  suspended identities and annulled results are left out.
- Fields may be added later; a change of meaning needs schema 3.

Examples, built by the export functions from a scripted campaign through the
real rules (test `meta_export_example_*`, regenerate with
`W822_WRITE_EXAMPLE=1 cargo test meta_export_example`):
`testdata/schema2/index.json`, `war-1.json` (an ended war), `war.json` (a
running war with its live turn), `war-decided.json` (W880: a decided war in
its frozen weeks), `season-1-round-1.json` (a round archive).

Common values:

| Name | Values |
|---|---|
| side | `"hsd"`, `"prf"`, `"rb"` (order of the game) |
| owner | a side or `null` (neutral) |
| trio | per side as an array in the order of the sides: `[hsd, prf, rb]` |
| time | ISO 8601 UTC, `"2026-12-14T06:00:00Z"` |
| week | the turn of a war, 1, 2, ... (a turn is one week) |
| change | key of the region model before W880, kept in the format: always `null` (since the campaign restart with 0.10.0 every war is fought on fields) |
| zone | W880: a region of the map shown as a zone of the strategic board; the id is the region id (`"jian-da"`), name, lore line and kind come from `board.zones[]` |
| fields | W880: `{"hsd": 3, "prf": 0, "rb": 0, "neutral": 0}`, the fields of one zone (3 in all) |
| take | W880, verbose (live, `last_week`, archive): `{"zone": "jian-da", "from": "hsd", "to": "prf", "hq": false, "owner_change": {"from": "hsd", "to": "prf"}}`; one field that changed hands, in order. `from` is `null` for a neutral field; `hq: true` = a field of the HQ of `from`; `owner_change` = the zone changed owner with this field, else `null`. Compact in `chronicle[]`: `["jian-da", "hsd", "prf"]` |
| operation | W880 (addendum 1): the **code word only**, 1-24 characters: `"Ashfall"` for the first operation of the campaign instance, `"Basalt"` for the second, ... alphabetical (KRIEG_UND_KAMPAGNE.md 2.2: Kittiwake, Ullage and Yardarm instead of Kestrel, Umber and Yarrow), after Z again with a numeral (`"Ashfall II"` for the 27th). Shown as "Operation Ashfall". Counted over **all rounds of the instance across seasons** (addendum 3): the n-th distinct (season, round) of the decided turns, the running round included; the rounds decided before W880 count. Not the round number |
| number | W880: the operation's number in that count (1, 2, ...); also the landing counter of the island memory |
| order | W880 (KRIEG_UND_KAMPAGNE.md 8.2): `{"side": "prf", "kind": "attack", "zone": "tisho-rin", "from_turn": 1, "until_turn": 8}` or `{"side": "hsd", "kind": "consolidate", "zone": null, "from_turn": 6, "until_turn": 8}`. At the start of every round each side with fields gets one attack order on a zone at its front, from the board alone: fields of the leading opponent first (most fields; equal: order of the sides), then of the other, then neutral; within those the target rule of the front (zones where it stands first, then most of its fields there, then most neighbours it owns, then the map order). RB's order counts from turn 3. `until_turn`: 8, or the turn that decided the war; after a decision the deciding side has `consolidate` from the next turn (none when turn 8 decided). "Hold <zone>" for the owner is derived from the attacks |
| stake | W880 (8.3): `{"sector": 9, "zone": "com-dang", "attacker": "hsd", "defender": "rb"}`. What one sector of a turn is fought for: `sector` = sector index of the round as in schema 1 `sectors[].index` (3 x (turn - 1) + slot); sector slot j of turn t -> active order (j + t) mod n of the n active orders (side still has fields, turn >= `from_turn`; order of the sides). `defender`: the other side with the most fields in the zone (equal: its owner, then the order of the sides), `null` for neutral fields only. Display only: the effect is the order of place 1 (below) |
| move | W880 (8.7): `{"zone": "com-dang", "from": "rb", "to": "hsd", "n": 2}`: the fields of a week per (zone, from, to) in the order they fell |

## W880 in short: fields, rule b, operations (KRIEG_UND_KAMPAGNE.md 2.4, 7.1)

- The board has the 11 regions of the map as **zones** (abstract names from
  `board.zones[]`, not places on the island). Every zone has **3 fields**;
  its owner is the side (or neutral) with the most fields, on a tie the old
  owner stays.
- After every turn place 1 takes **k fields** from the last place: k = 1,
  +1 at a quota ratio first/last of at least 1.5, +1 at 2.5 (a last place
  with quota 0 gives 3; addendum 3, before: 1.15/1.35). With 3 sectors per
  turn: 1:1 gives 1, 2:1 gives 2, a last place without a sector 3. Fields
  are taken at the front (a zone where place 1 already stands or which
  borders a zone of place 1), **in the order zone of place 1 first** while
  it holds fields of the source (KRIEG_UND_KAMPAGNE.md 8.3); when the last
  place has none: neutral fields, then fields of place 2. A single compared
  side takes one neutral field.
- Every round is an **operation** (`operation`, `number`) with one attack
  **order** per side (`operation.orders`, `rounds[].orders`) and a **stake**
  per sector (`live.stakes`, `rounds[].turns[].stakes`); all derived from the
  board and the stored results, nothing is entered and the server writes no
  text (briefings come from these fields in website and launcher).
- HQ fields are protected while their side has fields elsewhere; a side
  without fields is out of the war (`in_war: false`).
- **Rule b:** when one side holds all 33 fields the war is **decided**
  (`war.decided`, event `war_decided`). The board freezes (`event: "frozen"`,
  `live.frozen: true`); the war **ends with its round** (after turn 8,
  `war_ended: true`), and the next round starts the next war on the start
  board. A balanced war has no end. Should the round counter start over
  before the decided round's turn 8 (season reset), the war ends at its last
  decided week.
- Wars before W880 were fought on whole regions. Since the campaign restart
  with 0.10.0 (new database) there are none: `war.model` is always
  `"fields"` and `change` always `null` (both keys stay in the format).
- Glory only: no money, VTs or prices.

## `war/index.json`

```json
{"schema": 2, "kind": "war_index", "generated_at": "...", "campaign": {"id": "...", "name": "..."},
 "current": 2,
 "wars": [{"war": 1, "status": "ended", "started_at": "...", "ended_at": "...", "weeks": 24, "winner": "hsd", "model": "fields",
           "decided": {"side": "hsd", "week": 20, "season": 1, "round": 3, "turn": 4, "operation": "Operation Cobalt"}, "path": "1/war.json"},
          {"war": 2, "status": "running", "started_at": "...", "ended_at": null, "weeks": 13, "winner": null, "model": "fields",
           "decided": null, "path": "2/war.json"}]}
```

W880: `model` (always `"fields"`), `decided` (rule b, or `null`).

W880 addendum 6 (links to the leaderboards, see "Leaderboards" below; a link
is `null` until its file exists):

```json
 "wars": [{"war": 1, "...": "...", "leaderboard": "1/leaderboard.json"}],
 "rounds": [{"season": 1, "round": 3, "number": 3, "operation": "Cobalt", "wars": [1],
             "archive": "rounds/season-1-round-3.json", "leaderboard": "rounds/season-1-round-3/leaderboard.json",
             "turns": [{"turn": 1, "week": 17, "war": 1, "leaderboard": "rounds/season-1-round-3/turn-1.json"}]}],
 "live": {"round": "live/round.json", "turn": "live/turn.json"}
```

`rounds[]`: every round with a decided turn, oldest first (the running
round with its decided turns); `turns[]` its decided turns. `live`: `null`
links when no turn runs.

W983: next to every `leaderboard` link the link of the same list vs. bots,
`leaderboard_vs_bots` (in `wars[]`, `rounds[]` and `rounds[].turns[]`), and
`live.round_vs_bots`, `live.turn_vs_bots`; see "Leaderboards vs. bots". An
export before W983 has none of these keys.

`current` is the running war (the newest one if none runs). `path` is
relative to `war/`. `started_at` is the end of the turn before the war's
first turn (for war 1 the start of the campaign).

## `war/<n>/war.json`

| Field | Content |
|---|---|
| `schema`, `kind` (`"war"`), `generated_at`, `campaign` | header |
| `war` | `number`, `status` (`"running"`/`"ended"`; a decided war is `"running"` until its round ends), `started_at`, `ended_at`, `winner` (side or `null`), `weeks` (decided turns), `first` (`{season, round, turn, operation}` of week 1 or `null`), `current` (`{week, season, round, turn, operation}` of the live turn or `null`). W880: `model`, `week` (the live week, else `weeks`), `decided` (see below) |
| `operation` | W880 (8.7), the running operation (the live round, else the round of the latest decided week; `null` without either): `name` (code word), `number`, `season`, `round`, `orders[]` |
| `war.decided` | W880, rule b, `null` until a side holds every field: `side`, `week`, `season`, `round`, `turn`, `operation` of the deciding turn; `ends_with` `{season, round, operation, turn: 8}` (the war ends with that turn); `turns_left` (turns of the round after the live one; 0 once ended); `ends_at` (end of the round = end of the live turn + `turns_left` turns, `null` without a live turn) |
| `sides[]` | per side: `id`, `name`, `regions` (zones held now), `fields` (W880, fields held now, 0..33), `hq` (holds its own HQ), `in_war`, `out_week` (week it lost its last field / its HQ fell, or `null`), `turn_wins` (turns in which it took a region or a field) |
| `order` | the sides by fields, then regions, then `turn_wins`, then the order of the sides |
| `board` | W880, the strategic board: `name`, `fields_per_zone` (3), `zones[]` in map order: `id` (region id), `zone` (display slug of the website, e.g. `capital-command`), `name`, `lore`, `kind` (symbol: `hq`, `sea`, `rail`, `reserve`, `air`, `fuel`, `industry`, `contested`, `opensea`), `hq`, `start`, `neighbours`. Names from `src/campaign_core/meta_board.json` (W881, after the lore) |
| `fields` | W880, `{zone id: fields}` now |
| `last_week` | W880, the latest decided week or `null`: `week`, `season`, `round`, `operation`, `turn`, `event`, `k`, `takes[]` (verbose), `change` |
| `map` | `id`, `name`, `regions[]`: `id`, `name`, `hq` (side or `null`), `start` (owner), `neighbours` (region ids), `missions` (LoC missions of the lore), `lore` |
| `owners` | `{region id: owner}` now |
| `live` | the running turn as it stands, see below; `null` when the war has ended or no turn runs |
| `rounds[]` | rounds as sections of the chronicle: `season`, `round`, `operation` (W880), `first_week`, `last_week`, `archive` (path relative to `war/`; exists once the round is finished). W880 addendum 2: `number`, `orders[]` of the round, `turns[]` = per decided week of this war in the round `{turn, week, stakes[], moves[]}` (`stakes` empty for frozen weeks and weeks of the region model). Only when `war.json` would exceed the size limit (a war of years) the oldest sections give way first: `turns` and `orders` become `null` (the round archive keeps them) |
| `chronicle[]` | one entry per decided turn, oldest first, see below. Only when `war.json` would still exceed the size limit after the round details gave way (a war of decades), the oldest entries give way too (review 13.12.2026); the round archives keep those weeks |
| `chronicle_omitted` | only present when entries gave way: the number of oldest weeks missing at the start of `chronicle[]` (so `chronicle[0]` is week `chronicle_omitted + 1`) |
| `leaderboards` | `overall`, `hsd`, `prf`, `rb`: `rank`, `pilot`, `side`, `points`, `kills`, `deaths`, `wins`, `sorties`; sums over the war's decided turns (side = the pilot's latest side); the top `leaderboard_size` only. W880 addendum 6: every pilot with every column is in `<n>/leaderboard.json` (index `wars[].leaderboard`) |
| `vt_mix` | per side `[{"vt": "Vitzh", "battles": 140}]`, most driven first, at most 12 |
| `totals` | `battles` (counted battles of the war's decided turns), `pilots` |

### `chronicle[]` (compact, one per week)

```json
{"week": 19, "round": 3, "turn": 3, "placement": ["hsd", "prf", "rb"], "won": [2, 1, 0], "possible": [3, 3, 3],
 "event": "region_taken", "change": null, "k": 3,
 "takes": [["sha-wan-hills", "rb", "hsd"], ["sha-wan-hills", "rb", "hsd"], ["lo-gui", "rb", "hsd"]],
 "fields": [30, 0, 2], "war_ended": false}
```

- `placement`: the compared sides, first to last (2 sides in turns 1-2 or
  after a side is out, 1 side at the end, empty if nobody was compared).
- `won` / `possible`: trio of sector wins and possible sectors of the turn.
- `event`: field model (W880): `war_decided` (a side holds every field
  now), `hq_fallen` (a side lost its last field and is out), `region_taken` /
  `neutral_taken` (a zone changed owner, from a side / from neutral),
  `fields_taken` (fields moved, no zone changed owner), `frozen` (the war is
  decided: nothing moves), `no_change`. Region model: `region_taken`,
  `neutral_taken`, `hq_fallen`, `war_won`, `no_change`.
- W880: `k` (fields due to place 1; 0 when none), `takes` (compact
  `[zone, from, to]`, in order; fewer than `k` when the front had no more),
  `fields` (trio of fields held after the week), `war_ended` (the war ended
  with this week). Operation and season of a week: see `rounds[]`.
- The board after week k is the start board (3 fields of each zone's start
  owner, `board.zones[].start`) with the changes of weeks 1..k applied in
  order: a `change` moves the whole zone with its 3 fields, every take moves
  one field; the owner of a zone after a take is the side with the most
  fields, on a tie the old owner. The slider of the web page replays it
  (week 0 = start).

### `live`

```json
{"week": 14, "season": 1, "round": 4, "operation": "Drumfire", "turn": 5, "ends_at": "2027-07-26T06:00:00Z",
 "stakes": [{"sector": 12, "zone": "com-dang", "attacker": "prf", "defender": "hsd"}, "..."],
 "placement": ["hsd", "prf", "rb"], "separated_by": ["quota", "points"], "won": [1, 0, 0], "possible": [3, 3, 3], "points": [158, 0, 74],
 "k": 3, "takes": [{"zone": "wei-gu-pass", "from": "rb", "to": "hsd", "hq": false, "owner_change": null}, "..."],
 "frozen": false, "decides": null, "war_won": null, "ends_war": false,
 "owners": {"xin-feng-tian": "hsd", "...": "..."}, "fields": {"xin-feng-tian": {"hsd": 3, "prf": 0, "rb": 0, "neutral": 0}, "...": "..."},
 "options": [{"placement": ["hsd", "prf", "rb"], "takes": ["..."], "decides_with": null}, "..."]}
```

"If the turn ended now": `won`/`points` as `wartide` stands, the placement
(`separated_by`, W880 addendum 5: `"quota"`/`"points"`/`"order"` between
each two neighbouring places, see "Forecast" below),
`k` and the fields it would take, the owners and fields after it, `decides`
(the side that would then hold everything; `war_won` is the same value under
its old name) and `ends_war` (decided and this is turn 8). `options` lists
every placement of the compared sides (1, 2 or 6) with the fields place 1
would take with k = 3 (with k fields it takes the first k of them) and
`decides_with` (the smallest k that would decide the war, or `null`): who can
take what in this turn (both with place 1's order zone first). `stakes`
(W880): what the 3 sectors of the live turn are fought for (empty while
decided). While the war is decided: `frozen: true`, `k` 0, no takes, no
options.

**Removed with W880 (no longer exported):** `live.change` and
`options[].change` (the whole region a turn would move in the region model).
In the field model a turn moves single fields: use `live.takes` /
`options[].takes` (with `owner_change`) instead. `change` stays as a key in
`chronicle[]`, `last_week` and archive entries, always `null`.

## `war/rounds/season-<s>-round-<r>.json` (archive)

| Field | Content |
|---|---|
| `schema`, `kind` (`"round"`), `generated_at`, `campaign` | header |
| `season`, `round` | see above |
| `operation` | W880, the code word of the round's operation; `number` its number; `orders[]` the round's orders (see above; empty without a decided week) |
| `wars` | the wars the round's turns belong to (two when a war ended in the round) |
| `turns[]` | 8 entries: `turn`, `sector_wins` (trio, from the sectors), `battles`, `war_points`, `pilot` (best pilot of the turn: `pilot`, `side`, `points`, `kills`), `meta` (the decided turn or `null`): `war`, `week`, `decided_at`, `placement`, `won`, `possible`, `points`, `event`, `change`, `owners_before`, `owners_after`; W880: `k`, `takes` (verbose), `decided` (this turn decided the war), `frozen`, `war_ended`, `fields_before`, `fields_after`; addendum 2: `stakes[]`, `moves[]` |
| `sectors[]` | the 24 sectors as in schema 1: `index`, `turn`, `slot`, `name`, `played`, `points`, `share`, `leader`, `battles` |
| `leaderboards` | the round's leaderboards from schema 1 |
| `vt_mix` | VTs of the round per side |
| `matches` | grouped battles of the round as in schema 1; the oldest give way if the file would exceed the limit |
| `totals` | `battles`, `pilots` |

The campaign part (`sectors`, `leaderboards`, `matches`, `pilot`, ...) can
only be read while the round's season runs. An archive written after a
season reset (export not run in time) keeps the meta part and has empty
campaign fields.

W880 addendum 7: `pilots_withdrawn: true` (otherwise absent) marks an
archive of an earlier season that named a pilot hidden since (see
"Rewritten files"): its pilot parts are withdrawn (`leaderboards` `null`,
`matches` empty, `turns[].pilot` `null`); the board, the sectors and the
totals stay.

## Leaderboards (W880 addendum 6)

The website's leaderboards (W888) filter by war, round, turn and side with
the same columns on every level. Every level has a file of the same format
(`kind: "leaderboard"`), linked from `index.json`:

| Level | File | Written |
|---|---|---|
| turn | `rounds/season-<s>-round-<r>/turn-<t>.json` | once, when the turn is decided; afterwards only in the three cases of "Rewritten files" |
| round | `rounds/season-<s>-round-<r>/leaderboard.json` | once, when the round is finished (as the round archive); then as the turn files |
| war | `<n>/leaderboard.json` | with `war.json` on every export while the war runs, a last time when it has ended; then as the turn files |
| running turn, running round | `live/turn.json`, `live/round.json` | on every export while a turn runs; removed (with every page) while none runs, the links in `index.json` `live` are `null` then |

| Field | Content |
|---|---|
| `schema`, `kind` (`"leaderboard"`), `generated_at`, `campaign` | header |
| `scope` | `"turn"`, `"round"` or `"war"` |
| scope fields | turn: `war`, `week`, `season`, `round`, `turn`, `operation`, `decided_at` (live: `ends_at` instead, and `live: true`). Round: `wars`, `season`, `round`, `operation`, `number`, `turns` (the turns it covers; live: `live: true`). War: `war`, `status`, `weeks`, `pilot_weeks` (weeks whose pilots are known, see below) |
| `page`, `pages`, `next` | a list longer than 300 pilots is split into pages: `turn-3.json`, `turn-3-2.json`, ...; `next` is the path of the next page relative to `war/` or `null`. No pilot is cut |
| `pilots_total`, `page_size` | pilots in the whole list (all pages), pilots per page (300) |
| `totals` | `pilots`, `battles` (booked battles summed over the pilots), `war_points` |
| `awards` | `categories` (`["accuracy", "kill_points", "win_rate", "base_captures"]`, as schema 1), `per_turn` (places per category and turn, 10) |
| `pilots[]` | every pilot of the level, ranked by `points`, then `kills` (both descending); see below |

`pilots[]` (the same keys on every level):

| Key | Content |
|---|---|
| `rank` | place in the whole list (competition ranking, W880 addendum 7): equal `points` and `kills` share the place, the next place skips (1, 1, 3). Within a shared place the rows keep a fixed order (the server's player order, never the name: a new name never moves a row) |
| `side_rank` | the same among the pilots of the same side (1, 1, 3 within the side), `null` without a side |
| `pilot` | display name or `Pilot #NNNN` (as schema 1) |
| `side` | turn: the side of the pilot's most played missions in it; round and war: of the latest turn with one; `null` (missions outside the three sides only) |
| `points`, `kills`, `deaths`, `sorties`, `wins`, `hits`, `shots`, `base_captures`, `capture_count`, `tippings` | the ten sums of the game's rankings (schema 1 `pilots[].round`): kill points, kills, deaths, missions, mission victories, hits and shots (accuracy = hits / shots), base captures, captures, tip-overs |
| `war_points` | the pilot's contribution to the mission score: the booked war points of the pilot's own mission reports |
| `battles` | booked battles (the results that count for the rankings) |
| `best_streak` | longest run of won battles in order (a battle is won when its mission was won), across turn boundaries; addendum 7: never across a week whose pilots are not known (`pilot_weeks` < `weeks`), the run ends there |
| `top_vt` | most driven VT of the booked battles (equal: the lower type), `null` without a known VT |
| `awards` | per category (`awards.categories`) the turns with an award place (1..10), recomputed like schema 1 `awards`; summed over the turns of the level |
| `award_firsts` | of those, the first places |
| `award_places` | turn files (also `live/turn.json`) only: the place per category or `null` |

Source: only verified results, nothing estimated. At every turn change the
server stores one row per pilot of the decided turn (`meta.turn_pilot`,
`meta.turn_pilot_vt`), so turn, round and war lists survive the season
reset. Hidden pilots (banned, suspended) are left out when the files are
written. The live files read the same sources directly; once the turn is
decided its file has the list the live file showed if nothing changed since.
The war list covers the decided weeks (as `leaderboards` of `war.json`), not
the running one. Turns decided before addendum 6 in an earlier season have
no stored pilots: no turn file, round file only when all its turns are
known, and the war list counts only the known weeks (`pilot_weeks` <
`weeks`). Turns of the running season are filled in at the next turn change
after the deploy.

Sizes: a row is about 330 bytes (at most ~530), a page of 300 stays below
the 256 KiB limit.

### Leaderboards vs. bots (W983)

Battles against bots count separately. Every level above has a second
list of **the same format** below `vs-bots/` (`vs-bots/rounds/season-<s>-round-<r>/turn-<t>[-<k>].json`,
`vs-bots/rounds/season-<s>-round-<r>/leaderboard[-<k>].json`,
`vs-bots/<n>/leaderboard[-<k>].json`, `vs-bots/live/round[-<k>].json`,
`vs-bots/live/turn[-<k>].json`; `next` relative to `war/` as above),
written and rewritten by the same rules (its own revision of a turn).

Which battles: scored battles **without a human opponent** (the bots were a
party) whose bot result the server counted, within the cap of bot-only
battles per host and turn. Not counted: a result the server rejected or
could not match (the battle is then settled without the bots), an unpaired
or annulled battle, a battle above the cap. A battle with humans on both
sides (with or without bots) counts vs. players only.

Differences to the list vs. players:

| | |
|---|---|
| header | `versus: "bots"`; `host_reported`: the row keys that are the pilot's own report of his battles, not cross-checked by the server (no human opponent reports against it): `points`, `kills`, `deaths`, `hits`, `shots`, `base_captures`, `capture_count`, `tippings`. No `awards` |
| checked by the server | `battles`, `wins` (the battles the settlement says the pilot's side won; not the reported mission victories), `sorties` (= `battles`, so win rate and the rates per mission rest on the server's count), `best_streak` (from those wins), `top_vt`, `war_points` (booked, the fixed values of a battle against bots), `side` (the side of most of the pilot's battles against bots) |
| `rank`, `side_rank` | by the server's numbers only: `wins`, then `war_points` (both descending; equal values share the place, within it the server's player order, never the name). The reported kill points and kills never decide a place |
| rows | the same keys without `awards`, `award_firsts`, `award_places` |

The lists vs. players are not touched by it: no battle against bots is in
their numbers. Only their `side` (W983): a pilot whose own leaderboard rows
have no side (he fought bots only) gets the side of his battles against bots
there, so he is not listed without a side. Their `war_points` are, as
before, every booked war point of the pilot, battles against bots included
(they count for the war).

Stored with the turn (`meta.turn_pilot_bots`), so the lists survive the
season reset. Turns stored before W983 get their list at the next turn
change of the same season (earlier seasons: none; the war list counts its
known weeks in `pilot_weeks`).

Example: `testdata/schema2/leaderboard-vs-bots-turn.json` (test
`meta_export_example_leaderboard_vs_bots`).

### Rewritten files (W880 addenda 7 and 9)

The turn and round leaderboards, the round archives and the leaderboard and
`war.json` of an ended war are immutable with exactly three bounded
exceptions. The server keeps per written file the players it contains and
the decided turns it covers (`meta.public_file`, internal, never exported)
and writes the file again on the next export when

1. **a pilot in it is hidden now** (banned account, suspended identity):
   the file is built again without the pilot (hidden pilots never appear
   publicly). An archive of an earlier season can no longer be built (the
   season reset removed its campaign data): its pilot parts are withdrawn
   (`pilots_withdrawn`, see the archive);
2. **a result of one of its turns was annulled after the turn was decided**
   (`gateway_annul.sql`): the server computes the stored pilots of that turn
   again from the remaining results and sets the war sums of its pilots
   (`war.json` pilots, war leaderboard) again from the stored turns
   (addendum 8: never by subtraction, so a result booked late for a turn,
   during the next one, and annulled changes nothing that was never
   counted; a pilot left with nothing in the war leaves the war lists); the
   turn file, the round leaderboard, the war leaderboard, the round archive
   (running season) and the `war.json` of an ended war covering that turn
   are written again. Awards already handed out stay as they were (as
   schema 1). Only turns of the running season are corrected (after a
   season reset, from the start of the new season on);
3. **the turn grace of one of its turns is over** (addendum 9): a result of
   turn T is still accepted while the running turn is at most T + grace
   (gateway `limits.turn_grace`, default 1; same round). Each turn is
   computed **once more, finally**, at the turn change of T + grace + 1 or
   the first one of a later round, with every late result in; the war sums
   of its pilots are set again. Late results therefore always count, once
   the grace is over, and the numbers of a turn do not depend on whether
   something in it was annulled. Until then the turn shows the results
   booked by its decision (plus, after an annulment in it, those booked
   before that). Afterwards only case 1 and 2 change it. Turns still within
   their grace when the season is reset keep their last state.

In cases 2 and 3 the files are written again only when the stored pilots
of the turn really changed (a revision of the turn; an unchanged turn keeps
its files byte for byte).

Nothing else changes such a file: a new display name, for example, shows
in the running war's files only. A rewritten file keeps its path; clients
that cache it should revalidate (`generated_at` changes). Pages beyond a
rewritten list's new count are removed.

Examples (synthetic pilots, test `meta_export_example_leaderboards`):
`testdata/schema2/leaderboard-turn.json` (a turn file with `award_places`),
`testdata/schema2/leaderboard-war.json` (a war list over two turns; Kite's
`best_streak` 5 spans the turn boundary).

## Serving

steelnet (`--public-api`) serves `GET /v1/campaigns/<id>.json` and the pilot
files today. The war files need a route of their own
(`/v1/campaigns/<id>/war/index.json`, `/v1/campaigns/<id>/war/<n>/war.json`,
`/v1/campaigns/<id>/war/rounds/season-<s>-round-<r>.json`; W880 addendum 6
also `<n>/leaderboard[-<k>].json`, `rounds/season-<s>-round-<r>/leaderboard[-<k>].json`,
`rounds/season-<s>-round-<r>/turn-<t>[-<k>].json`, `live/round[-<k>].json`,
`live/turn[-<k>].json`; W983 the same paths below `vs-bots/`) with the same rules
(names from the server's own listing, no path from the request).

## Schema 1 (W880)

`<campaign>.json` gets `period.operation`, the code word of the running
operation (`"Ashfall"`, ...; counted over the campaign instance, see
`operation` above), the same word the war files show, and the **island
memory** (KRIEG_UND_KAMPAGNE.md 8.5/8.7). If the meta level cannot be read,
the server logs it and writes `period.operation` and `island` as `null`;
the rest of the file is unaffected (review 13.12.2026):

```json
"island": {"landings": 9, "sectors": [{"id": 0, "fought": 7, "wins": {"hsd": 4, "prf": 3, "rb": 0}, "last": "prf", "streak": 2}, "..."]}
```

`landings`: operations so far, the running one included ("the 9th landing
on Hai Shi Dao"). `sectors`: all 24 sectors of a round (`id` =
`sectors[].index`, the name is there) over every operation, war and season:
`fought` (decided weeks in which the sector was played), `wins` (strict
leader of the sector, as the game counts a won map), `last` (winner of the
latest fight, `null` when it had no strict leader or never), `streak`
(fights in a row `last` won). From `meta.turn_sector`, stored at every turn
change; the weeks of the season running at the W880 deploy are filled in
from `wartide`, earlier seasons are not known. `island` is `null` without
the meta campaign.

### Theatre map (W880 addendum 5)

The server hands out the 103 hex fields of the theatre map (the game's "War
situation" screen) itself, so the web page and the launcher need no game
tables: one field per percent of war influence (`sides[].influence`), HSD,
PRF and RB pick in turn from the game's priority lists, then the game's swaps
for some pairs of percentages, before RB joins field 8 shows field 2, every
side in the war holds its base field (HSD 51, PRF 63, RB 8). Same result as
`forceOwners` of the web page up to now.

```json
"theatre": {"owners": ["hsd", "hsd", null, "prf", "..."]}
```

- `theatre.owners`: 103 entries, field index as in the page's `cells[]`
  (the map geometry stays with the page); `"hsd"`/`"prf"`/`"rb"` or `null`
  (no side). From `sides[].influence` of the running turn.
- `turns[].theatre`: the same after every turn so far, from
  `turns[].influence` (RB only from turn 3); the running turn equals
  `theatre`.
- Both are `null` when the server has no tables (`[public] theatre_tables`
  missing or not the game's; logged at every export). Readers then show the
  base fields only, as the Steelbound client does without the game.

### Forecast "If the turn ended now" (`live`, W880 addendum 5)

`live` above is the forecast: the same rule as the real turn change
(`play_turn`, nothing written) on the sector wins as they stand. Placement by
sector share (`won` / `possible`), then war points, then the order of the
sides; `separated_by` (one entry per two neighbouring places of `placement`)
says which: `"quota"`, `"points"` or `"order"` (a full tie, the side order
decides). `k`, `takes`, `owners`, `fields`, `decides`, `ends_war` as the
turn would end. With no further result until the end of the turn the decided
week equals it (`last_week.k`/`takes`, top-level `owners`/`fields`; test
`db_meta_forecast_equals_the_turn_end`).

