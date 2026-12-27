//! Live Jitsi Meet Prosody Lobby (`mod_muc_lobby_rooms`) & Breakout Rooms (`mod_muc_breakout_rooms`)
//! End-to-End Test Suite against real local Docker Jitsi (`./docker/jitsi-ctl.sh up`).

#![cfg(feature = "protocol-jitsi")]

use conflux_core::jitsi_backend::JitsiBackend;
use conflux_core::{ConferenceEvent, CreateBreakoutRoomsRequest, MeetingBackend};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

async fn wait_for<F, Fut>(secs: u64, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    pred().await
}

#[tokio::test]
#[ignore = "requires local Docker Jitsi stack with ENABLE_LOBBY=1 ENABLE_BREAKOUT_ROOMS=1"]
async fn live_jitsi_prosody_breakout_rooms_and_lobby_e2e() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,conflux_jitsi=debug,conflux_core=info".into()),
        )
        .try_init();

    let url = std::env::var("CONFLUX_LIVE_JITSI_URL").unwrap_or_else(|_| {
        format!(
            "https://localhost:8444/conflux-jitsi-lb-{}",
            jiff::Timestamp::now().as_millisecond()
        )
    });

    // 1. Alice (moderator) and Bob join the main room
    let mut alice = JitsiBackend::new().expect("Alice");
    let mut bob = JitsiBackend::new().expect("Bob");
    let mut alice_ev = alice.subscribe();
    let mut bob_ev = bob.subscribe();
    type MoveLog = Arc<Mutex<Vec<(String, String, Option<String>)>>>;
    let bob_moves: MoveLog = Arc::new(Mutex::new(Vec::new()));
    let bm_bg = Arc::clone(&bob_moves);
    let tb_mv = tokio::spawn(async move {
        while let Ok(ev) = bob_ev.recv().await {
            if let ConferenceEvent::BreakoutRoomMoveRequested {
                room_id,
                room_name,
                join_url,
            } = ev
            {
                bm_bg.lock().await.push((room_id, room_name, join_url));
            }
        }
    });
    alice.join(&url, "Alice Mod").await.expect("Alice join");
    assert!(
        wait_for(12, || async { alice.inner().is_moderator().await }).await,
        "[JITSI-LB] Alice was not elected moderator before Bob joined"
    );
    bob.join(&url, "Bob Member").await.expect("Bob join");

    let lobby_guests_seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let lg_bg = Arc::clone(&lobby_guests_seen);
    let ta = tokio::spawn(async move {
        while let Ok(ev) = alice_ev.recv().await {
            match ev {
                ConferenceEvent::ParticipantJoined(p) | ConferenceEvent::ParticipantUpdated(p)
                    if p.in_lobby =>
                {
                    lg_bg.lock().await.push((p.id, p.display_name));
                }
                _ => {}
            }
        }
    });

    assert!(
        wait_for(12, || async { !alice.participants().await.is_empty() }).await,
        "[JITSI-LB] Alice did not see Bob in main room"
    );
    let bob_nick = bob.inner().local_nick().await;

    // 2. Breakout Rooms (`mod_muc_breakout_rooms`): Create + Assign -> Live Move -> Join Sub-Room -> Close All
    let br_ctl = alice.breakouts().expect("Alice breakout controller");
    br_ctl
        .create_rooms(CreateBreakoutRoomsRequest {
            room_count: 2,
            duration_minutes: 10,
            free_join: true,
            record: false,
            room_names: vec!["🚀 Team Alpha".into(), "🎨 Team Beta".into()],
            assignments: vec![(1, bob_nick.clone())],
        })
        .await
        .expect("[JITSI-BR] create_rooms with assignment failed");

    let br_created = wait_for(12, || async {
        br_ctl
            .list_rooms()
            .await
            .map(|r| {
                r.iter().any(|x| x.name == "🚀 Team Alpha")
                    && r.iter().any(|x| x.name == "🎨 Team Beta")
            })
            .unwrap_or(false)
    })
    .await;
    let rooms = br_ctl.list_rooms().await.unwrap_or_default();
    println!("[JITSI-BR] Breakout rooms listed by Prosody: {rooms:?}");
    assert!(
        br_created,
        "[JITSI-BR] Breakout rooms '🚀 Team Alpha' & '🎨 Team Beta' did not appear"
    );

    let alpha_move_ok = wait_for(10, || async {
        bob_moves
            .lock()
            .await
            .iter()
            .any(|(_, name, url)| name == "🚀 Team Alpha" && url.as_deref().is_some())
    })
    .await;
    assert!(
        alpha_move_ok,
        "[JITSI-BR] Bob did not receive Prosody move-to-room for creation-time assignment to 🚀 Team Alpha (moves={:?})",
        bob_moves.lock().await
    );

    let beta_room = rooms
        .iter()
        .find(|r| r.name == "🎨 Team Beta")
        .expect("[JITSI-BR] 🎨 Team Beta room missing");
    br_ctl
        .move_participant(&bob_nick, &beta_room.id)
        .await
        .expect("[JITSI-BR] live move_participant(Bob -> 🎨 Team Beta) failed");
    let beta_move_ok = wait_for(10, || async {
        bob_moves
            .lock()
            .await
            .iter()
            .any(|(_, name, url)| name == "🎨 Team Beta" && url.as_deref().is_some())
    })
    .await;
    assert!(
        beta_move_ok,
        "[JITSI-BR] Bob did not receive Prosody move-to-room for live move to 🎨 Team Beta (moves={:?})",
        bob_moves.lock().await
    );
    println!(
        "[JITSI-BR] PASS: Live Jitsi Prosody creation-time assignment (Team Alpha) + live move (Team Beta) verified! moves={:?}",
        bob_moves.lock().await
    );
    tb_mv.abort();

    let target = br_ctl
        .join_room(&rooms[0].id)
        .await
        .expect("[JITSI-BR] join_room URL");
    println!(
        "[JITSI-BR] Joining breakout sub-room URL: {}",
        target.join_url
    );
    let mut sub_peer = JitsiBackend::new().expect("Breakout sub-peer");
    sub_peer
        .join(&target.join_url, "Breakout Visitor")
        .await
        .expect("[JITSI-BR] joining breakout sub-room failed");
    sub_peer.leave().await.expect("[JITSI-BR] sub-room leave");

    br_ctl
        .close_all_rooms()
        .await
        .expect("[JITSI-BR] close_all_rooms failed");
    let br_closed = wait_for(12, || async {
        br_ctl
            .list_rooms()
            .await
            .map(|r| r.is_empty())
            .unwrap_or(false)
    })
    .await;
    assert!(
        br_closed,
        "[JITSI-BR] Breakout room was not removed by Prosody"
    );
    println!("[JITSI-BR] PASS: Live Jitsi Prosody Breakout Rooms create/list/join/close verified!");

    // 3. Prosody Lobby (`mod_muc_lobby_rooms`): Enable Lobby -> Guest1 Admit -> Guest2 Deny
    alice
        .inner()
        .set_lobby_enabled(true)
        .await
        .expect("[JITSI-LOBBY] set_lobby_enabled(true)");
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Guest 1: enters lobby -> Alice admits -> Guest 1 connects to main room
    let mut guest1 = JitsiBackend::new().expect("Guest1");
    let mut g1_ev = guest1.subscribe();
    let g1_states: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let g1s = Arc::clone(&g1_states);
    let tg1 = tokio::spawn(async move {
        while let Ok(ev) = g1_ev.recv().await {
            if let ConferenceEvent::StateChanged(st) = ev {
                g1s.lock().await.push(format!("{st:?}"));
            }
        }
    });
    guest1
        .join(&url, "Guest Admitted")
        .await
        .expect("Guest1 join");

    let g1_in_lobby = wait_for(12, || async {
        g1_states.lock().await.iter().any(|s| s.contains("InLobby"))
    })
    .await;
    println!("[JITSI-LOBBY] Guest1 states={:?}", g1_states.lock().await);
    assert!(
        g1_in_lobby,
        "[JITSI-LOBBY] Guest1 did not enter Prosody Lobby"
    );

    let g1_nick = guest1.inner().local_nick().await;
    let alice_sees_g1 = wait_for(12, || async {
        lobby_guests_seen
            .lock()
            .await
            .iter()
            .any(|(id, _)| id == &g1_nick)
    })
    .await;
    assert!(
        alice_sees_g1,
        "[JITSI-LOBBY] Alice did not see Guest1 in lobby roster"
    );
    let mod_ctl = alice.moderation().expect("Alice moderation");
    mod_ctl
        .admit_guest(&g1_nick, true)
        .await
        .expect("[JITSI-LOBBY] admit Guest1");

    let g1_admitted = wait_for(12, || async {
        g1_states.lock().await.iter().any(|s| s == "Connected")
            && guest1
                .participants()
                .await
                .iter()
                .any(|p| p.display_name == "Alice Mod")
    })
    .await;
    println!(
        "[JITSI-LOBBY] After admit: guest1_states={:?}, roster={:?}, alice_saw_lobby={:?}",
        g1_states.lock().await,
        guest1.participants().await,
        lobby_guests_seen.lock().await
    );
    assert!(
        g1_admitted,
        "[JITSI-LOBBY] Guest1 was not admitted into main room"
    );

    // Guest 2: enters lobby -> Alice denies -> Guest 2 gets Denied
    let mut guest2 = JitsiBackend::new().expect("Guest2");
    let mut g2_ev = guest2.subscribe();
    let g2_states: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let g2s = Arc::clone(&g2_states);
    let tg2 = tokio::spawn(async move {
        while let Ok(ev) = g2_ev.recv().await {
            if let ConferenceEvent::StateChanged(st) = ev {
                g2s.lock().await.push(format!("{st:?}"));
            }
        }
    });
    guest2
        .join(&url, "Guest Denied")
        .await
        .expect("Guest2 join");

    let g2_in_lobby = wait_for(12, || async {
        g2_states.lock().await.iter().any(|s| s.contains("InLobby"))
    })
    .await;
    assert!(
        g2_in_lobby,
        "[JITSI-LOBBY] Guest2 did not enter Prosody Lobby"
    );

    let g2_nick = guest2.inner().local_nick().await;
    let alice_sees_g2 = wait_for(12, || async {
        lobby_guests_seen
            .lock()
            .await
            .iter()
            .any(|(id, _)| id == &g2_nick)
    })
    .await;
    assert!(
        alice_sees_g2,
        "[JITSI-LOBBY] Alice did not see Guest2 in lobby roster"
    );
    mod_ctl
        .admit_guest(&g2_nick, false)
        .await
        .expect("[JITSI-LOBBY] deny Guest2");

    let g2_denied = wait_for(12, || async {
        g2_states.lock().await.iter().any(|s| s.contains("Denied"))
    })
    .await;
    println!(
        "[JITSI-LOBBY] Guest2 states after deny={:?}",
        g2_states.lock().await
    );
    assert!(
        g2_denied,
        "[JITSI-LOBBY] Guest2 did not transition to Denied"
    );

    tg1.abort();
    tg2.abort();
    ta.abort();
    let _ = guest1.leave().await;
    let _ = guest2.leave().await;
    let _ = bob.leave().await;
    let _ = alice.leave().await;
    println!("[JITSI-LB] === PASS: Live Jitsi Prosody Breakouts + Lobby Admit/Deny verified! ===");
}
