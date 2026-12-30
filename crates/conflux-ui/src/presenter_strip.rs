//! Pure speaker-prioritized ranking and pagination logic for the Minimal Presenter Companion
//! window (`PresenterWindow`), shared with receive-side SFU viewport reporting (`stage/viewport.rs`).

use std::collections::VecDeque;

/// Pure speaker-prioritized strip selection result for [`crate::presenter_window::PresenterWindow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PresenterStripPlan {
    pub(crate) video_indices: Vec<usize>,
    pub(crate) primary_avatar: Option<String>,
    pub(crate) audio_chips: Vec<String>,
    pub(crate) extra_cameras: usize,
    pub(crate) clamped_page: usize,
    pub(crate) total_pages: usize,
}

/// Pure ranking & pagination logic selecting which remote camera tiles and audio-only participants
/// appear on `page` of the Minimal Presenter window (`active speaker > recent speakers > others`).
pub(crate) fn select_presenter_strip_page(
    cam_labels: &[(usize, &str)],
    roster_names: &[&str],
    active_speaker: Option<&str>,
    recent_speakers: &VecDeque<String>,
    speaker_only: bool,
    page: usize,
    max_videos_per_page: usize,
) -> PresenterStripPlan {
    let speaker_rank = |name: &str| -> (u8, usize) {
        if active_speaker.is_some_and(|s| s.eq_ignore_ascii_case(name)) {
            (0, 0)
        } else if let Some(idx) = recent_speakers
            .iter()
            .position(|r| r.eq_ignore_ascii_case(name))
        {
            (1, idx)
        } else {
            (2, usize::MAX)
        }
    };

    let mut ranked_cams: Vec<(usize, &str)> = cam_labels.to_vec();
    ranked_cams.sort_by_key(|&(_, lbl)| speaker_rank(lbl));
    let page_size = if speaker_only {
        1
    } else {
        4.min(max_videos_per_page.max(1))
    };
    let total_pages = ranked_cams.len().div_ceil(page_size).max(1);
    let clamped_page = page.min(total_pages - 1);
    let start = (clamped_page * page_size).min(ranked_cams.len());
    let end = (start + page_size).min(ranked_cams.len());
    let video_indices: Vec<usize> = ranked_cams[start..end]
        .iter()
        .map(|&(idx, _)| idx)
        .collect();
    let extra_cameras = ranked_cams.len().saturating_sub(video_indices.len());

    let mut audio_only: Vec<&str> = roster_names
        .iter()
        .copied()
        .filter(|name| {
            !ranked_cams
                .iter()
                .any(|(_, lbl)| lbl.eq_ignore_ascii_case(name))
        })
        .collect();
    audio_only.sort_by_key(|name| speaker_rank(name));

    let (primary_avatar, audio_chips) = if video_indices.is_empty() && !audio_only.is_empty() {
        let primary = Some(audio_only[0].to_string());
        let chips = if speaker_only {
            Vec::new()
        } else {
            audio_only
                .iter()
                .skip(1)
                .take(3)
                .map(|s| (*s).to_string())
                .collect()
        };
        (primary, chips)
    } else if !speaker_only && !audio_only.is_empty() {
        (
            None,
            audio_only
                .iter()
                .take(3)
                .map(|s| (*s).to_string())
                .collect(),
        )
    } else {
        (None, Vec::new())
    };

    PresenterStripPlan {
        video_indices,
        primary_avatar,
        audio_chips,
        extra_cameras,
        clamped_page,
        total_pages,
    }
}

pub(crate) fn make_presenter_audio_chip(
    name: &str,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction_emoji: Option<&str>,
) -> gtk4::Box {
    use crate::theme::{avatar_color_class, initials_for};
    use gtk4::prelude::*;
    use gtk4::{Box as GtkBox, Label, Orientation};

    let chip = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .hexpand(true)
        .css_classes(if is_speaking {
            &["audio-chip", "audio-chip-speaking"][..]
        } else {
            &["audio-chip"][..]
        })
        .build();
    let avatar = Label::builder()
        .label(initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["avatar-mini", avatar_color_class(name)])
        .build();
    let lbl = Label::builder()
        .label(name)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["audio-chip-name"])
        .build();
    chip.append(&avatar);
    if is_muted && !is_speaking {
        let mute_img =
            crate::icons::make_portable_icon_image_sized("microphone-disabled-symbolic", 13);
        mute_img.add_css_class("tile-mute-icon");
        chip.append(&mute_img);
    }
    chip.append(&lbl);
    if hand_raised {
        chip.append(
            &Label::builder()
                .label("✋")
                .css_classes(["hand-chip-badge"])
                .build(),
        );
    }
    if let Some(emoji) = reaction_emoji.map(str::trim).filter(|s| !s.is_empty()) {
        chip.append(
            &Label::builder()
                .label(emoji)
                .css_classes(["hand-chip-badge"])
                .build(),
        );
    }
    chip
}

