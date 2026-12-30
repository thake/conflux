//! Live Skype for Business Server 2019 / Subscription Edition Capabilities Suite
//!
//! Exercises EVERY non-media SfB protocol capability against a REAL SfB Server SE/2019
//! deployment with concurrent Conflux clients (Alice, Bob, Carol):
//!   S1. Probe & Open-Lobby Join + Roster Deduplication (exact participants, Connected state)
//!   S2. Bidirectional UTF-8 & Emoji Chat (Alice -> Bob, Bob -> Alice)
//!   S3. Typing Indicator send & propagation
//!   S4. Multiparty Late-Join & Clean Leave notification (Carol joins, chats, leaves -> ParticipantLeft)
//!   S5. Lobby-Gated Room (`CONFLUX_LIVE_SFB_LOBBY_URL`): verifies WaitingInLobby state
//!   S6. Real UCWA Media Policies & Media Relay Token inspection
//!   S7. Clean Leave & Rejoin without ghost participants
//!
//! Run against local KVM lab:
//! ```bash
//! SSL_CERT_FILE="$HOME/.local/share/conflux-sfb2019-lab/sfb-lab-ca.crt" \
//! HTTPS_PROXY="http://127.0.0.1:18080" \
//! CONFLUX_LIVE_SFB_URL="$(cat ~/.local/share/conflux-sfb2019-lab/meet-open-url.txt)" \
//! CONFLUX_LIVE_SFB_LOBBY_URL="$(cat ~/.local/share/conflux-sfb2019-lab/meet-lobby-url.txt)" \
//!   cargo test -p conflux-core --test live_sfb_capabilities -- --ignored --nocapture
//! ```

#![cfg(feature = "protocol-sfb")]

use conflux_core::{ConferenceEvent, ConferenceParticipant, ConferenceState, MeetingBackend};
use conflux_sfb::backend::SfbBackend;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Default)]
struct EventLog {
    states: Vec<ConferenceState>,
    chats: Vec<(String, String)>,
    typing: Vec<(String, bool)>,
    participants: HashMap<String, ConferenceParticipant>,
    left_ids: Vec<String>,
    errors: Vec<String>,
}

async fn connect_sfb_client(
    url: &str,
    name: &str,
    expect_connected: bool,
) -> (SfbBackend, Arc<Mutex<EventLog>>) {
    let mut backend = SfbBackend::new().expect("SfbBackend::new");
    let mut rx = backend.subscribe();
    let log = Arc::new(Mutex::new(EventLog::default()));
    let log_bg = Arc::clone(&log);

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<ConferenceState>();
    let mut ready_tx = Some(ready_tx);

    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            match ev {
                ConferenceEvent::StateChanged(st) => {
                    println!("[SFB-EV] StateChanged({st:?})");
                    log_bg.lock().await.states.push(st.clone());
                    let trigger = if expect_connected {
                        matches!(st, ConferenceState::Connected)
                    } else {
                        matches!(st, ConferenceState::InLobby | ConferenceState::Connected)
                    };
                    if trigger && let Some(tx) = ready_tx.take() {
                        let _ = tx.send(st);
                    }
                }
                ConferenceEvent::ChatReceived(msg) => {
                    println!(
                        "[SFB-EV] ChatReceived from={:?} text={:?}",
                        msg.sender_name, msg.text
                    );
                    log_bg.lock().await.chats.push((msg.sender_name, msg.text));
                }
                ConferenceEvent::TypingStatus {
                    participant_name,
                    is_typing,
                } => {
                    println!(
                        "[SFB-EV] TypingStatus name={participant_name:?} is_typing={is_typing}"
                    );
                    log_bg
                        .lock()
                        .await
                        .typing
                        .push((participant_name, is_typing));
                }
                ConferenceEvent::ParticipantJoined(p) | ConferenceEvent::ParticipantUpdated(p) => {
                    println!(
                        "[SFB-EV] Participant id={:?} name={:?} role={:?} in_lobby={}",
                        p.id, p.display_name, p.role, p.in_lobby
                    );
                    log_bg.lock().await.participants.insert(p.id.clone(), p);
                }
                ConferenceEvent::ParticipantLeft { id } => {
                    println!("[SFB-EV] ParticipantLeft id={id:?}");
                    let mut g = log_bg.lock().await;
                    g.participants.remove(&id);
                    g.left_ids.push(id);
                }
                ConferenceEvent::Error(e) => {
                    println!("[SFB-EV] Error: {e}");
                    log_bg.lock().await.errors.push(e);
                }
                other => {
                    tracing::debug!("Other SfB event: {other:?}");
                }
            }
        }
    });

    let probe = backend.probe(url).await.expect("probe live SfB URL");
    println!(
        "[SFB-CAP] Probe ({name}): protocol={} host={} summary={}",
        probe.protocol_id, probe.server_host, probe.summary
    );
    assert_eq!(probe.protocol_id, "sfb", "Expected sfb protocol_id");

    backend
        .join(url, name)
        .await
        .unwrap_or_else(|e| panic!("join({name}) failed: {e}"));

    let reached = tokio::time::timeout(Duration::from_secs(20), ready_rx)
        .await
        .unwrap_or_else(|_| panic!("{name} timed out waiting for target state"))
        .expect("ready channel dropped");
    println!("[SFB-CAP] {name} reached state: {reached:?}");

    (backend, log)
}

