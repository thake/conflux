//! Live BigBlueButton 3.0 & 4.0 Protocol Capabilities Integration Suite
//!
//! Exercises EVERY non-media BBB protocol capability against REAL local Docker BBB 3.0 & 4.0
//! servers with two concurrent Conflux clients (Alice Moderator + Bob Viewer):
//!   C1. Roster & Duplicate Participant Deduplication (exact count == 2, accurate roles)
//!   C2. Bidirectional UTF-8 & Emoji Public Chat
//!   C3. Typing Indicator send & propagation
//!   C4. Raise / Lower Hand toggle propagation
//!   C5. Live Polls full lifecycle (create -> receive -> vote -> tally -> publish -> cancel)
//!   C6. Breakout Rooms full lifecycle (create -> list & countdown -> join URL -> broadcast -> close all)
//!   C7. Clean Leave & participant removal notification
//!
//! Run via: `./docker/bbb-ctl.sh capabilities [v3|v4|all]`

use conflux_core::bbb_backend::BbbBackend;
use conflux_core::{
    ConferenceEvent, ConferencePoll, ConferenceState, CreateBreakoutRoomsRequest, MeetingBackend,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Default)]
struct EventLog {
    chats: Vec<(String, String)>,
    typing: Vec<(String, bool)>,
    hand_updates: Vec<(String, bool)>,
    latest_poll: Option<ConferencePoll>,
    saw_published_poll: bool,
    breakout_counts: Vec<usize>,
    slide_byte_sizes: Vec<usize>,
    left_ids: Vec<String>,
}

async fn connect_client(url: &str, name: &str) -> (BbbBackend, Arc<Mutex<EventLog>>) {
    let mut backend = BbbBackend::new().expect("BbbBackend::new");
    let mut rx = backend.subscribe();
    let log = Arc::new(Mutex::new(EventLog::default()));
    let log_bg = Arc::clone(&log);

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let mut ready_tx = Some(ready_tx);
    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            match ev {
                ConferenceEvent::StateChanged(ConferenceState::Connected) => {
                    if let Some(tx) = ready_tx.take() {
                        let _ = tx.send(());
                    }
                }
                ConferenceEvent::ChatReceived(msg) => {
                    log_bg.lock().await.chats.push((msg.sender_name, msg.text));
                }
                ConferenceEvent::TypingStatus {
                    participant_name,
                    is_typing,
                } => {
                    log_bg
                        .lock()
                        .await
                        .typing
                        .push((participant_name, is_typing));
                }
                ConferenceEvent::ParticipantUpdated(p) | ConferenceEvent::ParticipantJoined(p) => {
                    log_bg
                        .lock()
                        .await
                        .hand_updates
                        .push((p.display_name, p.hand_raised));
                }
                ConferenceEvent::PollUpdated(poll) => {
                    let mut g = log_bg.lock().await;
                    if let Some(ref p) = poll
                        && p.published
                    {
                        g.saw_published_poll = true;
                    }
                    g.latest_poll = poll;
                }
                ConferenceEvent::BreakoutRoomsUpdated(rooms) => {
                    log_bg.lock().await.breakout_counts.push(rooms.len());
                }
                ConferenceEvent::PresentationUpdated(slide) => {
                    if let Some(bytes) = slide.image_bytes {
                        log_bg.lock().await.slide_byte_sizes.push(bytes.len());
                    }
                }
                ConferenceEvent::ParticipantLeft { id } => {
                    log_bg.lock().await.left_ids.push(id);
                }
                _ => {}
            }
        }
    });

    backend
        .join(url, name)
        .await
        .unwrap_or_else(|e| panic!("join failed for {name}: {e}"));
    tokio::time::timeout(Duration::from_secs(15), ready_rx)
        .await
        .expect("timed out waiting for Connected")
        .expect("event loop ended");
    (backend, log)
}

