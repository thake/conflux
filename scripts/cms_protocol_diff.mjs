#!/usr/bin/env node
/**
 * Deterministic CMS Web Bridge 3 Protocol-Diff Comparator.
 *
 * Compares anonymized JSONL wire traces from a reference browser session and
 * Conflux across HTTP sequences/versions, exact header order/casing, cookie
 * capture/replay, WebSocket upgrades/RPCs/ACKs/close codes, and per-offer
 * SDP/ICE/streams parity.
 *
 * Includes a built-in fail-closed leak verification pass over both input traces
 * and generated JSON/Markdown reports.
 *
 * Usage:
 *   node scripts/cms_protocol_diff.mjs \
 *     --browser <browser.jsonl> --conflux <conflux.jsonl> \
 *     --out-json <diff_report.json> --out-md <diff_report.md> [--strict] [--redact a,b]
 *   node scripts/cms_protocol_diff.mjs --self-test
 */

import fs from "node:fs";
import net from "node:net";
import path from "node:path";

const SEVERITIES = ["CRITICAL", "HIGH", "MEDIUM", "LOW"];
const SEVERITY_RANK = Object.fromEntries(SEVERITIES.map((s, i) => [s, i]));

const JWT_RE = /\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b/g;
const UA_VER_RE =
  /\b(?:HeadlessChrome|Chrome|Chromium|Firefox|Safari|AppleWebKit|CriOS|FxiOS|Edg|OPR|Version|Electron|Android)\/\d+\.\d+\.\d+\.\d+\b/gi;
const IPV4_RE = /\b(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\b/g;
const IPV6_RE =
  /(?<![A-Za-z0-9:])(?:[0-9a-fA-F]{0,4}:){2,7}[0-9a-fA-F]{0,4}(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9:])/g;

const DYNAMIC_IGNORE_HEADERS = new Set([
  "content-length",
  "date",
  "etag",
  "last-modified",
  "x-request-id",
  "cf-ray",
]);

function expandRedactTokens(rawList = []) {
  const tokens = new Set();
  for (const raw of rawList) {
    const s = String(raw || "").trim();
    if (!s) continue;
    if (!s.includes("://") && s.length >= 3) tokens.add(s);
    if (s.includes("://")) {
      try {
        const u = new URL(s);
        if (
          u.hostname &&
          u.hostname !== "127.0.0.1" &&
          u.hostname !== "localhost" &&
          !u.hostname.endsWith(".example.test")
        ) {
          tokens.add(u.hostname);
        }
        const m = u.pathname.match(/\/meeting\/([^/?]+)/i);
        if (m && m[1].length >= 3) tokens.add(m[1]);
        for (const [, v] of u.searchParams.entries()) {
          if (v.length >= 3) tokens.add(v);
        }
      } catch {}
    }
  }
  return Array.from(tokens).sort((a, b) => b.length - a.length);
}

/**
 * Fail-closed leak scanner over raw trace/report text.
 * Returns an array of leak descriptions (empty means clean).
 */
export function scanTextForLeaks(text, label = "trace", extraRedacts = []) {
  const leaks = [];
  if (!text) return leaks;

  const redactedTokens = expandRedactTokens(extraRedacts);
  const lowerText = text.toLowerCase();
  for (const tok of redactedTokens) {
    if (lowerText.includes(tok.toLowerCase())) {
      leaks.push(`${label}: leaked caller redact token (len=${tok.length})`);
    }
  }

  const jwtMatches = text.match(JWT_RE);
  if (jwtMatches && jwtMatches.length > 0) {
    leaks.push(`${label}: leaked raw JWT (${jwtMatches.length} occurrence(s))`);
  }

  // Strip browser User-Agent dotted versions before IPv4 scanning
  const ipv4Text = text.replace(UA_VER_RE, "Browser/VERSION");
  for (const m of ipv4Text.matchAll(IPV4_RE)) {
    const ip = m[1];
    const octets = ip.split(".").map(Number);
    if (octets.some((n) => n > 255)) continue;
    if (ip === "0.0.0.0" || ip === "127.0.0.1" || ip.startsWith("198.51.100.")) continue;
    leaks.push(`${label}: leaked unredacted IPv4 address (${ip})`);
    break;
  }

  for (const m of text.matchAll(IPV6_RE)) {
    const core = m[0].split("%", 1)[0];
    if (core === "::" || core === "::1" || core.toLowerCase().startsWith("2001:db8::")) continue;
    if (net.isIPv6(core)) {
      leaks.push(`${label}: leaked unredacted IPv6 address`);
      break;
    }
  }

  for (const line of text.split(/\r?\n/)) {
    if (/a=ice-pwd:(?!<ICE_PWD>(?:\\\\r|\\\\n|\\r|\\n|\\"|"|$))/.test(line)) {
      leaks.push(`${label}: leaked raw a=ice-pwd`);
      break;
    }
    if (/a=ice-ufrag:(?!<UFRAG>(?:\\\\r|\\\\n|\\r|\\n|\\"|"|$))/.test(line)) {
      leaks.push(`${label}: leaked raw a=ice-ufrag`);
      break;
    }
    if (/\btyp\s+(?:host|srflx|prflx|relay)\b[^"\\]*\bufrag\s+(?!<UFRAG>(?:\\\\r|\\\\n|\\r|\\n|\\"|"|\s|$))/.test(line)) {
      leaks.push(`${label}: leaked raw candidate ufrag`);
      break;
    }
    if (/a=fingerprint:\S+\s+(?!<FINGERPRINT>)/.test(line)) {
      leaks.push(`${label}: leaked raw a=fingerprint`);
      break;
    }
  }

  return leaks;
}

export function parseJsonlTrace(text) {
  const events = [];
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    events.push(JSON.parse(line));
  }
  return events;
}

export function isStaticBrowserAsset(rawPath) {
  const clean = String(rawPath || "").split("?")[0];
  if (
    clean.startsWith("/api/") ||
    clean.startsWith("/websockify") ||
    clean === "/" ||
    clean.startsWith("/invited.sf") ||
    clean.startsWith("/meeting/")
  ) {
    return false;
  }
  if (
    clean.startsWith("/static/") ||
    clean.startsWith("/assets/") ||
    clean.startsWith("/images/") ||
    clean.startsWith("/fonts/") ||
    clean.startsWith("/locales/") ||
    clean === "/favicon.ico" ||
    clean === "/manifest.json"
  ) {
    return true;
  }
  return /\.(?:js|mjs|css|svg|png|jpe?g|gif|webp|ico|woff2?|ttf|eot|map)$/i.test(clean);
}

function normalizeHttpPath(rawPath) {
  const [pathOnly, query] = String(rawPath || "/").split("?", 2);
  let norm = pathOnly
    .replace(/^\/[a-z]{2}-[A-Z]{2}(\/meeting\/)/i, "$1")
    .replace(/\/api\/call\/(participants|messageBoard|directedmessage)\/<GUID_\d+>/gi, "/api/call/$1/<GUID>");
  if (query) {
    const keys = query
      .split("&")
      .map((kv) => kv.split("=")[0])
      .filter(Boolean);
    if (keys.length > 0) norm += `?${keys.join("&")}`;
  }
  return norm;
}

function normalizeRpcPath(rawPath) {
  return String(rawPath || "")
    .replace(/\/api\/call\/(participants|messageBoard|directedmessage)\/<GUID_\d+>/gi, "/api/call/$1/<GUID>");
}