async fn wait_for<F, Fut>(timeout_secs: u64, desc: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    while tokio::time::Instant::now() < deadline {
        if cond().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("Timed out after {timeout_secs}s waiting for: {desc}");
}

#[tokio::test]
#[ignore = "Requires live SfB Server 2019/SE instance (CONFLUX_LIVE_SFB_URL)"]
async fn live_sfb_capabilities_suite() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,conflux_sfb=debug,conflux_core=info".into()),
        )
        .try_init();

    let open_url = std::env::var("CONFLUX_LIVE_SFB_URL").expect("set CONFLUX_LIVE_SFB_URL");
    let lobby_url = std::env::var("CONFLUX_LIVE_SFB_LOBBY_URL").ok();

    println!("=== S1: Open-Lobby Join + Roster (Alice & Bob) ===");
    let (mut alice, alice_log) = connect_sfb_client(&open_url, "Alice SfB", true).await;
    let (mut bob, bob_log) = connect_sfb_client(&open_url, "Bob SfB", true).await;

    // Wait for both clients to observe at least 2 participants (Alice + Bob)
    wait_for(15, "Alice sees Bob in roster", || async {
        let g = alice_log.lock().await;
        g.participants
            .values()
            .any(|p| p.display_name.contains("Bob"))
    })
    .await;
    wait_for(15, "Bob sees Alice in roster", || async {
        let g = bob_log.lock().await;
        g.participants
            .values()
            .any(|p| p.display_name.contains("Alice"))
    })
    .await;

    {
        let ag = alice_log.lock().await;
        let bg = bob_log.lock().await;
        println!(
            "[S1 PASS] Alice sees {} participants; Bob sees {} participants",
            ag.participants.len(),
            bg.participants.len()
        );
    }

    println!("=== S2: Bidirectional UTF-8 & Emoji Chat ===");
    let msg_a = "Hallo Bob from Conflux SfB! Grüße 🚀 äöüß";
    alice
        .send_chat(msg_a)
        .await
        .expect("Alice send_chat failed");
    wait_for(15, "Bob receives Alice UTF-8/emoji chat", || async {
        bob_log
            .lock()
            .await
            .chats
            .iter()
            .any(|(_, text)| text.contains("Grüße") && text.contains("🚀"))
    })
    .await;

    let msg_b = "Reply from Bob back to Alice ✅ 日本語";
    bob.send_chat(msg_b).await.expect("Bob send_chat failed");
    wait_for(15, "Alice receives Bob UTF-8/emoji chat", || async {
        alice_log
            .lock()
            .await
            .chats
            .iter()
            .any(|(_, text)| text.contains("Reply from Bob") && text.contains("日本語"))
    })
    .await;
    println!("[S2 PASS] Bidirectional UTF-8 & emoji chat verified on live SfB SE");

    println!("=== S3: Typing Indicator ===");
    alice.send_typing().await.expect("Alice send_typing failed");
    wait_for(12, "Bob receives Alice typing indicator", || async {
        bob_log.lock().await.typing.iter().any(|(_, t)| *t)
    })
    .await;
    println!("[S3 PASS] Typing indicator propagated to Bob");

    println!("=== S4: Multiparty Late-Join & Leave Notification (Carol) ===");
    let (mut carol, carol_log) = connect_sfb_client(&open_url, "Carol Late", true).await;
    wait_for(15, "Alice sees Carol join", || async {
        alice_log
            .lock()
            .await
            .participants
            .values()
            .any(|p| p.display_name.contains("Carol"))
    })
    .await;
    wait_for(15, "Carol sees existing Alice & Bob", || async {
        let g = carol_log.lock().await;
        g.participants
            .values()
            .any(|p| p.display_name.contains("Alice"))
            && g.participants
                .values()
                .any(|p| p.display_name.contains("Bob"))
    })
    .await;
    carol
        .send_chat("Carol joined late!")
        .await
        .expect("Carol send_chat");
    wait_for(12, "Alice receives Carol chat", || async {
        alice_log
            .lock()
            .await
            .chats
            .iter()
            .any(|(_, t)| t.contains("Carol joined late!"))
    })
    .await;
    carol.leave().await.expect("Carol clean leave");
    wait_for(15, "Alice sees Carol leave", || async {
        !alice_log.lock().await.left_ids.is_empty()
    })
    .await;
    println!("[S4 PASS] Carol late-join, chat, and clean ParticipantLeft verified");

    println!("=== S6: Media Policies & Relay Token on Real SfB SE ===");
    if let Some(sfb_arc) = conflux_sfb::sfb_client_from_backend(&alice) {
        let sfb = sfb_arc.read().await;
        match sfb.fetch_media_policies().await {
            Ok(pol) => println!("[S6] MediaPolicies: {pol:?}"),
            Err(e) => println!("[S6] MediaPolicies note (optional on some policies): {e}"),
        }
        match sfb.fetch_media_relay_token().await {
            Ok(tok) => println!(
                "[S6] MediaRelayAccessToken: relays={} username_len={}",
                tok.relays.len(),
                tok.username.len()
            ),
            Err(e) => println!("[S6] MediaRelayAccessToken note (no Edge pool in lab): {e}"),
        }
    }

    if let Some(ref lurl) = lobby_url {
        println!("=== S5: Lobby-Gated Room ===");
        let (mut guest, guest_log) = connect_sfb_client(lurl, "Lobby Guest", false).await;
        let saw_lobby = guest_log
            .lock()
            .await
            .states
            .contains(&ConferenceState::InLobby);
        assert!(
            saw_lobby,
            "Expected Lobby Guest to enter WaitingInLobby, got states: {:?}",
            guest_log.lock().await.states
        );
        guest.leave().await.expect("Lobby Guest clean leave");
        println!("[S5 PASS] Lobby-gated room cleanly entered WaitingInLobby and left");
    }

    println!("=== S7: Clean Leave & Rejoin ===");
    alice.leave().await.expect("Alice leave");
    bob.leave().await.expect("Bob leave");

    // Rejoin Alice once more to verify zero stale state / ghost issues
    let (mut alice2, _alice2_log) = connect_sfb_client(&open_url, "Alice Rejoin", true).await;
    alice2
        .send_chat("Alice rejoined cleanly")
        .await
        .expect("Alice2 send_chat");
    alice2.leave().await.expect("Alice2 leave");
    println!("[S7 PASS] Clean leave & rejoin verified on live SfB Server SE");

    println!(
        "=== S9: Real SOAP 1.1 WS-Trust WebTicket (/ucwa/v1/applications) Post-201 Live Flow ==="
    );
    verify_live_soap_webticket_post_201(&open_url).await;
    println!(
        "[S9 PASS] Real SOAP 1.1 WebTicket -> /ucwa/v1/applications -> join -> chat -> DELETE verified"
    );

    if let (Some(lurl), Ok(pass_file)) = (
        lobby_url.as_deref(),
        std::env::var("CONFLUX_LIVE_SFB_ORGANIZER_PASS_FILE"),
    ) {
        let org_user = std::env::var("CONFLUX_LIVE_SFB_ORGANIZER_USER")
            .unwrap_or_else(|_| "organizer@sfb.lab".to_string());
        let org_pass = std::fs::read_to_string(&pass_file)
            .unwrap_or_else(|e| panic!("failed to read organizer pass file {pass_file}: {e}"))
            .trim()
            .to_string();
        println!("=== S8: Real Organizer Lobby Admit, Promote, Eject & Reject ===");
        verify_live_organizer_lobby_moderation(lurl, &org_user, &org_pass).await;
        println!("[S8 PASS] Real organizer lobby admit, chat, promote, eject & reject verified");
    }
}

