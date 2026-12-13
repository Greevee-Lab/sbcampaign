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
| change | region model only (wars and weeks before W880): `{"region": "jian-da", "from": "hsd", "to": "prf", "hq": false}` or `null`; `from` is `null` for a neutral region; `hq: true` = the HQ of `from` fell and that side is out of the war. Field model: always `null` |
| zone | W880: a region of the map shown as a zone of the strategic board; the id is the region id (`"jian-da"`), name, lore line and kind come from `board.zones[]` |
| fields | W880: `{"hsd": 3, "prf": 0, "rb": 0, "neutral": 0}`, the fields of one zone (3 in all) |
| take | W880, verbose (live, `last_week`, archive): `{"zone": "jian-da", "from": "hsd", "to": "prf", "hq": false, "owner_change": {"from": "hsd", "to": "prf"}}`; one field that changed hands, in order. `from` is `null` for a neutral field; `hq: true` = a field of the HQ of `from`; `owner_change` = the zone changed owner with this field, else `null`. Compact in `chronicle[]`: `["jian-da", "hsd", "prf"]` |
| operation | W880: `"Operation Ashfall"` for round 1, `"Operation Basalt"` for round 2, ... alphabetical over the code words, after Z again with a numeral (`"Operation Ashfall II"` for round 27). Follows from the round number alone |

## W880 in short: fields, rule b, operations (KRIEG_UND_KAMPAGNE.md 2.4, 7.1)

- The board has the 11 regions of the map as **zones** (abstract names from
  `board.zones[]`, not places on the island). Every zone has **3 fields**;
  its owner is the side (or neutral) with the most fields, on a tie the old
  owner stays.
- After every turn place 1 takes **k fields** from the last place: k = 1,
  +1 at a quota ratio first/last of at least 1.15, +1 at 1.35 (a last place
  with quota 0 gives 3). With 3 sectors per turn the ratio is 1 or at least
  1.5, so k is 1 or 3 in practice. Fields are taken at the front (a zone
  where place 1 already stands or which borders a zone of place 1); when the
  last place has none: neutral fields, then fields of place 2. A single
  compared side takes one neutral field.
- HQ fields are protected while their side has fields elsewhere; a side
  without fields is out of the war (`in_war: false`).
- **Rule b:** when one side holds all 33 fields the war is **decided**
  (`war.decided`, event `war_decided`). The board freezes (`event: "frozen"`,
  `live.frozen: true`); the war **ends with its round** (after turn 8,
  `war_ended: true`), and the next round starts the next war on the start
  board. A balanced war has no end. Should the round counter start over
  before the decided round's turn 8 (season reset), the war ends at its last
  decided week.
- Wars and weeks before W880 were fought on whole regions (`war.model:
  "regions"`, `change`); the running war went on in the field model, every
  zone with 3 fields of its owner (migration `sql/fork/w880_war_fields.sql`).

## Rules in short of the region model (before W880; concept 11.4 no. 1-4 and 6, 11.5)

- 11 regions of Hai Shi Dao, start 3/3/3 plus 2 neutral (`map`). Fighting
  does not change: the sectors of the turn (3 per turn).
- After **every turn** the sides are placed by their quota of this turn (won
  of the possible sectors, `won` / `possible`). RB is not in the war in turns
  1 and 2 of a round (`possible` 0) and is not compared there. Equal quotas:
  more war points in the turn's sectors first, then the order of the sides.
- Place 1 takes one region from the last place: on the common border; else an
  adjacent neutral region; else one of place 2. Of the candidates the one with
  the most neighbours of the winner, on a tie the first in the map order.
- A turn in which no compared side won a sector changes nothing.
- An HQ falls when its side holds nothing else, is last and the winner
  borders it: the side is out of the war (`in_war: false`), its pilots play
  on. With two sides left the winner takes from the loser, with one side left
  it takes adjacent neutral regions.
- The war ended when one side held all 11 regions (`event: "war_won"`).
- Glory only: no money, VTs or prices (field model too).

## `war/index.json`

```json
{"schema": 2, "kind": "war_index", "generated_at": "...", "campaign": {"id": "...", "name": "..."},
 "current": 2,
 "wars": [{"war": 1, "status": "ended", "started_at": "...", "ended_at": "...", "weeks": 24, "winner": "hsd", "model": "fields",
           "decided": {"side": "hsd", "week": 20, "season": 1, "round": 3, "turn": 4, "operation": "Operation Cobalt"}, "path": "1/war.json"},
          {"war": 2, "status": "running", "started_at": "...", "ended_at": null, "weeks": 13, "winner": null, "model": "fields",
           "decided": null, "path": "2/war.json"}]}
```

W880: `model` (`"regions"` or `"fields"`), `decided` (rule b, or `null`).

`current` is the running war (the newest one if none runs). `path` is
relative to `war/`. `started_at` is the end of the turn before the war's
first turn (for war 1 the start of the campaign).

## `war/<n>/war.json`