function normalizeHttpVersion(ver) {
  if (!ver) return "UNKNOWN";
  return ver.startsWith("HTTP/") ? ver : `HTTP/${ver}`;
}

function parseSdp(sdpStr) {
  const lines = String(sdpStr || "")
    .replace(/\\r\\n/g, "\n")
    .split(/\r?\n/)
    .map((l) => l.trimEnd())
    .filter(Boolean);

  const session = {
    originUser: null,
    originAddr: null,
    bundle: null,
    msidSemantic: null,
    extmapAllowMixed: false,
    inlineCandidates: 0,
  };
  const media = [];
  let cur = null;

  for (const line of lines) {
    if (line.startsWith("m=")) {
      const parts = line.slice(2).split(" ");
      cur = {
        kind: parts[0] || "",
        port: parts[1] || "",
        proto: parts[2] || "",
        payloadTypes: parts.slice(3),
        direction: null,
        codecs: [],
        rtpmapByPt: new Map(),
        rtcpFb: [],
        fmtp: [],
        extmap: [],
        rtcpMux: false,
        rtcpRsize: false,
        setup: null,
        msid: null,
        inlineCandidates: 0,
        ssrcs: [],
        ssrcGroups: [],
        cnames: new Set(),
      };
      media.push(cur);
      continue;
    }

    if (!cur) {
      if (line.startsWith("o=")) {
        const parts = line.slice(2).split(" ");
        session.originUser = parts[0] ?? null;
        session.originAddr = parts[5] ?? null;
      } else if (line.startsWith("a=group:BUNDLE")) {
        session.bundle = line.slice("a=group:BUNDLE".length).trim();
      } else if (line.startsWith("a=msid-semantic:")) {
        session.msidSemantic = line.slice("a=msid-semantic:".length).trim();
      } else if (line === "a=extmap-allow-mixed") {
        session.extmapAllowMixed = true;
      } else if (line.startsWith("a=candidate:")) {
        session.inlineCandidates += 1;
      }
      continue;
    }

    if (["a=sendrecv", "a=sendonly", "a=recvonly", "a=inactive"].includes(line)) {
      cur.direction = line.slice(2);
    } else if (line.startsWith("a=rtpmap:")) {
      const m = line.match(/^a=rtpmap:(\S+)\s+([^/\s]+(?:\/\d+(?:\/\d+)?)?)/);
      if (m) {
        const codecName = m[2].split("/")[0].toUpperCase();
        cur.rtpmapByPt.set(m[1], codecName);
      }
    } else if (line.startsWith("a=rtcp-fb:")) {
      cur.rtcpFb.push(line.slice("a=rtcp-fb:".length));
    } else if (line.startsWith("a=fmtp:")) {
      cur.fmtp.push(line.slice("a=fmtp:".length));
    } else if (line.startsWith("a=extmap:")) {
      const uri = line.split(/\s+/)[1] || line;
      cur.extmap.push(uri);
    } else if (line === "a=rtcp-mux") {
      cur.rtcpMux = true;
    } else if (line === "a=rtcp-rsize") {
      cur.rtcpRsize = true;
    } else if (line.startsWith("a=setup:")) {
      cur.setup = line.slice("a=setup:".length).trim();
    } else if (line.startsWith("a=msid:")) {
      cur.msid = line.slice("a=msid:".length).trim();
    } else if (line.startsWith("a=candidate:")) {
      cur.inlineCandidates += 1;
      session.inlineCandidates += 1;
    } else if (line.startsWith("a=ssrc-group:")) {
      cur.ssrcGroups.push(line.slice("a=ssrc-group:".length).trim().split(/\s+/)[0]);
    } else if (line.startsWith("a=ssrc:")) {
      const rest = line.slice("a=ssrc:".length);
      const sp = rest.indexOf(" ");
      if (sp > 0) {
        const ssrcTag = rest.slice(0, sp);
        const attr = rest.slice(sp + 1);
        if (!cur.ssrcs.includes(ssrcTag)) cur.ssrcs.push(ssrcTag);
        if (attr.startsWith("cname:")) cur.cnames.add(attr.slice("cname:".length).trim());
      }
    }
  }

  for (const m of media) {
    m.codecs = m.payloadTypes
      .map((pt) => m.rtpmapByPt.get(pt) || pt)
      .filter((c) => c !== "RTX" && c !== "RED" && c !== "ULPFEC");
  }

  return { session, media };
}

function extractHeadersSummary(headers) {
  return (headers || []).map(([k, v]) => [String(k), String(v)]);
}

function extractCookieNamesFromSetCookie(headers) {
  const names = [];
  for (const [k, v] of headers || []) {
    if (String(k).toLowerCase() === "set-cookie") {
      const eq = String(v).indexOf("=");
      if (eq > 0) {
        const name = v.slice(0, eq).trim();
        if (name && !names.includes(name)) names.push(name);
      }
    }
  }
  return names;
}

function extractCookieNamesFromCookieHeader(headers) {
  const names = [];
  for (const [k, v] of headers || []) {
    if (String(k).toLowerCase() === "cookie") {
      for (const part of String(v).split(";")) {
        const eq = part.indexOf("=");
        if (eq > 0) {
          const name = part.slice(0, eq).trim();
          if (name) names.push(name);
        }
      }
    }
  }
  return names;
}

