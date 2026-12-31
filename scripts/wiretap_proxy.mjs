#!/usr/bin/env node
/**
 * Anonymized Wire-Tap Reverse Proxy ("Record Once, Blind-Audit Forever").
 *
 * Sits transparently between any client (native browser or Conflux) and a real
 * or mock conferencing server (Cisco Meeting Server Web Bridge 3, Skype for
 * Business Server 2019, etc.), recording EVERY inbound HTTP request & response,
 * HTTP header (in exact wire order), WebSocket upgrade headers, reassembled
 * WebSocket frames (c2s and s2c), close codes, and relative timestamp (`t_ms`)
 * into an anonymized JSONL trace.
 *
 * ALL sensitive identifiers (hostnames, IPs, JWTs, bearer tokens, cookies,
 * passcodes, secrets, meeting IDs, GUIDs, SIP URIs, display names, TURN creds,
 * SDP ICE creds/SSRC/CNAME/MSID) are deterministically scrubbed IN MEMORY
 * before a single byte hits disk.
 *
 * Zero external npm dependencies — pure Node.js built-ins only.
 *
 * Usage:
 *   node scripts/wiretap_proxy.mjs --upstream https://host --out trace.jsonl [--listen-port 0] [--label client]
 *   node scripts/wiretap_proxy.mjs --self-test
 */

import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import tls from "node:tls";
import { URL } from "node:url";

const SENSITIVE_QUERY_KEYS = new Set([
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
]);

const SENSITIVE_JSON_KEYS = new Set([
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
]);

const TURN_SENSITIVE_KEYS = new Set([
  "address",
  "url",
  "urls",
  "username",
  "password",
  "credential",
]);

const GENERIC_HOST_LABELS = new Set([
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
]);

const SAFE_HOSTS = new Set([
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
]);

const HOST_DOMAIN_RE =
  /\b([a-zA-Z0-9-]+\.)+(?:gov|de|edu|org|com|net|au|uk|eu|ch|at|fr|nl|int|it|es|se|ca|mil|io|cloud|app|local|internal|corp|lan|info|biz|co|me|tv)(?:\.[a-z]{2})?\b/gi;
const XML_SECRET_TAG_RE =
  /(<(?:[A-Za-z0-9_-]+:)?(?:Username|Password|BinarySecret|WebTicket|ProofToken|BinarySecurityToken|UserToken|CipherValue|EncryptedData)[^>]*>)([^<]+)(<\/[^>]+>)/gi;
