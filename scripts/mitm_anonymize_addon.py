#!/usr/bin/env python3
"""Mitmproxy in-memory anonymizing wire-tap addon ("Record Once, Blind-Audit Forever").

Records every inbound HTTP request & response (exact header order & casing,
HTTP version, method, status, scrubbed path/query, scrubbed JSON/form/SDP body)
and WebSocket upgrade, message frames (both c2s and s2c), and close events into
a 100% anonymized JSONL trace file.

ALL sensitive identifiers (target domains, IPs, JWTs, bearer tokens, cookies,
passcodes, secrets, room IDs, GUIDs, SIP URIs, display names, TURN creds,
SDP ICE creds/keys/SSRC/CNAME/MSID) are deterministically scrubbed IN MEMORY
before a single byte hits disk.

Usage with mitmdump:
  WIRETAP_OUT=/tmp/trace.jsonl WIRETAP_REDACT="host1,room1,pass1" \
    uvx --from mitmproxy mitmdump -q -p 8888 -s scripts/mitm_anonymize_addon.py

Optional env vars:
  WIRETAP_ONLY_HOSTS="host1,host2"
  WIRETAP_DROP_WS_ONCE_AFTER_PATH="/api/call/messageBoard"

Self-test:
  python3 scripts/mitm_anonymize_addon.py --self-test
"""

from __future__ import annotations

import asyncio
import base64
import ipaddress
import json
import os
import re
import sys
import tempfile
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
    "brandtitle",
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
    "callbridge",
    "calllegguid",
}

TURN_SENSITIVE_KEYS = {
    "address",
    "url",
    "urls",
    "username",
    "password",
    "credential",
}

GENERIC_HOST_LABELS = {
    "meet",
    "meeting",
    "meetings",
    "web",
    "bridge",
    "webbridge",
    "cisco",
    "cms",
    "call",
    "video",
    "app",
    "conference",
    "join",
    "portal",
    "www",
    "http",
    "https",
    "test",
    "example",
    "localhost",
}

SAFE_HOSTS = {
    "www.w3.org",
    "schemas.microsoft.com",
    "schemas.xmlsoap.org",
    "docs.oasis-open.org",
    "webrtc.org",
    "www.webrtc.org",
    "tools.ietf.org",
    "www.ietf.org",
    "datatracker.ietf.org",
    "127.0.0.1",
    "localhost",
}

