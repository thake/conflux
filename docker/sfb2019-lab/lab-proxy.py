#!/usr/bin/env python3
"""Minimal localhost HTTP CONNECT proxy mapping *.sfb.lab -> sfb-fe (192.168.122.51).

Allows Conflux, curl, and test harnesses to reach the local SfB Server SE lab over
strict TLS (SSL_CERT_FILE=sfb-lab-ca.crt) without modifying /etc/hosts or needing root.
"""

import argparse
import asyncio
import os


async def pipe(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
    try:
        while True:
            chunk = await reader.read(65536)
            if not chunk:
                break
            writer.write(chunk)
            await writer.drain()
    except Exception:
        pass
    finally:
        try:
            writer.close()
        except Exception:
            pass


async def handle_client(
    reader: asyncio.StreamReader,
    writer: asyncio.StreamWriter,
    fe_ip: str,
    dc_ip: str,
) -> None:
    try:
        line = await asyncio.wait_for(reader.readline(), timeout=15)
        if not line:
            writer.close()
            return
        parts = line.decode("latin1").strip().split()
        if len(parts) < 2 or parts[0].upper() != "CONNECT":
            writer.write(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")
            await writer.drain()
            writer.close()
            return
        # Drain remaining request headers
        while True:
            hdr = await asyncio.wait_for(reader.readline(), timeout=15)
            if not hdr or hdr in (b"\r\n", b"\n"):
                break

        target = parts[1]
        if ":" in target:
            host, port_s = target.rsplit(":", 1)
            port = int(port_s)
        else:
            host, port = target, 443

        host_l = host.lower().rstrip(".")
        connect_port = port
        if host_l == "sfb01.sfb.lab":
            connect_host = dc_ip
        elif host_l in {"webext.sfb.lab", "meet.sfb.lab", "dialin.sfb.lab", "lyncdiscover.sfb.lab"}:
            connect_host = fe_ip
            if port == 443:
                connect_port = 4443
        elif host_l == "sfb.lab" or host_l.endswith(".sfb.lab"):
            connect_host = fe_ip
        else:
            connect_host = host

        up_reader, up_writer = await asyncio.wait_for(
            asyncio.open_connection(connect_host, connect_port), timeout=15
        )
        writer.write(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        await writer.drain()

        await asyncio.gather(pipe(reader, up_writer), pipe(up_reader, writer))
    except Exception:
        try:
            writer.write(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
            await writer.drain()
        except Exception:
            pass
    finally:
        try:
            writer.close()
        except Exception:
            pass


async def run_server(port: int, fe_ip: str, dc_ip: str) -> None:
    server = await asyncio.start_server(
        lambda r, w: handle_client(r, w, fe_ip, dc_ip), "127.0.0.1", port
    )
    print(f"SFB_LAB_PROXY_READY http://127.0.0.1:{port} (*.sfb.lab -> {fe_ip})", flush=True)
    async with server:
        await server.serve_forever()


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=int(os.environ.get("SFB_LAB_PROXY_PORT", "18080")))
    ap.add_argument("--fe-ip", default=os.environ.get("SFB_FE_IP", "192.168.122.51"))
    ap.add_argument("--dc-ip", default=os.environ.get("SFB_DC_IP", "192.168.122.50"))
    args = ap.parse_args()
    asyncio.run(run_server(args.port, args.fe_ip, args.dc_ip))


if __name__ == "__main__":
    main()
