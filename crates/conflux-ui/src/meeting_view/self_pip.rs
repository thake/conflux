use crate::i18n::tr;
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, ContentFit, EventControllerMotion, Label, Orientation,
    Overflow, Overlay, Picture, ScrolledWindow,
};

pub(crate) struct SelfPipWidgets {
    pub(crate) picture: Picture,
    pub(crate) frame: Overlay,
    pub(crate) clamp: ScrolledWindow,
    pub(crate) hand_badge: Label,
    pub(crate) reaction_badge: Label,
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
    let pill = Label::builder()
        .label("You")
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(4)
        .margin_bottom(4)
        .css_classes(["name-pill"])
        .build();
    let size_btn = Button::builder()
        .icon_name("view-fullscreen-symbolic")
        .tooltip_text(tr("pip.enlarge_tooltip"))
        .focus_on_click(false)
        .css_classes(["pip-close-btn"])
        .build();
    let hide_btn = Button::builder()
        .icon_name("window-close-symbolic")
        .tooltip_text("Hide self-view")
        .focus_on_click(false)
        .css_classes(["pip-close-btn"])
        .build();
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
            size_btn_s.set_icon_name(if enlarged {
                "view-restore-symbolic"
            } else {
                "view-fullscreen-symbolic"
            });
            size_btn_s.set_tooltip_text(Some(&tr(if enlarged {
                "pip.shrink_tooltip"
            } else {
                "pip.enlarge_tooltip"
            })));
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
    }
}
