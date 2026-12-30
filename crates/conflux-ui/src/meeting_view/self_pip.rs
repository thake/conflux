use crate::i18n::tr;
use crate::state::MediaState;
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, ContentFit, EventControllerMotion, Label, Orientation,
    Overflow, Overlay, Picture, ScrolledWindow,
};
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) struct SelfPipWidgets {
    pub(crate) picture: Picture,
    pub(crate) frame: Overlay,
    pub(crate) clamp: ScrolledWindow,
    pub(crate) hand_badge: Label,
    pub(crate) reaction_badge: Label,
    pub(crate) mute_badge: gtk4::Image,
}

pub(crate) fn build_self_pip(
    hide_self_check: &CheckButton,
    enlarge_self_check: &CheckButton,
) -> SelfPipWidgets {
    let picture = Picture::builder()
        .hexpand(true)
        .vexpand(true)
        .can_shrink(true)
        .content_fit(ContentFit::Cover)
        .build();
    let clamp = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::External)
        .vscrollbar_policy(gtk4::PolicyType::External)
        .propagate_natural_width(false)
        .propagate_natural_height(false)
        .min_content_width(184)
        .max_content_width(184)
        .min_content_height(104)
        .max_content_height(104)
        .child(&picture)
        .build();
    clamp.set_cursor_from_name(Some("grab"));
    let mute_badge =
        crate::icons::make_portable_icon_image_sized("microphone-disabled-symbolic", 13);
    mute_badge.set_visible(true);
    mute_badge.add_css_class("tile-mute-icon");
    let pill = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(5)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(4)
        .margin_bottom(4)
        .css_classes(["name-pill"])
        .build();
    pill.append(&mute_badge);
    pill.append(&Label::new(Some("You")));
    let enlarge_tip = tr("pip.enlarge_tooltip");
    let size_btn = Button::builder()
        .tooltip_text(&enlarge_tip)
        .focus_on_click(false)
        .css_classes(["pip-close-btn"])
        .build();
    crate::icons::set_button_portable_icon(&size_btn, "view-fullscreen-symbolic");
    size_btn.update_property(&[gtk4::accessible::Property::Label(&enlarge_tip)]);
    let hide_tip = tr("view.hide_self");
    let hide_btn = Button::builder()
        .tooltip_text(&hide_tip)
        .focus_on_click(false)
        .css_classes(["pip-close-btn"])
        .build();
    crate::icons::set_button_portable_icon(&hide_btn, "window-close-symbolic");
    hide_btn.update_property(&[gtk4::accessible::Property::Label(&hide_tip)]);
    let actions = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .halign(gtk4::Align::End)
        .valign(gtk4::Align::Start)
        .margin_end(6)
        .margin_top(6)
        .visible(false)
        .build();
    actions.append(&size_btn);
    actions.append(&hide_btn);
    let badges = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .margin_start(6)
        .margin_top(6)
        .build();
    let hand_badge = Label::builder()
        .label("✋")
        .visible(false)
        .css_classes(["hand-badge"])
        .build();
    let reaction_badge = Label::builder()
        .label("")
        .visible(false)
        .css_classes(["reaction-badge"])
        .build();
    badges.append(&hand_badge);
    badges.append(&reaction_badge);
    let frame = Overlay::builder()
        .width_request(184)
        .height_request(104)
        .halign(gtk4::Align::End)
        .valign(gtk4::Align::End)
        .margin_end(14)
        .margin_bottom(14)
        .overflow(Overflow::Hidden)
        .css_classes(["self-pip"])
        .visible(false)
        .build();
    frame.set_child(Some(&clamp));
    frame.add_overlay(&pill);
    frame.set_measure_overlay(&pill, false);
    frame.add_overlay(&badges);
    frame.set_measure_overlay(&badges, false);
    frame.add_overlay(&actions);
    frame.set_measure_overlay(&actions, false);

    {
        let pip_motion = EventControllerMotion::new();
        let act_enter = actions.clone();
        pip_motion.connect_enter(move |_, _, _| act_enter.set_visible(true));
        let act_leave = actions.clone();
        pip_motion.connect_leave(move |_| act_leave.set_visible(false));
        frame.add_controller(pip_motion);
    }
    {
        let clamp_s = clamp.clone();
        let frame_s = frame.clone();
        let size_btn_s = size_btn.clone();
        enlarge_self_check.connect_toggled(move |b| {
            let enlarged = b.is_active();
            let (w, h) = if enlarged { (368, 207) } else { (184, 104) };
            // Reset min before updating max so GTK never warns `min > max` on grow/shrink.
            clamp_s.set_min_content_width(-1);
            clamp_s.set_min_content_height(-1);
            clamp_s.set_max_content_width(w);
            clamp_s.set_max_content_height(h);
            clamp_s.set_min_content_width(w);
            clamp_s.set_min_content_height(h);
            frame_s.set_width_request(w);
            frame_s.set_height_request(h);
            crate::icons::set_button_portable_icon(
                &size_btn_s,
                if enlarged {
                    "view-restore-symbolic"
                } else {
                    "view-fullscreen-symbolic"
                },
            );
            let tip = tr(if enlarged {
                "pip.shrink_tooltip"
            } else {
                "pip.enlarge_tooltip"
            });
            size_btn_s.set_tooltip_text(Some(&tip));
            size_btn_s.update_property(&[gtk4::accessible::Property::Label(&tip)]);
        });
        let enlarge_btn_c = enlarge_self_check.clone();
        size_btn.connect_clicked(move |_| {
            enlarge_btn_c.set_active(!enlarge_btn_c.is_active());
        });
        let dbl_click = gtk4::GestureClick::new();
        let enlarge_dbl_c = enlarge_self_check.clone();
        dbl_click.connect_released(move |g, n_press, _, _| {
            if n_press == 2 {
                g.set_state(gtk4::EventSequenceState::Claimed);
                enlarge_dbl_c.set_active(!enlarge_dbl_c.is_active());
            }
        });
        clamp.add_controller(dbl_click);
    }
    {
        let hide_self_c = hide_self_check.clone();
        hide_btn.connect_clicked(move |_| {
            hide_self_c.set_active(true);
        });
    }

    SelfPipWidgets {
        picture,
        frame,
        clamp,
        hand_badge,
        reaction_badge,
        mute_badge,
    }
}

