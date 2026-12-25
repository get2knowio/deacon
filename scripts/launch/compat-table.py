#!/usr/bin/env python3
"""Print the per-area status table of parity/SPEC_STATUS.md as markdown.

Used to regenerate docs/launch/COMPATIBILITY.md at a release commit, so the
compatibility report is derived from the ledger rather than retyped:

    python3 scripts/launch/compat-table.py [path/to/SPEC_STATUS.md]

Exits 1 if the per-area rows do not add up to the ledger's own summary total.
"""

import collections
import re
import sys
from pathlib import Path

COLUMNS = [
    ("matches the reference", "Matches"),
    ("follows-spec", "deacon follows the spec, reference deviates"),
    ("documented choice", "Documented choice"),
    ("deacon extension", "Extension"),
    ("open nonconformance", "Open gap"),
]


def status_key(text):
    if text.startswith("deacon follows the spec"):
        return "follows-spec"
    return text


def main():
    path = Path(sys.argv[1] if len(sys.argv) > 1 else "parity/SPEC_STATUS.md")
    lines = path.read_text(encoding="utf-8").split("\n")
    summary = re.search(r"Of \*\*(\d+) recorded behaviors\*\*", "\n".join(lines))
    start = next(i for i, l in enumerate(lines) if l.startswith("## Behaviors by area"))
    counts = collections.defaultdict(collections.Counter)
    area = None
    for line in lines[start:]:
        m = re.match(r"### `(.+)`", line)
        if m:
            area = m.group(1)
            continue
        if area and line.startswith("| ") and not line.startswith(("| Behavior", "|---")):
            cols = [c.strip() for c in line.strip().strip("|").split("|")]
            if len(cols) > 1:
                counts[area][status_key(cols[1])] += 1
    print("| Area | " + " | ".join(label for _, label in COLUMNS) + " | Total |")
    print("|---|" + "---|" * (len(COLUMNS) + 1))
    total = collections.Counter()
    for name in sorted(counts):
        row = counts[name]
        total += row
        cells = [str(row.get(key, 0) or "") for key, _ in COLUMNS]
        print(f"| `{name}` | " + " | ".join(cells) + f" | {sum(row.values())} |")
    cells = [f"**{total.get(key, 0)}**" for key, _ in COLUMNS]
    grand = sum(total.values())
    print("| **All** | " + " | ".join(cells) + f" | **{grand}** |")
    unknown = set(total) - {key for key, _ in COLUMNS}
    if unknown:
        print(f"unrecognized statuses: {sorted(unknown)}", file=sys.stderr)
        return 1
    if summary and int(summary.group(1)) != grand:
        print(f"rows add up to {grand}, summary says {summary.group(1)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
