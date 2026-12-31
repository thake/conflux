pub(super) const MOCK_CMS_LANDING_HTML: &str = r#"<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>Cisco Meeting Server web app</title>
</head>
<body>
  <main>
    <div data-testid="cms-join-form">
      <input data-testid="cms-display-name" type="text" placeholder="Your name" value="">
      <input data-testid="cms-passcode" type="password" placeholder="Passcode" value="">
      <button data-testid="cms-join-btn" type="button">Join meeting</button>
    </div>

    <div data-testid="cms-lobby-status" hidden>Waiting in lobby...</div>

    <section data-testid="cms-meeting-active" hidden>
      <div>
        <button data-testid="cms-mic-toggle" type="button" aria-pressed="false">Mic</button>
        <button data-testid="cms-cam-toggle" type="button" aria-pressed="true">Camera</button>
        <button data-testid="cms-share-toggle" type="button" aria-pressed="false">Share</button>
        <button data-testid="cms-hand-toggle" type="button" aria-pressed="false">Hand</button>
        <button data-testid="cms-chat-toggle" type="button" aria-expanded="false">Chat</button>
        <button data-testid="cms-leave-btn" type="button">Leave</button>
        <span data-testid="cms-ws-reconnect-count">0</span>
      </div>
      <div data-testid="cms-chat-panel" hidden>
        <input data-testid="cms-chat-input" type="text" placeholder="Message">
        <button data-testid="cms-chat-send" type="button">Send</button>
      </div>
    </section>
  </main>
  <script>
  (function () {
    const qs = new URLSearchParams(window.location.search);
    const pathParts = window.location.pathname.split('/').filter(Boolean);
    let urlNumericId = qs.get('id') || '';
    const meetingIdx = pathParts.indexOf('meeting');
    if (!urlNumericId && meetingIdx >= 0 && pathParts[meetingIdx + 1]) {
      urlNumericId = decodeURIComponent(pathParts[meetingIdx + 1]);
    }
    const urlSecret = qs.get('secret') || '';
    const urlPasscode = qs.get('passcode') || '';

    const nameEl = document.querySelector('[data-testid="cms-display-name"]');
    const passEl = document.querySelector('[data-testid="cms-passcode"]');
    const joinBtn = document.querySelector('[data-testid="cms-join-btn"]');
    const lobbyEl = document.querySelector('[data-testid="cms-lobby-status"]');
    const activeEl = document.querySelector('[data-testid="cms-meeting-active"]');
    const micBtn = document.querySelector('[data-testid="cms-mic-toggle"]');
    const camBtn = document.querySelector('[data-testid="cms-cam-toggle"]');
    const shareBtn = document.querySelector('[data-testid="cms-share-toggle"]');
    const handBtn = document.querySelector('[data-testid="cms-hand-toggle"]');
    const chatToggle = document.querySelector('[data-testid="cms-chat-toggle"]');
    const chatPanel = document.querySelector('[data-testid="cms-chat-panel"]');
    const chatInput = document.querySelector('[data-testid="cms-chat-input"]');
    const chatSend = document.querySelector('[data-testid="cms-chat-send"]');
    const leaveBtn = document.querySelector('[data-testid="cms-leave-btn"]');
    const reconnectCountEl = document.querySelector('[data-testid="cms-ws-reconnect-count"]');

    if (urlPasscode && !passEl.value) {
      passEl.value = urlPasscode;
    }

    fetch('/api/configuration', { credentials: 'include' }).then((r) => r.text()).catch(() => {});

    let ws = null;
    let pc = null;
    let localStream = null;
    let screenStream = null;
    let audioTransceiver = null;
    let videoTransceiver = null;
    let extTransceiver = null;
    let reqId = 1;
    const pending = new Map();
    let currentJwt = '';
    let selfGuid = '';
    let currentName = 'Guest';
    let audioMuted = false;
    let videoMuted = false;
    let sharing = false;
    let handRaised = false;
    let userLeft = false;
    let reconnectCount = 0;
    let reconnecting = false;

    function decodeJwtParticipantGuid(jwt) {
      try {
        const parts = jwt.split('.');
        if (parts.length < 2) return '';
        const b64 = parts[1].replace(/-/g, '+').replace(/_/g, '/');
        const payload = JSON.parse(atob(b64));
        return payload.participantGuid || '';
      } catch {
        return '';
      }
    }

    function sendReq(method, path, data) {
      return new Promise((resolve, reject) => {
        if (!ws || ws.readyState !== WebSocket.OPEN) {
          reject(new Error('WebSocket not open'));
          return;
        }
        const id = reqId++;
        pending.set(id, { resolve, reject });
        const frame = {};
        frame['http-method'] = method;
        frame.path = path;
        if (data !== undefined) frame.data = data;
        frame.requestId = id;
        ws.send(JSON.stringify(frame));
      });
    }

    async function postJoin() {
      currentName = (nameEl.value || '').trim() || 'Guest';
      const body = {
        numericId: urlNumericId || '5543327',
        trace: false,
        displayName: currentName,
        userAgent: navigator.userAgent,
      };
      if (urlSecret) {
        body.secret = urlSecret;
      } else {
        const passVal = (passEl.value || '').trim() || urlPasscode;
        if (passVal) body.passcode = passVal;
      }
      const resp = await fetch('/api/join', {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
      if (!resp.ok) {
        throw new Error('POST /api/join failed: ' + resp.status);
      }
      const data = await resp.json();
      currentJwt = data.jwt;
      selfGuid = decodeJwtParticipantGuid(currentJwt);
      return data;
    }

    function collectOobCandidates(pcInstance) {
      const cands = [];
      const lines = (pcInstance.localDescription && pcInstance.localDescription.sdp || '').split(/\r?\n/);
      let mid = null;
      let mIdx = -1;
      let ufrag = '';
      for (const line of lines) {
        if (line.startsWith('m=')) {
          mIdx += 1;
          mid = null;
        } else if (line.startsWith('a=mid:')) {
          mid = line.slice(6).trim();
        } else if (line.startsWith('a=ice-ufrag:')) {
          ufrag = line.slice(12).trim();
        } else if (line.startsWith('a=candidate:') && mIdx >= 0) {
          cands.push({
            candidate: line.slice(2),
            sdpMid: mid || String(mIdx),
            sdpMLineIndex: mIdx,
            usernameFragment: ufrag || undefined,
          });
        }
      }
      return cands;
    }

    function buildStreamsArray(includeExtended) {
      const streams = [];
      if (includeExtended && extTransceiver && extTransceiver.mid) {
        streams.push({ purpose: 'Extended', videoStreamIdentifier: extTransceiver.mid });
      }
      streams.push({
        purpose: 'Main',
        audioStreamIdentifier: audioTransceiver && audioTransceiver.mid ? audioTransceiver.mid : '0',
        videoStreamIdentifier: videoTransceiver && videoTransceiver.mid ? videoTransceiver.mid : '1',
      });
      return streams;
    }

    async function waitIceGathering(pcInstance, maxMs) {
      if (pcInstance.iceGatheringState === 'complete') return;
      await new Promise((resolve) => {
        const timer = setTimeout(() => {
          pcInstance.removeEventListener('icegatheringstatechange', onChange);
          resolve();
        }, maxMs);
        function onChange() {
          if (pcInstance.iceGatheringState === 'complete') {
            clearTimeout(timer);
            pcInstance.removeEventListener('icegatheringstatechange', onChange);
            resolve();
          }
        }
        pcInstance.addEventListener('icegatheringstatechange', onChange);
      });
    }

    async function sendOfferToServer(includeExtended) {
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      await waitIceGathering(pc, 250);
      const sdp = pc.localDescription ? pc.localDescription.sdp : offer.sdp;
      const candidates = collectOobCandidates(pc);
      const streams = buildStreamsArray(includeExtended);
      await sendReq('POST', '/api/call/description/offer', {
        SDP: sdp,
        candidates,
        isUnifiedPlan: true,
        streams,
      });
    }

    async function setupPeerAndInitialOffer() {
      pc = new RTCPeerConnection({ iceServers: [] });
      try {
        localStream = await navigator.mediaDevices.getUserMedia({ audio: true, video: true });
        const aTrack = localStream.getAudioTracks()[0];
        const vTrack = localStream.getVideoTracks()[0];
        audioTransceiver = aTrack
          ? pc.addTransceiver(aTrack, { direction: 'sendrecv', streams: [localStream] })
          : pc.addTransceiver('audio', { direction: 'sendrecv' });
        videoTransceiver = vTrack
          ? pc.addTransceiver(vTrack, { direction: 'sendrecv', streams: [localStream] })
          : pc.addTransceiver('video', { direction: 'sendrecv' });
      } catch {
        audioTransceiver = pc.addTransceiver('audio', { direction: 'sendrecv' });
        videoTransceiver = pc.addTransceiver('video', { direction: 'sendrecv' });
      }
      extTransceiver = pc.addTransceiver('video', { direction: 'recvonly' });
      await sendOfferToServer(false);
    }

    async function openAndAuthWs(isReconnect) {
      const wsProto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const sock = new WebSocket(wsProto + '//' + window.location.host + '/websockify/');
      ws = sock;
      await new Promise((res, rej) => {
        sock.addEventListener('open', res, { once: true });
        sock.addEventListener('error', rej, { once: true });
      });

      sock.addEventListener('message', async (ev) => {
        let msg;
        try { msg = JSON.parse(ev.data); } catch { return; }
        if (msg.requestId && msg.status !== undefined && pending.has(msg.requestId)) {
          const entry = pending.get(msg.requestId);
          pending.delete(msg.requestId);
          if (msg.status >= 200 && msg.status < 300) entry.resolve(msg);
          else entry.reject(msg);
          return;
        }
        if (msg.requestId && msg['http-method']) {
          sock.send(JSON.stringify({ requestId: msg.requestId, status: 200 }));
          const path = msg.path;
          const d = msg.data;
          if (path === '/api/call/participation/status' && d) {
            if (d.awaitingActivation) {
              lobbyEl.hidden = false;
              activeEl.hidden = true;
            } else {
              lobbyEl.hidden = true;
              activeEl.hidden = false;
            }
          } else if (path === '/api/call/info/') {
            if (lobbyEl.hidden) activeEl.hidden = false;
          } else if (path === '/api/call/description/answer' && d && (d.SDP || d.sdp) && pc) {
            await pc.setRemoteDescription({ type: 'answer', sdp: d.SDP || d.sdp }).catch(() => {});
          } else if (path === '/api/call/streams/advertisement' && d && Array.isArray(d.streams)) {
            const selection = d.streams.map((s) => ({
              purpose: s.purpose,
              audio: s.purpose === 'Main',
              video: true,
            }));
            sendReq('POST', '/api/call/streams/selection', { streams: selection }).catch(() => {});
          } else if (path === '/api/call/session/end') {
            userLeft = true;
            activeEl.hidden = true;
          }
        }
      });

      sock.addEventListener('close', async () => {
        for (const [, entry] of pending) entry.reject(new Error('WS closed'));
        pending.clear();
        if (userLeft || ws !== sock || reconnecting) return;
        reconnecting = true;
        try {
          await new Promise((r) => setTimeout(r, 200));
          if (userLeft) return;
          try {
            await openAndAuthWs(true);
          } catch {
            await postJoin();
            await openAndAuthWs(true);
          }
        } finally {
          reconnecting = false;
        }
      });

      try {
        await sendReq('POST', '/api/call/authentication', { jwt: currentJwt });
      } catch (err) {
        if (err && err.status === 401) {
          ws = null;
          try { sock.close(); } catch {}
          await postJoin();
          await openAndAuthWs(isReconnect);
          return;
        }
        throw err;
      }

      if (isReconnect) {
        reconnectCount += 1;
        reconnectCountEl.textContent = String(reconnectCount);
      }
    }

    joinBtn.addEventListener('click', async () => {
      userLeft = false;
      await fetch('/api/configuration', { credentials: 'include' }).then((r) => r.text()).catch(() => {});
      await postJoin();
      await openAndAuthWs(false);
      await setupPeerAndInitialOffer();
    });

    micBtn.addEventListener('click', async () => {
      audioMuted = !audioMuted;
      micBtn.setAttribute('aria-pressed', String(audioMuted));
      if (localStream) {
        for (const t of localStream.getAudioTracks()) t.enabled = !audioMuted;
      }
      await sendReq('POST', '/api/call/status', {
        audioMuted,
        videoMuted,
        extendedAudioMuted: true,
      }).catch(() => {});
    });

    camBtn.addEventListener('click', async () => {
      videoMuted = !videoMuted;
      camBtn.setAttribute('aria-pressed', String(!videoMuted));
      if (localStream) {
        for (const t of localStream.getVideoTracks()) t.enabled = !videoMuted;
      }
      await sendReq('POST', '/api/call/status', {
        audioMuted,
        videoMuted,
        extendedAudioMuted: true,
      }).catch(() => {});
    });

    shareBtn.addEventListener('click', async () => {
      if (!pc || !extTransceiver) return;
      sharing = !sharing;
      shareBtn.setAttribute('aria-pressed', String(sharing));
      if (sharing) {
        try {
          screenStream = await navigator.mediaDevices.getDisplayMedia({ video: true, audio: false });
        } catch {
          const canvas = document.createElement('canvas');
          canvas.width = 640;
          canvas.height = 360;
          screenStream = canvas.captureStream(5);
        }
        const sTrack = screenStream.getVideoTracks()[0];
        if (sTrack) await extTransceiver.sender.replaceTrack(sTrack);
        extTransceiver.direction = 'sendonly';
        await sendOfferToServer(true).catch(() => {});
      } else {
        if (screenStream) {
          for (const t of screenStream.getTracks()) t.stop();
          screenStream = null;
        }
        await extTransceiver.sender.replaceTrack(null);
        extTransceiver.direction = 'recvonly';
        await sendOfferToServer(false).catch(() => {});
      }
    });

    handBtn.addEventListener('click', async () => {
      handRaised = !handRaised;
      handBtn.setAttribute('aria-pressed', String(handRaised));
      const path = selfGuid
        ? '/api/call/participants/' + selfGuid
        : '/api/call/me/handRaised';
      const payload = selfGuid
        ? { handStatus: handRaised ? 'raised' : 'lowered' }
        : { handRaised };
      await sendReq('PUT', path, payload).catch(() => {});
    });

    chatToggle.addEventListener('click', () => {
      const opening = chatPanel.hidden;
      chatPanel.hidden = !opening;
      chatToggle.setAttribute('aria-expanded', String(opening));
    });

    chatSend.addEventListener('click', async () => {
      const text = (chatInput.value || '').trim();
      if (!text) return;
      await sendReq('POST', '/api/call/messageBoard', { body: text }).catch(() => {});
      chatInput.value = '';
    });

    leaveBtn.addEventListener('click', async () => {
      userLeft = true;
      await sendReq('POST', '/api/call/session/end').catch(() => {});
      await fetch('/api/clientAuditLog', {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ level: 'info', message: 'leave call' }),
      }).catch(() => {});
      if (ws) { try { ws.close(); } catch {} }
      if (pc) { try { pc.close(); } catch {} }
      if (localStream) { for (const t of localStream.getTracks()) t.stop(); }
      if (screenStream) { for (const t of screenStream.getTracks()) t.stop(); }
      activeEl.hidden = true;
    });
  })();
  </script>
</body>
</html>
"#;