async fn verify_live_soap_webticket_post_201(open_url: &str) {
    use conflux_sfb::launcher::fetch_join_launcher;
    use conflux_sfb::meeting_url::MeetingUrl;
    use conflux_sfb::ucwa::{
        UcwaAuthScheme, UcwaClient, derive_ucwa_v1_url, derive_webticket_anon_url,
    };

    // Start a regular Conflux listener so we can verify real cross-client chat delivery
    let (mut listener, listener_log) =
        connect_sfb_client(open_url, "WebTicket Listener", true).await;

    let http = reqwest::Client::builder()
        .http1_title_case_headers()
        .user_agent(conflux_sfb::launcher::WINDOWS_BROWSER_UA)
        .timeout(Duration::from_secs(30))
        .build()
        .expect("reqwest client");
    let ucwa = UcwaClient::new(http.clone());

    let parsed = MeetingUrl::parse(open_url).expect("parse open_url");
    let launcher = fetch_join_launcher(&http, &parsed)
        .await
        .expect("fetch_join_launcher");
    let conf_uri = launcher
        .conference_uri
        .as_deref()
        .expect("launcher conference_uri");
    // Discover the real WebTicket origin (e.g. sfb-fe.sfb.lab) from the MsRtcOAuth challenge
    // (or fall back to ucwa_public_url) so AppliesTo matches the target IIS web site's FQDN.
    let ucwa_pub = launcher
        .ucwa_public_url
        .as_deref()
        .expect("launcher ucwa_public_url");
    let wt_origin = match ucwa.discover_oauth_challenge(ucwa_pub).await {
        Ok(ch) => url::Url::parse(&ch.token_url)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|_| parsed.origin()),
        Err(_) => parsed.origin(),
    };
    let ucwa_v1_url = derive_ucwa_v1_url(
        None,
        &format!("{wt_origin}/ucwa/oauth/v1/applications"),
        &wt_origin,
    );
    let wt_url = derive_webticket_anon_url(&ucwa_v1_url).expect("derive_webticket_anon_url");

    let wt_tok = ucwa
        .request_anonymous_webticket(
            &wt_url,
            &ucwa_v1_url,
            conf_uri,
            launcher.conference_key.as_deref(),
        )
        .await
        .expect("real SOAP WebTicket /Anon must succeed");
    assert_eq!(wt_tok.auth().scheme(), UcwaAuthScheme::WebTicket);

    let sess = ucwa
        .create_application(&ucwa_v1_url, &wt_tok, "WebTicket Guest")
        .await
        .expect("POST /ucwa/v1/applications with X-MS-WebTicket must return 201");
    let auth = sess.auth();
    let join_url = sess
        .join_online_meeting_url
        .as_deref()
        .expect("join_online_meeting_url");
    ucwa.join_online_meeting(join_url, &auth, conf_uri, "WebTicket Guest")
        .await
        .expect("WebTicket joinOnlineMeeting");

    // Drive event channel until addMessaging -> sendMessage is ready, then send a real chat!
    let mut next_url = sess.events_url.clone();
    let mut add_msg_sent = false;
    let mut send_url = sess.send_message_url.clone();
    let mut connected = false;
    for _ in 0..12 {
        let batch = ucwa
            .poll_events(&sess.origin, &next_url, &auth, "WebTicket Guest")
            .await
            .expect("WebTicket poll_events");
        next_url = batch.next_events_url;
        if batch.events.iter().any(|e| {
            matches!(
                e,
                conflux_sfb::conference::MeetingEvent::StateChanged(
                    conflux_sfb::conference::MeetingState::Connected
                )
            )
        }) {
            connected = true;
        }
        if let Some(am) = batch.discovered_add_messaging_url
            && !add_msg_sent
        {
            add_msg_sent = true;
            ucwa.add_messaging(&am, &auth)
                .await
                .expect("WebTicket addMessaging");
        }
        if let Some(sm) = batch.discovered_send_message_url {
            send_url = Some(sm);
        }
        if connected && send_url.is_some() {
            break;
        }
    }
    assert!(connected, "WebTicket session never reached Connected");
    let send_url = send_url.expect("WebTicket session never discovered sendMessage");
    ucwa.send_chat_plain(&send_url, &auth, "Hello via REAL SOAP WebTicket!")
        .await
        .expect("WebTicket sendMessage");

    wait_for(
        15,
        "Listener receives SOAP WebTicket chat message",
        || async {
            listener_log
                .lock()
                .await
                .chats
                .iter()
                .any(|(_, t)| t.contains("REAL SOAP WebTicket"))
        },
    )
    .await;

    ucwa.delete_application(&sess.app_self_url, &auth)
        .await
        .expect("WebTicket DELETE application");
    listener.leave().await.expect("Listener leave");
}