/// Extracts the live local camera `gdk::Paintable` attached to the floating self-view PiP.
///
/// Unwraps GTK4's implicit `gtk4::Viewport` inserted by `ScrolledWindow::set_child` around
/// non-`Scrollable` children like `Picture`.
pub(crate) fn local_preview_paintable(local_preview_frame: &Overlay) -> Option<gdk::Paintable> {
    let sw = local_preview_frame
        .child()
        .and_downcast::<ScrolledWindow>()?;
    let inner = sw.child()?;
    if let Ok(pic) = inner.clone().downcast::<Picture>() {
        return pic.paintable();
    }
    inner
        .downcast::<gtk4::Viewport>()
        .ok()
        .and_then(|vp| vp.child())
        .and_downcast::<Picture>()
        .and_then(|pic| pic.paintable())
}

/// Updates the `Picture` inside an already-docked enlarged self-view tile (if present) when the
/// local camera paintable is hot-switched mid-call (device switch, codec/resolution renegotiation).
pub(crate) fn sync_docked_self_paintable(media: &MediaState, paintable: Option<&gdk::Paintable>) {
    if let Some(tile) = media.docked_self_tile.as_ref().and_then(|w| w.upgrade())
        && let Some(pic) = tile.child().and_downcast::<Picture>()
    {
        pic.set_paintable(paintable);
    }
}

