#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""W880 addendum 5: write the theatre tables data file of the server from the
operator's own copy of the game (``loc.xbe``).

The server hands out the fields of the theatre map ("War situation" screen)
with the game's own priority lists and swaps (``src/campaign_core/theatre.rs``).
Those tables are game data: they are not part of this repository. This tool
copies the table block (0x488 bytes at virtual address 0x27D7F0, the
``.data`` section of ``loc.xbe``) into the data file and checks it by SHA-256
- the same check the server and the Steelbound client make. It only reads the
XBE and contains no bytes of it, only the address, the length and the checksum.

    python3 tools/theatre_tables.py /path/to/loc.xbe /var/lib/steelcore/theatre-tables.bin

Exit 0: written. Exit 1: the XBE has no such block or it does not match (no
file is written then).
"""

import argparse
import hashlib
import os
import struct
import sys
import tempfile

TAB_VA = 0x27D7F0
TAB_LEN = 0x488
TAB_SHA256 = "09e5acc69cd221a8c91d72bc026f2868f201b821a11cba065f0380e523bc2d82"
MAX_XBE = 64 * 1024 * 1024


def xbe_read(x: bytes, va: int, length: int) -> bytes:
    """``length`` bytes at virtual address ``va`` from the XBE image ``x``
    (section headers: flags, VA, virtual size, file offset, file size)."""
    if len(x) < 0x124 or x[:4] != b"XBEH":
        raise ValueError("not an XBE file")
    base, = struct.unpack_from("<I", x, 0x104)
    count, = struct.unpack_from("<I", x, 0x11C)
    headers, = struct.unpack_from("<I", x, 0x120)
    if headers < base or count > 64:
        raise ValueError("bad XBE section table")
    headers -= base
    for i in range(count):
        off = headers + i * 0x38
        if off + 20 > len(x):
            raise ValueError("bad XBE section table")
        _flags, sva, _vsize, raw, rsize = struct.unpack_from("<5I", x, off)
        if sva <= va and va - sva + length <= rsize and raw + (va - sva) + length <= len(x):
            start = raw + (va - sva)
            return x[start:start + length]
    raise ValueError("address 0x%X not in the XBE" % va)


def extract(xbe_path: str) -> bytes:
    if os.path.getsize(xbe_path) > MAX_XBE:
        raise ValueError("file too large for loc.xbe")
    with open(xbe_path, "rb") as f:
        x = f.read()
    block = xbe_read(x, TAB_VA, TAB_LEN)
    if hashlib.sha256(block).hexdigest() != TAB_SHA256:
        raise ValueError("table block does not match (another game version?)")
    return block


def write_atomic(path: str, data: bytes) -> None:
    d = os.path.dirname(os.path.abspath(path))
    fd, tmp = tempfile.mkstemp(prefix=".theatre-", dir=d)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.chmod(tmp, 0o644)
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("xbe", help="the operator's loc.xbe (read only)")
    ap.add_argument("out", help="data file for [public] theatre_tables")
    a = ap.parse_args()
    try:
        block = extract(a.xbe)
    except (OSError, ValueError, struct.error) as e:
        print("theatre_tables: %s" % e, file=sys.stderr)
        return 1
    write_atomic(a.out, block)
    print("theatre_tables: %d bytes written to %s (SHA-256 ok)" % (len(block), a.out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
