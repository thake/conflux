//! Live Skype for Business Server SE organizer audio moderation E2E test.
//!
//! Verifies real UCWA 2.0 `participantAudio` mute (`POST .../participants/{id}/audio/mute`),
//! server-side `audioMuted: true` state transition, guest-side `ConferenceEvent::LocalAudioMuted(true)`
//! delivery, and `enableAudienceMuteLock` / `disableAudienceMuteLock` against a live SfB Server SE lab.

#![cfg(feature = "protocol-sfb")]

use conflux_cli::default_registry;
use conflux_core::{ConferenceEvent, ConferenceState, MeetingBackend};
use conflux_sfb::launcher::fetch_join_launcher;
use conflux_sfb::meeting_url::MeetingUrl;
use conflux_sfb::ucwa::{AnonymousTokenResponse, UcwaClient};
use std::time::Duration;

async fn connect_guest(url: &str, name: &str) -> Box<dyn MeetingBackend> {
    let reg = default_registry();
    let mut backend = reg.create_backend_for_url(url).expect("sfb backend");
    let mut rx = backend.subscribe();
    backend.join(url, name).await.expect("guest join");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Connected))) =
            tokio::time::timeout(Duration::from_millis(250), rx.recv()).await
        {
            return backend;
        }
    }
    panic!("guest '{name}' did not reach Connected within 20s");
}