/// Builds a full-fledged stage tile for the local user's camera when **Enlarge Self-View** is
/// active, docking it into the Gallery grid or filmstrip so it never floats over remote video.
pub(crate) fn build_docked_self_tile(
    paintable: &gdk::Paintable,
    strip_size: Option<(i32, i32)>,
    media: &Rc<RefCell<MediaState>>,
) -> Overlay {
    let (enlarge_w, hide_w, hand_src, rx_src, mute_src, speaking) = {
        let m = media.borrow();
        (
            m.self_enlarge_check.clone(),
            m.self_hide_check.clone(),
            m.self_hand_badge.as_ref().and_then(|w| w.upgrade()),
            m.self_reaction_badge.as_ref().and_then(|w| w.upgrade()),
            m.self_mute_badge.as_ref().and_then(|w| w.upgrade()),
            m.self_speaking_active,
        )
    };
    let pic = Picture::builder()
        .paintable(paintable)
        .hexpand(true)
        .vexpand(true)
        .can_shrink(true)
        .content_fit(ContentFit::Cover)
        .build();
    let pill_margin = if strip_size.is_some() { 4 } else { 6 };
    let mute_icon =
        crate::icons::make_portable_icon_image_sized("microphone-disabled-symbolic", 13);
    mute_icon.set_visible(false);
    mute_icon.add_css_class("tile-mute-icon");
    if let Some(src) = mute_src {
        src.bind_property("visible", &mute_icon, "visible")
            .sync_create()
            .build();
    }
    let pill = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(5)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(pill_margin)
        .margin_bottom(pill_margin)
        .css_classes(["name-pill"])
        .build();
    pill.append(&mute_icon);
    pill.append(&Label::new(Some("You")));
    let badges = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .margin_start(pill_margin)
        .margin_top(pill_margin)
        .build();
    let hand_badge = Label::builder()
        .label("✋")
        .visible(false)
        .css_classes(["hand-badge"])
        .build();
    let reaction_badge = Label::builder()
        .label("")
        .visible(false)
        .css_classes(["reaction-badge"])
        .build();
    if let Some(src) = hand_src {
        src.bind_property("visible", &hand_badge, "visible")
            .sync_create()
            .build();
    }
    if let Some(src) = rx_src {
        src.bind_property("visible", &reaction_badge, "visible")
            .sync_create()
            .build();
        src.bind_property("label", &reaction_badge, "label")
            .sync_create()
            .build();
    }
    badges.append(&hand_badge);
    badges.append(&reaction_badge);

    let shrink_tip = tr("pip.shrink_tooltip");
    let shrink_btn = Button::builder()
        .tooltip_text(&shrink_tip)
        .focus_on_click(false)
        .css_classes(["pip-close-btn"])
        .build();
    crate::icons::set_button_portable_icon(&shrink_btn, "view-restore-symbolic");
    shrink_btn.update_property(&[gtk4::accessible::Property::Label(&shrink_tip)]);
    let hide_tip = tr("view.hide_self");
    let hide_btn = Button::builder()
        .tooltip_text(&hide_tip)
        .focus_on_click(false)
        .css_classes(["pip-close-btn"])
        .build();
    crate::icons::set_button_portable_icon(&hide_btn, "window-close-symbolic");
    hide_btn.update_property(&[gtk4::accessible::Property::Label(&hide_tip)]);
    let actions = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .halign(gtk4::Align::End)
        .valign(gtk4::Align::Start)
        .margin_end(pill_margin)
        .margin_top(pill_margin)
        .visible(false)
        .build();
    actions.append(&shrink_btn);
    actions.append(&hide_btn);

    let mut classes = vec!["video-tile"];
    if speaking {
        classes.push("video-tile-speaking");
    }
    let card = Overlay::builder()
        .name("self-docked-tile")
        .hexpand(strip_size.is_none())
        .vexpand(strip_size.is_none())
        .overflow(Overflow::Hidden)
        .css_classes(classes)
        .build();
    if let Some((w, h)) = strip_size {
        card.set_width_request(w);
        card.set_height_request(h);
    }
    card.set_child(Some(&pic));
    card.add_overlay(&pill);
    card.set_measure_overlay(&pill, false);
    card.add_overlay(&badges);
    card.set_measure_overlay(&badges, false);
    card.add_overlay(&actions);
    card.set_measure_overlay(&actions, false);

    {
        let motion = EventControllerMotion::new();
        let act_in = actions.clone();
        motion.connect_enter(move |_, _, _| act_in.set_visible(true));
        let act_out = actions.clone();
        motion.connect_leave(move |_| act_out.set_visible(false));
        card.add_controller(motion);
    }
    {
        let en_c = enlarge_w.clone();
        shrink_btn.connect_clicked(move |_| {
            if let Some(cb) = en_c.as_ref().and_then(|w| w.upgrade()) {
                cb.set_active(false);
            }
        });
        let hi_c = hide_w.clone();
        hide_btn.connect_clicked(move |_| {
            if let Some(cb) = hi_c.as_ref().and_then(|w| w.upgrade()) {
                cb.set_active(true);
            }
        });
        let dbl = gtk4::GestureClick::new();
        let en_d = enlarge_w;
        dbl.connect_released(move |g, n_press, _, _| {
            if n_press == 2
                && let Some(cb) = en_d.as_ref().and_then(|w| w.upgrade())
            {
                g.set_state(gtk4::EventSequenceState::Claimed);
                cb.set_active(false);
            }
        });
        card.add_controller(dbl);
    }
    media.borrow_mut().docked_self_tile = Some(card.downgrade());
    card
}

/// Syncs the live speaking border on the docked self-view tile (if currently mounted in stage).
pub(crate) fn set_docked_self_speaking(media: &Rc<RefCell<MediaState>>, speaking: bool) {
    let tile = {
        let mut m = media.borrow_mut();
        m.self_speaking_active = speaking;
        m.docked_self_tile.as_ref().and_then(|w| w.upgrade())
    };
    if let Some(card) = tile {
        if speaking {
            card.add_css_class("video-tile-speaking");
        } else {
            card.remove_css_class("video-tile-speaking");
        }
    }
}
