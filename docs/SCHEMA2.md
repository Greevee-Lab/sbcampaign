<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Public export, schema 2: the war map, open war (W822, K21)

Schema 2 adds the meta campaign "Feldzug um Regionen" as an **open war**
(concept sections 11.4 and 11.5) to the public export. It does **not**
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
  one side holds all 11 regions, often for months; the next war starts with
  the next turn on the start map.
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
  newline. A war of 15 years (780 turns) with full leaderboards stays below
  the limit (test `meta_export_long_war_stays_under_the_limit`).
- Privacy as in schema 1: pilots appear with their display name only, or the
  neutral placeholder `Pilot #NNNN`. Never XUIDs, player or identity ids,
  account names, Elo, hardware binding, audit details. Banned accounts,
  suspended identities and annulled results are left out.
- Fields may be added later; a change of meaning needs schema 3.

Examples, built by the export functions from a scripted campaign through the
real rules (test `meta_export_example_*`, regenerate with
`W822_WRITE_EXAMPLE=1 cargo test meta_export_example`):
`testdata/schema2/index.json`, `war-1.json` (an ended war), `war.json` (a
running war with its live turn), `season-1-round-1.json` (a round archive).

Common values:

| Name | Values |
|---|---|
| side | `"hsd"`, `"prf"`, `"rb"` (order of the game) |
| owner | a side or `null` (neutral) |
| trio | per side as an array in the order of the sides: `[hsd, prf, rb]` |
| time | ISO 8601 UTC, `"2026-12-14T06:00:00Z"` |
| week | the turn of a war, 1, 2, ... (a turn is one week) |
| change | `{"region": "jian-da", "from": "hsd", "to": "prf", "hq": false}` or `null`; `from` is `null` for a neutral region; `hq: true` = the HQ of `from` fell and that side is out of the war |

## Rules in short (concept 11.4 no. 1-4 and 6, 11.5)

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
- The war ends when one side holds all 11 regions (`event: "war_won"`).
- Glory only: no money, VTs or prices.

## `war/index.json`

```json
{"schema": 2, "kind": "war_index", "generated_at": "...", "campaign": {"id": "...", "name": "..."},
 "current": 2,
 "wars": [{"war": 1, "status": "ended", "started_at": "...", "ended_at": "...", "weeks": 15, "winner": "hsd", "path": "1/war.json"},
          {"war": 2, "status": "running", "started_at": "...", "ended_at": null, "weeks": 13, "winner": null, "path": "2/war.json"}]}
```

`current` is the running war (the newest one if none runs). `path` is
relative to `war/`. `started_at` is the end of the turn before the war's
first turn (for war 1 the start of the campaign).

## `war/<n>/war.json`

| Field | Content |
|---|---|
| `schema`, `kind` (`"war"`), `generated_at`, `campaign` | header |
| `war` | `number`, `status` (`"running"`/`"ended"`), `started_at`, `ended_at`, `winner` (side or `null`), `weeks` (decided turns), `first` (`{season, round, turn}` of week 1 or `null`), `current` (`{week, round, turn}` of the live turn or `null`) |
| `sides[]` | per side: `id`, `name`, `regions` (held now), `hq` (holds its own HQ), `in_war`, `out_week` (week its HQ fell or `null`), `turn_wins` (turns in which it took a region) |
| `order` | the sides by regions, then `turn_wins`, then the order of the sides |
| `map` | `id`, `name`, `regions[]`: `id`, `name`, `hq` (side or `null`), `start` (owner), `neighbours` (region ids), `missions` (LoC missions of the lore), `lore` |
| `owners` | `{region id: owner}` now |
| `live` | the running turn as it stands, see below; `null` when the war has ended or no turn runs |
| `rounds[]` | rounds as sections of the chronicle: `season`, `round`, `first_week`, `last_week`, `archive` (path relative to `war/`; exists once the round is finished) |
| `chronicle[]` | one entry per decided turn, oldest first, see below |
| `leaderboards` | `overall`, `hsd`, `prf`, `rb`: `rank`, `pilot`, `side`, `points`, `kills`, `deaths`, `wins`, `sorties`; sums over the war's decided turns (side = the pilot's latest side) |
| `vt_mix` | per side `[{"vt": "Vitzh", "battles": 140}]`, most driven first, at most 12 |
| `totals` | `battles` (counted battles of the war's decided turns), `pilots` |

### `chronicle[]` (compact, one per week)

```json
{"week": 1, "round": 2, "turn": 8, "placement": ["rb", "hsd", "prf"], "won": [1, 0, 2], "possible": [3, 3, 3],
 "event": "region_taken", "change": {"region": "ji-feng-basin", "from": "prf", "to": "rb", "hq": false}}
```

- `placement`: the compared sides, first to last (2 sides in turns 1-2 or
  after a side is out, 1 side at the end, empty if nobody was compared).
- `won` / `possible`: trio of sector wins and possible sectors of the turn.
- `event`: `region_taken`, `neutral_taken`, `hq_fallen`, `war_won`, `no_change`.
- The ownership after week k is the start ownership (`map.regions[].start`)
  with the changes of weeks 1..k applied; the slider of the web page replays it
  (week 0 = start).

### `live`

```json
{"week": 14, "round": 4, "turn": 5, "ends_at": "2027-07-26T06:00:00Z",
 "placement": ["hsd", "prf"], "won": [1, 0, 0], "possible": [3, 3, 3], "points": [158, 0, 74],
 "change": {"region": "lo-gui", "from": "prf", "to": "hsd", "hq": true}, "war_won": null,
 "owners": {"xin-feng-tian": "hsd", "...": "..."},
 "options": [{"placement": ["hsd", "prf"], "change": {"...": "..."}, "war_won": null},
             {"placement": ["prf", "hsd"], "change": {"...": "..."}, "war_won": null}]}
```

"If the turn ended now": `won`/`points` as `wartide` stands, the placement,
the change and the ownership after it, and `war_won` (the side that would
then hold everything). `options` lists every placement of the compared sides
(1, 2 or 6) with its change: who can take what in this turn.

## `war/rounds/season-<s>-round-<r>.json` (archive)

| Field | Content |
|---|---|
| `schema`, `kind` (`"round"`), `generated_at`, `campaign` | header |
| `season`, `round` | see above |
| `wars` | the wars the round's turns belong to (two when a war ended in the round) |
| `turns[]` | 8 entries: `turn`, `sector_wins` (trio, from the sectors), `battles`, `war_points`, `pilot` (best pilot of the turn: `pilot`, `side`, `points`, `kills`), `meta` (the decided turn or `null`): `war`, `week`, `decided_at`, `placement`, `won`, `possible`, `points`, `event`, `change`, `owners_before`, `owners_after` |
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