function summarizeTrace(events) {
  const staticAssets = new Set();
  const httpReqs = [];
  const httpResps = [];
  const wsUpgrades = [];
  const wsUpgradeResps = [];
  const wsRpcReqs = [];
  const wsAckFrames = [];
  const wsPushes = [];
  const wsPings = [];
  const wsCloses = [];
  const wsDropsInjected = new Set();
  const s2cByWsAndReqId = new Map();
  const wsIndexById = new Map();

  const wsIdx = (wsId) => {
    const key = String(wsId || "0");
    if (!wsIndexById.has(key)) wsIndexById.set(key, wsIndexById.size);
    return wsIndexById.get(key);
  };

  for (const ev of events) {
    if (ev.type === "http_request") {
      if (isStaticBrowserAsset(ev.path)) {
        staticAssets.add(String(ev.path).split("?")[0]);
      } else {
        httpReqs.push({
          method: ev.method,
          path: normalizeHttpPath(ev.path),
          rawPath: ev.path,
          httpVersion: normalizeHttpVersion(ev.httpVersion),
          headers: extractHeadersSummary(ev.headers),
          body: ev.body ?? null,
        });
      }
    } else if (ev.type === "http_response") {
      if (!isStaticBrowserAsset(ev.path)) {
        httpResps.push({
          method: ev.method,
          path: normalizeHttpPath(ev.path),
          status: ev.status,
          httpVersion: normalizeHttpVersion(ev.httpVersion),
          headers: extractHeadersSummary(ev.headers),
        });
      }
    } else if (ev.type === "ws_upgrade_request") {
      wsUpgrades.push({
        wsSeq: wsIdx(ev.wsId),
        path: normalizeHttpPath(ev.path),
        headers: extractHeadersSummary(ev.headers),
      });
    } else if (ev.type === "ws_upgrade_response") {
      wsUpgradeResps.push({
        wsSeq: wsIdx(ev.wsId),
        statusLine: ev.statusLine || "",
        headers: extractHeadersSummary(ev.headers),
      });
    } else if (ev.type === "ws_c2s_frame") {
      const seq = wsIdx(ev.wsId);
      if (ev.opcode === 9) {
        wsPings.push({ dir: "c2s", wsSeq: seq, kind: "opcode9" });
      } else if (ev.body && typeof ev.body === "object") {
        if (ev.body["http-method"] && ev.body.path) {
          wsRpcReqs.push({
            wsSeq: seq,
            requestId: ev.body.requestId ?? null,
            method: ev.body["http-method"],
            path: normalizeRpcPath(ev.body.path),
            envelopeKeys: Object.keys(ev.body),
            body: ev.body,
          });
        } else if (ev.body.requestId !== undefined && ev.body.status !== undefined) {
          wsAckFrames.push({
            wsSeq: seq,
            requestId: ev.body.requestId,
            status: ev.body.status,
            keys: Object.keys(ev.body),
          });
        } else if (Object.keys(ev.body).length === 0 || ev.body.type === "ping") {
          wsPings.push({ dir: "c2s", wsSeq: seq, kind: "json" });
        }
      }
    } else if (ev.type === "ws_s2c_frame") {
      const seq = wsIdx(ev.wsId);
      if (ev.opcode === 9) {
        wsPings.push({ dir: "s2c", wsSeq: seq, kind: "opcode9" });
      } else if (ev.body && typeof ev.body === "object") {
        if (ev.body.requestId !== undefined && ev.body.status !== undefined && !ev.body["http-method"]) {
          s2cByWsAndReqId.set(`${seq}:${ev.body.requestId}`, ev.body);
        } else if (ev.body["http-method"] && ev.body.path) {
          wsPushes.push({
            wsSeq: seq,
            method: ev.body["http-method"],
            path: normalizeRpcPath(ev.body.path),
            requestId: ev.body.requestId ?? null,
            hasStringData: typeof ev.body.data === "string",
          });
        }
      }
    } else if (ev.type === "ws_drop_injected") {
      wsDropsInjected.add(wsIdx(ev.wsId));
    } else if (ev.type === "ws_closed") {
      const seq = wsIdx(ev.wsId);
      wsCloses.push({
        wsSeq: seq,
        closeCode: ev.closeCode ?? null,
        closedByClient: ev.closedByClient ?? null,
        dropInjected: wsDropsInjected.has(seq),
      });
    }
  }

  // Attach server response status to each RPC where captured
  for (const rpc of wsRpcReqs) {
    const resp = s2cByWsAndReqId.get(`${rpc.wsSeq}:${rpc.requestId}`);
    rpc.responseStatus = resp ? resp.status : null;
  }

  return {
    staticAssets: Array.from(staticAssets).sort(),
    httpReqs,
    httpResps,
    wsUpgrades,
    wsUpgradeResps,
    wsRpcReqs,
    wsAckFrames,
    wsPushes,
    wsPings,
    wsCloses,
  };
}

function addFinding(findings, severity, category, id, summary, browserVal, confluxVal) {
  findings.push({
    id,
    severity,
    category,
    summary,
    browser: browserVal,
    conflux: confluxVal,
  });
}

function compareHeaderLists(bHeaders, cHeaders, contextLabel, findings) {
  const bFiltered = bHeaders.filter(([k]) => !DYNAMIC_IGNORE_HEADERS.has(k.toLowerCase()));
  const cFiltered = cHeaders.filter(([k]) => !DYNAMIC_IGNORE_HEADERS.has(k.toLowerCase()));

  const bMap = new Map();
  for (const [k, v] of bFiltered) {
    const kl = k.toLowerCase();
    if (!bMap.has(kl)) bMap.set(kl, []);
    bMap.get(kl).push([k, v]);
  }
  const cMap = new Map();
  for (const [k, v] of cFiltered) {
    const kl = k.toLowerCase();
    if (!cMap.has(kl)) cMap.set(kl, []);
    cMap.get(kl).push([k, v]);
  }

  const allKeys = Array.from(new Set([...bMap.keys(), ...cMap.keys()])).sort();
  for (const kl of allKeys) {
    const bEntries = bMap.get(kl);
    const cEntries = cMap.get(kl);
    if (!bEntries) {
      addFinding(
        findings,
        "MEDIUM",
        "http_headers",
        `hdr_extra_${contextLabel}_${kl}`,
        `Extra header '${cEntries[0][0]}' sent by Conflux on ${contextLabel}`,
        null,
        cEntries.map((x) => `${x[0]}: ${x[1]}`)
      );
      continue;
    }
    if (!cEntries) {
      addFinding(
        findings,
        "MEDIUM",
        "http_headers",
        `hdr_missing_${contextLabel}_${kl}`,
        `Missing header '${bEntries[0][0]}' on ${contextLabel}`,
        bEntries.map((x) => `${x[0]}: ${x[1]}`),
        null
      );
      continue;
    }
    // Check casing
    if (bEntries[0][0] !== cEntries[0][0]) {
      addFinding(
        findings,
        "MEDIUM",
        "http_headers",
        `hdr_casing_${contextLabel}_${kl}`,
        `Header casing mismatch for '${kl}' on ${contextLabel}`,
        bEntries[0][0],
        cEntries[0][0]
      );
    }
    // Check key protocol header values
    if (
      ["accept", "content-type", "origin", "sec-websocket-protocol", "user-agent"].includes(kl) ||
      kl.startsWith("sec-fetch-")
    ) {
      const bv = bEntries.map((x) => x[1]).join(", ");
      const cv = cEntries.map((x) => x[1]).join(", ");
      if (bv !== cv) {
        addFinding(
          findings,
          kl === "sec-websocket-protocol" ? "HIGH" : "MEDIUM",
          "http_headers",
          `hdr_value_${contextLabel}_${kl}`,
          `Header '${bEntries[0][0]}' value differs on ${contextLabel}`,
          bv,
          cv
        );
      }
    }
  }

  // Compare shared header wire order
  const bSharedOrder = bFiltered.map(([k]) => k.toLowerCase()).filter((kl) => cMap.has(kl));
  const cSharedOrder = cFiltered.map(([k]) => k.toLowerCase()).filter((kl) => bMap.has(kl));
  if (JSON.stringify(bSharedOrder) !== JSON.stringify(cSharedOrder)) {
    addFinding(
      findings,
      "MEDIUM",
      "http_headers",
      `hdr_order_${contextLabel}`,
      `Header wire order differs on ${contextLabel}`,
      bSharedOrder,
      cSharedOrder
    );
  }
}