JWT_RE = re.compile(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")
SIP_RE = re.compile(r"\bsip:[^\s\"'<>;,]+", re.IGNORECASE)
IPV4_RE = re.compile(r"\b(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\b")
IPV6_RE = re.compile(
    r"(?<![A-Za-z0-9:])(?:[0-9a-fA-F]{0,4}:){2,7}[0-9a-fA-F]{0,4}(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9:])"
)
HOST_DOMAIN_RE = re.compile(
    r"\b([a-zA-Z0-9-]+\.)+(?:gov|de|edu|org|com|net|au|uk|eu|ch|at|fr|nl|int|it|es|se|ca|mil|io|cloud|app|local|internal|corp|lan|info|biz|co|me|tv)(?:\.[a-z]{2})?\b",
    re.IGNORECASE,
)
XML_SECRET_TAG_RE = re.compile(
    r"(<(?:[A-Za-z0-9_-]+:)?(?:Username|Password|BinarySecret|WebTicket|ProofToken|BinarySecurityToken|UserToken|CipherValue|EncryptedData)[^>]*>)([^<]+)(</[^>]+>)",
    re.IGNORECASE,
)
CWT_RE = re.compile(r"\bcwt=[A-Za-z0-9+/=_%-]{16,}(?![A-Za-z0-9+/=_%-])", re.IGNORECASE)
URL_HOST_RE = re.compile(r"(https?://)([^/:\s\"'<]+)", re.IGNORECASE)
GUID_PATH_RE = re.compile(
    r"(/api/call/(?:participants|messageBoard|directedmessage)/)([^/?]+)",
    re.IGNORECASE,
)


def expand_redact_seeds(raw_items: list[str] | None) -> list[str]:
    """Expand URLs and literal secrets into a longest-first redaction list."""
    tokens: set[str] = set()
    for item in raw_items or []:
        s = item.strip()
        if not s:
            continue
        if len(s) >= 3 and "://" not in s:
            tokens.add(s)
        if "://" in s:
            try:
                u = urlparse(s)
                if u.hostname and len(u.hostname) >= 3:
                    host = u.hostname.lower()
                    if host not in {"127.0.0.1", "localhost"} and not host.endswith(".example.test"):
                        tokens.add(host)
                        labels = host.split(".")
                        if len(labels) >= 2:
                            parent = ".".join(labels[-2:])
                            if len(parent) >= 4:
                                tokens.add(parent)
                        for lbl in labels[:-1]:
                            if len(lbl) >= 4 and lbl not in GENERIC_HOST_LABELS:
                                tokens.add(lbl)
                m = re.search(r"/meeting/([^/?]+)", u.path, re.IGNORECASE)
                if m and len(m.group(1)) >= 3:
                    tokens.add(m.group(1))
                for k, v in parse_qsl(u.query, keep_blank_values=False):
                    if k.lower() in SENSITIVE_QUERY_KEYS | {"name", "displayname"} and len(v) >= 3:
                        tokens.add(v)
            except Exception:
                pass
    return sorted(tokens, key=len, reverse=True)


class Anonymizer:
    def __init__(self, extra_redacts: list[str] | None = None) -> None:
        # Sort longest-first so shorter prefixes never leak longer suffixes
        self.extra_redacts = expand_redact_seeds(extra_redacts)
        self.maps: dict[str, dict[str, str]] = {
            "tok": {},
            "jwt": {},
            "cookie": {},
            "ip": {},
            "ipv6": {},
            "val": {},
            "sip": {},
            "host": {},
            "guid": {},
            "ssrc": {},
            "cname": {},
            "msid": {},
            "track": {},
        }

    def _tag(self, bucket: str, raw: str) -> str:
        m = self.maps[bucket]
        if raw not in m:
            if bucket == "ip":
                m[raw] = f"198.51.100.{len(m) + 1}"
            elif bucket == "ipv6":
                m[raw] = f"2001:db8::{len(m) + 1}"
            elif bucket == "host":
                m[raw] = f"host-{len(m) + 1}.example.test"
            elif bucket == "guid":
                m[raw] = f"<GUID_{len(m) + 1:02d}>"
            elif bucket == "ssrc":
                m[raw] = f"<SSRC_{len(m) + 1:02d}>"
            elif bucket == "cname":
                m[raw] = f"<CNAME_{len(m) + 1:02d}>"
            elif bucket == "msid":
                m[raw] = f"<MSID_{len(m) + 1:02d}>"
            elif bucket == "track":
                m[raw] = f"<TRACK_{len(m) + 1:02d}>"
            else:
                m[raw] = f"{bucket}_{len(m) + 1:02d}"
        return m[raw]

    def scrub_string(self, s: str) -> str:
        if not s:
            return s
        out = s

        # 1. Explicit caller-supplied sensitive literals (case-insensitive, longest-first)
        for lit in self.extra_redacts:
            if lit.lower() in out.lower():
                tag = self._tag("val", lit.lower())
                out = re.sub(re.escape(lit), tag, out, flags=re.IGNORECASE)

        # 2. JWTs & Compressed Web Tickets (SfB cwt=...)
        out = JWT_RE.sub(lambda m: self._tag("jwt", m.group(0)), out)
        out = CWT_RE.sub(lambda m: f"cwt={self._tag('tok', m.group(0))}", out)

        # 2b. SOAP / WS-Trust XML secret elements
        out = XML_SECRET_TAG_RE.sub(
            lambda m: f"{m.group(1)}{self._tag('tok', m.group(2))}{m.group(3)}",
            out,
        )

        # 3. SIP URIs
        out = SIP_RE.sub(lambda m: f"sip:{self._tag('sip', m.group(0))}@example.test", out)

        # 3b. Any http(s)://host inside XML/SOAP/text bodies
        def repl_url_host(m: re.Match[str]) -> str:
            h = m.group(2)
            hl = h.lower()
            if hl.endswith(".example.test") or hl in SAFE_HOSTS:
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

        # 5. Any remaining real FQDNs (except synthetic *.example.test and standard RFC URIs)
        def repl_host(m: re.Match[str]) -> str:
            h = m.group(0)
            hl = h.lower()
            if hl.endswith(".example.test") or hl in SAFE_HOSTS:
                return h
            return self._tag("host", hl)

        out = HOST_DOMAIN_RE.sub(repl_host, out)

        # 6. IPv4 & IPv6 addresses (preserve 0.0.0.0, 127.0.0.1, 198.51.100.*, ::, ::1, 2001:db8::*,
        #    and browser User-Agent dotted versions like Chrome/136.0.0.0)
        def repl_ip(m: re.Match[str]) -> str:
            ip = m.group(1)
            prefix = out[max(0, m.start() - 32) : m.start()]
            if re.search(
                r"(?:Chrome|HeadlessChrome|Chromium|Firefox|Safari|AppleWebKit|Edg|OPR|Version|Electron|Android)/$",
                prefix,
                re.IGNORECASE,
            ):
                return ip
            if ip in {"0.0.0.0", "127.0.0.1"} or ip.startswith("198.51.100."):
                return ip
            return self._tag("ip", ip)

        out = IPV4_RE.sub(repl_ip, out)

        def repl_ipv6(m: re.Match[str]) -> str:
            addr = m.group(0)
            core = addr.split("%", 1)[0]
            if core in {"::1", "::"} or core.lower().startswith("2001:db8::"):
                return addr
            try:
                ipaddress.IPv6Address(core)
            except ValueError:
                return addr
            return self._tag("ipv6", core.lower())

        out = IPV6_RE.sub(repl_ipv6, out)
        return out

    def _scrub_msid_pair(self, rest: str) -> str:
        parts = rest.split()
        out_parts = []
        for idx, tok in enumerate(parts):
            if tok in {"-", "*"}:
                out_parts.append(tok)
            elif idx == 0:
                out_parts.append(self._tag("msid", tok))
            else:
                out_parts.append(self._tag("track", tok))
        return " ".join(out_parts)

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
                rest = line[len("a=fingerprint:") :].strip()
                alg = rest.split()[0] if rest else "sha-256"
                lines.append(f"a=fingerprint:{alg} <FINGERPRINT>")
                continue
            if line.startswith("a=crypto:"):
                lines.append(re.sub(r"inline:[^\s|;]+", "inline:<SRTP_KEY>", line, flags=re.IGNORECASE))
                continue
            if line.startswith("a=candidate:"):
                scrubbed = self.scrub_string(line)
                scrubbed = re.sub(
                    r"(198\.51\.100\.\d+|2001:db8::\d+|127\.0\.0\.1)\s+\d{2,5}",
                    r"\1 <PORT>",
                    scrubbed,
                )
                scrubbed = re.sub(r"(\brport\s+)\d{2,5}", r"\1<PORT>", scrubbed)
                scrubbed = re.sub(r"(\bufrag\s+)\S+", r"\1<UFRAG>", scrubbed)
                lines.append(scrubbed)
                continue
            if line.startswith("a=ssrc-group:"):
                parts = line[len("a=ssrc-group:") :].split()
                if parts:
                    sem = parts[0]
                    ssrcs = [self._tag("ssrc", s) for s in parts[1:]]
                    lines.append("a=ssrc-group:" + " ".join([sem, *ssrcs]))
                    continue
            if line.startswith("a=ssrc:"):
                rest = line[len("a=ssrc:") :]
                sp = rest.find(" ")
                if sp > 0:
                    ssrc_id = rest[:sp]
                    attr = rest[sp + 1 :]
                    tag_id = self._tag("ssrc", ssrc_id)
                    if attr.startswith("cname:"):
                        cname_val = attr[len("cname:") :].strip()
                        lines.append(f"a=ssrc:{tag_id} cname:{self._tag('cname', cname_val)}")
                        continue
                    if attr.startswith("msid:"):
                        lines.append(f"a=ssrc:{tag_id} msid:{self._scrub_msid_pair(attr[len('msid:'):])}")
                        continue
                    if attr.startswith("mslabel:"):
                        val = attr[len("mslabel:") :].strip()
                        lines.append(f"a=ssrc:{tag_id} mslabel:{self._tag('msid', val)}")
                        continue
                    if attr.startswith("label:"):
                        val = attr[len("label:") :].strip()
                        lines.append(f"a=ssrc:{tag_id} label:{self._tag('track', val)}")
                        continue
                    lines.append(f"a=ssrc:{tag_id} {self.scrub_string(attr)}")
                    continue
            if line.startswith("a=msid:"):
                rest = line[len("a=msid:") :].strip()
                lines.append(f"a=msid:{self._scrub_msid_pair(rest)}")
                continue
            if line.startswith("a=msid-semantic:"):
                rest = line[len("a=msid-semantic:") :]
                leading_space = " " if rest.startswith(" ") else ""
                tokens = rest.strip().split()
                if tokens:
                    sem = tokens[0]
                    mapped = [
                        tok if tok in {"*", "-"} else self._tag("msid", tok)
                        for tok in tokens[1:]
                    ]
                    lines.append("a=msid-semantic:" + leading_space + " ".join([sem, *mapped]))
                    continue
            if line.startswith("o="):
                parts = line[2:].split()
                if len(parts) >= 6:
                    shape = "d" if parts[1].isdigit() else "x"
                    parts[1] = f"<SESSID_{len(parts[1])}{shape}>"
                    parts[5] = self.scrub_string(parts[5])
                    lines.append("o=" + " ".join(parts))
                    continue
            lines.append(self.scrub_string(line))
        return "\n".join(lines)

    def scrub_path(self, raw_path: str) -> str:
        parsed = urlparse(raw_path)
        clean_path = self.scrub_string(parsed.path)
        clean_path = re.sub(r"(/meeting/)[^/]+", r"\1<ROOM_ID>", clean_path, flags=re.IGNORECASE)
        clean_path = GUID_PATH_RE.sub(
            lambda m: f"{m.group(1)}{self._tag('guid', m.group(2))}",
            clean_path,
        )
        clean_path = re.sub(
            r"(/meet/)([^/]+)/([^/]+)",
            lambda m: f"{m.group(1)}{self._tag('val', m.group(2))}/{self._tag('val', m.group(3))}",
            clean_path,
            flags=re.IGNORECASE,
        )
        # Catch /<user>/<6..12-char-code> SfB meeting paths
        segs = [s for s in clean_path.split("/") if s]
        if (
            len(segs) == 2
            and segs[0].lower() not in {"api", "ucwa", "webticket", "autodiscover", "meet", "en-us", "de-de", "static"}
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

    def _scrub_cookie_pairs(self, val: str) -> str:
        parts = []
        for part in val.split(";"):
            if "=" in part:
                ck, cv = part.split("=", 1)
                parts.append(f"{ck.strip()}={self._tag('cookie', cv.strip())}")
            elif part.strip():
                parts.append(part.strip())
        return "; ".join(parts)

    def _scrub_set_cookie(self, val: str) -> str:
        parts = [p.strip() for p in val.split(";") if p.strip()]
        if not parts:
            return val
        out = []
        first = parts[0]
        if "=" in first:
            ck, cv = first.split("=", 1)
            out.append(f"{ck.strip()}={self._tag('cookie', cv.strip())}")
        else:
            out.append(self.scrub_string(first))
        for attr in parts[1:]:
            al = attr.lower()
            if al.startswith("domain="):
                out.append("Domain=meeting.example.test")
            elif al.startswith("path="):
                out.append(f"Path={self.scrub_path(attr[5:])}")
            else:
                out.append(self.scrub_string(attr))
        return "; ".join(out)

    def _scrub_location(self, val: str) -> str:
        u = urlparse(val)
        if u.scheme and u.netloc:
            pq = self.scrub_path(u.path + (f"?{u.query}" if u.query else ""))
            return f"{u.scheme.lower()}://meeting.example.test{pq}"
        return self.scrub_path(val)

    def scrub_headers(self, raw_pairs: list[tuple[str, str]]) -> list[list[str]]:
        out: list[list[str]] = []
        for name, val in raw_pairs:
            nl = name.lower()
            if nl in {"authorization", "proxy-authorization"}:
                sp = val.find(" ")
                cval = f"{val[:sp]} {self._tag('tok', val[sp + 1:])}" if sp > 0 else self._tag("tok", val)
            elif nl == "x-ms-webticket":
                cval = f"cwt={self._tag('tok', val)}" if val.lower().startswith("cwt=") else self._tag("tok", val)
            elif nl == "x-session-token":
                cval = self._tag("tok", val)
            elif nl == "cookie":
                cval = self._scrub_cookie_pairs(val)
            elif nl == "set-cookie":
                cval = self._scrub_set_cookie(val)
            elif nl == "location":
                cval = self._scrub_location(val)
            elif nl == "sec-websocket-key":
                cval = "<WS_KEY_16B_B64>"
            elif nl in {"host", ":authority", "x-ms-origin"}:
                cval = (
                    "https://meeting.example.test"
                    if val.startswith("https://")
                    else ("http://meeting.example.test" if val.startswith("http://") else "meeting.example.test")
                )
            elif nl == "origin":
                cval = re.sub(
                    r"^(https?://)[^/]+",
                    lambda m: f"{m.group(1).lower()}meeting.example.test",
                    val,
                    flags=re.IGNORECASE,
                )
            elif nl == "referer":
                u = urlparse(val)
                scheme = u.scheme.lower() if u.scheme else "https"
                p = self.scrub_path(u.path + (f"?{u.query}" if u.query else ""))
                cval = f"{scheme}://meeting.example.test{p}"
            else:
                cval = self.scrub_string(val)
            out.append([name, cval])
        return out

    def scrub_json(self, obj, key_hint: str = "", in_turn: bool = False):
        if obj is None:
            return None
        kl = key_hint.lower()
        now_in_turn = in_turn or kl == "turnservers"
        if isinstance(obj, str):
            # Double-encoded JSON string inside "data" (real CMS Web Bridge 3 behavior)
            if kl == "data" and obj.lstrip().startswith(("{", "[")):
                try:
                    inner = json.loads(obj)
                    scrubbed_inner = self.scrub_json(inner, "", now_in_turn)
                    return json.dumps(scrubbed_inner, ensure_ascii=False, separators=(",", ":"))
                except Exception:
                    pass
            if kl == "sdp" or obj.startswith("v=0\r\n") or obj.startswith("v=0\n"):
                return self.scrub_sdp(obj)
            if kl == "candidate" and "typ " in obj:
                scrubbed = self.scrub_string(obj)
                scrubbed = re.sub(
                    r"(198\.51\.100\.\d+|2001:db8::\d+|127\.0\.0\.1)\s+\d{2,5}",
                    r"\1 <PORT>",
                    scrubbed,
                )
                scrubbed = re.sub(r"(\brport\s+)\d{2,5}", r"\1<PORT>", scrubbed)
                return re.sub(r"(\bufrag\s+)\S+", r"\1<UFRAG>", scrubbed)
            if kl in SENSITIVE_JSON_KEYS or (now_in_turn and kl in TURN_SENSITIVE_KEYS):
                return self._tag("val", obj)
            if kl == "path" and obj.startswith("/"):
                return self.scrub_path(obj)
            return self.scrub_string(obj)
        if isinstance(obj, list):
            return [self.scrub_json(x, key_hint, now_in_turn) for x in obj]
        if isinstance(obj, dict):
            return {k: self.scrub_json(v, k, now_in_turn) for k, v in obj.items()}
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
                out[k] = (
                    self._tag("tok", v)
                    if k.lower() in SENSITIVE_QUERY_KEYS or k.lower() == "password"
                    else self.scrub_string(v)
                )
            return out
        if "sdp" in ct or text.startswith("v=0\r\n") or text.startswith("v=0\n"):
            return self.scrub_sdp(text)
        # Scrub FULL text BEFORE truncating so secrets spanning byte 2000 never leak!
        return self.scrub_string(text)[:2000]


def matches_drop_path(rpc_path: str, target_prefix: str) -> bool:
    if not rpc_path or not target_prefix:
        return False
    return (
        rpc_path == target_prefix
        or rpc_path.startswith(target_prefix + "/")
        or rpc_path.startswith(target_prefix + "?")
    )


class WiretapAddon:
    def __init__(self) -> None:
        default_out = os.path.join(tempfile.gettempdir(), "wiretap_trace.jsonl")
        out_path = os.environ.get("WIRETAP_OUT", default_out)
        redacts = [x for x in os.environ.get("WIRETAP_REDACT", "").split(",") if x]
        self.only_hosts = {
            h.strip().lower()
            for h in os.environ.get("WIRETAP_ONLY_HOSTS", "").split(",")
            if h.strip()
        }
        self.drop_ws_after_path = os.environ.get("WIRETAP_DROP_WS_ONCE_AFTER_PATH", "").strip()
        self._ws_drop_triggered = False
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

    def _drop_ws_flow(self, flow) -> None:
        try:
            from mitmproxy import ctx

            ps = ctx.master.addons.get("proxyserver")
            if ps is not None and flow.client_conn.id in ps.connections:
                handler = ps.connections[flow.client_conn.id]
                if flow.client_conn in handler.transports:
                    handler.close_connection(flow.client_conn, False)
                if flow.server_conn in handler.transports:
                    handler.close_connection(flow.server_conn, False)
                self._emit({"type": "ws_drop_injected", "wsId": flow.id[:8]})
        except Exception:
            pass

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
        raw_hdrs = [(k.decode("latin1"), v.decode("latin1")) for k, v in flow.response.headers.fields]
        self._emit(
            {
                "type": "http_response",
                "httpVersion": flow.response.http_version,
                "method": flow.request.method,
                "path": self.anon.scrub_path(flow.request.path),
                "status": flow.response.status_code,
                "headers": self.anon.scrub_headers(raw_hdrs),
            }
        )

    def websocket_start(self, flow) -> None:
        if not self._allowed(flow.request.pretty_host):
            return
        raw_req_hdrs = [(k.decode("latin1"), v.decode("latin1")) for k, v in flow.request.headers.fields]
        self._emit(
            {
                "type": "ws_upgrade_request",
                "wsId": flow.id[:8],
                "path": self.anon.scrub_path(flow.request.path),
                "headers": self.anon.scrub_headers(raw_req_hdrs),
            }
        )
        if flow.response is not None:
            raw_resp_hdrs = [(k.decode("latin1"), v.decode("latin1")) for k, v in flow.response.headers.fields]
            status_line = f"{flow.response.http_version} {flow.response.status_code} {flow.response.reason}".strip()
            self._emit(
                {
                    "type": "ws_upgrade_response",
                    "wsId": flow.id[:8],
                    "statusLine": status_line,
                    "headers": self.anon.scrub_headers(raw_resp_hdrs),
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
            "opcode": int(msg.type),
            "isText": msg.is_text,
            "bytes": len(msg.content or b""),
        }
        if msg.is_text:
            rec["body"] = self.anon.scrub_body(msg.content, "application/json")
        self._emit(rec)

        if (
            self.drop_ws_after_path
            and not self._ws_drop_triggered
            and msg.from_client
            and msg.is_text
        ):
            try:
                parsed = json.loads((msg.content or b"").decode("utf-8", errors="replace"))
                if isinstance(parsed, dict) and matches_drop_path(
                    str(parsed.get("path", "")), self.drop_ws_after_path
                ):
                    self._ws_drop_triggered = True
                    asyncio.get_running_loop().call_later(0.05, self._drop_ws_flow, flow)
            except Exception:
                pass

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
    anon = Anonymizer(
        [
            "https://portal.corp.secret.de/en-US/meeting/99887766?passcode=SuperPass42",
            "Alice",
            "Alice.Smith",
            "SecretOrgBrand",
            "turn-secret-cred",
            "turn.corp.secret.de",
        ]
    )
    jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def456ghi789"
    long_soap = (
        ("<x>" + ("A" * 1990) + "</x>")
        + "<wsse:Password>TRUNC_BOUNDARY_SECRET_99</wsse:Password>"
        + "<UserToken>cwt=AAEBHAEFAAAAAAAFFQAAAFsecretTicket123456==</UserToken>"
        + "<wsa:To>https://webpool.secret.internal/WebTicket/WebTicketService.svc/Anon</wsa:To>"
    ).encode()
    double_encoded = json.dumps(
        {
            "participantGuid": "p-guid-987654",
            "displayName": "Alice.Smith",
            "uri": "sip:alice.real@corp.secret.de",
            "body": "Private secret chat from Alice.Smith",
        }
    )
    sdp_text = (
        "v=0\r\n"
        "o=str0m-0.26.0 1234567890 2 IN IP4 203.0.113.9\r\n"
        "s=-\r\n"
        "t=0 0\r\n"
        "a=group:BUNDLE 0 1\r\n"
        "a=msid-semantic: WMS secret-stream-uuid-1 secret-stream-uuid-2\r\n"
        "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"
        "c=IN IP6 2001:4860:4860::8888\r\n"
        "a=ice-ufrag:u123Secret\r\n"
        "a=ice-pwd:p123SecretIcePwd\r\n"
        "a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF\r\n"
        "a=candidate:1 1 udp 2122260223 203.0.113.9 54321 typ host ufrag candUfragSecret\r\n"
        "a=msid:secret-stream-uuid-1 secret-audio-track-1\r\n"
        "a=ssrc:4123456789 cname:secret-cname-shared\r\n"
        "m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\n"
        "a=msid:- secret-video-track-2\r\n"
        "a=ssrc-group:FID 3111111111 3222222222\r\n"
        "a=ssrc:3111111111 cname:secret-cname-shared\r\n"
        "a=ssrc:3222222222 cname:secret-cname-shared\r\n"
    )
    dumped = json.dumps(
        {
            "path": anon.scrub_path("/en-US/meeting/99887766?passcode=SuperPass42&secret=XYZ999"),
            "guid_paths": [
                anon.scrub_path("/api/call/participants/550e8400-e29b-41d4-a716-446655440000"),
                anon.scrub_path("/api/call/messageBoard/msg-guid-abc-123"),
                anon.scrub_path("/api/call/directedmessage/dm-guid-xyz-789"),
            ],
            "hdrs": anon.scrub_headers(
                [
                    ("Host", "portal.corp.secret.de"),
                    ("User-Agent", "Mozilla/5.0 Chrome/159.0.0.0 Safari/537.36"),
                    ("Authorization", f"Bearer {jwt}"),
                    ("Proxy-Authorization", "Basic dXNlcjpwYXNz"),
                    ("X-MS-WebTicket", "cwt=AAEBHAEFAAAAAAAFFQAAAFsecretTicket123456=="),
                    ("Cookie", "CMSINITIAL=abc123cookie; sid=def456cookie"),
                    ("Set-Cookie", "CMSINITIAL=rotatedCookie999; Path=/; HttpOnly; Secure; SameSite=Lax; Domain=portal.corp.secret.de"),
                    ("Location", "https://portal.corp.secret.de/en-US/meeting/99887766?secret=LOCSECRET"),
                ]
            ),
            "soap": anon.scrub_body(long_soap, "text/xml; charset=utf-8"),
            "body": anon.scrub_json(
                {
                    "jwt": jwt,
                    "brandTitle": "SecretOrgBrand",
                    "displayName": "Alice.Smith and alice.smith",
                    "message": "Participant Alice.Smith joined",
                    "usernameFragment": "SecretUfrag",
                    "turnServers": [
                        {
                            "address": "turn.corp.secret.de:3478",
                            "username": "turnUserSecret",
                            "password": "turnPasswordSecret",
                            "credential": "turn-secret-cred",
                        }
                    ],
                    "data": double_encoded,
                    "sdp": sdp_text,
                }
            ),
        },
        ensure_ascii=False,
    )
    for bad in [
        "portal.corp.secret.de",
        "corp.secret.de",
        "turn.corp.secret.de",
        "webpool.secret.internal",
        "secretTicket123456",
        "TRUNC_BOUNDARY_SECRET_99",
        "dXNlcjpwYXNz",
        "2001:4860:4860::8888",
        "SecretUfrag",
        "99887766",
        "SuperPass42",
        "XYZ999",
        "LOCSECRET",
        "Alice.Smith",
        "alice.smith",
        "abc123cookie",
        "rotatedCookie999",
        "203.0.113.9",
        "54321",
        "550e8400-e29b-41d4-a716-446655440000",
        "msg-guid-abc-123",
        "dm-guid-xyz-789",
        "p-guid-987654",
        "alice.real",
        "Private secret chat",
        "SecretOrgBrand",
        "turnUserSecret",
        "turnPasswordSecret",
        "turn-secret-cred",
        "u123Secret",
        "candUfragSecret",
        "p123SecretIcePwd",
        "AA:BB:CC:DD:EE:FF",
        "secret-stream-uuid-1",
        "secret-stream-uuid-2",
        "secret-audio-track-1",
        "secret-video-track-2",
        "secret-cname-shared",
        "4123456789",
        "3111111111",
        jwt,
    ]:
        assert bad not in dumped, f"LEAKED {bad} in {dumped}"

    parsed_dump = json.loads(dumped)
    ua_hdr = dict(parsed_dump["hdrs"])["User-Agent"]
    assert "Chrome/159.0.0.0" in ua_hdr, ua_hdr
    set_cookie_hdr = dict(parsed_dump["hdrs"])["Set-Cookie"]
    assert "Path=/; HttpOnly; Secure; SameSite=Lax; Domain=meeting.example.test" in set_cookie_hdr, set_cookie_hdr
    loc_hdr = dict(parsed_dump["hdrs"])["Location"]
    assert loc_hdr.startswith("https://meeting.example.test/en-US/meeting/<ROOM_ID>?secret="), loc_hdr
    sdp_out = parsed_dump["body"]["sdp"]
    assert "o=str0m-0.26.0 <SESSID_10d> 2 IN IP4 198.51.100." in sdp_out, sdp_out
    assert "a=ssrc:<SSRC_01> cname:<CNAME_01>" in sdp_out, sdp_out
    assert "a=ssrc:<SSRC_02> cname:<CNAME_01>" in sdp_out, sdp_out
    assert "a=msid:<MSID_01> <TRACK_01>" in sdp_out, sdp_out
    assert "a=msid:- <TRACK_02>" in sdp_out, sdp_out
    assert "a=msid-semantic: WMS <MSID_01> <MSID_02>" in sdp_out, sdp_out
    assert isinstance(parsed_dump["body"]["data"], str), "double-encoded data should remain stringified JSON"
    assert matches_drop_path("/api/call/messageBoard", "/api/call/messageBoard")
    assert matches_drop_path("/api/call/messageBoard/guid", "/api/call/messageBoard")
    assert not matches_drop_path("/api/call/messageBoardExtra", "/api/call/messageBoard")
    print("MITM_ANONYMIZE_ADDON_SELF_TEST_OK")


if __name__ == "__main__" and "--self-test" in sys.argv:
    _self_test()
else:
    addons = [WiretapAddon()]