const CWT_RE = /\bcwt=[A-Za-z0-9+/=_%-]{16,}(?![A-Za-z0-9+/=_%-])/gi;
const URL_HOST_RE = /(https?:\/\/)([^/:\s"'<]+)/gi;
const IPV6_RE =
  /(?<![A-Za-z0-9:])(?:[0-9a-fA-F]{0,4}:){2,7}[0-9a-fA-F]{0,4}(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9:])/g;
const GUID_PATH_RE = /(\/api\/call\/(?:participants|messageBoard|directedmessage)\/)([^/?]+)/gi;

function escapeRegex(str) {
  return str.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function isValidIpv6(core) {
  return net.isIPv6(core);
}

function expandRedactSeeds(upstreamHost = "", extraRedactStrings = []) {
  const tokens = new Set();
  const addHostSeeds = (hostRaw) => {
    const host = String(hostRaw || "").trim().toLowerCase();
    if (
      host.length >= 3 &&
      host !== "127.0.0.1" &&
      host !== "localhost" &&
      !host.endsWith(".example.test")
    ) {
      tokens.add(host);
      const labels = host.split(".");
      if (labels.length >= 2) {
        const parent = labels.slice(-2).join(".");
        if (parent.length >= 4) tokens.add(parent);
      }
      for (const lbl of labels.slice(0, -1)) {
        if (lbl.length >= 4 && !GENERIC_HOST_LABELS.has(lbl)) {
          tokens.add(lbl);
        }
      }
    }
  };

  if (upstreamHost) addHostSeeds(upstreamHost);

  for (const item of extraRedactStrings || []) {
    const s = String(item || "").trim();
    if (!s) continue;
    if (s.length >= 3 && !s.includes("://")) {
      tokens.add(s);
    }
    if (s.includes("://")) {
      try {
        const u = new URL(s);
        addHostSeeds(u.hostname);
        const m = u.pathname.match(/\/meeting\/([^/?]+)/i);
        if (m && m[1].length >= 3) tokens.add(m[1]);
        for (const [k, v] of u.searchParams.entries()) {
          if (
            (SENSITIVE_QUERY_KEYS.has(k.toLowerCase()) ||
              k.toLowerCase() === "name" ||
              k.toLowerCase() === "displayname") &&
            v.length >= 3
          ) {
            tokens.add(v);
          }
        }
      } catch {
        // ignore invalid URL
      }
    }
  }

  return Array.from(tokens).sort((a, b) => b.length - a.length);
}

export class Anonymizer {
  constructor(upstreamHost = "", extraRedactStrings = []) {
    this.upstreamHost = upstreamHost.toLowerCase();
    this.extraRedacts = expandRedactSeeds(upstreamHost, extraRedactStrings);
    this.maps = {
      tok: new Map(),
      jwt: new Map(),
      cookie: new Map(),
      ip: new Map(),
      ipv6: new Map(),
      val: new Map(),
      uuid: new Map(),
      sip: new Map(),
      host: new Map(),
      guid: new Map(),
      ssrc: new Map(),
      cname: new Map(),
      msid: new Map(),
      track: new Map(),
    };
  }

  _tag(bucket, raw) {
    const m = this.maps[bucket];
    if (!m.has(raw)) {
      if (bucket === "ip") {
        m.set(raw, `198.51.100.${m.size + 1}`);
      } else if (bucket === "ipv6") {
        m.set(raw, `2001:db8::${m.size + 1}`);
      } else if (bucket === "host") {
        m.set(raw, `host-${m.size + 1}.example.test`);
      } else if (bucket === "guid") {
        m.set(raw, `<GUID_${String(m.size + 1).padStart(2, "0")}>`);
      } else if (bucket === "ssrc") {
        m.set(raw, `<SSRC_${String(m.size + 1).padStart(2, "0")}>`);
      } else if (bucket === "cname") {
        m.set(raw, `<CNAME_${String(m.size + 1).padStart(2, "0")}>`);
      } else if (bucket === "msid") {
        m.set(raw, `<MSID_${String(m.size + 1).padStart(2, "0")}>`);
      } else if (bucket === "track") {
        m.set(raw, `<TRACK_${String(m.size + 1).padStart(2, "0")}>`);
      } else {
        const idx = String(m.size + 1).padStart(2, "0");
        m.set(raw, `${bucket}_${idx}`);
      }
    }
    return m.get(raw);
  }

  scrubString(str) {
    if (typeof str !== "string" || str.length === 0) return str;
    let out = str;

    // 1. Extra caller-supplied literal secrets (longest-first, case-insensitive)
    for (const lit of this.extraRedacts) {
      if (out.toLowerCase().includes(lit.toLowerCase())) {
        const tag = this._tag("val", lit.toLowerCase());
        out = out.replace(new RegExp(escapeRegex(lit), "gi"), tag);
      }
    }

    // 2. Upstream hostname & subdomains
    if (this.upstreamHost && this.upstreamHost !== "127.0.0.1" && this.upstreamHost !== "localhost") {
      out = out.replace(new RegExp(escapeRegex(this.upstreamHost), "gi"), "meeting.example.test");
    }

    // 3. JWTs & Compressed Web Tickets (SfB cwt=...)
    out = out.replace(/\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b/g, (m) =>
      this._tag("jwt", m)
    );
    out = out.replace(CWT_RE, (m) => `cwt=${this._tag("tok", m)}`);

    // 3b. SOAP / WS-Trust XML secret elements
    out = out.replace(
      XML_SECRET_TAG_RE,
      (_, openTag, secretVal, closeTag) => `${openTag}${this._tag("tok", secretVal)}${closeTag}`
    );

    // 4. SIP URIs
    out = out.replace(/\bsip:[^\s"'<>;,]+/gi, (m) => `sip:${this._tag("sip", m)}@example.test`);

    // 4b. http(s)://host URLs inside XML/text bodies
    out = out.replace(URL_HOST_RE, (whole, proto, h) => {
      const hl = h.toLowerCase();
      if (hl.endsWith(".example.test") || SAFE_HOSTS.has(hl)) return whole;
      return `${proto}${this._tag("host", hl)}`;
    });

    // 5. Data URIs carrying SDP (SfB UCWA)
    if (out.startsWith("data:application/sdp;")) {
      const idx = out.indexOf(",");
      if (idx > 0) {
        const prefix = out.slice(0, idx + 1);
        const rawPayload = out.slice(idx + 1);
        if (prefix.includes(";base64")) {
          try {
            const decoded = Buffer.from(rawPayload, "base64").toString("utf8");
            return `${prefix}[SDP_BASE64:\n${this.scrubSdp(decoded)}]`;
          } catch {
            return `${prefix}${this._tag("tok", rawPayload)}`;
          }
        }
        return `${prefix}${this.scrubSdp(decodeURIComponent(rawPayload))}`;
      }
    }

    // 6. Remaining real FQDNs (except *.example.test and standard RFC schema hosts)
    out = out.replace(HOST_DOMAIN_RE, (h) => {
      const hl = h.toLowerCase();
      if (hl.endsWith(".example.test") || SAFE_HOSTS.has(hl)) return h;
      return this._tag("host", hl);
    });

    // 7. IPv4 & IPv6 addresses (preserve 0.0.0.0, 127.0.0.1, 198.51.100.*, ::, ::1, 2001:db8::*,
    //    and browser User-Agent dotted versions like Chrome/136.0.0.0)
    out = out.replace(/\b(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\b/g, (ip, _g1, offset) => {
      const prefix = out.slice(Math.max(0, offset - 32), offset);
      if (
        /(?:Chrome|HeadlessChrome|Chromium|Firefox|Safari|AppleWebKit|Edg|OPR|Version|Electron|Android)\/$/i.test(
          prefix
        )
      ) {
        return ip;
      }
      if (ip === "0.0.0.0" || ip === "127.0.0.1" || ip.startsWith("198.51.100.")) return ip;
      return this._tag("ip", ip);
    });

    out = out.replace(IPV6_RE, (addr) => {
      const core = addr.split("%", 1)[0];
      if (core === "::1" || core === "::" || core.toLowerCase().startsWith("2001:db8::")) return addr;
      if (!isValidIpv6(core)) return addr;
      return this._tag("ipv6", core.toLowerCase());
    });

    // 8. Local ephemeral ports on meeting.example.test
    out = out.replace(/(meeting\.example\.test):\d{2,5}/g, "$1");

    return out;
  }

  _scrubMsidPair(rest) {
    return rest
      .trim()
      .split(/\s+/)
      .map((tok, idx) => {
        if (tok === "-" || tok === "*") return tok;
        return idx === 0 ? this._tag("msid", tok) : this._tag("track", tok);
      })
      .join(" ");
  }

  scrubSdp(sdp) {
    if (typeof sdp !== "string") return sdp;
    return sdp
      .split(/\r?\n/)
      .map((line) => {
        if (line.startsWith("a=ice-ufrag:")) return "a=ice-ufrag:<UFRAG>";
        if (line.startsWith("a=ice-pwd:")) return "a=ice-pwd:<ICE_PWD>";
        if (line.startsWith("a=fingerprint:")) {
          const rest = line.slice("a=fingerprint:".length).trim();
          const alg = rest ? rest.split(/\s+/)[0] : "sha-256";
          return `a=fingerprint:${alg} <FINGERPRINT>`;
        }
        if (line.startsWith("a=crypto:")) {
          return line.replace(/inline:[^\s|;]+/gi, "inline:<SRTP_KEY>");
        }
        if (line.startsWith("a=candidate:")) {
          let scrubbed = this.scrubString(line);
          scrubbed = scrubbed.replace(
            /(198\.51\.100\.\d+|2001:db8::\d+|127\.0\.0\.1)\s+\d{2,5}/g,
            "$1 <PORT>"
          );
          return scrubbed
            .replace(/(\brport\s+)\d{2,5}/g, "$1<PORT>")
            .replace(/(\bufrag\s+)\S+/g, "$1<UFRAG>");
        }
        if (line.startsWith("a=ssrc-group:")) {
          const parts = line.slice("a=ssrc-group:".length).trim().split(/\s+/);
          if (parts.length > 0 && parts[0]) {
            const sem = parts[0];
            const ssrcs = parts.slice(1).map((s) => this._tag("ssrc", s));
            return `a=ssrc-group:${[sem, ...ssrcs].join(" ")}`;
          }
        }
        if (line.startsWith("a=ssrc:")) {
          const rest = line.slice("a=ssrc:".length);
          const sp = rest.indexOf(" ");
          if (sp > 0) {
            const ssrcId = rest.slice(0, sp);
            const attr = rest.slice(sp + 1);
            const tagId = this._tag("ssrc", ssrcId);
            if (attr.startsWith("cname:")) {
              const cnameVal = attr.slice("cname:".length).trim();
              return `a=ssrc:${tagId} cname:${this._tag("cname", cnameVal)}`;
            }
            if (attr.startsWith("msid:")) {
              return `a=ssrc:${tagId} msid:${this._scrubMsidPair(attr.slice("msid:".length))}`;
            }
            if (attr.startsWith("mslabel:")) {
              const val = attr.slice("mslabel:".length).trim();
              return `a=ssrc:${tagId} mslabel:${this._tag("msid", val)}`;
            }
            if (attr.startsWith("label:")) {
              const val = attr.slice("label:".length).trim();
              return `a=ssrc:${tagId} label:${this._tag("track", val)}`;
            }
            return `a=ssrc:${tagId} ${this.scrubString(attr)}`;
          }
        }
        if (line.startsWith("a=msid:")) {
          return `a=msid:${this._scrubMsidPair(line.slice("a=msid:".length))}`;
        }
        if (line.startsWith("a=msid-semantic:")) {
          const rest = line.slice("a=msid-semantic:".length);
          const leadingSpace = rest.startsWith(" ") ? " " : "";
          const tokens = rest.trim().split(/\s+/);
          if (tokens.length > 0 && tokens[0]) {
            const sem = tokens[0];
            const mapped = tokens
              .slice(1)
              .map((tok) => (tok === "*" || tok === "-" ? tok : this._tag("msid", tok)));
            return `a=msid-semantic:${leadingSpace}${[sem, ...mapped].join(" ")}`;
          }
        }
        if (line.startsWith("o=")) {
          const parts = line.slice(2).split(" ");
          if (parts.length >= 6) {
            const shape = /^\d+$/.test(parts[1]) ? "d" : "x";
            parts[1] = `<SESSID_${parts[1].length}${shape}>`;
            parts[5] = this.scrubString(parts[5]);
            return `o=${parts.join(" ")}`;
          }
        }
        return this.scrubString(line);
      })
      .join("\n");
  }

  scrubUrlPath(rawUrl) {
    try {
      const u = new URL(rawUrl, "https://meeting.example.test");
      const params = [];
      for (const [k, v] of u.searchParams.entries()) {
        if (SENSITIVE_QUERY_KEYS.has(k.toLowerCase())) {
          params.push(`${k}=${this._tag("tok", v)}`);
        } else {
          params.push(`${k}=${this.scrubString(v)}`);
        }
      }
      let cleanPath = this.scrubString(u.pathname)
        .replace(/(\/meeting\/)[^/]+/gi, (_, p) => `${p}<ROOM_ID>`)
        .replace(GUID_PATH_RE, (_, p, guid) => `${p}${this._tag("guid", guid)}`)
        .replace(
          /(\/meet\/)([^/]+)\/([^/]+)/gi,
          (_, p, u1, id) => `${p}${this._tag("val", u1)}/${this._tag("val", id)}`
        );
      const segs = cleanPath.split("/").filter(Boolean);
      if (
        segs.length === 2 &&
        !["api", "ucwa", "webticket", "autodiscover", "meet", "en-us", "de-de", "static"].includes(
          segs[0].toLowerCase()
        ) &&
        /^[A-Za-z0-9]{6,12}$/.test(segs[1])
      ) {
        cleanPath = `/${this._tag("val", segs[0])}/${this._tag("val", segs[1])}`;
      }
      return params.length ? `${cleanPath}?${params.join("&")}` : cleanPath;
    } catch {
      return this.scrubString(rawUrl);
    }
  }

  _scrubCookiePairs(val) {
    return val
      .split(";")
      .map((part) => {
        const eq = part.indexOf("=");
        if (eq < 0) return part.trim();
        const ck = part.slice(0, eq).trim();
        const cv = part.slice(eq + 1).trim();
        return `${ck}=${this._tag("cookie", cv)}`;
      })
      .filter(Boolean)
      .join("; ");
  }

  _scrubSetCookie(val) {
    const parts = val
      .split(";")
      .map((p) => p.trim())
      .filter(Boolean);
    if (parts.length === 0) return val;
    const out = [];
    const first = parts[0];
    const eq = first.indexOf("=");
    if (eq >= 0) {
      out.push(`${first.slice(0, eq).trim()}=${this._tag("cookie", first.slice(eq + 1).trim())}`);
    } else {
      out.push(this.scrubString(first));
    }
    for (const attr of parts.slice(1)) {
      const al = attr.toLowerCase();
      if (al.startsWith("domain=")) {
        out.push("Domain=meeting.example.test");
      } else if (al.startsWith("path=")) {
        out.push(`Path=${this.scrubUrlPath(attr.slice(5))}`);
      } else {
        out.push(this.scrubString(attr));
      }
    }
    return out.join("; ");
  }

  _scrubLocation(val) {
    try {
      if (/^https?:\/\//i.test(val)) {
        const u = new URL(val);
        const pq = this.scrubUrlPath(`${u.pathname}${u.search}`);
        return `${u.protocol.toLowerCase()}//meeting.example.test${pq}`;
      }
    } catch {
      // fall through
    }
    return this.scrubUrlPath(val);
  }

  scrubRawHeaders(rawHeaders) {
    // Preserve EXACT wire order and header name casing!
    const pairs = [];
    for (let i = 0; i < rawHeaders.length; i += 2) {
      const name = rawHeaders[i];
      const val = rawHeaders[i + 1] ?? "";
      const lower = name.toLowerCase();
      let cleanVal;
      if (lower === "authorization" || lower === "proxy-authorization") {
        const sp = val.indexOf(" ");
        cleanVal = sp > 0 ? `${val.slice(0, sp)} ${this._tag("tok", val.slice(sp + 1))}` : this._tag("tok", val);
      } else if (lower === "x-ms-webticket") {
        cleanVal = val.toLowerCase().startsWith("cwt=")
          ? `cwt=${this._tag("tok", val)}`
          : this._tag("tok", val);
      } else if (lower === "cookie") {
        cleanVal = this._scrubCookiePairs(val);
      } else if (lower === "set-cookie") {
        cleanVal = this._scrubSetCookie(val);
      } else if (lower === "location") {
        cleanVal = this._scrubLocation(val);
      } else if (lower === "sec-websocket-key") {
        cleanVal = "<WS_KEY_16B_B64>";
      } else if (lower === "x-session-token") {
        cleanVal = this._tag("tok", val);
      } else if (lower === "host" || lower === "x-ms-origin") {
        cleanVal = val.startsWith("https://")
          ? "https://meeting.example.test"
          : val.startsWith("http://")
            ? "http://meeting.example.test"
            : "meeting.example.test";
      } else if (lower === "origin") {
        cleanVal = val.replace(/^(https?:\/\/)[^/]+/i, (_, proto) => `${proto.toLowerCase()}meeting.example.test`);
      } else if (lower === "referer") {
        let scheme = "https";
        try {
          const u = new URL(val);
          scheme = u.protocol.replace(":", "").toLowerCase() || "https";
        } catch {}
        cleanVal = `${scheme}://meeting.example.test${this.scrubUrlPath(val)}`;
      } else {
        cleanVal = this.scrubString(val);
      }
      pairs.push([name, cleanVal]);
    }
    return pairs;
  }

  scrubJson(value, keyHint = "", inTurn = false) {
    if (value === null || value === undefined) return value;
    const kl = keyHint.toLowerCase();
    const nowInTurn = inTurn || kl === "turnservers";
    if (typeof value === "string") {
      // Double-encoded JSON string inside "data" (real CMS Web Bridge 3 behavior)
      if (kl === "data" && (value.trimStart().startsWith("{") || value.trimStart().startsWith("["))) {
        try {
          const inner = JSON.parse(value);
          return JSON.stringify(this.scrubJson(inner, "", nowInTurn));
        } catch {
          // fall through
        }
      }
      if (kl === "sdp" || value.startsWith("v=0\r\n") || value.startsWith("v=0\n")) {
        return this.scrubSdp(value);
      }
      if (kl === "candidate" && value.includes("typ ")) {
        return this.scrubString(value)
          .replace(/(198\.51\.100\.\d+|2001:db8::\d+|127\.0\.0\.1)\s+\d{2,5}/g, "$1 <PORT>")
          .replace(/(\brport\s+)\d{2,5}/g, "$1<PORT>")
          .replace(/(\bufrag\s+)\S+/g, "$1<UFRAG>");
      }
      if (SENSITIVE_JSON_KEYS.has(kl) || (nowInTurn && TURN_SENSITIVE_KEYS.has(kl))) {
        return this._tag("val", value);
      }
      if (kl === "path" && value.startsWith("/")) {
        return this.scrubUrlPath(value);
      }
      return this.scrubString(value);
    }
    if (Array.isArray(value)) {
      return value.map((item) => this.scrubJson(item, keyHint, nowInTurn));
    }
    if (typeof value === "object") {
      const out = {};
      for (const [k, v] of Object.entries(value)) {
        out[k] = this.scrubJson(v, k, nowInTurn);
      }
      return out;
    }
    return value;
  }

  scrubBody(rawText, contentType = "") {
    if (!rawText) return null;
    const ct = contentType.toLowerCase();
    if (ct.includes("json") || rawText.trimStart().startsWith("{") || rawText.trimStart().startsWith("[")) {
      try {
        return this.scrubJson(JSON.parse(rawText));
      } catch {
        // fall through
      }
    }
    if (ct.includes("x-www-form-urlencoded")) {
      const params = new URLSearchParams(rawText);
      const out = {};
      for (const [k, v] of params.entries()) {
        out[k] =
          SENSITIVE_QUERY_KEYS.has(k.toLowerCase()) || k.toLowerCase() === "password"
            ? this._tag("tok", v)
            : this.scrubString(v);
      }
      return out;
    }
    if (ct.includes("sdp") || rawText.startsWith("v=0\r\n") || rawText.startsWith("v=0\n")) {
      return this.scrubSdp(rawText);
    }
    // Scrub FULL text BEFORE truncating so secrets spanning byte 2000 never leak!
    return this.scrubString(rawText).slice(0, 2000);
  }
}

/**
 * RFC 6455 WebSocket frame parser with FIN=0 continuation reassembly for passive wire-tapping.
 */
class WsFrameTap {
  constructor(onMessage) {
    this.buf = Buffer.alloc(0);
    this.onMessage = onMessage;
    this.fragOpcode = null;
    this.fragChunks = [];
  }

  push(chunk) {
    this.buf = Buffer.concat([this.buf, chunk]);
    while (this.buf.length >= 2) {
      const b0 = this.buf[0];
      const b1 = this.buf[1];
      const fin = Boolean(b0 & 0x80);
      const opcode = b0 & 0x0f;
      const masked = Boolean(b1 & 0x80);
      let len = b1 & 0x7f;
      let offset = 2;
      if (len === 126) {
        if (this.buf.length < 4) return;
        len = this.buf.readUInt16BE(2);
        offset = 4;
      } else if (len === 127) {
        if (this.buf.length < 10) return;
        len = Number(this.buf.readBigUInt64BE(2));
        offset = 10;
      }
      const maskBytes = masked ? 4 : 0;
      if (this.buf.length < offset + maskBytes + len) return;
      const payload = Buffer.from(this.buf.subarray(offset + maskBytes, offset + maskBytes + len));
      if (masked) {
        const mask = this.buf.subarray(offset, offset + 4);
        for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i & 3];
      }
      this.buf = this.buf.subarray(offset + maskBytes + len);

      // Control frames (close=8, ping=9, pong=10) are never fragmented and may interleave.
      if (opcode >= 0x08) {
        this.onMessage({ fin: true, opcode, masked, payload });
        continue;
      }

      if (opcode !== 0) {
        if (fin) {
          this.onMessage({ fin: true, opcode, masked, payload });
        } else {
          this.fragOpcode = opcode;
          this.fragChunks = [payload];
        }
      } else {
        // Continuation frame (opcode === 0)
        if (this.fragOpcode === null) {
          // Unexpected continuation without start; emit defensively
          if (fin) this.onMessage({ fin: true, opcode: 2, masked, payload });
          continue;
        }
        this.fragChunks.push(payload);
        if (fin) {
          const full = Buffer.concat(this.fragChunks);
          const fullOp = this.fragOpcode;
          this.fragOpcode = null;
          this.fragChunks = [];
          this.onMessage({ fin: true, opcode: fullOp, masked, payload: full });
        }
      }
    }
  }
}

function parseRawHttpResponseHead(headStr) {
  const lines = headStr.split("\r\n");
  const statusLine = lines[0] || "";
  const rawHeaders = [];
  for (const line of lines.slice(1)) {
    const colon = line.indexOf(":");
    if (colon > 0) {
      rawHeaders.push(line.slice(0, colon), line.slice(colon + 1).trimStart());
    }
  }
  return { statusLine, rawHeaders };
}

function matchesDropPath(rpcPath, targetPrefix) {
  if (!rpcPath || !targetPrefix) return false;
  return (
    rpcPath === targetPrefix ||
    rpcPath.startsWith(`${targetPrefix}/`) ||
    rpcPath.startsWith(`${targetPrefix}?`)
  );
}

function formatHttpVersion(ver) {
  if (!ver) return "HTTP/1.1";
  return ver.startsWith("HTTP/") ? ver : `HTTP/${ver}`;
}

export async function startWiretapProxy({
  upstreamUrl,
  outPath,
  listenPort = 0,
  extraRedacts = [],
  tlsOptions = null,
  dropWsOnceAfterPath = "",
}) {
  const upstream = new URL(upstreamUrl);
  const isUpstreamTls = upstream.protocol === "https:";
  const upstreamPort = Number(upstream.port) || (isUpstreamTls ? 443 : 80);
  const envRedacts = (process.env.WIRETAP_REDACT || "").split(",").filter(Boolean);
  const anon = new Anonymizer(upstream.hostname, [...extraRedacts, ...envRedacts]);
  const dropPath = String(
    dropWsOnceAfterPath || process.env.WIRETAP_DROP_WS_ONCE_AFTER_PATH || ""
  ).trim();
  let wsDropTriggered = false;

  const startMs = Date.now();
  const outStream = fs.createWriteStream(outPath, { flags: "w", mode: 0o600 });

  const emit = (rec) => {
    const line = JSON.stringify({ t_ms: Date.now() - startMs, ...rec });
    outStream.write(line + "\n");
  };

  const handler = (req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const bodyBuf = Buffer.concat(chunks);
      const bodyStr = bodyBuf.toString("utf8");
      const contentType = String(req.headers["content-type"] || "");

      emit({
        type: "http_request",
        httpVersion: formatHttpVersion(req.httpVersion),
        method: req.method,
        path: anon.scrubUrlPath(req.url || "/"),
        headers: anon.scrubRawHeaders(req.rawHeaders),
        bodyBytes: bodyBuf.length,
        body: anon.scrubBody(bodyStr, contentType),
      });

      const fwdHeaders = { ...req.headers, host: upstream.host };
      delete fwdHeaders["accept-encoding"];
      if (fwdHeaders.origin) {
        fwdHeaders.origin = `${upstream.protocol}//${upstream.host}`;
      }
      if (fwdHeaders.referer) {
        try {
          const ru = new URL(fwdHeaders.referer);
          fwdHeaders.referer = `${upstream.protocol}//${upstream.host}${ru.pathname}${ru.search}`;
        } catch {}
      }

      const proxyOrigin = `${tlsOptions ? "https" : "http"}://127.0.0.1:${server.address().port}`;
      const upOriginRe = new RegExp(`https?://${escapeRegex(upstream.host)}`, "gi");

      const clientMod = isUpstreamTls ? https : http;
      const upReq = clientMod.request(
        {
          hostname: upstream.hostname,
          port: upstreamPort,
          method: req.method,
          path: req.url,
          headers: fwdHeaders,
          rejectUnauthorized: false,
        },
        (upRes) => {
          emit({
            type: "http_response",
            httpVersion: formatHttpVersion(upRes.httpVersion),
            method: req.method,
            path: anon.scrubUrlPath(req.url || "/"),
            status: upRes.statusCode,
            headers: anon.scrubRawHeaders(upRes.rawHeaders || []),
          });

          const respHeaders = { ...upRes.headers };
          for (const hdr of ["location", "www-authenticate"]) {
            if (respHeaders[hdr]) {
              respHeaders[hdr] = Array.isArray(respHeaders[hdr])
                ? respHeaders[hdr].map((v) => String(v).replace(upOriginRe, proxyOrigin))
                : String(respHeaders[hdr]).replace(upOriginRe, proxyOrigin);
            }
          }
          const ct = String(respHeaders["content-type"] || "").toLowerCase();
          const isText =
            ct.includes("html") ||
            ct.includes("json") ||
            ct.includes("text/") ||
            ct.includes("xml");
          if (isText && !respHeaders["content-encoding"]) {
            const respChunks = [];
            upRes.on("data", (c) => respChunks.push(c));
            upRes.on("end", () => {
              const rewritten = Buffer.from(
                Buffer.concat(respChunks).toString("utf8").replace(upOriginRe, proxyOrigin),
                "utf8"
              );
              delete respHeaders["transfer-encoding"];
              respHeaders["content-length"] = String(rewritten.length);
              res.writeHead(upRes.statusCode || 502, respHeaders);
              res.end(rewritten);
            });
          } else {
            res.writeHead(upRes.statusCode || 502, respHeaders);
            upRes.pipe(res);
          }
        }
      );
      upReq.on("error", (err) => {
        emit({ type: "proxy_error", error: anon.scrubString(String(err)) });
        if (!res.headersSent) {
          res.writeHead(502);
          res.end("Bad Gateway");
        }
      });
      if (bodyBuf.length > 0) upReq.write(bodyBuf);
      upReq.end();
    });
  };

  const server = tlsOptions ? https.createServer(tlsOptions, handler) : http.createServer(handler);

  // Transparent WebSocket upgrade & reassembled frame wire-tapping
  server.on("upgrade", (req, clientSocket, head) => {
    const wsId = crypto.randomBytes(4).toString("hex");
    emit({
      type: "ws_upgrade_request",
      wsId,
      path: anon.scrubUrlPath(req.url || "/"),
      headers: anon.scrubRawHeaders(req.rawHeaders),
    });

    const connectOpts = { host: upstream.hostname, port: upstreamPort };
    const upSocket = isUpstreamTls
      ? tls.connect({ ...connectOpts, servername: upstream.hostname, rejectUnauthorized: false })
      : net.connect(connectOpts);

    let upHeaderBuf = Buffer.alloc(0);
    let handshakeDone = false;
    let lastCloseCode = null;
    let closedByClient = null;
    let wsClosedEmitted = false;

    const emitWsClosed = () => {
      if (wsClosedEmitted) return;
      wsClosedEmitted = true;
      emit({
        type: "ws_closed",
        wsId,
        closeCode: lastCloseCode,
        closedByClient,
      });
    };

    const closeBoth = () => {
      try { clientSocket.destroy(); } catch {}
      try { upSocket.destroy(); } catch {}
      emitWsClosed();
    };

    const c2sTap = new WsFrameTap(({ opcode, masked, payload }) => {
      const isText = opcode === 1;
      const rec = {
        type: "ws_c2s_frame",
        wsId,
        opcode,
        isText,
        masked,
        bytes: payload.length,
      };
      if (isText) {
        const text = payload.toString("utf8");
        rec.body = anon.scrubBody(text, "application/json");
        if (dropPath && !wsDropTriggered) {
          try {
            const parsed = JSON.parse(text);
            if (parsed && typeof parsed === "object" && matchesDropPath(String(parsed.path || ""), dropPath)) {
              wsDropTriggered = true;
              setTimeout(() => {
                emit({ type: "ws_drop_injected", wsId });
                closeBoth();
              }, 50);
            }
          } catch {}
        }
      } else if (opcode === 8) {
        if (closedByClient === null) closedByClient = true;
        if (payload.length >= 2) {
          lastCloseCode = payload.readUInt16BE(0);
          rec.closeCode = lastCloseCode;
        }
      }
      emit(rec);
    });

    const s2cTap = new WsFrameTap(({ opcode, masked, payload }) => {
      const isText = opcode === 1;
      const rec = {
        type: "ws_s2c_frame",
        wsId,
        opcode,
        isText,
        masked,
        bytes: payload.length,
      };
      if (isText) {
        rec.body = anon.scrubBody(payload.toString("utf8"), "application/json");
      } else if (opcode === 8) {
        if (closedByClient === null) closedByClient = false;
        if (payload.length >= 2) {
          lastCloseCode = payload.readUInt16BE(0);
          rec.closeCode = lastCloseCode;
        }
      }
      emit(rec);
    });

    const onConnected = () => {
      const reqLines = [`${req.method} ${req.url} HTTP/1.1`];
      for (let i = 0; i < req.rawHeaders.length; i += 2) {
        const k = req.rawHeaders[i];
        let v = req.rawHeaders[i + 1] ?? "";
        const kl = k.toLowerCase();
        if (kl === "host") v = upstream.host;
        else if (kl === "origin") v = `${upstream.protocol}//${upstream.host}`;
        reqLines.push(`${k}: ${v}`);
      }
      upSocket.write(reqLines.join("\r\n") + "\r\n\r\n");
      if (head && head.length > 0) {
        c2sTap.push(head);
        upSocket.write(head);
      }
    };

    if (isUpstreamTls) upSocket.on("secureConnect", onConnected);
    else upSocket.on("connect", onConnected);

    upSocket.on("data", (chunk) => {
      clientSocket.write(chunk);
      if (!handshakeDone) {
        upHeaderBuf = Buffer.concat([upHeaderBuf, chunk]);
        const idx = upHeaderBuf.indexOf("\r\n\r\n");
        if (idx >= 0) {
          handshakeDone = true;
          const headStr = upHeaderBuf.subarray(0, idx).toString("latin1");
          const { statusLine, rawHeaders } = parseRawHttpResponseHead(headStr);
          emit({
            type: "ws_upgrade_response",
            wsId,
            statusLine,
            headers: anon.scrubRawHeaders(rawHeaders),
          });
          const rest = upHeaderBuf.subarray(idx + 4);
          if (rest.length > 0) s2cTap.push(rest);
          upHeaderBuf = Buffer.alloc(0);
        }
      } else {
        s2cTap.push(chunk);
      }
    });

    clientSocket.on("data", (chunk) => {
      c2sTap.push(chunk);
      upSocket.write(chunk);
    });

    clientSocket.on("error", closeBoth);
    upSocket.on("error", closeBoth);
    clientSocket.on("close", () => {
      try { upSocket.end(); } catch {}
      emitWsClosed();
    });
    upSocket.on("close", () => {
      try { clientSocket.end(); } catch {}
      emitWsClosed();
    });
  });

  await new Promise((resolve) => server.listen(listenPort, "127.0.0.1", resolve));
  const actualPort = server.address().port;
  const scheme = tlsOptions ? "https" : "http";

  return {
    port: actualPort,
    baseUrl: `${scheme}://127.0.0.1:${actualPort}`,
    close: () =>
      new Promise((resolve) => {
        server.close(() => {
          outStream.end(resolve);
        });
      }),
  };
}

function buildWsFrame(fin, opcode, payloadBuf, masked = false) {
  const b0 = (fin ? 0x80 : 0x00) | (opcode & 0x0f);
  const len = payloadBuf.length;
  let header;
  if (len < 126) {
    header = Buffer.from([b0, (masked ? 0x80 : 0x00) | len]);
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = b0;
    header[1] = (masked ? 0x80 : 0x00) | 126;
    header.writeUInt16BE(len, 2);
  } else {
    throw new Error("Unexpected large frame in self-test");
  }
  if (!masked) return Buffer.concat([header, payloadBuf]);
  const mask = Buffer.from([0x11, 0x22, 0x33, 0x44]);
  const outPayload = Buffer.from(payloadBuf);
  for (let i = 0; i < outPayload.length; i++) outPayload[i] ^= mask[i & 3];
  return Buffer.concat([header, mask, outPayload]);
}

function runSelfTest() {
  const secretJwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
  const anon = new Anonymizer("portal.secret-corp.example.org", [
    "MyRealRoom999",
    "TopSecretPass",
    "AliceRealName",
    "SecretBrandOrg",
    "turn-secret-cred",
  ]);
  const longText = `${"A".repeat(1990)}SECRET_ACROSS_2000_BOUNDARY_99${"B".repeat(50)}`;
  const doubleEncodedData = JSON.stringify({
    participantGuid: "part-guid-secret-111",
    displayName: "AliceRealName",
    uri: "sip:alice.real@portal.secret-corp.example.org",
    body: "Confidential message from AliceRealName",
  });
  const sdp = [
    "v=0",
    "o=str0m-0.26.0 1234567890 2 IN IP4 203.0.113.42",
    "s=-",
    "t=0 0",
    "a=msid-semantic: WMS secret-stream-a secret-stream-b",
    "m=audio 9 UDP/TLS/RTP/SAVPF 111",
    "c=IN IP6 2001:4860:4860::8888",
    "a=ice-ufrag:myufrag",
    "a=ice-pwd:supersecreticepwd",
    "a=fingerprint:sha-256 AA:BB:CC",
    "a=candidate:1 1 udp 2122260223 203.0.113.42 54321 typ host ufrag candUfragSecret",
    "a=msid:secret-stream-a secret-track-a",
    "a=ssrc:4123456789 cname:shared-secret-cname",
    "m=video 9 UDP/TLS/RTP/SAVPF 96",
    "a=msid:- secret-track-b",
    "a=ssrc:4223456789 cname:shared-secret-cname",
    "",
  ].join("\r\n");

  const scrubbedHeaders = anon.scrubRawHeaders([
    "Host", "portal.secret-corp.example.org:8443",
    "Authorization", `Bearer ${secretJwt}`,
    "Cookie", "session=abcd1234; csrf=xyz987",
    "Set-Cookie", "CMSINITIAL=rotated999; Path=/; HttpOnly; Secure; SameSite=Lax; Domain=portal.secret-corp.example.org",
    "Location", "https://portal.secret-corp.example.org/en-US/meeting/MyRealRoom999?secret=LOCSECRET",
    "Origin", "https://portal.secret-corp.example.org:8443",
    "User-Agent", "Mozilla/5.0 Chrome/136.0.0.0",
  ]);
  const scrubbedPath = anon.scrubUrlPath("/en-US/meeting/MyRealRoom999?passcode=TopSecretPass&secret=S3CR3T");
  const scrubbedGuidPaths = [
    anon.scrubUrlPath("/api/call/participants/550e8400-e29b-41d4-a716-446655440000"),
    anon.scrubUrlPath("/api/call/messageBoard/msg-guid-12345"),
    anon.scrubUrlPath("/api/call/directedmessage/dm-guid-67890"),
  ];
  const scrubbedJson = anon.scrubJson({
    jwt: secretJwt,
    brandTitle: "SecretBrandOrg",
    displayName: "AliceRealName",
    turnServers: [
      {
        address: "turn.secret-corp.example.org:3478",
        username: "turnUserSecret",
        password: "turnPasswordSecret",
        credential: "turn-secret-cred",
      },
    ],
    data: doubleEncodedData,
    sdp,
  });
  const scrubbedLongText = anon.scrubBody(longText, "text/plain");
  const dump = JSON.stringify({
    scrubbedHeaders,
    scrubbedPath,
    scrubbedGuidPaths,
    scrubbedJson,
    scrubbedLongText,
  });
  for (const forbidden of [
    "portal.secret-corp.example.org",
    "secret-corp.example.org",
    "turn.secret-corp.example.org",
    "MyRealRoom999",
    "TopSecretPass",
    "S3CR3T",
    "LOCSECRET",
    "AliceRealName",
    "SecretBrandOrg",
    "abcd1234",
    "xyz987",
    "rotated999",
    "203.0.113.42",
    "54321",
    "2001:4860:4860::8888",
    "myufrag",
    "candUfragSecret",
    "supersecreticepwd",
    "AA:BB:CC",
    "550e8400-e29b-41d4-a716-446655440000",
    "msg-guid-12345",
    "dm-guid-67890",
    "part-guid-secret-111",
    "alice.real",
    "Confidential message",
    "turnUserSecret",
    "turnPasswordSecret",
    "turn-secret-cred",
    "secret-stream-a",
    "secret-stream-b",
    "secret-track-a",
    "secret-track-b",
    "shared-secret-cname",
    "4123456789",
    "4223456789",
    "SECRET_ACROSS_2000_BOUNDARY_99",
    secretJwt,
  ]) {
    if (dump.includes(forbidden)) {
      console.error(`SELF-TEST FAILED: leaked '${forbidden}' in:\n${dump}`);
      process.exit(1);
    }
  }
  const uaVal = Object.fromEntries(scrubbedHeaders)["User-Agent"];
  if (!uaVal.includes("Chrome/136.0.0.0")) {
    console.error(`SELF-TEST FAILED: User-Agent version mangled: ${uaVal}`);
    process.exit(1);
  }
  const setCookieVal = Object.fromEntries(scrubbedHeaders)["Set-Cookie"];
  if (!setCookieVal.includes("Path=/; HttpOnly; Secure; SameSite=Lax; Domain=meeting.example.test")) {
    console.error(`SELF-TEST FAILED: Set-Cookie attributes lost: ${setCookieVal}`);
    process.exit(1);
  }
  if (!scrubbedJson.sdp.includes("a=ssrc:<SSRC_01> cname:<CNAME_01>") ||
      !scrubbedJson.sdp.includes("a=ssrc:<SSRC_02> cname:<CNAME_01>") ||
      !scrubbedJson.sdp.includes("a=msid:<MSID_01> <TRACK_01>") ||
      !scrubbedJson.sdp.includes("a=msid:- <TRACK_02>")) {
    console.error(`SELF-TEST FAILED: SDP SSRC/MSID normalization broken:\n${scrubbedJson.sdp}`);
    process.exit(1);
  }

  // Verify RFC 6455 fragmented frame reassembly + interleaved ping control frame
  const reassembled = [];
  const tap = new WsFrameTap((msg) => reassembled.push(msg));
  const part1 = Buffer.from('{"requestId":1,"path":"/api/call/chat', "utf8");
  const part2 = Buffer.from('/messages","data":{"text":"hi"}}', "utf8");
  const ping = Buffer.from("ping", "utf8");
  const wire = Buffer.concat([
    buildWsFrame(false, 1, part1, true),
    buildWsFrame(true, 9, ping, true),
    buildWsFrame(true, 0, part2, true),
  ]);
  // Feed byte-by-byte / uneven chunks
  tap.push(wire.subarray(0, 7));
  tap.push(wire.subarray(7));
  if (
    reassembled.length !== 2 ||
    reassembled[0].opcode !== 9 ||
    reassembled[1].opcode !== 1 ||
    reassembled[1].payload.toString("utf8") !== '{"requestId":1,"path":"/api/call/chat/messages","data":{"text":"hi"}}'
  ) {
    console.error("SELF-TEST FAILED: WS fragmented frame reassembly failed", reassembled);
    process.exit(1);
  }

  console.log("WIRETAP_PROXY_SELF_TEST_OK");
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const args = process.argv.slice(2);
  if (args.includes("--self-test")) {
    runSelfTest();
    process.exit(0);
  }
  const getArg = (flag, fallback = null) => {
    const i = args.indexOf(flag);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
  };
  const upstreamUrl = getArg("--upstream");
  const outPath = getArg("--out");
  const listenPort = Number(getArg("--listen-port", "0"));
  if (!upstreamUrl || !outPath) {
    console.error("Usage: wiretap_proxy.mjs --upstream <url> --out <trace.jsonl> [--listen-port 0]");
    process.exit(2);
  }
  const proxy = await startWiretapProxy({ upstreamUrl, outPath, listenPort });
  console.log(`WIRETAP_READY ${proxy.baseUrl}`);
  const shutdown = async () => {
    await proxy.close();
    process.exit(0);
  };
  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}