function compareOfferPayloads(bOffers, cOffers, findings) {
  const count = Math.max(bOffers.length, cOffers.length);
  for (let i = 0; i < count; i++) {
    const bo = bOffers[i];
    const co = cOffers[i];
    if (!bo || !co) {
      addFinding(
        findings,
        "HIGH",
        "sdp_offer",
        `offer_count_mismatch_${i}`,
        `SDP offer #${i} missing on ${!bo ? "browser" : "conflux"} side`,
        Boolean(bo),
        Boolean(co)
      );
      continue;
    }

    const bd = bo.body?.data && typeof bo.body.data === "object" ? bo.body.data : {};
    const cd = co.body?.data && typeof co.body.data === "object" ? co.body.data : {};

    // Compare offer payload key order & schema
    const bKeys = Object.keys(bd);
    const cKeys = Object.keys(cd);
    if (JSON.stringify(bKeys) !== JSON.stringify(cKeys)) {
      const missingKeys = bKeys.filter((k) => !cKeys.includes(k));
      const sev =
        missingKeys.some((k) => ["candidates", "streams", "isUnifiedPlan", "SDP", "sdp"].includes(k))
          ? "HIGH"
          : "MEDIUM";
      addFinding(
        findings,
        sev,
        "sdp_offer",
        `offer_${i}_payload_keys`,
        `SDP offer #${i} JSON payload keys/order differ`,
        bKeys,
        cKeys
      );
    }

    // isUnifiedPlan parity
    if (bd.isUnifiedPlan !== cd.isUnifiedPlan) {
      addFinding(
        findings,
        "HIGH",
        "sdp_offer",
        `offer_${i}_unified_plan`,
        `SDP offer #${i} isUnifiedPlan differs`,
        bd.isUnifiedPlan ?? null,
        cd.isUnifiedPlan ?? null
      );
    }

    // streams array order / purpose parity
    const bStreams = Array.isArray(bd.streams) ? bd.streams.map((s) => s.purpose || s) : null;
    const cStreams = Array.isArray(cd.streams) ? cd.streams.map((s) => s.purpose || s) : null;
    if (JSON.stringify(bStreams) !== JSON.stringify(cStreams)) {
      addFinding(
        findings,
        "HIGH",
        "sdp_offer",
        `offer_${i}_streams`,
        `SDP offer #${i} streams array differs`,
        bStreams,
        cStreams
      );
    }

    // out-of-band candidates schema
    const bCands = Array.isArray(bd.candidates) ? bd.candidates : null;
    const cCands = Array.isArray(cd.candidates) ? cd.candidates : null;
    if (Boolean(bCands) !== Boolean(cCands)) {
      addFinding(
        findings,
        "HIGH",
        "ice_candidates",
        `offer_${i}_oob_candidates_presence`,
        `SDP offer #${i} out-of-band candidates field presence differs`,
        bCands ? bCands.length : null,
        cCands ? cCands.length : null
      );
    } else if (bCands && cCands && bCands.length > 0 && cCands.length > 0) {
      const bCandKeys = Object.keys(bCands[0]);
      const cCandKeys = Object.keys(cCands[0]);
      if (JSON.stringify(bCandKeys) !== JSON.stringify(cCandKeys)) {
        addFinding(
          findings,
          "HIGH",
          "ice_candidates",
          `offer_${i}_oob_candidate_keys`,
          `SDP offer #${i} out-of-band candidate object keys differ`,
          bCandKeys,
          cCandKeys
        );
      }
      const bTypes = Array.from(
        new Set(bCands.map((x) => (String(x.candidate || "").match(/\btyp\s+(\S+)/) || [])[1]).filter(Boolean))
      ).sort();
      const cTypes = Array.from(
        new Set(cCands.map((x) => (String(x.candidate || "").match(/\btyp\s+(\S+)/) || [])[1]).filter(Boolean))
      ).sort();
      if (JSON.stringify(bTypes) !== JSON.stringify(cTypes)) {
        addFinding(
          findings,
          "MEDIUM",
          "ice_candidates",
          `offer_${i}_oob_candidate_types`,
          `SDP offer #${i} ICE candidate types differ`,
          bTypes,
          cTypes
        );
      }
    }

    const bSdpRaw = bd.SDP ?? bd.sdp ?? "";
    const cSdpRaw = cd.SDP ?? cd.sdp ?? "";
    const bSdp = parseSdp(bSdpRaw);
    const cSdp = parseSdp(cSdpRaw);

    if (Boolean(bSdp.session.inlineCandidates) !== Boolean(cSdp.session.inlineCandidates)) {
      addFinding(
        findings,
        "HIGH",
        "ice_candidates",
        `offer_${i}_inline_candidates`,
        `SDP offer #${i} inline a=candidate: presence differs`,
        bSdp.session.inlineCandidates,
        cSdp.session.inlineCandidates
      );
    }

    if (bSdp.session.originUser !== cSdp.session.originUser) {
      addFinding(
        findings,
        "MEDIUM",
        "sdp_session",
        `offer_${i}_origin_user`,
        `SDP offer #${i} o= username differs`,
        bSdp.session.originUser,
        cSdp.session.originUser
      );
    }
    if (bSdp.session.originAddr !== cSdp.session.originAddr) {
      addFinding(
        findings,
        "MEDIUM",
        "sdp_session",
        `offer_${i}_origin_addr`,
        `SDP offer #${i} o= address shape differs`,
        bSdp.session.originAddr,
        cSdp.session.originAddr
      );
    }
    if (bSdp.session.bundle !== cSdp.session.bundle) {
      addFinding(
        findings,
        "HIGH",
        "sdp_session",
        `offer_${i}_bundle`,
        `SDP offer #${i} a=group:BUNDLE differs`,
        bSdp.session.bundle,
        cSdp.session.bundle
      );
    }
    if (bSdp.session.extmapAllowMixed !== cSdp.session.extmapAllowMixed) {
      addFinding(
        findings,
        "MEDIUM",
        "sdp_session",
        `offer_${i}_extmap_allow_mixed`,
        `SDP offer #${i} a=extmap-allow-mixed presence differs`,
        bSdp.session.extmapAllowMixed,
        cSdp.session.extmapAllowMixed
      );
    }
    if (Boolean(bSdp.session.msidSemantic) !== Boolean(cSdp.session.msidSemantic)) {
      addFinding(
        findings,
        "MEDIUM",
        "sdp_session",
        `offer_${i}_msid_semantic`,
        `SDP offer #${i} a=msid-semantic presence differs`,
        bSdp.session.msidSemantic,
        cSdp.session.msidSemantic
      );
    }

    // Compare m= sections
    const bKinds = bSdp.media.map((m) => `${m.kind}:${m.direction}`);
    const cKinds = cSdp.media.map((m) => `${m.kind}:${m.direction}`);
    if (JSON.stringify(bKinds) !== JSON.stringify(cKinds)) {
      addFinding(
        findings,
        "HIGH",
        "sdp_media",
        `offer_${i}_media_sections`,
        `SDP offer #${i} m= sections (kind/order/direction) differ`,
        bKinds,
        cKinds
      );
    }

    const mCount = Math.min(bSdp.media.length, cSdp.media.length);
    for (let mi = 0; mi < mCount; mi++) {
      const bm = bSdp.media[mi];
      const cm = cSdp.media[mi];
      if (bm.proto !== cm.proto) {
        addFinding(
          findings,
          "HIGH",
          "sdp_media",
          `offer_${i}_m${mi}_proto`,
          `SDP offer #${i} m=${mi} (${bm.kind}) transport protocol differs`,
          bm.proto,
          cm.proto
        );
      }
      if (bm.setup !== cm.setup) {
        addFinding(
          findings,
          "HIGH",
          "sdp_media",
          `offer_${i}_m${mi}_setup`,
          `SDP offer #${i} m=${mi} (${bm.kind}) a=setup differs`,
          bm.setup,
          cm.setup
        );
      }
      if (bm.rtcpMux !== cm.rtcpMux) {
        addFinding(
          findings,
          "HIGH",
          "sdp_media",
          `offer_${i}_m${mi}_rtcp_mux`,
          `SDP offer #${i} m=${mi} (${bm.kind}) a=rtcp-mux differs`,
          bm.rtcpMux,
          cm.rtcpMux
        );
      }
      if (bm.rtcpRsize !== cm.rtcpRsize) {
        addFinding(
          findings,
          "MEDIUM",
          "sdp_media",
          `offer_${i}_m${mi}_rtcp_rsize`,
          `SDP offer #${i} m=${mi} (${bm.kind}) a=rtcp-rsize differs`,
          bm.rtcpRsize,
          cm.rtcpRsize
        );
      }
      const bUniqueCodecs = Array.from(new Set(bm.codecs));
      const cUniqueCodecs = Array.from(new Set(cm.codecs));
      if (JSON.stringify(bUniqueCodecs) !== JSON.stringify(cUniqueCodecs)) {
        addFinding(
          findings,
          "MEDIUM",
          "sdp_media",
          `offer_${i}_m${mi}_codecs`,
          `SDP offer #${i} m=${mi} (${bm.kind}) codec priority list differs`,
          bUniqueCodecs,
          cUniqueCodecs
        );
      }
      if (Boolean(bm.msid) !== Boolean(cm.msid)) {
        addFinding(
          findings,
          "MEDIUM",
          "sdp_media",
          `offer_${i}_m${mi}_msid`,
          `SDP offer #${i} m=${mi} (${bm.kind}, ${bm.direction}) a=msid presence differs`,
          bm.msid,
          cm.msid
        );
      }
      if (bm.ssrcs.length !== cm.ssrcs.length || bm.ssrcGroups.length !== cm.ssrcGroups.length) {
        addFinding(
          findings,
          "MEDIUM",
          "sdp_media",
          `offer_${i}_m${mi}_ssrc`,
          `SDP offer #${i} m=${mi} (${bm.kind}) SSRC/FID group count differs`,
          { ssrcs: bm.ssrcs.length, groups: bm.ssrcGroups },
          { ssrcs: cm.ssrcs.length, groups: cm.ssrcGroups }
        );
      }
    }
  }
}

