#!/usr/bin/env python3
"""Mitmproxy in-memory anonymizing wire-tap addon ("Record Once, Blind-Audit Forever").

Records every inbound HTTP request (exact header order & casing, HTTP version,
method, scrubbed path/query, scrubbed JSON/form/SDP body) and WebSocket upgrade
& message frames into a 100% anonymized JSONL trace file.

ALL sensitive identifiers (target domains, IPs, JWTs, bearer tokens, cookies,
passcodes, secrets, room IDs, SIP URIs, display names, SDP ICE creds/keys) are
deterministically scrubbed IN MEMORY before a single byte hits disk.

Usage with mitmdump:
  WIRETAP_OUT=/tmp/trace.jsonl WIRETAP_REDACT="host1,room1,pass1" \
    uvx --from mitmproxy mitmdump -q -p 8888 -s scripts/mitm_anonymize_addon.py

Self-test:
  python3 scripts/mitm_anonymize_addon.py --self-test
"""

from __future__ import annotations

import base64
import ipaddress
import json
import os
import re
import sys
import time
from urllib.parse import parse_qsl, unquote, urlparse

SENSITIVE_QUERY_KEYS = {
    "secret",
    "passcode",
    "password",
    "jwt",
    "token",
    "access_token",
    "sessiontoken",
    "id",
    "code",
    "key",
    "auth",
    "conferencekey",
}

SENSITIVE_JSON_KEYS = {
    "jwt",
    "token",
    "access_token",
    "secret",
    "passcode",
    "password",
    "credential",
    "username",
    "conferencekey",
    "conferenceuri",
    "onlinemeetinguri",
    "displayname",
    "anonymousdisplayname",
    "name",
    "callid",
    "numericid",
    "uri",
    "target",
    "ms_rtc_identity",
    "sipuri",
    "message",
    "body",
    "text",
    "usernamefragment",
    "participantguid",
    "callguid",
}

