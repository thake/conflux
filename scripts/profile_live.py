#!/usr/bin/env python3
"""One-shot live telemetry capture for a running `conflux` process.

Samples accurate delta per-thread CPU% from `/proc/<pid>/task/*/stat` over a
configurable window (default 10 s), reports process memory/FD/GPU env summary,
and prints a secret-redacted tail of recent logs (if a log file is supplied).
Never captures or records any meeting audio or video.
"""

from __future__ import annotations

import os
import re
import sys
import time
from pathlib import Path

SECRET_RE = re.compile(
    r"((?:[?&#]|^|\b)(?:jwt|token|access_token|passcode|password|secret|key|auth|e2ee)=)([^&\s#\"']+)",
    re.IGNORECASE,
)


def redact(text: str) -> str:
    return SECRET_RE.sub(r"\1<REDACTED>", text)


def find_conflux_pids() -> list[int]:
    pids: list[int] = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            comm = (entry / "comm").read_text(errors="ignore").strip()
            cmdline = (entry / "cmdline").read_bytes().replace(b"\x00", b" ").decode("utf-8", "ignore")
        except OSError:
            continue
        if comm == "conflux" or ("/conflux" in cmdline and "profile_live.py" not in cmdline and "conflux-cli" not in cmdline):
            pids.append(int(entry.name))
    return sorted(pids)


def read_thread_ticks(pid: int) -> dict[int, tuple[str, int, int]]:
    out: dict[int, tuple[str, int, int]] = {}
    task_dir = Path(f"/proc/{pid}/task")
    if not task_dir.exists():
        return out
    for tdir in task_dir.iterdir():
        if not tdir.name.isdigit():
            continue
        tid = int(tdir.name)
        try:
            stat = (tdir / "stat").read_text(errors="ignore")
            lparen = stat.find("(")
            rparen = stat.rfind(")")
            if lparen < 0 or rparen < 0:
                continue
            name = stat[lparen + 1 : rparen]
            fields = stat[rparen + 2 :].split()
            utime = int(fields[11])
            stime = int(fields[12])
            out[tid] = (name, utime, stime)
        except (OSError, IndexError, ValueError):
            continue
    return out


def read_status_summary(pid: int) -> dict[str, str]:
    wanted = {"VmRSS", "VmSize", "VmSwap", "Threads"}
    res: dict[str, str] = {}
    try:
        for line in Path(f"/proc/{pid}/status").read_text(errors="ignore").splitlines():
            if ":" in line:
                k, v = line.split(":", 1)
                if k in wanted:
                    res[k] = v.strip()
    except OSError:
        pass
    return res


def read_env_subset(pid: int) -> dict[str, str]:
    keys = {
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "GSK_RENDERER",
        "CONFLUX_HW_ACCEL",
        "CONFLUX_VIDEO_CODEC",
        "LIBVA_DRIVER_NAME",
        "PIPEWIRE_REMOTE",
    }
    res: dict[str, str] = {}
    try:
        raw = Path(f"/proc/{pid}/environ").read_bytes().split(b"\x00")
        for item in raw:
            if b"=" in item:
                k, v = item.decode("utf-8", "ignore").split("=", 1)
                if k in keys:
                    res[k] = v
    except OSError:
        pass
    return res


def main() -> int:
    duration = float(os.environ.get("PROFILE_SECS", "10"))
    if len(sys.argv) >= 2:
        try:
            duration = max(1.0, float(sys.argv[1]))
        except ValueError:
            print(f"Usage: {sys.argv[0]} [duration_secs] [pid]", file=sys.stderr)
            return 2

    if len(sys.argv) >= 3:
        pid = int(sys.argv[2])
    else:
        pids = find_conflux_pids()
        if not pids:
            print("No running `conflux` process found. Start Conflux first and re-run.", file=sys.stderr)
            return 1
        if len(pids) > 1:
            print(f"Found multiple conflux PIDs {pids}; profiling newest PID {pids[-1]}.")
        pid = pids[-1]

    clk_tck = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
    ncpu = os.cpu_count() or 1
    print(f"=== Conflux Live Telemetry Snapshot (PID {pid}, window {duration:.1f}s, {ncpu} logical CPUs) ===")
    env_sub = read_env_subset(pid)
    if env_sub:
        print("Env:", ", ".join(f"{k}={v}" for k, v in sorted(env_sub.items())))

    t0 = time.monotonic()
    snap0 = read_thread_ticks(pid)
    time.sleep(duration)
    elapsed = max(0.01, time.monotonic() - t0)
    snap1 = read_thread_ticks(pid)

    if not snap1:
        print(f"Process {pid} exited before sampling completed.", file=sys.stderr)
        return 1

    status = read_status_summary(pid)
    try:
        fd_count = len(list(Path(f"/proc/{pid}/fd").iterdir()))
    except OSError:
        fd_count = -1

    rows: list[tuple[float, float, float, int, str]] = []
    total_cpu = 0.0
    for tid, (name, u1, s1) in snap1.items():
        _, u0, s0 = snap0.get(tid, (name, u1, s1))
        du = max(0, u1 - u0)
        ds = max(0, s1 - s0)
        user_pct = 100.0 * (du / clk_tck) / elapsed
        sys_pct = 100.0 * (ds / clk_tck) / elapsed
        tot_pct = user_pct + sys_pct
        total_cpu += tot_pct
        rows.append((tot_pct, user_pct, sys_pct, tid, name))

    rows.sort(key=lambda r: r[0], reverse=True)
    print(
        f"Total CPU: {total_cpu:.1f}% (of {ncpu * 100}% max) | "
        f"RSS: {status.get('VmRSS', '?')} | Threads: {status.get('Threads', '?')} | Open FDs: {fd_count}"
    )
    print("\nTop 20 threads by delta CPU%:")
    print(f"  {'CPU%':>6}  {'USR%':>6}  {'SYS%':>6}  {'TID':>8}  THREAD")
    for tot, usr, sys_p, tid, name in rows[:20]:
        if tot < 0.1:
            continue
        print(f"  {tot:6.1f}  {usr:6.1f}  {sys_p:6.1f}  {tid:8d}  {name}")

    log_path = os.environ.get("CONFLUX_LOG_FILE")
    if log_path and Path(log_path).is_file():
        print(f"\nRecent redacted log tail ({log_path}):")
        lines = Path(log_path).read_text(errors="ignore").splitlines()[-40:]
        for line in lines:
            print(" ", redact(line))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