export function compareCmsTraces(browserEvents, confluxEvents) {
  const b = summarizeTrace(browserEvents);
  const c = summarizeTrace(confluxEvents);
  const findings = [];

  // 1. HTTP Sequence & Versions
  const bHttpSeq = b.httpReqs.map((r) => `${r.method} ${r.path}`);
  const cHttpSeq = c.httpReqs.map((r) => `${r.method} ${r.path}`);
  const bHttpSet = new Set(bHttpSeq);
  const cHttpSet = new Set(cHttpSeq);

  for (const ep of Array.from(bHttpSet).sort()) {
    if (!cHttpSet.has(ep)) {
      addFinding(
        findings,
        "HIGH",
        "http_sequence",
        `http_missing_${ep}`,
        `Browser HTTP endpoint missing in Conflux: ${ep}`,
        ep,
        null
      );
    }
  }
  for (const ep of Array.from(cHttpSet).sort()) {
    if (!bHttpSet.has(ep)) {
      addFinding(
        findings,
        "HIGH",
        "http_sequence",
        `http_extra_${ep}`,
        `Extra HTTP endpoint in Conflux not seen in browser: ${ep}`,
        null,
        ep
      );
    }
  }

  // Compare per-endpoint HTTP version, status, and headers for shared endpoints
  const sharedHttpEps = Array.from(bHttpSet).filter((ep) => cHttpSet.has(ep)).sort();
  for (const ep of sharedHttpEps) {
    const br = b.httpReqs.find((r) => `${r.method} ${r.path}` === ep);
    const cr = c.httpReqs.find((r) => `${r.method} ${r.path}` === ep);
    if (br.httpVersion !== cr.httpVersion) {
      addFinding(
        findings,
        "MEDIUM",
        "http_version",
        `http_ver_${ep}`,
        `HTTP version differs for ${ep}`,
        br.httpVersion,
        cr.httpVersion
      );
    }
    compareHeaderLists(br.headers, cr.headers, `http_${ep.replace(/\s+/g, "_")}`, findings);

    const bResp = b.httpResps.find((r) => `${r.method} ${r.path}` === ep);
    const cResp = c.httpResps.find((r) => `${r.method} ${r.path}` === ep);
    if (bResp && cResp && bResp.status !== cResp.status) {
      const oneFailed =
        (bResp.status < 400 && cResp.status >= 400) ||
        (cResp.status < 400 && bResp.status >= 400);
      addFinding(
        findings,
        oneFailed ? "CRITICAL" : "HIGH",
        "http_status",
        `http_status_${ep}`,
        `HTTP response status differs for ${ep}`,
        bResp.status,
        cResp.status
      );
    }
  }

  // 2. Cookie Capture & Replay Parity
  const bSetCookies = Array.from(
    new Set(
      [...b.httpResps, ...b.wsUpgradeResps].flatMap((r) => extractCookieNamesFromSetCookie(r.headers))
    )
  ).sort();
  const cSetCookies = Array.from(
    new Set(
      [...c.httpResps, ...c.wsUpgradeResps].flatMap((r) => extractCookieNamesFromSetCookie(r.headers))
    )
  ).sort();

  const bReplayedApiCookies = Array.from(
    new Set(
      b.httpReqs
        .filter((r) => r.path.startsWith("/api/"))
        .flatMap((r) => extractCookieNamesFromCookieHeader(r.headers))
    )
  ).sort();
  const cReplayedApiCookies = Array.from(
    new Set(
      c.httpReqs
        .filter((r) => r.path.startsWith("/api/"))
        .flatMap((r) => extractCookieNamesFromCookieHeader(r.headers))
    )
  ).sort();

  if (bSetCookies.length > 0 && JSON.stringify(bReplayedApiCookies) !== JSON.stringify(cReplayedApiCookies)) {
    addFinding(
      findings,
      "HIGH",
      "cookies",
      "cookie_api_replay",
      "Cookie names replayed on /api/* differ between browser and Conflux",
      { setCookies: bSetCookies, replayed: bReplayedApiCookies },
      { setCookies: cSetCookies, replayed: cReplayedApiCookies }
    );
  }

  const bWsCookies = b.wsUpgrades[0] ? extractCookieNamesFromCookieHeader(b.wsUpgrades[0].headers) : [];
  const cWsCookies = c.wsUpgrades[0] ? extractCookieNamesFromCookieHeader(c.wsUpgrades[0].headers) : [];
  if (JSON.stringify(bWsCookies) !== JSON.stringify(cWsCookies)) {
    addFinding(
      findings,
      "HIGH",
      "cookies",
      "cookie_ws_upgrade_replay",
      "Cookie header names/order/duplicates on WS upgrade differ",
      bWsCookies,
      cWsCookies
    );
  }

  // 3. WebSocket Upgrade Parity
  if (b.wsUpgrades.length === 0 || c.wsUpgrades.length === 0) {
    if (b.wsUpgrades.length !== c.wsUpgrades.length) {
      addFinding(
        findings,
        "CRITICAL",
        "ws_upgrade",
        "ws_upgrade_missing",
        "WebSocket upgrade missing on one side",
        b.wsUpgrades.length,
        c.wsUpgrades.length
      );
    }
  } else {
    if (b.wsUpgrades[0].path !== c.wsUpgrades[0].path) {
      addFinding(
        findings,
        "HIGH",
        "ws_upgrade",
        "ws_upgrade_path",
        "WebSocket upgrade path differs",
        b.wsUpgrades[0].path,
        c.wsUpgrades[0].path
      );
    }
    compareHeaderLists(b.wsUpgrades[0].headers, c.wsUpgrades[0].headers, "ws_upgrade", findings);
    const bUpResp = b.wsUpgradeResps[0]?.statusLine || null;
    const cUpResp = c.wsUpgradeResps[0]?.statusLine || null;
    if (bUpResp && cUpResp && bUpResp.split(" ")[1] !== cUpResp.split(" ")[1]) {
      addFinding(
        findings,
        "CRITICAL",
        "ws_upgrade",
        "ws_upgrade_status",
        "WebSocket upgrade response status differs",
        bUpResp,
        cUpResp
      );
    }
  }

  const isOfferRpc = (r) =>
    r.method === "POST" &&
    (r.path.includes("/description/offer") || r.path.includes("/webrtc/offer"));
  const bOffers = b.wsRpcReqs.filter(isOfferRpc);
  const cOffers = c.wsRpcReqs.filter(isOfferRpc);

  const hasUpfrontNonHostCandidates = (offer) => {
    const cands = offer?.body?.data?.candidates;
    if (!Array.isArray(cands) || cands.length === 0) return false;
    return cands.some((cand) => {
      const candLine = typeof cand === "string" ? cand : cand?.candidate;
      return /\btyp\s+(?:srflx|relay)\b/.test(String(candLine || ""));
    });
  };

  // 4. WebSocket RPC Sequence, Rejections & Key Order Parity
  const bRpcSeq = b.wsRpcReqs.map((r) => `${r.method} ${r.path}`);
  const cRpcSeq = c.wsRpcReqs.map((r) => `${r.method} ${r.path}`);
  const bRpcSet = new Set(bRpcSeq);
  const cRpcSet = new Set(cRpcSeq);

  for (const rpc of Array.from(bRpcSet).sort()) {
    if (!cRpcSet.has(rpc)) {
      const isConditionalTrickle =
        rpc === "POST /api/call/description/candidates" && hasUpfrontNonHostCandidates(cOffers[0]);
      addFinding(
        findings,
        isConditionalTrickle ? "LOW" : "HIGH",
        isConditionalTrickle ? "conditional_trickle_ice" : "ws_rpc",
        `rpc_missing_${rpc}`,
        isConditionalTrickle
          ? `Browser WS RPC omitted in Conflux because offer #0 already bundled non-host ICE candidates: ${rpc}`
          : `Browser WS RPC missing in Conflux: ${rpc}`,
        rpc,
        null
      );
    }
  }
  for (const rpc of Array.from(cRpcSet).sort()) {
    if (!bRpcSet.has(rpc)) {
      const isConditionalTrickle =
        rpc === "POST /api/call/description/candidates" && hasUpfrontNonHostCandidates(bOffers[0]);
      addFinding(
        findings,
        isConditionalTrickle ? "LOW" : "HIGH",
        isConditionalTrickle ? "conditional_trickle_ice" : "ws_rpc",
        `rpc_extra_${rpc}`,
        isConditionalTrickle
          ? `Extra WS RPC in Conflux because browser offer #0 already bundled non-host ICE candidates: ${rpc}`
          : `Extra WS RPC in Conflux not seen in browser: ${rpc}`,
        null,
        rpc
      );
    }
  }

  const sharedRpcs = Array.from(bRpcSet).filter((r) => cRpcSet.has(r)).sort();
  for (const rpc of sharedRpcs) {
    const br = b.wsRpcReqs.find((r) => `${r.method} ${r.path}` === rpc);
    const cr = c.wsRpcReqs.find((r) => `${r.method} ${r.path}` === rpc);
    if (
      br.responseStatus !== null &&
      cr.responseStatus !== null &&
      ((br.responseStatus < 400 && cr.responseStatus >= 400) ||
        (cr.responseStatus < 400 && br.responseStatus >= 400))
    ) {
      addFinding(
        findings,
        "CRITICAL",
        "ws_rpc",
        `rpc_status_${rpc}`,
        `WS RPC server response status differs for ${rpc}`,
        br.responseStatus,
        cr.responseStatus
      );
    }
    if (JSON.stringify(br.envelopeKeys) !== JSON.stringify(cr.envelopeKeys)) {
      addFinding(
        findings,
        "MEDIUM",
        "ws_rpc",
        `rpc_envelope_keys_${rpc}`,
        `WS RPC envelope key order/presence differs for ${rpc}`,
        br.envelopeKeys,
        cr.envelopeKeys
      );
    }
    const bDataKeys = br.body?.data && typeof br.body.data === "object" ? Object.keys(br.body.data) : null;
    const cDataKeys = cr.body?.data && typeof cr.body.data === "object" ? Object.keys(cr.body.data) : null;
    if (JSON.stringify(bDataKeys) !== JSON.stringify(cDataKeys)) {
      addFinding(
        findings,
        "MEDIUM",
        "ws_rpc",
        `rpc_payload_keys_${rpc}`,
        `WS RPC payload 'data' keys/order differ for ${rpc}`,
        bDataKeys,
        cDataKeys
      );
    }
  }

  // Server-push ACK envelope parity
  const bAckKeys = b.wsAckFrames[0]?.keys || null;
  const cAckKeys = c.wsAckFrames[0]?.keys || null;
  if (b.wsPushes.length > 0 && JSON.stringify(bAckKeys) !== JSON.stringify(cAckKeys)) {
    addFinding(
      findings,
      bAckKeys && !cAckKeys ? "HIGH" : "MEDIUM",
      "ws_ack",
      "ws_server_push_ack",
      "Server-push ACK envelope keys/presence differ",
      bAckKeys,
      cAckKeys
    );
  }

  // Keepalive / ping parity
  if ((b.wsPings.length > 0) !== (c.wsPings.length > 0)) {
    addFinding(
      findings,
      "LOW",
      "ws_keepalive",
      "ws_ping_presence",
      "WebSocket ping/keepalive presence differs",
      b.wsPings.map((p) => p.kind),
      c.wsPings.map((p) => p.kind)
    );
  }

  // WS close code parity (ignore intentional injected drop closes)
  const bCleanCloses = b.wsCloses.filter((x) => !x.dropInjected).map((x) => x.closeCode);
  const cCleanCloses = c.wsCloses.filter((x) => !x.dropInjected).map((x) => x.closeCode);
  if (
    bCleanCloses.length > 0 &&
    cCleanCloses.length > 0 &&
    JSON.stringify(bCleanCloses) !== JSON.stringify(cCleanCloses)
  ) {
    addFinding(
      findings,
      "HIGH",
      "ws_close",
      "ws_close_code",
      "WebSocket close code differs",
      bCleanCloses,
      cCleanCloses
    );
  }

  // 5. Per-offer SDP & ICE Parity
  compareOfferPayloads(bOffers, cOffers, findings);

  findings.sort((x, y) => {
    const r = (SEVERITY_RANK[x.severity] ?? 99) - (SEVERITY_RANK[y.severity] ?? 99);
    if (r !== 0) return r;
    if (x.category !== y.category) return x.category < y.category ? -1 : 1;
    return x.id < y.id ? -1 : x.id > y.id ? 1 : 0;
  });

  const counts = { CRITICAL: 0, HIGH: 0, MEDIUM: 0, LOW: 0 };
  for (const f of findings) counts[f.severity] = (counts[f.severity] || 0) + 1;

  return {
    schemaVersion: 1,
    summary: {
      counts,
      totalFindings: findings.length,
      browserHttpCount: b.httpReqs.length,
      confluxHttpCount: c.httpReqs.length,
      browserWsRpcCount: b.wsRpcReqs.length,
      confluxWsRpcCount: c.wsRpcReqs.length,
      browserOfferCount: bOffers.length,
      confluxOfferCount: cOffers.length,
    },
    informational_browser_assets: {
      count: b.staticAssets.length,
      paths: b.staticAssets,
    },
    findings,
  };
}