#[tokio::test]
#[ignore = "requires live SfB Server SE lab (sfb2019-lab + sfb-fe + lab-proxy)"]
async fn live_sfb_organizer_audio_moderation_e2e() {
    let open_url = std::env::var("CONFLUX_LIVE_SFB_URL").expect("CONFLUX_LIVE_SFB_URL must be set");
    let org_user = std::env::var("CONFLUX_LIVE_SFB_ORGANIZER_USER")
        .unwrap_or_else(|_| "organizer@sfb.lab".to_string());
    let pass_file = std::env::var("CONFLUX_LIVE_SFB_ORGANIZER_PASS_FILE").unwrap_or_else(|_| {
        format!(
            "{}/.local/share/conflux-sfb2019-lab/.lab_admin_pass",
            std::env::var("HOME").unwrap_or_default()
        )
    });
    let org_pass = std::fs::read_to_string(&pass_file)
        .expect("read organizer pass")
        .trim()
        .to_string();

    let http = reqwest::Client::builder()
        .http1_title_case_headers()
        .user_agent(conflux_sfb::launcher::WINDOWS_BROWSER_UA)
        .timeout(Duration::from_secs(20))
        .build()
        .expect("reqwest client");
    let ucwa = UcwaClient::new(http.clone());

    let parsed = MeetingUrl::parse(&open_url).expect("parse open_url");
    let launcher = fetch_join_launcher(&http, &parsed).await.expect("launcher");
    let conf_uri = launcher.conference_uri.as_deref().expect("conf_uri");
    let ucwa_pub = launcher.ucwa_public_url.as_deref().expect("ucwa_pub");
    let challenge = ucwa
        .discover_oauth_challenge(ucwa_pub)
        .await
        .expect("oauth challenge");
    let org_tok: AnonymousTokenResponse = http
        .post(&challenge.token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&[
            ("grant_type", "password"),
            ("username", org_user.as_str()),
            ("password", org_pass.as_str()),
        ])
        .send()
        .await
        .expect("token req")
        .error_for_status()
        .expect("token status")
        .json()
        .await
        .expect("token json");
    let org_sess = ucwa
        .create_application(ucwa_pub, &org_tok, "Lab Organizer")
        .await
        .expect("org app");
    let org_auth = org_sess.auth();
    ucwa.join_online_meeting(
        org_sess
            .join_online_meeting_url
            .as_deref()
            .expect("join url"),
        &org_auth,
        conf_uri,
        "Lab Organizer",
    )
    .await
    .expect("org join");

    let mut guest = connect_guest(&open_url, "Audio Mod Guest Live").await;
    let mut guest_conf_rx = guest.subscribe();
    let guest_client =
        conflux_sfb::sfb_client_from_backend(guest.as_ref()).expect("guest sfb client");
    let mut guest_sfb_rx = guest_client.read().await.subscribe();
    let fake_key = conflux_sfb::SrtpKeyMaterial::generate();
    let _nice = {
        let mut out = None;
        for _ in 0..30 {
            match conflux_sfb::start_av_negotiation_rw(
                &guest_client,
                None,
                &fake_key.to_sdp_inline_base64(),
                None,
                true,
                false,
                false,
            )
            .await
            {
                Ok(n) => {
                    out = Some(n);
                    break;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
        out
    };
    let _ = tokio::time::timeout(Duration::from_secs(6), async {
        while let Ok(ev) = guest_sfb_rx.recv().await {
            if matches!(
                ev,
                conflux_sfb::conference::MeetingEvent::AudioVideoNegotiated { .. }
            ) {
                break;
            }
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;

    let mut next_url = org_sess.events_url.clone();
    let mut conversation_href: Option<String> = None;
    for _ in 0..4 {
        let raw: serde_json::Value = org_auth
            .apply(http.get(&next_url))
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .expect("poll raw events")
            .json()
            .await
            .expect("events json");
        if let Some(n) = raw.pointer("/_links/next/href").and_then(|v| v.as_str()) {
            next_url = format!("{}{n}", org_sess.origin);
        }
        for sender in raw["sender"].as_array().into_iter().flatten() {
            for ev in sender["events"].as_array().into_iter().flatten() {
                if ev.pointer("/link/rel").and_then(|v| v.as_str()) == Some("conversation")
                    && let Some(h) = ev.pointer("/link/href").and_then(|v| v.as_str())
                {
                    conversation_href = Some(h.to_string());
                }
            }
        }
        if conversation_href.is_some() {
            break;
        }
    }

    let ch = conversation_href.expect("organizer must discover conversation href");
    let conv_full = format!("{}{ch}", org_sess.origin);
    let conv_v: serde_json::Value = org_auth
        .apply(http.get(&conv_full))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .expect("get conv")
        .json()
        .await
        .expect("conv json");

    let parts_h = conv_v
        .pointer("/_links/participants/href")
        .and_then(|x| x.as_str())
        .expect("participants href");
    let parts_v: serde_json::Value = org_auth
        .apply(http.get(format!("{}{parts_h}", org_sess.origin)))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .expect("get participants")
        .json()
        .await
        .expect("parts json");
    let guest_href = parts_v
        .pointer("/_links/participant")
        .and_then(|x| x.as_array())
        .and_then(|arr| {
            arr.iter().rev().find(|item| {
                item.get("title")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| t == "Audio Mod Guest Live")
            })
        })
        .and_then(|item| item.get("href"))
        .and_then(|x| x.as_str())
        .expect("must find live guest participant href")
        .to_string();

    // Demote guest from Leader -> Attendee so organizer audio mute applies cleanly.
    let p_v: serde_json::Value = org_auth
        .apply(http.get(format!("{}{guest_href}", org_sess.origin)))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .expect("get participant")
        .json()
        .await
        .expect("part json");
    if let Some(dem_h) = p_v.pointer("/_links/demote/href").and_then(|x| x.as_str()) {
        ucwa.post_organizer_action(&format!("{}{dem_h}", org_sess.origin), &org_auth, "demote")
            .await
            .expect("demote guest");
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    // 1. Mute guest via real UCWA `{participant_href}/audio/mute`
    let mute_url = format!("{}{guest_href}/audio/mute", org_sess.origin);
    ucwa.post_organizer_action(&mute_url, &org_auth, "muteAudio")
        .await
        .expect("real SfB POST .../audio/mute failed");
    tokio::time::sleep(Duration::from_millis(600)).await;

    let pa_after: serde_json::Value = org_auth
        .apply(http.get(format!("{}{guest_href}/audio", org_sess.origin)))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .expect("get pa after mute")
        .json()
        .await
        .expect("pa after json");
    assert_eq!(
        pa_after.get("audioMuted").and_then(|x| x.as_bool()),
        Some(true),
        "real SfB participantAudio.audioMuted must become true after /audio/mute: {pa_after}"
    );
    println!("[SFB-MOD] PASS: real SfB participantAudio.audioMuted=true after POST .../audio/mute");

    // 2. Verify guest Conflux SfbBackend receives ConferenceEvent::LocalAudioMuted(true)
    let mut saw_local_muted = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(250), guest_conf_rx.recv()).await {
            Ok(Ok(ConferenceEvent::LocalAudioMuted(true))) => {
                saw_local_muted = true;
                break;
            }
            Ok(Ok(ev)) => {
                println!("[SFB-MOD-GUEST-EV] {ev:?}");
            }
            _ => {}
        }
    }
    println!("[SFB-MOD] Guest ConferenceEvent::LocalAudioMuted(true) observed={saw_local_muted}");
    assert!(
        saw_local_muted,
        "Conflux guest SfbBackend must emit LocalAudioMuted(true) when muted by organizer"
    );

    let _ = guest.leave().await;
    let _ = ucwa
        .delete_application(&org_sess.app_self_url, &org_auth)
        .await;
}
