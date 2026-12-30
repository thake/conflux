//! Reusable mock Jitsi HTTP `config.js` + XMPP-over-WebSocket test server.
//!
//! Eliminates copy-pasted inline XMPP handshake servers across `jitsi_backend` tests and
//! supports event-driven server pushes (`push_stanza`) and WS close injection (`close_ws`).

use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::tungstenite::Message as WsMsg;

pub(super) enum MockJitsiAction {
    Ignore,
    Reply(Vec<String>),
    Close,
}

enum ServerCmd {
    Push(String),
    Close,
}

type StanzaHandler = Arc<dyn Fn(&str) -> MockJitsiAction + Send + Sync>;

pub(super) struct MockJitsiServer {
    port: u16,
    cmd_tx: mpsc::UnboundedSender<ServerCmd>,
    task: tokio::task::JoinHandle<()>,
}

impl MockJitsiServer {
    /// Starts a mock Jitsi server that handles HTTP `config.js`, XMPP WS framing,
    /// SASL ANONYMOUS auth, resource bind (`id='bind-1'`), and conference IQ (`id='conf-1'`),
    /// delegating all subsequent stanzas (`<presence>`, `<message>`, `<iq>`, `<close>`) to `on_stanza`.
    pub(super) async fn start<F>(on_stanza: F) -> Self
    where
        F: Fn(&str) -> MockJitsiAction + Send + Sync + 'static,
    {
        Self::start_inner(false, Arc::new(on_stanza)).await
    }

    /// Starts a mock Jitsi server that closes the WebSocket immediately upon receiving `<open/>`
    /// (simulating a pre-MUC transport drop).
    pub(super) async fn start_drop_on_open() -> Self {
        Self::start_inner(true, Arc::new(|_| MockJitsiAction::Ignore)).await
    }

    async fn start_inner(drop_on_open: bool, handler: StanzaHandler) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<ServerCmd>();
        let cmd_rx = Arc::new(Mutex::new(Some(cmd_rx)));

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut peek = [0u8; 512];
                let n = stream.peek(&mut peek).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&peek[..n]);
                if head.contains("Upgrade: websocket") || head.contains("upgrade: websocket") {
                    let handler = Arc::clone(&handler);
                    let cmd_holder = Arc::clone(&cmd_rx);
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static(
                                        "xmpp",
                                    ),
                                );
                                Ok(resp)
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        if drop_on_open {
                            let _ = ws.next().await;
                            let _ = ws.close(None).await;
                            return;
                        }
                        let mut cmd_rx = cmd_holder.lock().await.take();
                        let mut open_count = 0u32;
                        loop {
                            let next_msg = if let Some(ref mut rx) = cmd_rx {
                                tokio::select! {
                                    cmd = rx.recv() => {
                                        match cmd {
                                            Some(ServerCmd::Push(stanza)) => {
                                                let _ = ws.send(WsMsg::Text(stanza.into())).await;
                                                continue;
                                            }
                                            Some(ServerCmd::Close) => {
                                                let _ = ws.close(None).await;
                                                break;
                                            }
                                            None => {
                                                cmd_rx = None;
                                                continue;
                                            }
                                        }
                                    }
                                    m = ws.next() => m,
                                }
                            } else {
                                ws.next().await
                            };
                            let Some(Ok(WsMsg::Text(txt))) = next_msg else {
                                break;
                            };
                            let s = txt.as_str();
                            if s.starts_with("<open") {
                                open_count += 1;
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='meet.jitsi' id='s1' version='1.0'/>".into(),
                                    ))
                                    .await;
                                let features = if open_count == 1 {
                                    "<features xmlns='http://etherx.jabber.org/streams'><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>ANONYMOUS</mechanism></mechanisms></features>"
                                } else {
                                    "<features xmlns='http://etherx.jabber.org/streams'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></features>"
                                };
                                let _ = ws.send(WsMsg::Text(features.into())).await;
                            } else if s.starts_with("<auth") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else if s.contains("id='bind-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='bind-1' type='result' xmlns='jabber:client'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><jid>me@meet.jitsi/1</jid></bind></iq>".into(),
                                    ))
                                    .await;
                            } else if s.contains("id='conf-1'") {
                                let _ = ws
                                    .send(WsMsg::Text(
                                        "<iq id='conf-1' type='result' xmlns='jabber:client'/>"
                                            .into(),
                                    ))
                                    .await;
                            } else {
                                match handler(s) {
                                    MockJitsiAction::Ignore => {}
                                    MockJitsiAction::Reply(stanzas) => {
                                        for st in stanzas {
                                            let _ = ws.send(WsMsg::Text(st.into())).await;
                                        }
                                    }
                                    MockJitsiAction::Close => {
                                        let _ = ws.close(None).await;
                                        break;
                                    }
                                }
                            }
                        }
                    });
                } else {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = format!(
                            "var config = {{ hosts: {{ domain: 'meet.jitsi', muc: 'conference.meet.jitsi' }}, websocket: 'ws://127.0.0.1:{port}/xmpp-websocket' }};"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        Self { port, cmd_tx, task }
    }

    pub(super) fn url(&self, room: &str) -> String {
        format!("http://127.0.0.1:{}/{room}", self.port)
    }

    pub(super) fn push_stanza(&self, stanza: impl Into<String>) {
        let _ = self.cmd_tx.send(ServerCmd::Push(stanza.into()));
    }

    pub(super) fn close_ws(&self) {
        let _ = self.cmd_tx.send(ServerCmd::Close);
    }
}

impl Drop for MockJitsiServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