export function renderMarkdownReport(report) {
  const lines = [
    "# CMS Web Bridge 3 Protocol-Diff Report",
    "",
    "## Summary",
    "",
    `- **CRITICAL:** ${report.summary.counts.CRITICAL}`,
    `- **HIGH:** ${report.summary.counts.HIGH}`,
    `- **MEDIUM:** ${report.summary.counts.MEDIUM}`,
    `- **LOW:** ${report.summary.counts.LOW}`,
    `- **HTTP Requests (non-asset):** Browser=${report.summary.browserHttpCount}, Conflux=${report.summary.confluxHttpCount}`,
    `- **WS RPCs:** Browser=${report.summary.browserWsRpcCount}, Conflux=${report.summary.confluxWsRpcCount}`,
    `- **SDP Offers:** Browser=${report.summary.browserOfferCount}, Conflux=${report.summary.confluxOfferCount}`,
    `- **Informational Browser Static Assets Filtered:** ${report.informational_browser_assets.count}`,
    "",
    "## Findings",
    "",
  ];
  if (report.findings.length === 0) {
    lines.push("Zero protocol differences detected.");
  } else {
    lines.push("| Severity | Category | ID | Summary | Browser | Conflux |");
    lines.push("|---|---|---|---|---|---|");
    for (const f of report.findings) {
      const esc = (v) => JSON.stringify(v).replace(/\|/g, "\\|");
      lines.push(
        `| ${f.severity} | ${f.category} | \`${f.id}\` | ${f.summary.replace(/\|/g, "\\|")} | \`${esc(f.browser)}\` | \`${esc(f.conflux)}\` |`
      );
    }
  }
  lines.push("");
  return lines.join("\n");
}