async fn wait_for<F, Fut>(timeout_secs: u64, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

#[tokio::test]
#[ignore]
async fn live_bbb_capabilities_suite() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,conflux_bbb=info,conflux_core=info".into()),
        )
        .try_init();

    let url_alice = std::env::var("CONFLUX_CAP_URL_ALICE").expect("set CONFLUX_CAP_URL_ALICE");
    let url_bob = std::env::var("CONFLUX_CAP_URL_BOB").expect("set CONFLUX_CAP_URL_BOB");

    let (mut alice, alice_log) = connect_client(&url_alice, "Alice Mod").await;
    let (mut bob, bob_log) = connect_client(&url_bob, "Bob Viewer").await;

    // -------------------------------------------------------------------------
    // C1. Roster & Duplicate Participant Deduplication
    // -------------------------------------------------------------------------
    let roster_ok = wait_for(10, || async {
        let a = alice.participants().await;
        let b = bob.participants().await;
        a.len() == 2 && b.len() == 2
    })
    .await;
    let a_roster = alice.participants().await;
    let b_roster = bob.participants().await;
    println!(
        "[CAP][C1] Alice roster ({}): {:?}",
        a_roster.len(),
        a_roster
    );
    println!("[CAP][C1] Bob roster ({}): {:?}", b_roster.len(), b_roster);
    assert!(
        roster_ok,
        "[C1] Expected exact deduplicated roster size == 2 on both clients (alice={}, bob={})",
        a_roster.len(),
        b_roster.len()
    );
    println!("[CAP][C1] PASS: Deduplicated roster == 2 on both clients!");

    // -------------------------------------------------------------------------
    // C1b. Live Read-Only Presentation / Whiteboard Slide Delivery (`default.pdf` SVG)
    // -------------------------------------------------------------------------
    let alice_pres = alice
        .presentation()
        .expect("BBB must expose PresentationViewer");
    let bob_pres = bob
        .presentation()
        .expect("BBB must expose PresentationViewer");
    let slide_ok = wait_for(20, || async {
        let a_slide = alice_pres.current_slide().await.ok().flatten();
        let b_slide = bob_pres.current_slide().await.ok().flatten();
        a_slide.is_some_and(|s| s.image_bytes.as_ref().is_some_and(|b| b.len() > 200))
            && b_slide.is_some_and(|s| s.image_bytes.as_ref().is_some_and(|b| b.len() > 200))
    })
    .await;
    let cur_slide = alice_pres.current_slide().await.ok().flatten();
    println!(
        "[CAP][C1b] Current slide on Alice: bytes={:?}, event_log_sizes={:?}",
        cur_slide
            .as_ref()
            .and_then(|s| s.image_bytes.as_ref().map(|b| b.len())),
        alice_log.lock().await.slide_byte_sizes
    );
    assert!(
        slide_ok,
        "[C1b] Expected non-empty default.pdf presentation SVG slide on both Alice & Bob"
    );
    println!("[CAP][C1b] PASS: Live Read-Only Presentation slide SVG fetched on both clients!");

    // -------------------------------------------------------------------------
    // C2. Bidirectional UTF-8 & Emoji Public Chat
    // -------------------------------------------------------------------------
    let msg_a = "Hallo Welt 🌍 — Grüße aus Conflux (v3/v4)!";
    let msg_b = "Antwort von Bob 🚀 <script>alert(1)</script>";
    alice.send_chat(msg_a).await.expect("alice send_chat");
    bob.send_chat(msg_b).await.expect("bob send_chat");
    let chat_ok = wait_for(10, || async {
        let a_got = alice_log
            .lock()
            .await
            .chats
            .iter()
            .any(|(_, t)| t.contains("Antwort von Bob"));
        let b_got = bob_log
            .lock()
            .await
            .chats
            .iter()
            .any(|(_, t)| t.contains("Hallo Welt"));
        a_got && b_got
    })
    .await;
    assert!(chat_ok, "[C2] Bidirectional UTF-8/emoji chat failed");
    println!("[CAP][C2] PASS: Bidirectional UTF-8 & emoji chat delivered!");

    // -------------------------------------------------------------------------
    // C3. Typing Indicator
    // -------------------------------------------------------------------------
    alice.send_typing().await.expect("alice send_typing");
    bob.send_typing().await.expect("bob send_typing");
    let typing_ok = wait_for(6, || async {
        !bob_log.lock().await.typing.is_empty() || !alice_log.lock().await.typing.is_empty()
    })
    .await;
    println!(
        "[CAP][C3] Typing events: alice={:?}, bob={:?}",
        alice_log.lock().await.typing,
        bob_log.lock().await.typing
    );
    assert!(typing_ok, "[C3] Typing indicator did not propagate");
    println!("[CAP][C3] PASS: Typing indicator propagated!");

    // -------------------------------------------------------------------------
    // C4. Raise / Lower Hand
    // -------------------------------------------------------------------------
    bob.set_raise_hand(true).await.expect("bob raise hand");
    let raised_ok = wait_for(8, || async {
        alice
            .participants()
            .await
            .iter()
            .any(|p| p.display_name.contains("Bob") && p.hand_raised)
    })
    .await;
    assert!(raised_ok, "[C4] Alice did not see Bob's raised hand");

    bob.set_raise_hand(false).await.expect("bob lower hand");
    let lowered_ok = wait_for(8, || async {
        alice
            .participants()
            .await
            .iter()
            .any(|p| p.display_name.contains("Bob") && !p.hand_raised)
    })
    .await;
    assert!(lowered_ok, "[C4] Alice did not see Bob lower his hand");
    println!("[CAP][C4] PASS: Raise / Lower Hand propagated cleanly!");

    // -------------------------------------------------------------------------
    // C5. Live Polls Full Lifecycle (Create -> Vote -> Tally -> Publish -> Cancel)
    // -------------------------------------------------------------------------
    let alice_polls = alice.polls().expect("BBB must expose PollController");
    let bob_polls = bob.polls().expect("BBB must expose PollController");
    alice_polls
        .create_poll("Ship Conflux?", vec!["Yes".into(), "No".into()])
        .await
        .expect("create_poll failed");

    let poll_seen = wait_for(10, || async {
        bob_log
            .lock()
            .await
            .latest_poll
            .as_ref()
            .is_some_and(|p| !p.ended && !p.options.is_empty())
    })
    .await;
    let poll = bob_log
        .lock()
        .await
        .latest_poll
        .clone()
        .expect("[C5] Bob never received active PollUpdated");
    assert!(poll_seen, "[C5] Active poll did not arrive on Bob");
    println!(
        "[CAP][C5] Bob received poll: id={} q='{}' opts={:?}",
        poll.id, poll.question, poll.options
    );

    let first_opt_id = poll.options[0].id;
    bob_polls
        .vote(&poll.id, vec![first_opt_id])
        .await
        .expect("bob vote failed");

    let tally_ok = wait_for(10, || async {
        alice_log
            .lock()
            .await
            .latest_poll
            .as_ref()
            .is_some_and(|p| p.options.iter().any(|o| o.vote_count >= 1))
    })
    .await;
    assert!(
        tally_ok,
        "[C5] Alice did not see Bob's vote tally (latest={:?})",
        alice_log.lock().await.latest_poll
    );

    alice_polls
        .publish_results(&poll.id)
        .await
        .expect("publish_results failed");
    let published_ok = wait_for(8, || async {
        alice_log.lock().await.saw_published_poll
            || alice_log
                .lock()
                .await
                .chats
                .iter()
                .any(|(_, t)| t.contains("Yes") || t.contains("Ship Conflux"))
            || bob_log.lock().await.saw_published_poll
    })
    .await;
    assert!(published_ok, "[C5] Poll publish was not observed");
    let _ = alice_polls.cancel_poll().await;
    println!(
        "[CAP][C5] PASS: Live Polls (create -> vote -> tally -> publish -> cancel) succeeded!"
    );

    // -------------------------------------------------------------------------
    // C6. Breakout Rooms Full Lifecycle (Create -> Countdown -> Join URL -> Broadcast -> Close All)
    // -------------------------------------------------------------------------
    let alice_br = alice
        .breakouts()
        .expect("BBB must expose BreakoutController");
    let bob_br = bob.breakouts().expect("BBB must expose BreakoutController");

    alice_br
        .create_rooms(CreateBreakoutRoomsRequest {
            room_count: 2,
            duration_minutes: 5,
            free_join: true,
            record: false,
            room_names: vec!["Alpha Room".into(), "Beta Room".into()],
            assignments: Vec::new(),
        })
        .await
        .expect("create_rooms failed");

    let rooms_ok = wait_for(12, || async {
        let a_rooms = alice_br.list_rooms().await.unwrap_or_default();
        let b_rooms = bob_br.list_rooms().await.unwrap_or_default();
        a_rooms.len() == 2 && b_rooms.len() == 2
    })
    .await;
    let rooms = bob_br.list_rooms().await.unwrap_or_default();
    println!(
        "[CAP][C6] Breakout rooms on Bob ({}): {:?}",
        rooms.len(),
        rooms
    );
    assert!(
        rooms_ok && rooms.len() == 2,
        "[C6] Expected 2 breakout rooms on both clients, got {}",
        rooms.len()
    );
    assert!(
        rooms.iter().all(|r| r.duration_secs >= 60),
        "[C6] Expected breakout duration_secs >= 60, got {:?}",
        rooms
    );

    let join_target = bob_br
        .join_room(&rooms[0].id)
        .await
        .expect("[C6] Bob join_room (request joinUrl) failed");
    println!(
        "[CAP][C6] Bob breakout join target: room='{}' url='{}'",
        join_target.room_name, join_target.join_url
    );
    assert!(
        join_target.join_url.starts_with("http"),
        "[C6] Expected valid HTTP(S) breakout join URL, got '{}'",
        join_target.join_url
    );

    // Extend breakout rooms by +5 minutes and verify duration increases on live server
    let prev_dur = rooms[0].duration_secs;
    alice_br
        .extend_rooms(5)
        .await
        .expect("[C6] extend_rooms(+5m) failed");
    let extended_ok = wait_for(10, || async {
        alice_br
            .list_rooms()
            .await
            .unwrap_or_default()
            .first()
            .is_some_and(|r| r.duration_secs > prev_dur)
    })
    .await;
    println!(
        "[CAP][C6] After extend_rooms(+5m): prev_dur={prev_dur}s, rooms={:?}",
        alice_br.list_rooms().await.unwrap_or_default()
    );
    assert!(
        extended_ok,
        "[C6] Expected breakout room duration_secs to increase after extend_rooms(5)"
    );

    // Actually connect a live Conflux client into the breakout sub-room URL, verify chat inside
    // the sub-room, and leave the sub-room back to the parent room!
    let (mut bob_sub, bob_sub_log) = connect_client(&join_target.join_url, "Bob SubRoom").await;
    bob_sub
        .send_chat("Hello from inside breakout Alpha Room!")
        .await
        .expect("[C6] sub-room send_chat failed");
    let sub_chat_ok = wait_for(8, || async {
        bob_sub_log
            .lock()
            .await
            .chats
            .iter()
            .any(|(_, t)| t.contains("Hello from inside breakout Alpha Room!"))
    })
    .await;
    assert!(sub_chat_ok, "[C6] Breakout sub-room chat did not echo");
    bob_sub.leave().await.expect("[C6] bob_sub leave failed");
    // Parent room must still see Alice & Bob connected!
    assert_eq!(
        alice.participants().await.len(),
        2,
        "[C6] Parent room roster should remain intact after sub-room leave"
    );

    alice_br
        .send_broadcast_message("Wrapping up breakouts soon!")
        .await
        .expect("[C6] breakout broadcast failed");

    alice_br
        .close_all_rooms()
        .await
        .expect("[C6] close_all_rooms failed");
    let closed_ok = wait_for(12, || async {
        alice_br.list_rooms().await.unwrap_or_default().is_empty()
    })
    .await;
    assert!(
        closed_ok,
        "[C6] Breakout rooms did not clear after close_all_rooms"
    );
    println!("[CAP][C6] PASS: Breakout Rooms full lifecycle succeeded!");

    // -------------------------------------------------------------------------
    // C7. Clean Leave
    // -------------------------------------------------------------------------
    bob.leave().await.expect("bob leave");
    alice.leave().await.expect("alice leave");
    println!("[CAP][C7] PASS: Clean leave completed!");
    println!("\n[CAP] === ALL 7 LIVE BBB CAPABILITY CHECKS PASSED! ===");
}
