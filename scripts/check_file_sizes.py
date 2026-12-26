#!/usr/bin/env python3
"""Enforce AI-friendly Rust source file sizes across `crates/`.

Every new `.rs` file must stay at or below `DEFAULT_MAX_LINES` (950 LOC).
Existing files above that limit are tracked in `LEGACY_CAPS` as a strict
one-way ratchet so no monolith can grow back.
"""

from pathlib import Path
import sys

DEFAULT_MAX_LINES = 950

# Existing files above DEFAULT_MAX_LINES (ratchet caps; all 19 legacy monoliths have been split!).
LEGACY_CAPS: dict[str, int] = {}


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    crates_dir = repo_root / "crates"
    violations: list[str] = []
    stale_entries: list[str] = []

    seen: set[str] = set()
    for rs_file in sorted(crates_dir.rglob("*.rs")):
        rel = rs_file.relative_to(repo_root).as_posix()
        seen.add(rel)
        with rs_file.open("r", encoding="utf-8") as fh:
            lines = sum(1 for _ in fh)
        cap = LEGACY_CAPS.get(rel, DEFAULT_MAX_LINES)
        if lines > cap:
            violations.append(
                f"  {rel}: {lines} lines (limit {cap}) — split into focused sibling modules"
            )
        elif rel in LEGACY_CAPS and lines <= DEFAULT_MAX_LINES:
            stale_entries.append(
                f"  {rel}: now {lines} lines (<= {DEFAULT_MAX_LINES}) — remove from LEGACY_CAPS"
            )

    for rel in sorted(LEGACY_CAPS):
        if rel not in seen:
            stale_entries.append(
                f"  {rel}: file removed/split — remove from LEGACY_CAPS"
            )

    if violations:
        print("FILE SIZE GUARDRAIL FAILED:", file=sys.stderr)
        for v in violations:
            print(v, file=sys.stderr)
        return 1

    if stale_entries:
        print("FILE SIZE RATCHET REMINDER (tighten scripts/check_file_sizes.py):", file=sys.stderr)
        for s in stale_entries:
            print(s, file=sys.stderr)
        return 1

    print(
        f"FILE_SIZE_CHECK_OK ({len(seen)} Rust files checked; "
        f"default cap {DEFAULT_MAX_LINES}, legacy ratchet {len(LEGACY_CAPS)})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
