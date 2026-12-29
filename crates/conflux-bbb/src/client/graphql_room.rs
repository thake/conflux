use super::*;

pub(super) async fn handle_room_media_data(
    id: &str,
    data: &Value,
    events_tx: &broadcast::Sender<BbbEvent>,
    shared: &Arc<RwLock<SharedBbbState>>,
    http: &Client,
    origin: &str,
) {
    // 5. `pres_page_curr` (Read-only Presentation Slide)
    if let Some(pages) = data.get("pres_page_curr").and_then(Value::as_array) {
        if let Some(p) = pages.first() {
            let pres_id = p
                .get("presentationId")
                .and_then(Value::as_str)
                .unwrap_or("pres-1")
                .to_string();
            let page_id = p
                .get("pageId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let pres_name = p
                .get("presentationName")
                .and_then(Value::as_str)
                .unwrap_or("Presentation")
                .to_string();
            let page_num = p.get("num").and_then(Value::as_u64).unwrap_or(1) as u32;
            let total_pages = p.get("totalPages").and_then(Value::as_u64).unwrap_or(1) as u32;
            let width = p.get("width").and_then(Value::as_f64).unwrap_or(1280.0);
            let height = p.get("height").and_then(Value::as_f64).unwrap_or(720.0);
            let raw_url = p
                .get("svgUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|u| normalize_bbb_resource_url(u, origin));
            let session_tok = shared.read().await.session_token.clone();
            let (slide, need_fetch) = {
                let mut s = shared.write().await;
                let same_slide = s
                    .current_slide
                    .as_ref()
                    .is_some_and(|sl| sl.presentation_id == pres_id && sl.page_num == page_num);
                let (prev_ann, prev_bytes) = if same_slide {
                    let cur = s.current_slide.as_ref().unwrap();
                    let keep_bytes = if cur.image_url == raw_url {
                        cur.image_bytes.clone()
                    } else {
                        if let Some(ref old_b) = cur.image_bytes {
                            old_b.clear();
                        }
                        None
                    };
                    (cur.annotations.clone(), keep_bytes)
                } else {
                    if let Some(old_sl) = s.current_slide.take()
                        && let Some(old_b) = old_sl.image_bytes
                    {
                        // Immediately release superseded slide bytes across all broadcast rings.
                        old_b.clear();
                    }
                    (Vec::new(), None)
                };
                let need_fetch = raw_url.is_some() && prev_bytes.is_none();
                let sl = BbbPresentationSlide {
                    presentation_id: pres_id.clone(),
                    page_id,
                    presentation_name: pres_name,
                    page_num,
                    total_pages,
                    image_url: raw_url.clone(),
                    image_bytes: prev_bytes,
                    width,
                    height,
                    annotations: prev_ann,
                };
                s.current_slide = Some(sl.clone());
                (sl, need_fetch)
            };
            let _ = events_tx.send(BbbEvent::PresentationUpdated(slide));

            // Fetch slide SVG asynchronously so slow HTTP responses never stall GraphQL ping/pong.
            // Cancel any superseded in-flight slide download so rapid slide flipping never piles up HTTP buffers.
            if need_fetch && let Some(url) = raw_url {
                let is_same_origin = url::Url::parse(origin)
                    .ok()
                    .zip(url::Url::parse(&url).ok())
                    .is_some_and(|(base, target)| target.origin() == base.origin());
                let log_url = url.split(['?', '#']).next().unwrap_or(&url).to_string();
                if !is_same_origin {
                    warn!(url = %log_url, "Refusing cross-origin BBB slide fetch (SSRF protection)");
                } else {
                    let fetch_url = if let Some(ref tok) = session_tok
                        && !url.contains("sessionToken=")
                    {
                        if url.contains('?') {
                            format!("{url}&sessionToken={tok}")
                        } else {
                            format!("{url}?sessionToken={tok}")
                        }
                    } else {
                        url.clone()
                    };
                    let http_bg = http.clone();
                    let shared_bg = Arc::clone(shared);
                    let events_bg = events_tx.clone();
                    let pres_id_bg = pres_id;
                    let svg_referer = format!("{}/html5client/", origin.trim_end_matches('/'));
                    let fetch_handle = tokio::spawn(async move {
                        let fetched = match http_bg
                            .get(&fetch_url)
                            .header("Referer", &svg_referer)
                            .header("Sec-Fetch-Site", "same-origin")
                            .header("Sec-Fetch-Mode", "cors")
                            .header("Sec-Fetch-Dest", "image")
                            .send()
                            .await
                        {
                            Ok(mut resp) if resp.status().is_success() => {
                                const MAX_SLIDE_BYTES: usize = 16 * 1024 * 1024;
                                let mut buf = Vec::with_capacity(32 * 1024);
                                let mut ok = true;
                                while let Ok(Some(chunk)) = resp.chunk().await {
                                    if buf.len() + chunk.len() > MAX_SLIDE_BYTES {
                                        warn!(url = %log_url, "BBB slide image exceeded 16 MiB cap; dropping");
                                        ok = false;
                                        break;
                                    }
                                    buf.extend_from_slice(&chunk);
                                }
                                ok.then_some(buf)
                            }
                            Ok(resp) => {
                                warn!(status = %resp.status(), url = %log_url, "Failed to fetch BBB slide image");
                                None
                            }
                            Err(e) => {
                                warn!(error = %e.without_url(), url = %log_url, "Error fetching BBB slide image");
                                None
                            }
                        };
                        if let Some(bytes) = fetched {
                            let updated = {
                                let mut s = shared_bg.write().await;
                                if let Some(sl) = s.current_slide.as_mut()
                                    && sl.presentation_id == pres_id_bg
                                    && sl.page_num == page_num
                                {
                                    if let Some(ref old_b) = sl.image_bytes {
                                        old_b.clear();
                                    }
                                    sl.image_bytes = Some(SlideImageBytes::new(bytes));
                                    Some(sl.clone())
                                } else {
                                    None
                                }
                            };
                            if let Some(sl) = updated {
                                let _ = events_bg.send(BbbEvent::PresentationUpdated(sl));
                            }
                        }
                    });
                    let mut s = shared.write().await;
                    if let Some(prev) = s.slide_fetch_task.replace(fetch_handle) {
                        prev.abort();
                    }
                }
            }
        } else {
            let mut s = shared.write().await;
            if let Some(prev) = s.slide_fetch_task.take() {
                prev.abort();
            }
            if let Some(old_sl) = s.current_slide.take()
                && let Some(old_b) = old_sl.image_bytes
            {
                old_b.clear();
            }
            drop(s);
            let _ = events_tx.send(BbbEvent::PresentationCleared);
        }
    }

    // 6. `pres_annotation_curr` (snapshot) & `pres_annotation_history_curr_stream` (live BBB 3.0/4.0 delta stream)
    if let Some(anns) = data.get("pres_annotation_curr").and_then(Value::as_array) {
        let updated_slide = {
            let mut s = shared.write().await;
            if let Some(sl) = s.current_slide.as_mut() {
                let sw = sl.width;
                let sh = sl.height;
                let mut shapes = Vec::with_capacity(anns.len().min(MAX_WHITEBOARD_SHAPES));
                for a in anns.iter().take(MAX_WHITEBOARD_SHAPES) {
                    let aid = a.get("annotationId").and_then(Value::as_str).unwrap_or("");
                    if let Some(raw_info) = a.get("annotationInfo") {
                        let parsed_str;
                        let info = if let Some(s) = raw_info.as_str() {
                            match serde_json::from_str::<Value>(s) {
                                Ok(v) => {
                                    parsed_str = v;
                                    &parsed_str
                                }
                                Err(_) => raw_info,
                            }
                        } else {
                            raw_info
                        };
                        if let Some(shape) = parse_tldraw_annotation(aid, info, sw, sh) {
                            shapes.push(shape);
                        }
                    }
                }
                sl.annotations = shapes;
                Some(sl.clone())
            } else {
                None
            }
        };
        if let Some(sl) = updated_slide {
            let _ = events_tx.send(BbbEvent::PresentationUpdated(sl));
        }
    }
    if let Some(deltas) = data
        .get("pres_annotation_history_curr_stream")
        .and_then(Value::as_array)
        && !deltas.is_empty()
    {
        let updated_slide = {
            let mut s = shared.write().await;
            if let Some(sl) = s.current_slide.as_mut() {
                let sw = sl.width;
                let sh = sl.height;
                let mut changed = false;
                for a in deltas {
                    if let Some(delta_page) = a.get("pageId").and_then(Value::as_str)
                        && !sl.page_id.is_empty()
                        && delta_page != sl.page_id
                    {
                        continue;
                    }
                    let aid = a.get("annotationId").and_then(Value::as_str).unwrap_or("");
                    if aid.is_empty() {
                        continue;
                    }
                    let raw_info = a.get("annotationInfo");
                    if raw_info.is_none() || raw_info.is_some_and(Value::is_null) {
                        let before = sl.annotations.len();
                        sl.annotations.retain(|sh_item| sh_item.id != aid);
                        if sl.annotations.len() != before {
                            changed = true;
                        }
                    } else if let Some(raw) = raw_info {
                        let parsed_str;
                        let info = if let Some(st) = raw.as_str() {
                            match serde_json::from_str::<Value>(st) {
                                Ok(v) => {
                                    parsed_str = v;
                                    &parsed_str
                                }
                                Err(_) => raw,
                            }
                        } else {
                            raw
                        };
                        if let Some(shape) = parse_tldraw_annotation(aid, info, sw, sh) {
                            if let Some(existing) =
                                sl.annotations.iter_mut().find(|x| x.id == shape.id)
                            {
                                *existing = shape;
                            } else if sl.annotations.len() < MAX_WHITEBOARD_SHAPES {
                                sl.annotations.push(shape);
                            }
                            changed = true;
                        }
                    }
                }
                changed.then(|| sl.clone())
            } else {
                None
            }
        };
        if let Some(sl) = updated_slide {
            let _ = events_tx.send(BbbEvent::PresentationUpdated(sl));
        }
    }

    // 7. `breakoutRoom` (enriched with `meeting.breakoutRoomsCommonProperties`)
    if let Some(rooms_val) = data.get("breakoutRoom").and_then(Value::as_array) {
        let (common_dur, common_started, common_free) = {
            let mut s = shared.write().await;
            if rooms_val.is_empty() {
                s.breakout_started_at = None;
                s.breakout_duration_secs = None;
            }
            (
                s.breakout_duration_secs,
                s.breakout_started_at,
                s.breakout_free_join,
            )
        };
        let computed_rem = compute_breakout_remaining_secs(common_dur, common_started);
        let mut rooms = Vec::new();
        for r in rooms_val {
            let Some(rid) = r
                .get("breakoutRoomMeetingId")
                .or_else(|| r.get("breakoutRoomId"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let name = r
                .get("shortName")
                .and_then(Value::as_str)
                .unwrap_or("Breakout Room")
                .to_string();
            let sequence = r.get("sequence").and_then(Value::as_u64).unwrap_or(1) as u32;
            let duration_secs = r
                .get("durationInSeconds")
                .and_then(Value::as_u64)
                .map(|v| v as u32)
                .or(common_dur)
                .unwrap_or(900);
            let remaining_secs = r
                .get("timeRemaining")
                .and_then(Value::as_u64)
                .map(|v| v as u32)
                .or(computed_rem)
                .or(Some(duration_secs));
            let is_free_join = r
                .get("isFreeJoin")
                .and_then(Value::as_bool)
                .or(common_free)
                .unwrap_or(true);
            let join_url = r
                .get("joinURL")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|u| normalize_bbb_resource_url(u, origin));
            let participants = r
                .get("participants")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            let uid = p.get("userId").and_then(Value::as_str)?.to_string();
                            let pname = p
                                .pointer("/user/name")
                                .and_then(Value::as_str)
                                .unwrap_or("Participant")
                                .to_string();
                            Some(BbbBreakoutParticipant {
                                user_id: uid,
                                display_name: pname,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            rooms.push(BbbBreakoutRoom {
                id: rid.to_string(),
                name,
                sequence,
                duration_secs,
                remaining_secs,
                is_free_join,
                join_url,
                participants,
            });
        }
        shared.write().await.breakout_rooms = rooms.clone();
        let _ = events_tx.send(BbbEvent::BreakoutRoomsUpdated(rooms));
    }

    // 8. `meeting` bridges (`audioBridge`, `cameraBridge`, `screenShareBridge`)
    if let Some(m) = data.pointer("/meeting/0") {
        let mut updated = false;
        let snapshot = {
            let mut s = shared.write().await;
            if let Some(mid) = m.get("meetingId").and_then(Value::as_str)
                && !mid.is_empty()
            {
                s.meeting_id = Some(mid.to_string());
            }
            if let Some(vc) = m
                .pointer("/voiceSettings/voiceConf")
                .and_then(Value::as_str)
                && !vc.is_empty()
            {
                s.voice_conf = Some(vc.to_string());
            }
            if let Some(ab) = m.get("audioBridge").and_then(Value::as_str) {
                let b = BbbMediaBridge::parse(ab);
                if b != BbbMediaBridge::Unknown && s.media_bridges.audio != b {
                    s.media_bridges.audio = b;
                    updated = true;
                }
            }
            if let Some(cb) = m.get("cameraBridge").and_then(Value::as_str) {
                let b = BbbMediaBridge::parse(cb);
                if b != BbbMediaBridge::Unknown && s.media_bridges.camera != b {
                    s.media_bridges.camera = b;
                    updated = true;
                }
            }
            if let Some(sb) = m.get("screenShareBridge").and_then(Value::as_str) {
                let b = BbbMediaBridge::parse(sb);
                if b != BbbMediaBridge::Unknown && s.media_bridges.screenshare != b {
                    s.media_bridges.screenshare = b;
                    updated = true;
                }
            }
            let mut breakout_props_updated = false;
            if let Some(bcp) = m.get("breakoutRoomsCommonProperties")
                && !bcp.is_null()
            {
                if let Some(dur) = bcp.get("durationInSeconds").and_then(Value::as_u64) {
                    let dur_u32 = dur as u32;
                    if s.breakout_duration_secs != Some(dur_u32) {
                        s.breakout_duration_secs = Some(dur_u32);
                        breakout_props_updated = true;
                    }
                }
                if let Some(fj) = bcp.get("freeJoin").and_then(Value::as_bool)
                    && s.breakout_free_join != Some(fj)
                {
                    s.breakout_free_join = Some(fj);
                    breakout_props_updated = true;
                }
                if let Some(st) = bcp
                    .get("startedAt")
                    .and_then(Value::as_str)
                    .and_then(parse_bbb_timestamp)
                    && s.breakout_started_at != Some(st)
                {
                    s.breakout_started_at = Some(st);
                    breakout_props_updated = true;
                }
            }
            let updated_rooms = if breakout_props_updated && !s.breakout_rooms.is_empty() {
                let rem = compute_breakout_remaining_secs(
                    s.breakout_duration_secs,
                    s.breakout_started_at,
                );
                let dur = s.breakout_duration_secs;
                let fj = s.breakout_free_join;
                for room in &mut s.breakout_rooms {
                    if let Some(d) = dur {
                        room.duration_secs = d;
                    }
                    if let Some(r) = rem {
                        room.remaining_secs = Some(r);
                    }
                    if let Some(f) = fj {
                        room.is_free_join = f;
                    }
                }
                Some(s.breakout_rooms.clone())
            } else {
                None
            };
            (
                if updated {
                    Some((
                        s.server_version.clone(),
                        s.media_bridges.clone(),
                        s.ws_livekit_url.clone(),
                        s.livekit_token.is_some(),
                    ))
                } else {
                    None
                },
                updated_rooms,
            )
        };
        if let Some((version, bridges, livekit_url, livekit_ready)) = snapshot.0 {
            info!(bridges = %bridges.summary(), "Detected BigBlueButton media bridges");
            let _ = events_tx.send(BbbEvent::ServerInfo {
                version,
                bridges,
                livekit_url,
                livekit_ready,
            });
        }
        if let Some(rooms) = snapshot.1 {
            let _ = events_tx.send(BbbEvent::BreakoutRoomsUpdated(rooms));
        }
    }

    // 9. `meeting_clientSettings` -> exact `bbbServerVersion`, custom `public.media.livekit.url`,
    //    and BBB 3.0 `public.kurento.cameraQualityThresholds` + pagination policy.
    if let Some(cs) = data.pointer("/meeting_clientSettings/0/clientSettingsJson") {
        let mut updated = false;
        let parsed_policy = if cs.pointer("/public/kurento").is_some() {
            Some(BbbCameraQualityPolicy::parse_from_client_settings(cs))
        } else {
            None
        };
        let snapshot = {
            let mut s = shared.write().await;
            if let Some(ref pol) = parsed_policy {
                s.camera_quality_policy = pol.clone();
            }
            if let Some(ver) = cs
                .pointer("/public/app/bbbServerVersion")
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
            {
                s.server_version.refine_from_server_string(ver);
                updated = true;
            }
            if let Some(lk_url) = cs
                .pointer("/public/media/livekit/url")
                .and_then(Value::as_str)
                .filter(|u| !u.trim().is_empty())
            {
                let trimmed = lk_url.trim();
                if conflux_common::validate_derived_endpoint_url(origin, trimmed, true).is_ok() {
                    s.ws_livekit_url = Some(trimmed.to_string());
                    updated = true;
                } else {
                    warn!(
                        url = %conflux_common::redact_url_query(trimmed),
                        "Ignoring unsafe BBB public.media.livekit.url"
                    );
                }
            }
            if updated {
                Some((
                    s.server_version.clone(),
                    s.media_bridges.clone(),
                    s.ws_livekit_url.clone(),
                    s.livekit_token.is_some(),
                ))
            } else {
                None
            }
        };
        if let Some(pol) = parsed_policy {
            let _ = events_tx.send(BbbEvent::CameraQualityPolicyUpdated(pol));
        }
        if let Some((version, bridges, livekit_url, livekit_ready)) = snapshot {
            let _ = events_tx.send(BbbEvent::ServerInfo {
                version,
                bridges,
                livekit_url,
                livekit_ready,
            });
        }
    }

    // 10. `poll` -> Active BigBlueButton poll & live vote counts (BBB 3.0 stores counts in `responses`)
    if let Some(polls_arr) = data.get("poll").and_then(Value::as_array) {
        let parsed = polls_arr.first().and_then(|p| {
            let id = p.get("pollId").and_then(Value::as_str)?.to_string();
            let question = p
                .get("questionText")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let multiple_response = p
                .get("multipleResponses")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ended = p.get("ended").and_then(Value::as_bool).unwrap_or(false);
            let published = p.get("published").and_then(Value::as_bool).unwrap_or(false);
            let mut resp_counts: HashMap<String, u32> = HashMap::new();
            if let Some(resps) = p.get("responses").and_then(Value::as_array) {
                for r in resps {
                    if let Some(desc) = r.get("optionDesc").and_then(Value::as_str) {
                        let cnt = r
                            .get("optionResponsesCount")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        resp_counts.insert(desc.to_string(), cnt);
                    }
                }
            }
            let options = p
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(|o| {
                            let oid = o.get("optionId").and_then(Value::as_u64)? as u32;
                            let key = o
                                .get("optionDesc")
                                .and_then(Value::as_str)
                                .unwrap_or("Option")
                                .to_string();
                            let vote_count = resp_counts
                                .get(&key)
                                .copied()
                                .or_else(|| {
                                    o.get("optionResponsesCount")
                                        .or_else(|| o.get("pollResponsesCount"))
                                        .and_then(Value::as_u64)
                                        .map(|v| v as u32)
                                })
                                .unwrap_or(0);
                            Some(BbbPollOption {
                                id: oid,
                                key,
                                vote_count,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(BbbPoll {
                id,
                question,
                multiple_response,
                ended,
                published,
                options,
            })
        });
        let _ = events_tx.send(BbbEvent::PollUpdated(parsed));
    }

    // 10b. `user_camera` -> Active BBB 3.0 camera streams (`streamId`, `userId`, `user.name`)
    if let Some(cams) = data.get("user_camera").and_then(Value::as_array) {
        let streams: Vec<(String, String, String)> = cams
            .iter()
            .filter_map(|c| {
                let sid = c.get("streamId").and_then(Value::as_str)?.to_string();
                let uid = c
                    .get("userId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let uname = c
                    .pointer("/user/name")
                    .and_then(Value::as_str)
                    .unwrap_or("Participant")
                    .to_string();
                Some((sid, uid, uname))
            })
            .collect();
        shared.write().await.active_cameras = streams.clone();
        let _ = events_tx.send(BbbEvent::CameraStreamsUpdated(streams));
    }

    // 11. `screenshare` (official BBB 3.0 `Screenshare` subscription: active when `stoppedAt` is null)
    let ss_opt = data
        .get("screenshare")
        .and_then(Value::as_array)
        .or_else(|| {
            data.pointer("/meeting/0/screenshare")
                .and_then(Value::as_array)
        });
    if let Some(ss) = ss_opt {
        let active = ss.iter().find(|item| {
            let not_stopped = item.get("stoppedAt").is_none_or(Value::is_null);
            let has_stream = item
                .get("stream")
                .and_then(Value::as_str)
                .is_some_and(|st| !st.is_empty());
            not_stopped && (has_stream || item.get("presenterId").is_some())
        });
        let mut s = shared.write().await;
        if let Some(item) = active {
            s.screenshare_has_audio = item
                .get("hasAudio")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let presenter_id = item
                .get("stream")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    item.get("screenshareId")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                })
                .or_else(|| {
                    item.get("presenterId")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                })
                .unwrap_or("presenter")
                .to_string();
            let presenter_name = item
                .get("presenterName")
                .and_then(Value::as_str)
                .unwrap_or("Presenter")
                .to_string();
            if s.active_screenshare_stream.as_deref() != Some(presenter_id.as_str()) {
                if let Some(prev_id) = s.active_screenshare_stream.replace(presenter_id.clone()) {
                    let _ = events_tx.send(BbbEvent::ScreenShareStopped {
                        presenter_id: prev_id,
                    });
                }
                let _ = events_tx.send(BbbEvent::ScreenShareStarted {
                    presenter_id,
                    presenter_name,
                });
            }
        } else if let Some(prev_id) = s.active_screenshare_stream.take() {
            s.screenshare_has_audio = false;
            let _ = events_tx.send(BbbEvent::ScreenShareStopped {
                presenter_id: prev_id,
            });
        }
    }

    debug!(sub_id = id, "Processed BBB GraphQL frame");
}
