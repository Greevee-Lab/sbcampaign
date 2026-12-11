<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Public export, schema 2: the season war map (W822, K21)

Schema 2 adds the meta campaign "Feldzug um Regionen" (concept section 11.4)
to the public export. It does **not** replace schema 1: `<campaign>.json`
(current round, sectors, rankings, matches) and the pilot files stay as they
are. `sbcampaign <config> --public-export` writes the schema 2 files next to
them:

```
<out_dir>/<campaign>.json                       schema 1, current round (unchanged)
<out_dir>/<campaign>/pilots/<slug>.json         schema 1, pilot files (unchanged)
<out_dir>/<campaign>/seasons/index.json         schema 2, list of the seasons
<out_dir>/<campaign>/seasons/<n>/season.json    schema 2, one season, rewritten on every export
<out_dir>/<campaign>/seasons/<n>/round-<k>.json schema 2, one finished round, written once
```

- `<n>` is the season number (1, 2, ...), `<k>` the round of the season (1..5).
- `round-<k>.json` is written once, after the round is decided, and never
  changed afterwards (immutable archive; an existing file is never rewritten).
- Every file is at most **256 KiB** (262 144 bytes); a larger result is an
  error and the previous file stays. Compact JSON, UTF-8, one trailing newline.
- Privacy as in schema 1: pilots appear with their display name only, or the
  neutral placeholder `Pilot #NNNN`. Never XUIDs, player or identity ids,
  account names, Elo, hardware binding, audit details. Banned accounts,
  suspended identities and annulled results are left out.
- Fields may be added later; a change of meaning needs schema 3.

Common values:

| Name | Values |
|---|---|
| side | `"hsd"`, `"prf"`, `"rb"` (order of the game) |
| owner | a side or `null` (neutral) |
| time | ISO 8601 UTC, `"2026-12-14T06:00:00Z"` |
| quota | `{"won": 9, "possible": 24, "ratio": 0.375}`; `ratio` = won / possible rounded to 4 places, 0 when `possible` is 0 |

## Rules in short (concept 11.4)

- 11 regions, start 3/3/3 plus 2 neutral. Fighting stays in the 24 sectors of a round.
- Placement after a round by **quota** = won / possible sectors (HSD/PRF 24, RB 18).
  Equal quotas: order HSD, PRF, RB.
- Place 1 takes one region from place 3 on the common border; without a border
  an adjacent neutral region, otherwise one of place 2. Of the candidates the
  region with the most neighbours of the winner, on a tie the first in the map
  order (`map.regions`). A round without any won sector changes nothing.
- An HQ is never a target, except in the final (round 5): when place 3 holds
  nothing but its HQ and the winner borders it, the HQ falls.
- Season winner after round 5: most regions, then the highest sum of the
  round quotas, then the order HSD, PRF, RB.
- Glory only: nothing changes money, VTs or prices.

## `seasons/index.json`

```json
{
  "schema": 2,
  "kind": "season_index",
  "generated_at": "2026-12-14T06:05:00Z",
  "campaign": {"id": "steelcore", "name": "Steelcore Campaign"},
  "current": 1,
  "seasons": [
    {"season": 1, "status": "running", "round": 3, "winner": null, "hq_fallen": false, "path": "seasons/1/season.json"}
  ]
}
```

`current` is the running season (or the last one when none runs). `path` is
relative to `<out_dir>/<campaign>/`. The list is the season chronicle across
seasons (winner, fallen HQ).

## `seasons/<n>/season.json`

Example from the simulation: [`testdata/schema2/season.json`](../testdata/schema2/season.json)
(the data of `season_meta_mockup.html`: four rounds decided, the final live after turn 5).

| Field | Meaning |
|---|---|
| `schema`, `kind` | `2`, `"season"` |
| `generated_at` | time of the export |
| `campaign` | `{"id", "name"}` |
| `season` | `{"number", "rounds": 5, "status": "running" \| "ended", "current_round": 1..5 \| null, "first_campaign_round", "started_at", "ended_at"}`; `first_campaign_round` is the campaign round number of round 1 (the game counts rounds through all seasons) |
| `sides` | `[{"id", "name"}]` in side order |
| `map` | `{"id": "hai-shi-dao", "name", "regions": [...]}`; region: `{"id", "name", "hq": side \| null, "start": owner, "neighbours": [region ids], "missions": [LoC mission numbers], "lore": "..."}`. The order of `regions` is the tie order of the rule. |
| `owners` | `{region id: owner}` now (after the last decided round; the live projection is in `live`) |
| `rounds` | one entry per **decided** round, see below |
| `live` | the running round as it stands, or `null` (season ended, or no round running) |
| `standing` | the season as it stands now (live round included), see below |
| `result` | `null` while the season runs; at the end `{"winner": side, "decided_by": "regions" \| "quota_sum" \| "order", "regions": {side: n}, "quota_sum": {side: x}, "hq_fallen": {"region", "side", "by"} \| null, "ended_round"}` |
| `chronicle` | events in order, see below |
| `leaderboards` | the season's pilots: `{"overall": [row], "hsd": [row], "prf": [row], "rb": [row]}`, row = `{"rank", "pilot", "side", "points", "kills", "deaths", "wins", "sorties"}`, sums over the season's rounds, ranked by points, then kills, then name |
| `vt_mix` | VTs driven in the season per side: `{side: [{"vt": name, "battles": n}]}`, most driven first (at most 12 per side) |
| `totals` | `{"battles", "pilots"}` of the season |