| Field | Content |
|---|---|
| `schema`, `kind` (`"war"`), `generated_at`, `campaign` | header |
| `war` | `number`, `status` (`"running"`/`"ended"`; a decided war is `"running"` until its round ends), `started_at`, `ended_at`, `winner` (side or `null`), `weeks` (decided turns), `first` (`{season, round, turn, operation}` of week 1 or `null`), `current` (`{week, round, turn, operation}` of the live turn or `null`). W880: `model`, `week` (the live week, else `weeks`), `decided` (see below) |
| `war.decided` | W880, rule b, `null` until a side holds every field: `side`, `week`, `season`, `round`, `turn`, `operation` of the deciding turn; `ends_with` `{season, round, operation, turn: 8}` (the war ends with that turn); `turns_left` (turns of the round after the live one; 0 once ended); `ends_at` (end of the round = end of the live turn + `turns_left` turns, `null` without a live turn) |
| `sides[]` | per side: `id`, `name`, `regions` (zones held now), `fields` (W880, fields held now, 0..33), `hq` (holds its own HQ), `in_war`, `out_week` (week it lost its last field / its HQ fell, or `null`), `turn_wins` (turns in which it took a region or a field) |
| `order` | the sides by fields, then regions, then `turn_wins`, then the order of the sides |
| `board` | W880, the strategic board: `name`, `fields_per_zone` (3), `zones[]` in map order: `id` (region id), `name`, `lore`, `kind` (symbol: `hq`, `sea`, `air`, `fuel`, `rail`, `signals`, `reserve`, ...), `hq`, `start`, `neighbours` |
| `fields` | W880, `{zone id: fields}` now |
| `last_week` | W880, the latest decided week or `null`: `week`, `season`, `round`, `operation`, `turn`, `event`, `k`, `takes[]` (verbose), `change` |
| `map` | `id`, `name`, `regions[]`: `id`, `name`, `hq` (side or `null`), `start` (owner), `neighbours` (region ids), `missions` (LoC missions of the lore), `lore` |
| `owners` | `{region id: owner}` now |
| `live` | the running turn as it stands, see below; `null` when the war has ended or no turn runs |
| `rounds[]` | rounds as sections of the chronicle: `season`, `round`, `operation` (W880), `first_week`, `last_week`, `archive` (path relative to `war/`; exists once the round is finished) |
| `chronicle[]` | one entry per decided turn, oldest first, see below |
| `leaderboards` | `overall`, `hsd`, `prf`, `rb`: `rank`, `pilot`, `side`, `points`, `kills`, `deaths`, `wins`, `sorties`; sums over the war's decided turns (side = the pilot's latest side) |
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
{"week": 14, "round": 4, "operation": "Operation Drumfire", "turn": 5, "ends_at": "2027-07-26T06:00:00Z",
 "placement": ["hsd", "prf", "rb"], "won": [1, 0, 0], "possible": [3, 3, 3], "points": [158, 0, 74],
 "k": 3, "takes": [{"zone": "wei-gu-pass", "from": "rb", "to": "hsd", "hq": false, "owner_change": null}, "..."],
 "frozen": false, "decides": null, "war_won": null, "ends_war": false,
 "owners": {"xin-feng-tian": "hsd", "...": "..."}, "fields": {"xin-feng-tian": {"hsd": 3, "prf": 0, "rb": 0, "neutral": 0}, "...": "..."},
 "options": [{"placement": ["hsd", "prf", "rb"], "takes": ["..."], "decides_with": null}, "..."]}
```

"If the turn ended now": `won`/`points` as `wartide` stands, the placement,
`k` and the fields it would take, the owners and fields after it, `decides`
(the side that would then hold everything; `war_won` is the same value under
its old name) and `ends_war` (decided and this is turn 8). `options` lists
every placement of the compared sides (1, 2 or 6) with the fields place 1
would take with k = 3 (with k fields it takes the first k of them) and
`decides_with` (the smallest k that would decide the war, or `null`): who can
take what in this turn. While the war is decided: `frozen: true`, `k` 0, no
takes, no options.

## `war/rounds/season-<s>-round-<r>.json` (archive)

| Field | Content |
|---|---|
| `schema`, `kind` (`"round"`), `generated_at`, `campaign` | header |
| `season`, `round` | see above |
| `operation` | W880, the operation name of the round |
| `wars` | the wars the round's turns belong to (two when a war ended in the round) |
| `turns[]` | 8 entries: `turn`, `sector_wins` (trio, from the sectors), `battles`, `war_points`, `pilot` (best pilot of the turn: `pilot`, `side`, `points`, `kills`), `meta` (the decided turn or `null`): `war`, `week`, `decided_at`, `placement`, `won`, `possible`, `points`, `event`, `change`, `owners_before`, `owners_after`; W880: `k`, `takes` (verbose), `decided` (this turn decided the war), `frozen`, `war_ended`, `fields_before`, `fields_after` |
| `sectors[]` | the 24 sectors as in schema 1: `index`, `turn`, `slot`, `name`, `played`, `points`, `share`, `leader`, `battles` |
| `leaderboards` | the round's leaderboards from schema 1 |
| `vt_mix` | VTs of the round per side |
| `matches` | grouped battles of the round as in schema 1; the oldest give way if the file would exceed the limit |
| `totals` | `battles`, `pilots` |

The campaign part (`sectors`, `leaderboards`, `matches`, `pilot`, ...) can
only be read while the round's season runs. An archive written after a
season reset (export not run in time) keeps the meta part and has empty
campaign fields.

## Serving

steelnet (`--public-api`) serves `GET /v1/campaigns/<id>.json` and the pilot
files today. The war files need a route of their own
(`/v1/campaigns/<id>/war/index.json`, `/v1/campaigns/<id>/war/<n>/war.json`,
`/v1/campaigns/<id>/war/rounds/season-<s>-round-<r>.json`) with the same rules
(names from the server's own listing, no path from the request).

## Schema 1 (W880)

`<campaign>.json` gets `period.operation`, the operation name of the current
round (`"Operation Ashfall"`, ...), the same name the war files show.
