/// Parses active `(mid, track_sid)` pairs and `a=inactive` `mid`s for BOTH video and audio
/// m-lines from a LiveKit Subscriber SDP offer.
#[allow(clippy::type_complexity)]
pub(super) fn parse_livekit_mids(
    sdp: &str,
) -> (
    Vec<(String, String)>,
    Vec<String>,
    Vec<(String, String)>,
    Vec<String>,
) {
    let mut active_video = Vec::new();
    let mut inactive_video = Vec::new();
    let mut active_audio = Vec::new();
    let mut inactive_audio = Vec::new();
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SectionKind {
        None,
        Video,
        Audio,
    }
    let mut section = SectionKind::None;
    let mut cur_mid: Option<String> = None;
    let mut cur_track: Option<String> = None;
    let mut cur_inactive = false;

    let flush = |section: SectionKind,
                 cur_mid: &mut Option<String>,
                 cur_track: &mut Option<String>,
                 cur_inactive: &mut bool,
                 active_video: &mut Vec<(String, String)>,
                 inactive_video: &mut Vec<String>,
                 active_audio: &mut Vec<(String, String)>,
                 inactive_audio: &mut Vec<String>| {
        if let Some(mid) = cur_mid.take() {
            match section {
                SectionKind::Video => {
                    if *cur_inactive {
                        inactive_video.push(mid);
                    } else if let Some(tid) = cur_track.take() {
                        active_video.push((mid, tid));
                    }
                }
                SectionKind::Audio => {
                    if *cur_inactive {
                        inactive_audio.push(mid);
                    } else if let Some(tid) = cur_track.take() {
                        active_audio.push((mid, tid));
                    }
                }
                SectionKind::None => {}
            }
        }
        *cur_mid = None;
        *cur_track = None;
        *cur_inactive = false;
    };

    for raw in sdp.lines() {
        let line = raw.trim();
        if line.starts_with("m=") {
            flush(
                section,
                &mut cur_mid,
                &mut cur_track,
                &mut cur_inactive,
                &mut active_video,
                &mut inactive_video,
                &mut active_audio,
                &mut inactive_audio,
            );
            section = if line.starts_with("m=video ") {
                SectionKind::Video
            } else if line.starts_with("m=audio ") {
                SectionKind::Audio
            } else {
                SectionKind::None
            };
        } else if section != SectionKind::None {
            if let Some(m) = line.strip_prefix("a=mid:") {
                cur_mid = Some(m.trim().to_string());
            } else if let Some(msid) = line.strip_prefix("a=msid:") {
                if let Some(tid) = msid.split_whitespace().nth(1) {
                    cur_track = Some(tid.to_string());
                }
            } else if line == "a=inactive" {
                cur_inactive = true;
            }
        }
    }
    flush(
        section,
        &mut cur_mid,
        &mut cur_track,
        &mut cur_inactive,
        &mut active_video,
        &mut inactive_video,
        &mut active_audio,
        &mut inactive_audio,
    );
    (active_video, inactive_video, active_audio, inactive_audio)
}

pub(super) fn effective_participant_label(name: &str, identity: &str, sid: &str) -> String {
    let n = name.trim();
    if !n.is_empty() {
        return n.to_string();
    }
    let id = identity.trim();
    if !id.is_empty() {
        return id.to_string();
    }
    sid.to_string()
}
