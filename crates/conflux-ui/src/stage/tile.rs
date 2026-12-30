use crate::stage::cards::make_status_badges;
use crate::stage::rebuild_stage;
use crate::state::{MediaState, RemoteTileData};
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, ContentFit, EventControllerMotion, GestureClick, Grid, Image, Label, MenuButton,
    Orientation, Overflow, Overlay, Picture,
};
use std::cell::RefCell;
use std::rc::Rc;

/// Builds a bottom-left `"name-pill"` overlay showing an inline red crossed-mic icon to the left
/// of `label` when `is_muted` is true (zero clutter when unmuted).
pub(crate) fn make_name_pill(
    label: &str,
    is_muted: bool,
    margin: i32,
    max_width_chars: Option<i32>,
) -> GtkBox {
    let pill = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(5)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(margin)
        .margin_bottom(margin)
        .css_classes(["name-pill"])
        .build();
    if is_muted {
        pill.append(
            &Image::builder()
                .icon_name("microphone-disabled-symbolic")
                .pixel_size(13)
                .css_classes(["tile-mute-icon"])
                .build(),
        );
    }
    let mut lbl_b = Label::builder().label(label);
    if let Some(mc) = max_width_chars {
        lbl_b = lbl_b
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(mc);
    }
    pill.append(&lbl_b.build());
    pill
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_remote_video_tile(
    t: &RemoteTileData,
    is_pinned: bool,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction: Option<&str>,
    strip_size: Option<(i32, i32)>,
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) -> Overlay {
    let is_screenshare = crate::state::is_screen_share_tile(t.ssrc, &t.label);
    let pic = Picture::builder()
        .paintable(&t.paintable)
        .hexpand(true)
        .vexpand(true)
        .can_shrink(true)
        .content_fit(ContentFit::Contain)
        .build();
    let pill_margin = if strip_size.is_some() { 4 } else { 6 };
    let pill = make_name_pill(
        &t.label,
        is_muted && !is_speaking && !is_screenshare,
        pill_margin,
        None,
    );
    let pin_badge = Label::builder()
        .label(if is_pinned { "Pinned" } else { "Pin" })
        .halign(gtk4::Align::End)
        .valign(gtk4::Align::End)
        .margin_end(pill_margin)
        .margin_bottom(pill_margin)
        .visible(is_pinned)
        .css_classes(if is_pinned {
            &["pin-badge", "pin-badge-active"][..]
        } else {
            &["pin-badge"][..]
        })
        .build();

    let mut tile_classes = vec!["video-tile"];
    if is_speaking {
        tile_classes.push("video-tile-speaking");
    } else if is_pinned {
        tile_classes.push("video-tile-pinned");
    }
    let card = Overlay::builder()
        .hexpand(strip_size.is_none())
        .vexpand(strip_size.is_none())
        .overflow(Overflow::Hidden)
        .tooltip_text(if is_pinned {
            "Click to unpin"
        } else {
            "Click to pin to spotlight"
        })
        .css_classes(tile_classes)
        .build();
    if let Some((w, h)) = strip_size {
        card.set_width_request(w);
        card.set_height_request(h);
    }
    card.set_child(Some(&pic));
    card.add_overlay(&pill);
    card.set_measure_overlay(&pill, false);
    card.add_overlay(&pin_badge);
    card.set_measure_overlay(&pin_badge, false);
    if !is_screenshare
        && let Some(badges) = make_status_badges(hand_raised, reaction, strip_size.is_none())
    {
        card.add_overlay(&badges);
        card.set_measure_overlay(&badges, false);
    }

    if !is_pinned {
        let motion = EventControllerMotion::new();
        let badge_enter = pin_badge.clone();
        motion.connect_enter(move |_, _, _| badge_enter.set_visible(true));
        let badge_leave = pin_badge.clone();
        motion.connect_leave(move |_| badge_leave.set_visible(false));
        card.add_controller(motion);
    }

    let click = GestureClick::new();
    let ssrc = t.ssrc;
    let media_w = Rc::downgrade(media);
    let stage_w = stage_container.downgrade();
    let screen_w = screen_picture.downgrade();
    let pip_w = local_preview_frame.downgrade();
    let layout_w = layout_btn.downgrade();
    click.connect_released(move |_, _, _, _| {
        let (Some(media), Some(stage_c), Some(screen_p), Some(pip_c), Some(layout_b)) = (
            media_w.upgrade(),
            stage_w.upgrade(),
            screen_w.upgrade(),
            pip_w.upgrade(),
            layout_w.upgrade(),
        ) else {
            return;
        };
        media.borrow_mut().toggle_pin_tile(ssrc);
        rebuild_stage(&stage_c, &screen_p, &pip_c, &media, &layout_b);
    });
    card.add_controller(click);
    card
}

pub(super) fn empty_placeholder() -> Label {
    Label::builder()
        .label("Waiting for participant video...")
        .hexpand(true)
        .vexpand(true)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["stage-placeholder"])
        .build()
}

pub(super) fn build_uniform_grid(items: Vec<gtk4::Widget>, cols: i32) -> Grid {
    let grid = Grid::builder()
        .row_homogeneous(true)
        .column_homogeneous(true)
        .row_spacing(6)
        .column_spacing(6)
        .hexpand(true)
        .vexpand(true)
        .build();
    for (idx, widget) in items.into_iter().enumerate() {
        grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
    }
    grid
}
