#!/usr/bin/env python3
"""Generate the macOS Adobe-Japan1 fallback from Unicode's IVD_Sequences.txt."""

import argparse
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data", type=Path, help="Unicode IVD_Sequences.txt")
    parser.add_argument("--output", type=Path, default=(
        Path(__file__).resolve().parents[1] / "crates/gui/assets/adobe-japan1-ivs.bin"
    ))
    args = parser.parse_args()
    mappings = {}
    for line in args.data.read_text(encoding="utf-8").splitlines():
        record = line.partition("#")[0].strip()
        if not record:
            continue
        sequence, collection, identifier = map(str.strip, record.split(";"))
        if collection != "Adobe-Japan1":
            continue
        base, selector = (int(code, 16) for code in sequence.split())
        if not (0 <= base <= 0x10FFFF and 0xE0100 <= selector <= 0xE01EF):
            raise ValueError(f"Invalid Adobe-Japan1 sequence: {line}")
        if not identifier.startswith("CID+"):
            raise ValueError(f"Invalid Adobe-Japan1 identifier: {line}")
        cid = int(identifier.removeprefix("CID+"))
        if (base, selector) in mappings or not 0 < cid <= 0xFFFF:
            raise ValueError(f"Duplicate Adobe-Japan1 sequence or invalid CID: {line}")
        mappings[base, selector] = cid

    if not mappings:
        raise ValueError("No Adobe-Japan1 sequences found")
    output = bytearray()
    for (base, selector), cid in sorted(mappings.items()):
        output.extend(base.to_bytes(3, "big"))
        output.append(selector - 0xE0100)
        output.extend(cid.to_bytes(2, "big"))
    args.output.write_bytes(output)


if __name__ == "__main__":
    main()
