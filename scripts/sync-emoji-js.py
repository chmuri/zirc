#!/usr/bin/env python3
"""Generate the offline emoji frontend catalog from the pinned Rust TSV.

No network access is used.  The output is deterministic and contains only
JSON-like JavaScript data, never executable third-party code.
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "crates/irc-format/data/emoji.tsv"
OUTPUT = ROOT / "crates/irc-ui/assets/js/emoji-catalog.js"
VERSION = "Unicode Emoji 15.1"


def load_catalog() -> list[dict[str, object]]:
    entries: list[dict[str, object]] = []
    aliases: set[str] = set()
    for line_no, raw in enumerate(SOURCE.read_text(encoding="utf-8").splitlines(), 1):
        if not raw:
            continue
        fields = raw.split("\t")
        if len(fields) != 5:
            raise SystemExit(f"{SOURCE}:{line_no}: expected 5 TSV fields")
        alias, sequence, category, tags, nsfw_text = fields
        if alias in aliases:
            raise SystemExit(f"{SOURCE}:{line_no}: duplicate alias {alias}")
        aliases.add(alias)
        entries.append({
            "alias": alias,
            "sequence": sequence,
            "category": category,
            "tags": tags,
            "nsfw": nsfw_text == "true",
        })
    if len(entries) < 3773:
        raise SystemExit(f"catalog incomplete: {len(entries)} entries")
    return entries


def render(entries: list[dict[str, object]]) -> str:
    payload = json.dumps(entries, ensure_ascii=False, separators=(",", ":"))
    digest = hashlib.sha256(SOURCE.read_bytes()).hexdigest()
    return (
        "\"use strict\";\n"
        "window.zircEmojiCatalog = Object.freeze({\n"
        f"  version: {json.dumps(VERSION)},\n"
        f"  sourceSha256: {json.dumps(digest)},\n"
        f"  entries: Object.freeze({payload})\n"
        "});\n"
    )


def main() -> int:
    entries = load_catalog()
    output = render(entries)
    if "--check" in sys.argv:
        if not OUTPUT.exists():
            raise SystemExit(f"missing generated file: {OUTPUT}")
        if OUTPUT.read_text(encoding="utf-8") != output:
            raise SystemExit("emoji catalog is stale; run python3 scripts/sync-emoji-js.py")
        print(f"emoji catalog OK: {len(entries)} entries")
        return 0
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_text(output, encoding="utf-8", newline="\n")
    print(f"generated {OUTPUT}: {len(entries)} entries")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
