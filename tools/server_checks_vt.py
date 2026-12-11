#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Print the `vt = { ... }` line of `[server_checks]` from the VT table.

The server check of the mission pay (W820 K02) needs the value (+0xA0) and
the generation of every VT type. Those are game data and are not part of
this repository; they stay in the server configuration. This tool reads them
from the Markdown table of the Steelbound documentation
(LOC_BOTS_VT_WAFFEN_DATEN.md, table "Typ | Name | Cockpit +0x9C -> Gen. | ...
| Preis +0xA0 | ...") and prints one TOML line to paste into the
`[server_checks]` section (see deploy/config/steelbound-rules.toml.example).

    python3 tools/server_checks_vt.py LOC_BOTS_VT_WAFFEN_DATEN.md

Reads only the given file, writes only to stdout. Exit code 1 when the table
is missing or a row cannot be read; rows without a value (0) are skipped.
"""

import re
import sys


def cells(line):
    return [c.strip() for c in line.strip().strip("|").split("|")]


def find_columns(header):
    typ = gen = price = None
    for i, h in enumerate(header):
        if h == "Typ":
            typ = i
        elif "+0x9C" in h and "Gen" in h:
            gen = i
        elif "+0xA0" in h:
            price = i
    return typ, gen, price


def parse(text):
    lines = text.splitlines()
    for n, line in enumerate(lines):
        if not line.startswith("|"):
            continue
        typ, gen, price = find_columns(cells(line))
        if None in (typ, gen, price):
            continue
        rows = {}
        for row in lines[n + 2:]:
            if not row.startswith("|"):
                break
            c = cells(row)
            if not c[typ].isdigit():
                continue
            m = re.search(r"→\s*(\d)|->\s*(\d)", c[gen])
            value = re.match(r"\d+", c[price])
            if not m or not value:
                raise ValueError(f"type {c[typ]}: cannot read generation/value from {c[gen]!r} / {c[price]!r}")
            g = int(m.group(1) or m.group(2))
            v = int(value.group(0))
            if v == 0:
                continue
            if not (1 <= v <= 1000 and 1 <= g <= 3):
                raise ValueError(f"type {c[typ]}: value {v} / generation {g} out of range")
            rows[int(c[typ])] = (v, g)
        return rows
    raise ValueError("no table with the columns Typ, Cockpit +0x9C -> Gen. and Preis +0xA0")


def main(argv):
    if len(argv) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    with open(argv[1], encoding="utf-8") as f:
        try:
            rows = parse(f.read())
        except ValueError as e:
            print(f"server_checks_vt: {e}", file=sys.stderr)
            return 1
    if not rows:
        print("server_checks_vt: the table has no rows", file=sys.stderr)
        return 1
    body = ", ".join(f'"{t}" = [{v}, {g}]' for t, (v, g) in sorted(rows.items()))
    print(f"vt = {{ {body} }}")
    print(f"server_checks_vt: {len(rows)} VT types", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