pub(crate) fn make_presenter_video_card(
    tile: &crate::state::RemoteTileData,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction_emoji: Option<&str>,
    speaker_only: bool,
) -> gtk4::Overlay {
    use gtk4::prelude::*;
    use gtk4::{ContentFit, Overflow, Overlay, Picture};

    let pic = Picture::for_paintable(&tile.paintable);
    pic.set_can_shrink(true);
    pic.set_content_fit(ContentFit::Cover);
    pic.set_hexpand(true);
    pic.set_vexpand(speaker_only);
    pic.set_size_request(236, if speaker_only { 132 } else { 116 });

    let pill =
        crate::stage::tile::make_name_pill(&tile.label, is_muted && !is_speaking, 4, Some(20));

    let card = Overlay::builder()
        .hexpand(true)
        .vexpand(speaker_only)
        .overflow(Overflow::Hidden)
        .css_classes(if is_speaking {
            &["video-tile", "video-tile-speaking"][..]
        } else {
            &["video-tile"][..]
        })
        .build();
    card.set_child(Some(&pic));
    card.add_overlay(&pill);
    card.set_measure_overlay(&pill, false);
    if let Some(badges) = crate::stage::make_status_badges(hand_raised, reaction_emoji, false) {
        card.add_overlay(&badges);
        card.set_measure_overlay(&badges, false);
    }
    card
}

pub(crate) fn make_presenter_avatar_card(
    name: &str,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction_emoji: Option<&str>,
) -> gtk4::Overlay {
    use crate::theme::{avatar_color_class, initials_for};
    use gtk4::prelude::*;
    use gtk4::{Box as GtkBox, Label, Orientation, Overflow, Overlay};

    let center = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Fill)
        .height_request(118)
        .width_request(236)
        .hexpand(true)
        .build();
    let avatar = Label::builder()
        .label(initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .vexpand(true)
        .css_classes(["avatar-circle", avatar_color_class(name)])
        .build();
    center.append(&avatar);

    let pill = crate::stage::tile::make_name_pill(name, is_muted && !is_speaking, 4, Some(24));

    let card = Overlay::builder()
        .hexpand(true)
        .overflow(Overflow::Hidden)
        .css_classes(if is_speaking {
            &["video-tile", "video-tile-speaking"][..]
        } else {
            &["video-tile"][..]
        })
        .build();
    card.set_child(Some(&center));
    card.add_overlay(&pill);
    card.set_measure_overlay(&pill, false);
    if let Some(badges) = crate::stage::make_status_badges(hand_raised, reaction_emoji, false) {
        card.add_overlay(&badges);
        card.set_measure_overlay(&badges, false);
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presenter_strip_prioritizes_active_then_recent_speakers_and_paginates_all_cameras() {
        let cams = vec![
            (0, "Alice"),
            (1, "Bob"),
            (2, "Cara"),
            (3, "Dan"),
            (4, "Eve"),
        ];
        let roster = vec!["Alice", "Bob", "Cara", "Dan", "Eve", "AudioOnly"];
        let recent = VecDeque::from(vec!["Dan".to_string(), "Bob".to_string()]);

        let p0 = select_presenter_strip_page(&cams, &roster, Some("Eve"), &recent, false, 0, 9);
        assert_eq!(p0.video_indices, vec![4, 3, 1, 0]);
        assert_eq!((p0.clamped_page, p0.total_pages), (0, 2));
        assert_eq!(p0.extra_cameras, 1);
        assert_eq!(p0.primary_avatar, None);
        assert_eq!(p0.audio_chips, vec!["AudioOnly".to_string()]);

        // Page 2 shows the remaining 5th camera (Cara) and clamps out-of-range page requests
        let p1 = select_presenter_strip_page(&cams, &roster, Some("Eve"), &recent, false, 99, 9);
        assert_eq!(p1.video_indices, vec![2]);
        assert_eq!((p1.clamped_page, p1.total_pages), (1, 2));

        // Speaker-only mode paginates 1 tile per page across all 5 cameras
        let sp0 = select_presenter_strip_page(&cams, &roster, Some("Eve"), &recent, true, 0, 9);
        assert_eq!(sp0.video_indices, vec![4]);
        assert_eq!((sp0.clamped_page, sp0.total_pages), (0, 5));
        assert!(sp0.audio_chips.is_empty());

        let sp1 = select_presenter_strip_page(&cams, &roster, Some("Eve"), &recent, true, 1, 9);
        assert_eq!(sp1.video_indices, vec![3]);

        // Lower configured max_videos_per_page=2 caps compact strip to 2 per page (3 pages)
        let cap2 = select_presenter_strip_page(&cams, &roster, Some("Eve"), &recent, false, 0, 2);
        assert_eq!(cap2.video_indices, vec![4, 3]);
        assert_eq!((cap2.clamped_page, cap2.total_pages), (0, 3));
    }
}