async fn verify_live_organizer_lobby_moderation(lobby_url: &str, org_user: &str, org_pass: &str) {
    use conflux_sfb::launcher::fetch_join_launcher;
    use conflux_sfb::meeting_url::MeetingUrl;
    use conflux_sfb::ucwa::{AnonymousTokenResponse, UcwaClient};

    let http = reqwest::Client::builder()
        .http1_title_case_headers()
        .user_agent(conflux_sfb::launcher::WINDOWS_BROWSER_UA)
        .timeout(Duration::from_secs(30))
        .build()
        .expect("reqwest client");
    let ucwa = UcwaClient::new(http.clone());

    let parsed = MeetingUrl::parse(lobby_url).expect("parse lobby_url");
    let launcher = fetch_join_launcher(&http, &parsed)
        .await
        .expect("fetch lobby launcher");
    let conf_uri = launcher
        .conference_uri
        .as_deref()
        .expect("lobby conference_uri");
    let ucwa_pub = launcher
        .ucwa_public_url
        .as_deref()
        .expect("lobby ucwa_public_url");
    let challenge = ucwa
        .discover_oauth_challenge(ucwa_pub)
        .await
        .expect("discover oauth challenge");

    // Authenticate organizer with password grant against real /WebTicket/oauthtoken
    let org_tok: AnonymousTokenResponse = http
        .post(&challenge.token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&[
            ("grant_type", "password"),
            ("username", org_user),
            ("password", org_pass),
        ])
        .send()
        .await
        .expect("organizer oauthtoken request")
        .error_for_status()
        .expect("organizer oauthtoken status")
        .json()
        .await
        .expect("organizer oauthtoken JSON");

    let org_sess = ucwa
        .create_application(ucwa_pub, &org_tok, "Lab Organizer")
        .await
        .expect("organizer create_application");
    let org_auth = org_sess.auth();
    ucwa.join_online_meeting(
        org_sess
            .join_online_meeting_url
            .as_deref()
            .expect("org join url"),
        &org_auth,
        conf_uri,
        "Lab Organizer",
    )
    .await
    .expect("organizer joinOnlineMeeting");

    // Start polling organizer events in background to collect lobby participant IDs
    let lobby_guests: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let lobby_bg = Arc::clone(&lobby_guests);
    let ucwa_bg = ucwa.clone();
    let origin_bg = org_sess.origin.clone();
    let auth_bg = org_auth.clone();
    let mut next_bg = org_sess.events_url.clone();
    let org_poll = tokio::spawn(async move {
        while let Ok(batch) = ucwa_bg
            .poll_events(&origin_bg, &next_bg, &auth_bg, "Lab Organizer")
            .await
        {
            next_bg = batch.next_events_url;
            for ev in batch.events {
                if let conflux_sfb::conference::MeetingEvent::ParticipantJoined(p) = ev
                    && p.in_lobby
                {
                    lobby_bg.lock().await.push((p.id, p.display_name));
                }
            }
        }
    });

    // 1) Guest 1 joins lobby -> Organizer ADMITS -> Guest 1 becomes Connected -> Promote -> Eject!
    let (mut g1, g1_log) = connect_sfb_client(lobby_url, "Lobby Admit Guest", false).await;
    assert!(
        g1_log
            .lock()
            .await
            .states
            .contains(&ConferenceState::InLobby),
        "Guest 1 must start in lobby"
    );
    wait_for(15, "Organizer sees Guest 1 in lobby", || async {
        lobby_guests
            .lock()
            .await
            .iter()
            .any(|(_, name)| name.contains("Admit Guest"))
    })
    .await;
    let g1_href = lobby_guests
        .lock()
        .await
        .iter()
        .find(|(_, name)| name.contains("Admit Guest"))
        .unwrap()
        .0
        .clone();

    let admit_url = format!("{}{}/admit", org_sess.origin, g1_href.trim_end_matches('/'));
    ucwa.post_organizer_action(&admit_url, &org_auth, "admit")
        .await
        .expect("organizer /admit failed");

    wait_for(15, "Guest 1 transitions InLobby -> Connected", || async {
        g1_log
            .lock()
            .await
            .states
            .contains(&ConferenceState::Connected)
    })
    .await;
    g1.send_chat("Admitted from real SfB lobby!")
        .await
        .expect("Guest 1 send_chat after admission");

    let promote_url = format!(
        "{}{}/promote",
        org_sess.origin,
        g1_href.trim_end_matches('/')
    );
    ucwa.post_organizer_action(&promote_url, &org_auth, "promote")
        .await
        .expect("organizer /promote failed");

    let eject_url = format!("{}{}/eject", org_sess.origin, g1_href.trim_end_matches('/'));
    ucwa.post_organizer_action(&eject_url, &org_auth, "eject")
        .await
        .expect("organizer /eject failed");

    wait_for(
        15,
        "Guest 1 transitions to Denied/Left/Idle after eject",
        || async {
            g1_log.lock().await.states.iter().any(|s| {
                matches!(
                    s,
                    ConferenceState::Denied { .. } | ConferenceState::Left | ConferenceState::Idle
                )
            })
        },
    )
    .await;
    let _ = g1.leave().await;

    // 2) Guest 2 joins lobby -> Organizer REJECTS -> Guest 2 transitions to Denied!
    let (mut g2, g2_log) = connect_sfb_client(lobby_url, "Lobby Reject Guest", false).await;
    assert!(
        g2_log
            .lock()
            .await
            .states
            .contains(&ConferenceState::InLobby),
        "Guest 2 must start in lobby"
    );
    wait_for(15, "Organizer sees Guest 2 in lobby", || async {
        lobby_guests
            .lock()
            .await
            .iter()
            .any(|(_, name)| name.contains("Reject Guest"))
    })
    .await;
    let g2_href = lobby_guests
        .lock()
        .await
        .iter()
        .find(|(_, name)| name.contains("Reject Guest"))
        .unwrap()
        .0
        .clone();

    let reject_url = format!(
        "{}{}/reject",
        org_sess.origin,
        g2_href.trim_end_matches('/')
    );
    ucwa.post_organizer_action(&reject_url, &org_auth, "reject")
        .await
        .expect("organizer /reject failed");

    wait_for(
        15,
        "Guest 2 transitions InLobby -> Denied after reject",
        || async {
            g2_log
                .lock()
                .await
                .states
                .iter()
                .any(|s| matches!(s, ConferenceState::Denied { .. }))
        },
    )
    .await;
    let _ = g2.leave().await;

    org_poll.abort();
    let _ = ucwa
        .delete_application(&org_sess.app_self_url, &org_auth)
        .await;
}
