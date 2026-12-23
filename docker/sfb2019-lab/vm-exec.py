#!/usr/bin/env python3
"""Headless QEMU Guest Agent helper for orchestrating the local SfB lab VM."""

import argparse
import base64
import json
import subprocess
import sys
import time


def qga(vm: str, payload: dict) -> dict:
    proc = subprocess.run(
        ["virsh", "--connect", "qemu:///system", "qemu-agent-command", vm, json.dumps(payload)],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(proc.stderr.strip() or f"virsh exited {proc.returncode}")
    return json.loads(proc.stdout)


def run_ps(vm: str, script: str, timeout: int) -> int:
    encoded = base64.b64encode(script.encode("utf-16-le")).decode("ascii")
    res = qga(
        vm,
        {
            "execute": "guest-exec",
            "arguments": {
                "path": "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
                "arg": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-EncodedCommand", encoded],
                "capture-output": True,
            },
        },
    )
    pid = res["return"]["pid"]
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        st = qga(vm, {"execute": "guest-exec-status", "arguments": {"pid": pid}})["return"]
        if st.get("exited"):
            out = base64.b64decode(st.get("out-data", "")).decode("utf-8", errors="replace")
            err = base64.b64decode(st.get("err-data", "")).decode("utf-8", errors="replace")
            if out:
                sys.stdout.write(out)
                if not out.endswith("\n"):
                    sys.stdout.write("\n")
            if err:
                sys.stderr.write(err)
                if not err.endswith("\n"):
                    sys.stderr.write("\n")
            return int(st.get("exitcode", 0))
        time.sleep(2)
    raise TimeoutError(f"Guest command (pid {pid}) timed out after {timeout}s")


def pull_file(vm: str, guest_path: str, host_path: str) -> None:
    handle = qga(
        vm,
        {"execute": "guest-file-open", "arguments": {"path": guest_path, "mode": "rb"}},
    )["return"]
    try:
        chunks = []
        while True:
            rd = qga(
                vm,
                {"execute": "guest-file-read", "arguments": {"handle": handle, "count": 65536}},
            )["return"]
            if rd.get("buf-b64"):
                chunks.append(base64.b64decode(rd["buf-b64"]))
            if rd.get("eof"):
                break
        with open(host_path, "wb") as f:
            for c in chunks:
                f.write(c)
    finally:
        qga(vm, {"execute": "guest-file-close", "arguments": {"handle": handle}})


def push_file(vm: str, host_path: str, guest_path: str) -> None:
    with open(host_path, "rb") as f:
        data = f.read()
    handle = qga(
        vm,
        {"execute": "guest-file-open", "arguments": {"path": guest_path, "mode": "wb"}},
    )["return"]
    try:
        for i in range(0, len(data), 32768):
            chunk = base64.b64encode(data[i : i + 32768]).decode("ascii")
            qga(
                vm,
                {"execute": "guest-file-write", "arguments": {"handle": handle, "buf-b64": chunk}},
            )
    finally:
        qga(vm, {"execute": "guest-file-close", "arguments": {"handle": handle}})


def run_ps_as_admin(vm: str, script: str, password: str, user: str, timeout: int, interactive: bool = False) -> int:
    # Stage script to C:\conflux-task.ps1 via guest-file-write, run via one-shot Scheduled Task
    # under SFB\Administrator (full Kerberos TGT / Enterprise+Schema Admin token), stream log back.
    wrapper = (
        "$ErrorActionPreference = 'Stop'\n"
        "$ProgressPreference = 'SilentlyContinue'\n"
        "$code = 0\n"
        "try {\n"
        + script
        + "\n} catch {\n"
        "  $_ | Out-String | Add-Content -Path 'C:\\conflux-task.err'\n"
        "  $code = 1\n"
        "} finally {\n"
        "  Set-Content -Path 'C:\\conflux-task.rc' -Value $code -Encoding Ascii\n"
        "}\n"
        "exit $code\n"
    )
    # Write C:\conflux-task.ps1
    handle = qga(
        vm,
        {"execute": "guest-file-open", "arguments": {"path": "C:\\conflux-task.ps1", "mode": "wb"}},
    )["return"]
    try:
        raw = wrapper.encode("utf-8")
        for i in range(0, len(raw), 32768):
            chunk = base64.b64encode(raw[i : i + 32768]).decode("ascii")
            qga(vm, {"execute": "guest-file-write", "arguments": {"handle": handle, "buf-b64": chunk}})
    finally:
        qga(vm, {"execute": "guest-file-close", "arguments": {"handle": handle}})

    pw_b64 = base64.b64encode(password.encode("utf-8")).decode("ascii")
    launcher = f"""
$ProgressPreference = 'SilentlyContinue'
$ErrorActionPreference = 'Stop'
Remove-Item 'C:\\conflux-task.out','C:\\conflux-task.err','C:\\conflux-task.rc' -Force -ErrorAction SilentlyContinue
$pw = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{pw_b64}'))
$taskName = 'ConfluxLabRunner'
Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
$action = New-ScheduledTaskAction -Execute 'C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe' -Argument '-NoProfile -ExecutionPolicy Bypass -Command "& ''C:\\conflux-task.ps1'' *> ''C:\\conflux-task.out''"'
{("$principal = New-ScheduledTaskPrincipal -UserId '" + user + "' -LogonType Interactive -RunLevel Highest; Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Force | Out-Null") if interactive else ("Register-ScheduledTask -TaskName $taskName -Action $action -User '" + user + "' -Password $pw -RunLevel Highest -Force | Out-Null")}
Start-ScheduledTask -TaskName $taskName
$deadline = (Get-Date).AddSeconds({timeout})
while ((Get-Date) -lt $deadline) {{
    if (Test-Path 'C:\\conflux-task.rc') {{ break }}
    $info = Get-ScheduledTaskInfo -TaskName $taskName -ErrorAction SilentlyContinue
    $state = (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue).State
    if ($state -eq 'Ready' -and $info.LastTaskResult -ne 267009) {{ break }}
    Start-Sleep -Seconds 2
}}
Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
if (Test-Path 'C:\\conflux-task.out') {{ Get-Content 'C:\\conflux-task.out' }}
if (Test-Path 'C:\\conflux-task.err') {{ [Console]::Error.WriteLine((Get-Content 'C:\\conflux-task.err' -Raw)) }}
$rc = if (Test-Path 'C:\\conflux-task.rc') {{ [int](Get-Content 'C:\\conflux-task.rc' -Raw).Trim() }} else {{ 1 }}
exit $rc
"""
    return run_ps(vm, launcher, timeout + 30)


def main() -> int:
    ap = argparse.ArgumentParser(description="Orchestrate sfb2019-lab via QEMU Guest Agent")
    ap.add_argument("--vm", default="sfb2019-lab")
    ap.add_argument("--timeout", type=int, default=600)
    ap.add_argument("--as-admin", metavar="PASS_FILE", help="Run --ps/--ps-file as SFB\\Administrator via Scheduled Task")
    ap.add_argument("--interactive", action="store_true", help="Run scheduled task in active desktop Session 1 (for UIAutomation)")
    ap.add_argument("--admin-user", default="SFB\\Administrator")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--ping", action="store_true")
    g.add_argument("--ps", help="Inline PowerShell script to run")
    g.add_argument("--ps-file", help="Local PowerShell file to run")
    g.add_argument("--pull", nargs=2, metavar=("GUEST_PATH", "HOST_PATH"))
    g.add_argument("--push", nargs=2, metavar=("HOST_PATH", "GUEST_PATH"))
    args = ap.parse_args()

    if args.ping:
        qga(args.vm, {"execute": "guest-ping"})
        print("QGA_OK")
        return 0
    if args.ps is not None:
        if args.as_admin:
            with open(args.as_admin, "r", encoding="utf-8") as f:
                pw = f.read().strip()
            return run_ps_as_admin(args.vm, args.ps, pw, args.admin_user, args.timeout, args.interactive)
        return run_ps(args.vm, args.ps, args.timeout)
    if args.ps_file is not None:
        with open(args.ps_file, "r", encoding="utf-8") as f:
            script = f.read()
        if args.as_admin:
            with open(args.as_admin, "r", encoding="utf-8") as f:
                pw = f.read().strip()
            return run_ps_as_admin(args.vm, script, pw, args.admin_user, args.timeout, args.interactive)
        return run_ps(args.vm, script, args.timeout)
    if args.pull:
        pull_file(args.vm, args.pull[0], args.pull[1])
        print(f"PULLED {args.pull[0]} -> {args.pull[1]}")
        return 0
    if args.push:
        push_file(args.vm, args.push[0], args.push[1])
        print(f"PUSHED {args.push[0]} -> {args.push[1]}")
        return 0
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        sys.exit(1)