function runSelfTest() {
  // 1. Determinism & diff detection
  const browserLines = [
    { type: "http_request", httpVersion: "HTTP/2.0", method: "GET", path: "/static/app.js", headers: [["Host", "meeting.example.test"]] },
    { type: "http_request", httpVersion: "HTTP/2.0", method: "GET", path: "/api/configuration", headers: [["Host", "meeting.example.test"], ["Accept", "application/json, text/plain, */*"]] },
    { type: "http_response", httpVersion: "HTTP/2.0", method: "GET", path: "/api/configuration", status: 200, headers: [["Set-Cookie", "CMSINITIAL=cookie_01; Path=/; HttpOnly; Secure"]] },
    { type: "http_request", httpVersion: "HTTP/2.0", method: "POST", path: "/api/join", headers: [["Host", "meeting.example.test"], ["Cookie", "CMSINITIAL=cookie_01"]] },
    { type: "ws_upgrade_request", wsId: "aaaa1111", path: "/websockify/", headers: [["Host", "meeting.example.test"], ["Cookie", "CMSINITIAL=cookie_01"]] },
    { type: "ws_upgrade_response", wsId: "aaaa1111", statusLine: "HTTP/1.1 101 Switching Protocols", headers: [] },
    {
      type: "ws_c2s_frame",
      wsId: "aaaa1111",
      opcode: 1,
      isText: true,
      body: {
        requestId: 1,
        "http-method": "POST",
        path: "/api/call/webrtc/offer",
        data: {
          SDP: "v=0\r\no=- <SESSID_10d> 2 IN IP4 127.0.0.1\r\na=group:BUNDLE 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\na=setup:actpass\r\na=rtcp-mux\r\na=sendrecv\r\n",
          candidates: [{ candidate: "candidate:1 1 udp 1 198.51.100.1 <PORT> typ host", sdpMid: "0", sdpMLineIndex: 0 }],
          streams: [{ purpose: "Main" }],
          isUnifiedPlan: true,
        },
      },
    },
    { type: "ws_closed", wsId: "aaaa1111", closeCode: 1000, closedByClient: true },
  ];

  const confluxLines = [
    { type: "http_request", httpVersion: "HTTP/1.1", method: "POST", path: "/api/join", headers: [["Host", "meeting.example.test"]] },
    { type: "ws_upgrade_request", wsId: "bbbb2222", path: "/websockify/", headers: [["Host", "meeting.example.test"]] },
    { type: "ws_upgrade_response", wsId: "bbbb2222", statusLine: "HTTP/1.1 101 Switching Protocols", headers: [] },
    {
      type: "ws_c2s_frame",
      wsId: "bbbb2222",
      opcode: 1,
      isText: true,
      body: {
        requestId: 1,
        "http-method": "POST",
        path: "/api/call/webrtc/offer",
        data: {
          sdp: "v=0\r\no=str0m <SESSID_10d> 2 IN IP4 0.0.0.0\r\na=group:BUNDLE 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\na=setup:actpass\r\na=rtcp-mux\r\na=sendonly\r\n",
          isUnifiedPlan: false,
        },
      },
    },
    { type: "ws_closed", wsId: "bbbb2222", closeCode: 1005, closedByClient: true },
  ];

  const r1 = compareCmsTraces(browserLines, confluxLines);
  const r2 = compareCmsTraces(browserLines, confluxLines);
  const j1 = JSON.stringify(r1, null, 2);
  const j2 = JSON.stringify(r2, null, 2);
  const m1 = renderMarkdownReport(r1);
  const m2 = renderMarkdownReport(r2);
  if (j1 !== j2 || m1 !== m2) {
    console.error("SELF-TEST FAILED: non-deterministic output");
    process.exit(1);
  }
  if (r1.informational_browser_assets.count !== 1) {
    console.error("SELF-TEST FAILED: static asset filtering broken", r1.informational_browser_assets);
    process.exit(1);
  }
  const ids = new Set(r1.findings.map((f) => f.id));
  for (const expected of [
    "http_missing_GET /api/configuration",
    "http_ver_POST /api/join",
    "cookie_ws_upgrade_replay",
    "offer_0_unified_plan",
    "offer_0_media_sections",
    "ws_close_code",
  ]) {
    if (!ids.has(expected)) {
      console.error(`SELF-TEST FAILED: expected finding '${expected}', got ${Array.from(ids).join(", ")}`);
      process.exit(1);
    }
  }

  // 2. Leak rejection tests
  const cleanLeaks = scanTextForLeaks(
    [
      '{"ua":"Mozilla/5.0 HeadlessChrome/159.0.0.0 Chrome/159.0.8154.58","ip":"198.51.100.1","ip6":"2001:db8::1","cand":"candidate:1 1 udp 1 198.51.100.1 <PORT> typ host ufrag <UFRAG>","sdp":"a=ice-pwd:<ICE_PWD>\\na=ice-ufrag:<UFRAG>\\na=fingerprint:sha-256 <FINGERPRINT>"}',
      '{"data":"{\\"sdp\\":\\"v=0\\\\r\\\\na=ice-pwd:<ICE_PWD>\\\\r\\\\na=ice-ufrag:<UFRAG>\\\\na=ice-ufrag:<UFRAG>\\"}","cand":"candidate:1 1 udp 1 198.51.100.1 <PORT> typ host ufrag <UFRAG>\\r\\n"}',
    ].join("\n"),
    "clean",
    ["SecretHost.de"]
  );
  if (cleanLeaks.length !== 0) {
    console.error("SELF-TEST FAILED: false positive in leak scanner:", cleanLeaks);
    process.exit(1);
  }
  const badJwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def456ghi789";
  for (const [name, sample] of [
    ["ipv4", '{"ip":"203.0.113.5"}'],
    ["ipv6", '{"ip":"2001:4860:4860::8888"}'],
    ["jwt", `{"jwt":"${badJwt}"}`],
    ["ice-pwd", '"a=ice-pwd:rawSecretPwd"'],
    ["double-encoded-ice-pwd", '{"data":"{\\"sdp\\":\\"a=ice-pwd:rawSecretPwd\\\\n\\"}"}'],
    ["double-encoded-ice-ufrag", '{"data":"{\\"sdp\\":\\"a=ice-ufrag:rawUfrag\\\\n\\"}"}'],
    ["cand-ufrag", '"candidate:1 1 udp 2130706175 198.51.100.1 <PORT> typ host ufrag rawCandUfrag"'],
    ["fingerprint", '"a=fingerprint:sha-256 AA:BB:CC:DD"'],
    ["token", '{"host":"SecretHost.de"}'],
  ]) {
    const found = scanTextForLeaks(sample, name, ["SecretHost.de"]);
    if (found.length === 0) {
      console.error(`SELF-TEST FAILED: leak scanner missed ${name}`);
      process.exit(1);
    }
  }

  // 3. Conditional trickle ICE classification tests
  const makeOfferLine = (candidates) =>
    JSON.stringify({
      type: "ws_c2s_frame",
      isText: true,
      body: {
        requestId: 1,
        "http-method": "POST",
        path: "/api/call/description/offer",
        data: {
          candidates,
          isUnifiedPlan: true,
          streams: [{ purpose: "main", id: "<STREAM_01>" }],
        },
      },
    });
  const trickleCandLine = JSON.stringify({
    type: "ws_c2s_frame",
    isText: true,
    body: {
      requestId: 2,
      "http-method": "POST",
      path: "/api/call/description/candidates",
      data: { candidates: [{ candidate: "candidate:2 1 udp 1686052607 198.51.100.2 <PORT> typ srflx ufrag <UFRAG>" }] },
    },
  });
  const browserTrickleTrace = [
    makeOfferLine([{ candidate: "candidate:1 1 udp 2130706175 198.51.100.1 <PORT> typ host ufrag <UFRAG>" }]),
    trickleCandLine,
  ].join("\n");
  const confluxUpfrontSrflxTrace = makeOfferLine([
    { candidate: "candidate:1 1 udp 2130706175 198.51.100.1 <PORT> typ host ufrag <UFRAG>" },
    { candidate: "candidate:2 1 udp 1686052607 198.51.100.2 <PORT> typ srflx ufrag <UFRAG>" },
  ]);
  const trickleLowReport = compareCmsTraces(
    parseJsonlTrace(browserTrickleTrace),
    parseJsonlTrace(confluxUpfrontSrflxTrace)
  );
  const trickleLowFinding = trickleLowReport.findings.find(
    (f) => f.id === "rpc_missing_POST /api/call/description/candidates"
  );
  if (
    !trickleLowFinding ||
    trickleLowFinding.severity !== "LOW" ||
    trickleLowFinding.category !== "conditional_trickle_ice"
  ) {
    console.error("SELF-TEST FAILED: expected LOW conditional_trickle_ice finding, got:", trickleLowFinding);
    process.exit(1);
  }

  const confluxHostOnlyTrace = makeOfferLine([
    { candidate: "candidate:1 1 udp 2130706175 198.51.100.1 <PORT> typ host ufrag <UFRAG>" },
  ]);
  const trickleHighReport = compareCmsTraces(
    parseJsonlTrace(browserTrickleTrace),
    parseJsonlTrace(confluxHostOnlyTrace)
  );
  const trickleHighFinding = trickleHighReport.findings.find(
    (f) => f.id === "rpc_missing_POST /api/call/description/candidates"
  );
  if (
    !trickleHighFinding ||
    trickleHighFinding.severity !== "HIGH" ||
    trickleHighFinding.category !== "ws_rpc"
  ) {
    console.error("SELF-TEST FAILED: expected HIGH ws_rpc finding for host-only offer, got:", trickleHighFinding);
    process.exit(1);
  }

  console.log("CMS_PROTOCOL_DIFF_SELF_TEST_OK");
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
  const browserPath = getArg("--browser");
  const confluxPath = getArg("--conflux");
  const outJsonPath = getArg("--out-json");
  const outMdPath = getArg("--out-md");
  const strict = args.includes("--strict");
  const redactArg = getArg("--redact", "");
  const redacts = [
    ...redactArg.split(",").filter(Boolean),
    ...(process.env.WIRETAP_REDACT || "").split(",").filter(Boolean),
  ];

  if (!browserPath || !confluxPath || !outJsonPath || !outMdPath) {
    console.error(
      "Usage: cms_protocol_diff.mjs --browser <jsonl> --conflux <jsonl> --out-json <json> --out-md <md> [--strict] [--redact a,b]"
    );
    process.exit(2);
  }

  const browserText = fs.readFileSync(browserPath, "utf8");
  const confluxText = fs.readFileSync(confluxPath, "utf8");

  const inputLeaks = [
    ...scanTextForLeaks(browserText, path.basename(browserPath), redacts),
    ...scanTextForLeaks(confluxText, path.basename(confluxPath), redacts),
  ];
  if (inputLeaks.length > 0) {
    console.error("LEAK_CHECK_FAILED (inputs):\n" + inputLeaks.join("\n"));
    process.exit(3);
  }

  const report = compareCmsTraces(parseJsonlTrace(browserText), parseJsonlTrace(confluxText));
  const jsonStr = JSON.stringify(report, null, 2) + "\n";
  const mdStr = renderMarkdownReport(report);

  const outputLeaks = [
    ...scanTextForLeaks(jsonStr, "out-json", redacts),
    ...scanTextForLeaks(mdStr, "out-md", redacts),
  ];
  if (outputLeaks.length > 0) {
    console.error("LEAK_CHECK_FAILED (outputs):\n" + outputLeaks.join("\n"));
    process.exit(3);
  }

  fs.mkdirSync(path.dirname(path.resolve(outJsonPath)), { recursive: true });
  fs.mkdirSync(path.dirname(path.resolve(outMdPath)), { recursive: true });
  fs.writeFileSync(outJsonPath, jsonStr, { mode: 0o600 });
  fs.writeFileSync(outMdPath, mdStr, { mode: 0o600 });

  console.log(
    `CMS_DIFF_OK CRITICAL=${report.summary.counts.CRITICAL} HIGH=${report.summary.counts.HIGH} MEDIUM=${report.summary.counts.MEDIUM} LOW=${report.summary.counts.LOW}`
  );
  if (
    strict &&
    (report.summary.counts.CRITICAL > 0 ||
      report.summary.counts.HIGH > 0 ||
      report.summary.counts.MEDIUM > 0)
  ) {
    process.exit(1);
  }
}
