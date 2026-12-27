#!/usr/bin/env python3
"""Repository-wide privacy, secret-hygiene, and no-local-recorder scanner.

Checks tracked and untracked non-ignored files in the repository for:
  1. Forbidden local meeting recorder symbols/UI strings (AGENTS.md Hard Rule #1).
  2. Generic accidental secret leaks (PEM private keys, raw WebTicket headers).
  3. Optional external private blocklist patterns loaded from `$CONFLUX_PRIVACY_BLOCKLIST`
     (a local newline-delimited regex file kept strictly outside VCS).

Zero third-party domains, hostnames, IPs, room IDs, or credentials are embedded in this file.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

FORBIDDEN_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    (
        "local meeting recorder symbol",
        re.compile(r"\b(local_?record|record_meeting|start_recording)\b", re.IGNORECASE),
    ),
    (
        "private key PEM header",
        re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----"),
    ),
    (
        "hardcoded WebTicket secret",
        re.compile(r"X-MS-WebTicket:\s*cwt=[A-Za-z0-9+/=_-]{24,}", re.IGNORECASE),
    ),
]

# Paths excluded from scanning (self, lockfile, binary/media assets, local dev docker tests)
SKIP_PREFIXES = (
    "scripts/privacy_scan.py",
    "Cargo.lock",
    "target/",
    ".git/",
)
SKIP_EXTENSIONS = {
    ".png",
    ".jpg",
    ".jpeg",
    ".webp",
    ".gif",
    ".ico",
    ".svg",
    ".ivf",
    ".onnx",
    ".tar",
    ".gz",
    ".deb",
    ".woff",
    ".woff2",
    ".ttf",
    ".pyc",
}


def list_repo_files() -> list[Path]:
    try:
        out = subprocess.check_output(
            [
                "git",
                "-c",
                f"safe.directory={ROOT}",
                "ls-files",
                "-co",
                "--exclude-standard",
                "-z",
            ],
            cwd=ROOT,
            stderr=subprocess.DEVNULL,
        )
        raw_rels = [raw.decode("utf-8", errors="replace") for raw in out.split(b"\0") if raw]
    except (subprocess.CalledProcessError, FileNotFoundError):
        raw_rels = [
            p.relative_to(ROOT).as_posix()
            for p in ROOT.rglob("*")
            if p.is_file()
        ]
    paths: list[Path] = []
    for rel in raw_rels:
        if any(rel == p or rel.startswith(p) for p in SKIP_PREFIXES):
            continue
        p = ROOT / rel
        if p.suffix.lower() in SKIP_EXTENSIONS or not p.is_file():
            continue
        paths.append(p)
    return paths


def load_external_blocklist() -> list[tuple[str, re.Pattern[str]]]:
    extra_path = os.environ.get("CONFLUX_PRIVACY_BLOCKLIST", "").strip()
    if not extra_path:
        return []
    path = Path(extra_path)
    if not path.is_file():
        print(f"ERROR: CONFLUX_PRIVACY_BLOCKLIST file not found: {extra_path}", file=sys.stderr)
        sys.exit(2)
    patterns: list[tuple[str, re.Pattern[str]]] = []
    for idx, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        patterns.append((f"external blocklist line {idx}", re.compile(stripped, re.IGNORECASE)))
    return patterns


def main() -> int:
    patterns = FORBIDDEN_PATTERNS + load_external_blocklist()
    violations: list[str] = []

    for path in list_repo_files():
        rel = path.relative_to(ROOT).as_posix()
        try:
            text = path.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        for lineno, line in enumerate(text.splitlines(), start=1):
            for label, rx in patterns:
                if rx.search(line):
                    violations.append(f"  {rel}:{lineno}: matched {label}")

    if violations:
        print("ERROR: Privacy / secret / recorder policy violations found:", file=sys.stderr)
        for v in violations[:50]:
            print(v, file=sys.stderr)
        if len(violations) > 50:
            print(f"  ... and {len(violations) - 50} more", file=sys.stderr)
        return 1

    print("PRIVACY_AND_RECORDER_SCAN_CLEAN")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