JWT_RE = re.compile(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")
SIP_RE = re.compile(r"\bsip:[^\s\"'<>;,]+", re.IGNORECASE)
IPV4_RE = re.compile(r"\b(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\b")
IPV6_RE = re.compile(
    r"(?<![A-Za-z0-9:])(?:[0-9a-fA-F]{0,4}:){2,7}[0-9a-fA-F]{0,4}(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9:])"
)
HOST_DOMAIN_RE = re.compile(
    r"\b([a-zA-Z0-9-]+\.)+(?:gov|de|edu|org|com|net|au|uk|eu|ch|at|fr|nl|int|it|es|se|ca|mil|io|cloud|app|local|internal|corp|lan)(?:\.[a-z]{2})?\b",
    re.IGNORECASE,
)
XML_SECRET_TAG_RE = re.compile(
    r"(<(?:[A-Za-z0-9_-]+:)?(?:Username|Password|BinarySecret|WebTicket|ProofToken|BinarySecurityToken|UserToken|CipherValue|EncryptedData)[^>]*>)([^<]+)(</[^>]+>)",
    re.IGNORECASE,
)
CWT_RE = re.compile(r"\bcwt=[A-Za-z0-9+/=_%-]{16,}(?![A-Za-z0-9+/=_%-])", re.IGNORECASE)
URL_HOST_RE = re.compile(r"(https?://)([^/:\s\"'<]+)", re.IGNORECASE)


class Anonymizer:
    def __init__(self, extra_redacts: list[str] | None = None) -> None:
        # Sort longest-first so shorter prefixes never leak longer suffixes (e.g., "alice" vs "alice.smith")
        self.extra_redacts = sorted(
            {x.strip() for x in (extra_redacts or []) if len(x.strip()) >= 3},
            key=len,
            reverse=True,
        )
        self.maps: dict[str, dict[str, str]] = {
            "tok": {},
            "jwt": {},
            "cookie": {},
            "ip": {},
            "val": {},
            "sip": {},
            "host": {},
        }

    def _tag(self, bucket: str, raw: str) -> str:
        m = self.maps[bucket]
        if raw not in m:
            if bucket == "ip":
                m[raw] = f"198.51.100.{len(m) + 1}"
            elif bucket == "host":
                m[raw] = f"host-{len(m) + 1}.example.test"
            else:
                m[raw] = f"{bucket}_{len(m) + 1:02d}"
        return m[raw]

    def scrub_string(self, s: str) -> str:
        if not s:
            return s
        out = s

        # 1. Explicit caller-supplied sensitive literals (hostnames, room IDs, passcodes, names),
        #    unconditionally case-insensitive so mixed-case occurrences cannot bypass redaction.
        for lit in self.extra_redacts:
            if lit.lower() in out.lower():
                out = re.sub(re.escape(lit), self._tag("val", lit), out, flags=re.IGNORECASE)

        # 2. JWTs & Compressed Web Tickets (SfB cwt=...)
        out = JWT_RE.sub(lambda m: self._tag("jwt", m.group(0)), out)
        out = CWT_RE.sub(lambda m: f"cwt={self._tag('tok', m.group(0))}", out)

        # 2b. SOAP / WS-Trust XML secret elements (<Username>, <Password>, <BinarySecret>, ...)
        out = XML_SECRET_TAG_RE.sub(
            lambda m: f"{m.group(1)}{self._tag('tok', m.group(2))}{m.group(3)}",
            out,
        )

        # 3. SIP URIs
        out = SIP_RE.sub(lambda m: f"sip:{self._tag('sip', m.group(0))}@example.test", out)

        # 3b. Any http(s)://host inside XML/SOAP/text bodies (except standard XML schema namespaces)
        def repl_url_host(m: re.Match[str]) -> str:
            h = m.group(2)
            hl = h.lower()
            if hl.endswith(".example.test") or hl in {
                "www.w3.org",
                "schemas.microsoft.com",
                "schemas.xmlsoap.org",
                "docs.oasis-open.org",
                "127.0.0.1",
                "localhost",
            }:
                return m.group(0)
            return f"{m.group(1)}{self._tag('host', hl)}"

        out = URL_HOST_RE.sub(repl_url_host, out)

        # 4. Data URIs carrying SDP (SfB UCWA)
        if out.startswith("data:application/sdp;"):
            idx = out.find(",")
            if idx > 0:
                prefix = out[: idx + 1]
                raw_payload = out[idx + 1 :]
                if ";base64" in prefix:
                    try:
                        decoded = base64.b64decode(raw_payload).decode("utf-8", errors="replace")
                        return f"{prefix}[SDP_BASE64:\n{self.scrub_sdp(decoded)}]"
                    except Exception:
                        return f"{prefix}{self._tag('tok', raw_payload)}"
                return f"{prefix}{self.scrub_sdp(unquote(raw_payload))}"

        # 5. Any remaining real FQDNs (except synthetic *.example.test and standard RFC URIs like w3.org)
        def repl_host(m: re.Match[str]) -> str:
            h = m.group(0)
            hl = h.lower()
            if hl.endswith(".example.test") or hl in {"www.w3.org", "schemas.microsoft.com"}:
                return h
            return self._tag("host", hl)

        out = HOST_DOMAIN_RE.sub(repl_host, out)

        # 6. IPv4 & IPv6 addresses (preserve 0.0.0.0 and 127.0.0.1 shape markers!)
        def repl_ip(m: re.Match[str]) -> str:
            ip = m.group(1)
            if ip in {"0.0.0.0", "127.0.0.1"}:
                return ip
            return self._tag("ip", ip)

        out = IPV4_RE.sub(repl_ip, out)

        def repl_ipv6(m: re.Match[str]) -> str:
            addr = m.group(0)
            core = addr.split("%", 1)[0]
            if core in {"::1", "::"}:
                return addr
            try:
                ipaddress.IPv6Address(core)
            except ValueError:
                return addr
            return f"2001:db8::{len(self.maps['ip']) + 1}"

        out = IPV6_RE.sub(repl_ipv6, out)
        return out

    def scrub_sdp(self, sdp: str) -> str:
        lines = []
        for raw_line in sdp.replace("\r\n", "\n").split("\n"):
            line = raw_line
            if line.startswith("a=ice-ufrag:"):
                lines.append("a=ice-ufrag:<UFRAG>")
                continue
            if line.startswith("a=ice-pwd:"):
                lines.append("a=ice-pwd:<ICE_PWD>")
                continue
            if line.startswith("a=fingerprint:"):
                alg = line[len("a=fingerprint:") :].split()[0] if line[len("a=fingerprint:") :].strip() else "sha-256"
                lines.append(f"a=fingerprint:{alg} <FINGERPRINT>")
                continue
            if line.startswith("a=crypto:"):
                lines.append(re.sub(r"inline:[^\s|;]+", "inline:<SRTP_KEY>", line, flags=re.IGNORECASE))
                continue
            if line.startswith("a=candidate:"):
                scrubbed = self.scrub_string(line)
                scrubbed = re.sub(r"(198\.51\.100\.\d+)\s+\d{2,5}", r"\1 <PORT>", scrubbed)
                lines.append(scrubbed)
                continue
            if line.startswith("o="):
                parts = line[2:].split()
                if len(parts) >= 6:
                    parts[1] = f"<SESSID_{len(parts[1])}d>"
                    parts[5] = self.scrub_string(parts[5])
                    lines.append("o=" + " ".join(parts))
                    continue
            lines.append(self.scrub_string(line))
        return "\n".join(lines)

    def scrub_path(self, raw_path: str) -> str:
        parsed = urlparse(raw_path)
        clean_path = self.scrub_string(parsed.path)
        clean_path = re.sub(r"(/meeting/)[^/]+", r"\1<ROOM_ID>", clean_path, flags=re.IGNORECASE)
        clean_path = re.sub(
            r"(/meet/)([^/]+)/([^/]+)",
            lambda m: f"{m.group(1)}{self._tag('val', m.group(2))}/{self._tag('val', m.group(3))}",
            clean_path,
            flags=re.IGNORECASE,
        )
        # Also catch /<user>/<8-char-code> SfB meeting paths
        segs = [s for s in clean_path.split("/") if s]
        if (
            len(segs) == 2
            and not segs[0].lower() in {"api", "ucwa", "webticket", "autodiscover", "meet", "en-us", "de-de"}
            and re.fullmatch(r"[A-Za-z0-9]{6,12}", segs[1])
        ):
            clean_path = f"/{self._tag('val', segs[0])}/{self._tag('val', segs[1])}"

        if parsed.query:
            params = []
            for k, v in parse_qsl(parsed.query, keep_blank_values=True):
                if k.lower() in SENSITIVE_QUERY_KEYS:
                    params.append(f"{k}={self._tag('tok', v)}")
                else:
                    params.append(f"{k}={self.scrub_string(v)}")
            return f"{clean_path}?{'&'.join(params)}"
        return clean_path

    def scrub_headers(self, raw_pairs: list[tuple[str, str]]) -> list[list[str]]:
        out: list[list[str]] = []
        for name, val in raw_pairs:
            nl = name.lower()
            if nl in {"authorization", "proxy-authorization"}:
                sp = val.find(" ")
                cval = f"{val[:sp]} {self._tag('tok', val[sp + 1:])}" if sp > 0 else self._tag("tok", val)
            elif nl == "x-ms-webticket":
                cval = f"cwt={self._tag('tok', val)}" if val.lower().startswith("cwt=") else self._tag("tok", val)
            elif nl == "cookie":
                parts = []
                for part in val.split(";"):
                    if "=" in part:
                        ck, cv = part.split("=", 1)
                        parts.append(f"{ck.strip()}={self._tag('cookie', cv.strip())}")
                    elif part.strip():
                        parts.append(part.strip())
                cval = "; ".join(parts)
            elif nl == "sec-websocket-key":
                cval = "<WS_KEY_16B_B64>"
            elif nl in {"host", "x-ms-origin"}:
                cval = "https://meeting.example.test" if val.startswith("https://") else (
                    "http://meeting.example.test" if val.startswith("http://") else "meeting.example.test"
                )
            elif nl == "origin":
                cval = re.sub(r"^https?://[^/]+", "https://meeting.example.test", val, flags=re.IGNORECASE)
            elif nl == "referer":
                u = urlparse(val)
                p = self.scrub_path(u.path + (f"?{u.query}" if u.query else ""))
                cval = f"https://meeting.example.test{p}"
            else:
                cval = self.scrub_string(val)
            out.append([name, cval])
        return out

    def scrub_json(self, obj, key_hint: str = ""):
        if obj is None:
            return None
        if isinstance(obj, str):
            kl = key_hint.lower()
            if kl == "sdp" or obj.startswith("v=0\r\n") or obj.startswith("v=0\n"):
                return self.scrub_sdp(obj)
            if kl == "candidate" and "typ " in obj:
                return re.sub(r"(198\.51\.100\.\d+)\s+\d{2,5}", r"\1 <PORT>", self.scrub_string(obj))
            if kl in SENSITIVE_JSON_KEYS:
                return self._tag("val", obj)
            if kl == "path" and obj.startswith("/"):
                return self.scrub_path(obj)
            return self.scrub_string(obj)
        if isinstance(obj, list):
            return [self.scrub_json(x, key_hint) for x in obj]
        if isinstance(obj, dict):
            return {k: self.scrub_json(v, k) for k, v in obj.items()}
        return obj

    def scrub_body(self, raw_bytes: bytes, content_type: str = ""):
        if not raw_bytes:
            return None
        text = raw_bytes.decode("utf-8", errors="replace")
        ct = content_type.lower()
        if "json" in ct or text.lstrip().startswith(("{", "[")):
            try:
                return self.scrub_json(json.loads(text))
            except Exception:
                pass
        if "x-www-form-urlencoded" in ct:
            out = {}
            for k, v in parse_qsl(text, keep_blank_values=True):
                out[k] = self._tag("tok", v) if k.lower() in SENSITIVE_QUERY_KEYS or k.lower() == "password" else self.scrub_string(v)
            return out
        if "sdp" in ct or text.startswith("v=0\r\n") or text.startswith("v=0\n"):
            return self.scrub_sdp(text)
        # Always scrub FULL text BEFORE truncating so secrets spanning byte 2000 are never leaked!
        return self.scrub_string(text)[:2000]


class WiretapAddon:
    def __init__(self) -> None:
        import tempfile
        default_out = os.path.join(tempfile.gettempdir(), "wiretap_trace.jsonl")
        out_path = os.environ.get("WIRETAP_OUT", default_out)
        redacts = [x for x in os.environ.get("WIRETAP_REDACT", "").split(",") if x]
        self.only_hosts = {
            h.strip().lower()
            for h in os.environ.get("WIRETAP_ONLY_HOSTS", "").split(",")
            if h.strip()
        }
        self.anon = Anonymizer(redacts)
        self.start_ts = time.monotonic()
        os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
        fd = os.open(out_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        self.fh = os.fdopen(fd, "w", encoding="utf-8", buffering=1)

    def _allowed(self, host: str) -> bool:
        if not self.only_hosts:
            return True
        hl = host.lower()
        return any(hl == allowed or hl.endswith("." + allowed) for allowed in self.only_hosts)

    def _emit(self, rec: dict) -> None:
        rec["t_ms"] = int((time.monotonic() - self.start_ts) * 1000)
        self.fh.write(json.dumps(rec, ensure_ascii=False) + "\n")

    def request(self, flow) -> None:
        if not self._allowed(flow.request.pretty_host):
            return
        raw_hdrs = [(k.decode("latin1"), v.decode("latin1")) for k, v in flow.request.headers.fields]
        ct = flow.request.headers.get("content-type", "")
        raw_path = flow.request.path
        self._emit(
            {
                "type": "http_request",
                "httpVersion": flow.request.http_version,
                "method": flow.request.method,
                "path": self.anon.scrub_path(raw_path),
                "headers": self.anon.scrub_headers(raw_hdrs),
                "bodyBytes": len(flow.request.raw_content or b""),
                "body": self.anon.scrub_body(flow.request.raw_content or b"", ct),
            }
        )

    def response(self, flow) -> None:
        if not self._allowed(flow.request.pretty_host):
            return
        self._emit(
            {
                "type": "http_response",
                "method": flow.request.method,
                "path": self.anon.scrub_path(flow.request.path),
                "status": flow.response.status_code,
            }
        )

    def websocket_start(self, flow) -> None:
        if not self._allowed(flow.request.pretty_host):
            return
        raw_hdrs = [(k.decode("latin1"), v.decode("latin1")) for k, v in flow.request.headers.fields]
        self._emit(
            {
                "type": "ws_upgrade_request",
                "wsId": flow.id[:8],
                "path": self.anon.scrub_path(flow.request.path),
                "headers": self.anon.scrub_headers(raw_hdrs),
            }
        )

    def websocket_message(self, flow) -> None:
        if not self._allowed(flow.request.pretty_host):
            return
        msg = flow.websocket.messages[-1]
        direction = "ws_c2s_frame" if msg.from_client else "ws_s2c_frame"
        rec: dict = {
            "type": direction,
            "wsId": flow.id[:8],
            "isText": msg.is_text,
            "bytes": len(msg.content or b""),
        }
        if msg.from_client and msg.is_text:
            rec["body"] = self.anon.scrub_body(msg.content, "application/json")
        self._emit(rec)

    def websocket_end(self, flow) -> None:
        if not self._allowed(flow.request.pretty_host):
            return
        self._emit(
            {
                "type": "ws_closed",
                "wsId": flow.id[:8],
                "closeCode": getattr(flow.websocket, "close_code", None),
                "closedByClient": getattr(flow.websocket, "closed_by_client", None),
            }
        )

    def done(self) -> None:
        try:
            self.fh.close()
        except Exception:
            pass


def _self_test() -> None:
    anon = Anonymizer(["corp.secret.de", "99887766", "SuperPass42", "Alice", "Alice.Smith"])
    jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def456ghi789"
    # Build a long SOAP XML where <Password> crosses byte 2000 to verify scrub-before-truncate!
    long_soap = (
        ("<x>" + ("A" * 1990) + "</x>")
        + "<wsse:Password>TRUNC_BOUNDARY_SECRET_99</wsse:Password>"
        + "<UserToken>cwt=AAEBHAEFAAAAAAAFFQAAAFsecretTicket123456==</UserToken>"
        + "<wsa:To>https://webpool.secret.internal/WebTicket/WebTicketService.svc/Anon</wsa:To>"
    ).encode()
    dumped = json.dumps(
        {
            "path": anon.scrub_path("/en-US/meeting/99887766?passcode=SuperPass42&secret=XYZ999"),
            "hdrs": anon.scrub_headers(
                [
                    ("Host", "corp.secret.de"),
                    ("Authorization", f"Bearer {jwt}"),
                    ("Proxy-Authorization", "Basic dXNlcjpwYXNz"),
                    ("X-MS-WebTicket", "cwt=AAEBHAEFAAAAAAAFFQAAAFsecretTicket123456=="),
                    ("Cookie", "CMSINITIAL=abc123; sid=def456"),
                ]
            ),
            "soap": anon.scrub_body(long_soap, "text/xml; charset=utf-8"),
            "body": anon.scrub_json(
                {
                    "jwt": jwt,
                    "displayName": "Alice.Smith and alice.smith",
                    "message": "Participant Alice.Smith joined",
                    "usernameFragment": "SecretUfrag",
                    "sdp": "v=0\r\no=str0m-0.26.0 123456 2 IN IP4 203.0.113.9\r\nc=IN IP6 2001:4860:4860::8888\r\na=ice-ufrag:u123\r\na=ice-pwd:p123\r\n",
                }
            ),
        }
    )
    for bad in [
        "corp.secret.de",
        "webpool.secret.internal",
        "secretTicket123456",
        "TRUNC_BOUNDARY_SECRET_99",
        "dXNlcjpwYXNz",
        "2001:4860:4860::8888",
        "SecretUfrag",
        "99887766",
        "SuperPass42",
        "XYZ999",
        "Alice.Smith",
        "alice.smith",
        "abc123",
        "203.0.113.9",
        jwt,
    ]:
        assert bad not in dumped, f"LEAKED {bad} in {dumped}"
    print("MITM_ANONYMIZE_ADDON_SELF_TEST_OK")


if __name__ == "__main__" and "--self-test" in sys.argv:
    _self_test()
else:
    addons = [WiretapAddon()]