### `rounds[]` (decided rounds)

```json
{
  "round": 1, "campaign_round": 21, "decided_at": "2026-11-02T06:00:00Z",
  "placement": ["prf", "hsd", "rb"],
  "quotas": {"hsd": {"won": 9, "possible": 24, "ratio": 0.375}, "prf": {...}, "rb": {...}},
  "change": {"region": "tisho-rin", "from": "rb", "to": "prf", "hq": false},
  "owners": {"xin-feng-tian": "hsd", ...},
  "archive": "round-1.json"
}
```

- `placement`: places 1 to 3. `change`: the region that changed hands, or
  `null` (nothing qualified, or no sector won). `from` is `null` for a neutral
  region. `hq: true` only when an HQ fell (final).
- `owners`: ownership **after** this round (`map.regions[].start` before round 1).
- `archive`: file name of the round archive in the same directory.

### `live`

```json
{
  "round": 5, "campaign_round": 25, "final": true,
  "turn": 6, "after_turn": 5,
  "placement": ["rb", "hsd", "prf"],
  "quotas": {"hsd": {"won": 7, "possible": 15, "ratio": 0.4667}, ...},
  "change": {"region": "sha-wan-hills", "from": "prf", "to": "rb", "hq": false},
  "owners": {...},
  "options": [{"placement": ["hsd", "prf", "rb"], "change": {...} | null, "winner": "hsd", "regions": {"hsd": 5, "prf": 2, "rb": 4}}, ...]
}
```

- Counts only the **finished turns** of the running round (`after_turn`,
  0..8; `turn` is the running turn). Possible sectors grow with the turns
  (HSD/PRF 3 per turn, RB 3 per turn from turn 3). It changes once per turn.
- `change` and `owners`: what would happen if the round ended with this placement.
- `options` only in the final (`final: true`): all six placements with their
  change and the season winner; otherwise `[]`.

### `standing`

```json
{"order": ["rb", "hsd", "prf"], "decided_by": "regions",
 "sides": {"hsd": {"regions": 4, "quota_sum": 2.0917, "round_wins": 1, "hq": true}, ...}}
```

`regions` after the live projection, `quota_sum` over the decided rounds plus
the live quota, `round_wins` = rounds won so far (place 1 of decided rounds),
`hq` = the side still holds its HQ.

### `chronicle[]`

One entry per decided round, plus the end of the season:

| `event` | Fields |
|---|---|
| `region_taken` | `round`, `side` (the winner), `region`, `from` (side) |
| `neutral_taken` | `round`, `side`, `region` |
| `hq_fallen` | `round`, `side` (the winner), `region`, `from` |
| `no_change` | `round`, `side` (place 1) |
| `season_won` | `round`, `side`, `decided_by` |

## `seasons/<n>/round-<k>.json` (archive)

Written once when round `k` is decided. Everything about the round, so that
the page never needs the live database for an old round. Example:
[`testdata/schema2/round-1.json`](../testdata/schema2/round-1.json) (built from
the synthetic schema 1 snapshot of the tests; the quotas follow its sectors).

| Field | Meaning |
|---|---|
| `schema`, `kind` | `2`, `"round"` |
| `generated_at` | time the archive was written |
| `campaign`, `season`, `round`, `campaign_round`, `final` | identification; `final` = round 5 |
| `decided_at`, `placement`, `quotas`, `change` | as in `season.json` `rounds[]` |
| `owners_before`, `owners_after` | ownership before and after the round |
| `turns` | per turn: `{"turn", "sector_wins": {side: n}, "possible": {side: n}, "battles", "war_points": {side: n}, "pilot": {"pilot", "side", "points", "kills"} \| null}` (`pilot` = best pilot of the turn by points) |
| `sectors` | the 24 sectors as in schema 1 `sectors` (`index`, `turn`, `slot`, `name`, `played`, `points`, `share`, `leader`, `battles`) |
| `leaderboards` | as in schema 1 (`overall`, `hsd`, `prf`, `rb`), for this round |
| `vt_mix` | `{side: [{"vt", "battles"}]}` for this round, most driven first (at most 12 per side) |
| `matches` | as in schema 1 `matches` (newest first; the oldest give way when the file would exceed the limit) |
| `totals` | `{"battles", "pilots"}` of the round |

## Serving

steelnet (`--public-api`) serves `GET /v1/campaigns/<id>.json` and the pilot
files today. The season files need a route of their own
(`/v1/campaigns/<id>/seasons/index.json`, `/v1/campaigns/<id>/seasons/<n>/season.json`,
`/v1/campaigns/<id>/seasons/<n>/round-<k>.json`) with the same rules (names
from the server's own listing, no path from the request).
