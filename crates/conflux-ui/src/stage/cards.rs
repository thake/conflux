use super::rebuild_stage;
use crate::i18n::tr;
use crate::state::{LayoutMode, MediaState};
use crate::theme::{avatar_color_class, initials_for};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, EventControllerScroll, EventControllerScrollFlags,
    GestureZoom, Label, MenuButton, Orientation, Overflow, Overlay, Picture, ScrolledWindow,
    Window,
};
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) fn detach_picture(screen_picture: &Picture) {
    if let Some(parent) = screen_picture.parent() {
        if let Ok(ov) = parent.clone().downcast::<Overlay>() {
            ov.set_child(None::<&gtk4::Widget>);
        } else if let Ok(win) = parent.clone().downcast::<Window>() {
            win.set_child(None::<&gtk4::Widget>);
        } else if let Ok(sw) = parent.clone().downcast::<ScrolledWindow>() {
            sw.set_child(None::<&gtk4::Widget>);
        } else if let Ok(vp) = parent.clone().downcast::<gtk4::Viewport>() {
            vp.set_child(None::<&gtk4::Widget>);
        } else if let Ok(bx) = parent.clone().downcast::<GtkBox>() {
            bx.remove(screen_picture);
        } else {
            screen_picture.unparent();
        }
    }
}

/// Opens or closes the secondary Dual-Monitor pop-out window for the shared screen,
/// then rebuilds the main stage so video tiles reclaim the full stage when popped out.
pub(crate) fn sync_popout_window(
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
    popout_check: &CheckButton,
) {
    let (popout_target, existing_win, clear_popout_check) = {
        let mut m = media.borrow_mut();
        let webrtc_ss = m
            .remote_tiles
            .iter()
            .find(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
            .map(|t| (t.paintable.clone(), t.label.clone()));
        let stage_content_eligible =
            m.stage_content_active && !(m.stage_is_whiteboard && m.hide_whiteboard);
        let target = if !m.screen_popped_out {
            None
        } else if let Some((paintable, lbl)) = webrtc_ss {
            Some((Some(paintable), format!("{lbl} — Conflux")))
        } else if stage_content_eligible {
            let title = if m.stage_is_whiteboard {
                format!("{} — Conflux", tr("stage.whiteboard"))
            } else {
                tr("stage.shared_screen_title")
            };
            Some((None, title))
        } else {
            None
        };
        let mut clear_check = false;
        let existing = if target.is_none() {
            if m.screen_popped_out {
                m.screen_popped_out = false;
                clear_check = true;
            }
            m.popout_window.take()
        } else {
            None
        };
        (target, existing, clear_check)
    };

    if let Some(w) = existing_win {
        w.set_child(None::<&gtk4::Widget>);
        w.destroy();
    }
    if clear_popout_check && popout_check.is_active() {
        popout_check.set_active(false);
    }

    if let Some((webrtc_paintable_opt, pop_title)) = popout_target {
        let existing_pop = media.borrow().popout_window.clone();
        if let Some(pop) = existing_pop {
            pop.set_title(Some(&pop_title));
            if let Some(paintable) = webrtc_paintable_opt {
                let current_is_screen_pic = pop
                    .child()
                    .and_downcast::<Picture>()
                    .is_some_and(|p| p == *screen_picture);
                if current_is_screen_pic {
                    pop.set_child(None::<&gtk4::Widget>);
                    let p = Picture::for_paintable(&paintable);
                    p.set_can_shrink(true);
                    p.set_content_fit(gtk4::ContentFit::Contain);
                    p.set_hexpand(true);
                    p.set_vexpand(true);
                    pop.set_child(Some(&p));
                } else if let Some(p) = pop.child().and_downcast::<Picture>() {
                    p.set_paintable(Some(&paintable));
                }
            } else {
                let current_is_screen_pic = pop
                    .child()
                    .and_downcast::<Picture>()
                    .is_some_and(|p| p == *screen_picture);
                if !current_is_screen_pic {
                    detach_picture(screen_picture);
                    screen_picture.set_size_request(-1, -1);
                    pop.set_child(Some(screen_picture));
                }
            }
        } else {
            let pop_pic = if let Some(paintable) = webrtc_paintable_opt {
                let p = Picture::for_paintable(&paintable);
                p.set_can_shrink(true);
                p.set_content_fit(gtk4::ContentFit::Contain);
                p.set_hexpand(true);
                p.set_vexpand(true);
                p
            } else {
                detach_picture(screen_picture);
                // Reset any inline zoom minimum size so the pop-out window remains freely resizable
                screen_picture.set_size_request(-1, -1);
                screen_picture.clone()
            };
            let (pop_w, pop_h) =
                crate::desktop_env::clamp_window_size_to_monitor(1024, 640, 640, 400);
            let pop = Window::builder()
                .title(&pop_title)
                .default_width(pop_w)
                .default_height(pop_h)
                .child(&pop_pic)
                .build();
            let use_dark = stage_container
                .root()
                .and_then(|r| r.downcast::<Window>().ok())
                .is_none_or(|w| w.has_css_class("conflux-dark"));
            crate::theme::apply_window_appearance(&pop, use_dark);
            let media_w = Rc::downgrade(media);
            let stage_w = stage_container.downgrade();
            let screen_w = screen_picture.downgrade();
            let pip_w = local_preview_frame.downgrade();
            let layout_w = layout_btn.downgrade();
            let check_w = popout_check.downgrade();
            pop.connect_close_request(move |w| {
                w.set_child(None::<&gtk4::Widget>);
                if let Some(media_c) = media_w.upgrade() {
                    {
                        let mut m = media_c.borrow_mut();
                        m.popout_window = None;
                        m.screen_popped_out = false;
                    }
                    if let Some(check_c) = check_w.upgrade() {
                        check_c.set_active(false);
                    }
                    if let (Some(stage_c), Some(screen_p), Some(pip_c), Some(layout_b)) = (
                        stage_w.upgrade(),
                        screen_w.upgrade(),
                        pip_w.upgrade(),
                        layout_w.upgrade(),
                    ) {
                        rebuild_stage(&stage_c, &screen_p, &pip_c, &media_c, &layout_b);
                    }
                }
                glib::Propagation::Proceed
            });
            pop.present();
            media.borrow_mut().popout_window = Some(pop);
        }
    }

    rebuild_stage(
        stage_container,
        screen_picture,
        local_preview_frame,
        media,
        layout_btn,
    );
}

/// Builds the top-left overlay badge cluster showing raised hand (`✋`) and/or active reaction
/// emoji side-by-side on a video or avatar tile.
pub(crate) fn make_status_badges(
    hand_raised: bool,
    reaction_emoji: Option<&str>,
    large: bool,
) -> Option<GtkBox> {
    let reaction = reaction_emoji.map(str::trim).filter(|s| !s.is_empty());
    if !hand_raised && reaction.is_none() {
        return None;
    }
    let margin = if large { 10 } else { 6 };
    let row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(if large { 6 } else { 4 })
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .margin_start(margin)
        .margin_top(margin)
        .build();
    if hand_raised {
        let classes: &[&str] = if large {
            &["hand-badge", "hand-badge-large"]
        } else {
            &["hand-badge"]
        };
        row.append(&Label::builder().label("✋").css_classes(classes).build());
    }
    if let Some(emoji) = reaction {
        let classes: &[&str] = if large {
            &["reaction-badge", "reaction-badge-large"]
        } else {
            &["reaction-badge"]
        };
        row.append(&Label::builder().label(emoji).css_classes(classes).build());
    }
    Some(row)
}

/// Compact pill chip for audio-only (camera-off) participants so they stay visible
/// without stealing space from active video feeds.
pub(super) fn make_compact_audio_chip(
    name: &str,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction_emoji: Option<&str>,
) -> GtkBox {
    let chip = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .valign(gtk4::Align::Center)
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
        .max_width_chars(22)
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

pub(super) fn make_avatar_tile(
    name: &str,
    is_speaking: bool,
    is_muted: bool,
    hand_raised: bool,
    reaction_emoji: Option<&str>,
) -> Overlay {
    let center = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .vexpand(true)
        .build();
    let badge = Label::builder()
        .label(initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["avatar-circle", avatar_color_class(name)])
        .build();
    center.append(&badge);

    let pill = crate::stage::tile::make_name_pill(name, is_muted && !is_speaking, 6, Some(24));

    let card = Overlay::builder()
        .hexpand(true)
        .vexpand(true)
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
    if let Some(badges) = make_status_badges(hand_raised, reaction_emoji, true) {
        card.add_overlay(&badges);
        card.set_measure_overlay(&badges, false);
    }
    card
}

pub(super) fn make_screen_card(
    screen_picture: &Picture,
    label: &str,
    stage_container: &GtkBox,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) -> Overlay {
    let zoom = media.borrow().screen_zoom;
    let pill = Label::builder()
        .label(label)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(6)
        .margin_bottom(6)
        .css_classes(["name-pill"])
        .build();

    let zoom_bar = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(2)
        .halign(gtk4::Align::End)
        .valign(gtk4::Align::End)
        .margin_end(10)
        .margin_bottom(10)
        .visible(zoom > 1.05)
        .css_classes(["zoom-pill"])
        .build();
    let zoom_out_btn = Button::builder()
        .label("−")
        .tooltip_text("Zoom out")
        .focus_on_click(false)
        .css_classes(["zoom-btn"])
        .build();
    zoom_out_btn.update_property(&[gtk4::accessible::Property::Label("Zoom out")]);
    let zoom_lbl_text = if (zoom - 1.0).abs() < 0.05 {
        tr("stage.zoom_fit")
    } else {
        format!("{}%", (zoom * 100.0).round() as i32)
    };
    let zoom_reset_btn = Button::builder()
        .label(&zoom_lbl_text)
        .tooltip_text("Reset zoom to Fit")
        .focus_on_click(false)
        .css_classes(["zoom-btn"])
        .build();
    let zoom_in_btn = Button::builder()
        .label("+")
        .tooltip_text("Zoom in")
        .focus_on_click(false)
        .css_classes(["zoom-btn"])
        .build();
    zoom_in_btn.update_property(&[gtk4::accessible::Property::Label("Zoom in")]);
    zoom_bar.append(&zoom_out_btn);
    zoom_bar.append(&zoom_reset_btn);
    zoom_bar.append(&zoom_in_btn);

    let wire_zoom = |btn: &Button, delta: Option<f64>| {
        let media_w = Rc::downgrade(media);
        let stage_w = stage_container.downgrade();
        let screen_w = screen_picture.downgrade();
        let pip_w = local_preview_frame.downgrade();
        let layout_w = layout_btn.downgrade();
        btn.connect_clicked(move |_| {
            let (Some(media), Some(stage_c), Some(screen_p), Some(pip_c), Some(layout_b)) = (
                media_w.upgrade(),
                stage_w.upgrade(),
                screen_w.upgrade(),
                pip_w.upgrade(),
                layout_w.upgrade(),
            ) else {
                return;
            };
            {
                let mut m = media.borrow_mut();
                m.screen_zoom = match delta {
                    Some(d) => (m.screen_zoom + d).clamp(1.0, 3.0),
                    None => 1.0,
                };
            }
            rebuild_stage(&stage_c, &screen_p, &pip_c, &media, &layout_b);
        });
    };
    wire_zoom(&zoom_out_btn, Some(-0.5));
    wire_zoom(&zoom_reset_btn, None);
    wire_zoom(&zoom_in_btn, Some(0.5));

    let card = Overlay::builder()
        .hexpand(true)
        .vexpand(true)
        .overflow(Overflow::Hidden)
        .css_classes(["video-tile"])
        .build();
    if zoom > 1.05 {
        let (content_w, content_h) = media
            .borrow()
            .stage_content_resolution
            .unwrap_or((1280, 720));
        // Scale relative to the larger of the live stage viewport and native slide/screen size so
        // 125%–150%+ always enlarges visibly even on maximized 1080p/1440p/4K displays.
        let stage_w = stage_container.width().max(0) as u32;
        let stage_h = stage_container.height().max(0) as u32;
        let base_w = content_w.max(stage_w);
        let base_h = content_h.max(stage_h);
        screen_picture.set_width_request(((base_w as f64) * zoom).round() as i32);
        screen_picture.set_height_request(((base_h as f64) * zoom).round() as i32);
        let scroller = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(screen_picture)
            .build();
        card.set_child(Some(&scroller));
    } else {
        screen_picture.set_width_request(-1);
        screen_picture.set_height_request(-1);
        card.set_child(Some(screen_picture));
    }
    card.add_overlay(&pill);
    card.set_measure_overlay(&pill, false);
    card.add_overlay(&zoom_bar);
    card.set_measure_overlay(&zoom_bar, false);

    // Reveal zoom controls on pointer hover even at 100% Fit (and keep visible while zoomed).
    {
        let motion = gtk4::EventControllerMotion::new();
        let zb_enter = zoom_bar.clone();
        motion.connect_enter(move |_, _, _| {
            zb_enter.set_visible(true);
        });
        let zb_leave = zoom_bar.clone();
        let media_l = Rc::downgrade(media);
        motion.connect_leave(move |_| {
            let zoomed = media_l
                .upgrade()
                .is_some_and(|m| m.borrow().screen_zoom > 1.05);
            if !zoomed {
                zb_leave.set_visible(false);
            }
        });
        card.add_controller(motion);
    }

    // Ctrl + Scroll wheel zooming on the shared screen / whiteboard card:
    // resizes in-place when staying on the same side of the 105% ScrolledWindow threshold
    // so smooth-scrolling trackpads never tear down all live 30fps video tiles per tick.
    {
        let scroll_ctrl = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        scroll_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let media_w = Rc::downgrade(media);
        let stage_w = stage_container.downgrade();
        let screen_w = screen_picture.downgrade();
        let pip_w = local_preview_frame.downgrade();
        let layout_w = layout_btn.downgrade();
        let reset_w = zoom_reset_btn.downgrade();
        let bar_w = zoom_bar.downgrade();
        scroll_ctrl.connect_scroll(move |ctrl, _dx, dy| {
            if !ctrl
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
            {
                return glib::Propagation::Proceed;
            }
            let (
                Some(media_s),
                Some(stage_s),
                Some(screen_s),
                Some(pip_s),
                Some(layout_s),
                Some(reset_s),
                Some(bar_s),
            ) = (
                media_w.upgrade(),
                stage_w.upgrade(),
                screen_w.upgrade(),
                pip_w.upgrade(),
                layout_w.upgrade(),
                reset_w.upgrade(),
                bar_w.upgrade(),
            )
            else {
                return glib::Propagation::Proceed;
            };
            let step = if dy < 0.0 { 0.25 } else { -0.25 };
            let (changed, prev_zoom, next_zoom, res) = {
                let mut m = media_s.borrow_mut();
                let prev = m.screen_zoom;
                let next = (prev + step).clamp(1.0, 3.0);
                let diff = (next - prev).abs() > 0.01;
                m.screen_zoom = next;
                (
                    diff,
                    prev,
                    next,
                    m.stage_content_resolution.unwrap_or((1280, 720)),
                )
            };
            if changed {
                let crossed_threshold = (prev_zoom > 1.05) != (next_zoom > 1.05);
                if crossed_threshold {
                    rebuild_stage(&stage_s, &screen_s, &pip_s, &media_s, &layout_s);
                } else {
                    if next_zoom > 1.05 {
                        let base_w = res.0.max(stage_s.width().max(0) as u32);
                        let base_h = res.1.max(stage_s.height().max(0) as u32);
                        screen_s.set_width_request((base_w as f64 * next_zoom).round() as i32);
                        screen_s.set_height_request((base_h as f64 * next_zoom).round() as i32);
                    }
                    reset_s.set_label(&format!("{}%", (next_zoom * 100.0).round() as i32));
                    bar_s.set_visible(next_zoom > 1.05);
                }
            }
            glib::Propagation::Stop
        });
        card.add_controller(scroll_ctrl);
    }

    // Trackpad pinch-to-zoom gesture on the shared screen / whiteboard card:
    // resizes in-place during the gesture so continuous pinch is never aborted by rebuild_stage,
    // and only rebuilds the ScrolledWindow container on gesture end when crossing the 100% Fit threshold.
    {
        let pinch = GestureZoom::new();
        let base_zoom = Rc::new(RefCell::new(zoom));
        let base_zoom_b = Rc::clone(&base_zoom);
        let media_bw = Rc::downgrade(media);
        pinch.connect_begin(move |_, _| {
            if let Some(media_b) = media_bw.upgrade() {
                *base_zoom_b.borrow_mut() = media_b.borrow().screen_zoom;
            }
        });
        let base_zoom_s = Rc::clone(&base_zoom);
        let media_zw = Rc::downgrade(media);
        let screen_zw = screen_picture.downgrade();
        let zoom_bar_zw = zoom_bar.downgrade();
        let zoom_reset_zw = zoom_reset_btn.downgrade();
        pinch.connect_scale_changed(move |_, scale| {
            let (Some(media_z), Some(screen_z), Some(zoom_bar_z), Some(zoom_reset_z)) = (
                media_zw.upgrade(),
                screen_zw.upgrade(),
                zoom_bar_zw.upgrade(),
                zoom_reset_zw.upgrade(),
            ) else {
                return;
            };
            let target = ((*base_zoom_s.borrow()) * scale).clamp(1.0, 3.0);
            let (base_w, base_h) = {
                let mut m = media_z.borrow_mut();
                m.screen_zoom = target;
                m.stage_content_resolution.unwrap_or((1280, 720))
            };
            if target > 1.05 {
                // Only mutate Picture size_request in-place when already wrapped in a ScrolledWindow;
                // mutating an unwrapped Picture would force the top-level GTK window to grow off-screen.
                if *base_zoom_s.borrow() > 1.05 {
                    let vp_w = screen_z
                        .parent()
                        .map(|p| p.width().max(0) as u32)
                        .unwrap_or(0);
                    let vp_h = screen_z
                        .parent()
                        .map(|p| p.height().max(0) as u32)
                        .unwrap_or(0);
                    let eff_w = base_w.max(vp_w);
                    let eff_h = base_h.max(vp_h);
                    screen_z.set_width_request(((eff_w as f64) * target).round() as i32);
                    screen_z.set_height_request(((eff_h as f64) * target).round() as i32);
                }
                zoom_reset_z.set_label(&format!("{}%", (target * 100.0).round() as i32));
                zoom_bar_z.set_visible(true);
            } else {
                screen_z.set_size_request(-1, -1);
                zoom_reset_z.set_label(&tr("stage.zoom_fit"));
                zoom_bar_z.set_visible(false);
            }
        });
        let media_ew = Rc::downgrade(media);
        let stage_ew = stage_container.downgrade();
        let screen_ew = screen_picture.downgrade();
        let pip_ew = local_preview_frame.downgrade();
        let layout_ew = layout_btn.downgrade();
        pinch.connect_end(move |_, _| {
            let (Some(media_e), Some(stage_e), Some(screen_e), Some(pip_e), Some(layout_e)) = (
                media_ew.upgrade(),
                stage_ew.upgrade(),
                screen_ew.upgrade(),
                pip_ew.upgrade(),
                layout_ew.upgrade(),
            ) else {
                return;
            };
            let start_zoom = *base_zoom.borrow();
            let final_zoom = media_e.borrow().screen_zoom;
            if (start_zoom > 1.05) != (final_zoom > 1.05) {
                rebuild_stage(&stage_e, &screen_e, &pip_e, &media_e, &layout_e);
            }
        });
        card.add_controller(pinch);
    }

    card
}

pub(crate) fn position_self_pip(
    pip: &Overlay,
    mode: LayoutMode,
    has_strip: bool,
    horizontal_strip_h: i32,
    vertical_strip_w: i32,
    corner_override: Option<crate::state::PipCorner>,
    stage_is_whiteboard: bool,
) {
    use crate::state::PipCorner;
    let corner = corner_override.unwrap_or(match mode {
        LayoutMode::SideBySide if has_strip => PipCorner::BottomLeft,
        _ => PipCorner::BottomRight,
    });
    let top_base = if has_strip && mode == LayoutMode::TopStrip {
        horizontal_strip_h.max(56) + 24
    } else {
        14
    };
    // Clear top-right `fullscreen_overlay_btn` and top-left `whiteboard_draw_bar` so PiP hover
    // buttons (Enlarge / Hide) are never buried beneath stage overlay controls.
    let top_clear = match corner {
        PipCorner::TopRight => top_base.max(58),
        PipCorner::TopLeft if stage_is_whiteboard => {
            if has_strip && mode == LayoutMode::TopStrip {
                top_base + 48
            } else {
                top_base.max(58)
            }
        }
        _ => top_base,
    };
    let bottom_clear = if has_strip && mode == LayoutMode::Speaker {
        horizontal_strip_h.max(56) + 24
    } else {
        14
    };
    let left_clear = if has_strip && mode == LayoutMode::StripLeft {
        vertical_strip_w.max(160) + 20
    } else {
        16
    };
    let right_clear = if has_strip && mode == LayoutMode::SideBySide {
        vertical_strip_w.max(160) + 20
    } else {
        16
    };
    match corner {
        PipCorner::TopLeft => {
            pip.set_halign(gtk4::Align::Start);
            pip.set_valign(gtk4::Align::Start);
            pip.set_margin_start(left_clear);
            pip.set_margin_end(0);
            pip.set_margin_top(top_clear);
            pip.set_margin_bottom(0);
        }
        PipCorner::TopRight => {
            pip.set_halign(gtk4::Align::End);
            pip.set_valign(gtk4::Align::Start);
            pip.set_margin_start(0);
            pip.set_margin_end(right_clear);
            pip.set_margin_top(top_clear);
            pip.set_margin_bottom(0);
        }
        PipCorner::BottomLeft => {
            pip.set_halign(gtk4::Align::Start);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(left_clear);
            pip.set_margin_end(0);
            pip.set_margin_top(0);
            pip.set_margin_bottom(bottom_clear);
        }
        PipCorner::BottomRight => {
            pip.set_halign(gtk4::Align::End);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(0);
            pip.set_margin_end(right_clear);
            pip.set_margin_top(0);
            pip.set_margin_bottom(bottom_clear);
        }
    }
}

/// Wires mouse/touch dragging on `local_preview_clamp` so the user can drag the Self-View PiP
/// smoothly across the stage and snap it to any of the 4 corners (persisted in `settings.json`).
///
/// Pointer motion is projected into fixed `stage_container` coordinates on every event so mutating
/// `local_preview_frame`'s margins never creates a GTK4 local-coordinate feedback loop.
pub(crate) fn wire_self_pip_drag(
    local_preview_clamp: &ScrolledWindow,
    local_preview_frame: &Overlay,
    stage_container: &GtkBox,
    media: &Rc<RefCell<MediaState>>,
) {
    #[derive(Clone, Copy)]
    struct PipDragStart {
        ha: gtk4::Align,
        va: gtk4::Align,
        ms: i32,
        me: i32,
        mt: i32,
        mb: i32,
        local_x: f32,
        local_y: f32,
        stage_x: f32,
        stage_y: f32,
        max_dx: f32,
        max_dy: f32,
    }
    let drag = gtk4::GestureDrag::new();
    let start_state = Rc::new(std::cell::Cell::new(PipDragStart {
        ha: gtk4::Align::End,
        va: gtk4::Align::End,
        ms: 0,
        me: 16,
        mt: 0,
        mb: 14,
        local_x: 0.0,
        local_y: 0.0,
        stage_x: 0.0,
        stage_y: 0.0,
        max_dx: 0.0,
        max_dy: 0.0,
    }));
    let pip_b = local_preview_frame.downgrade();
    let clamp_b = local_preview_clamp.downgrade();
    let stage_b = stage_container.downgrade();
    let media_b = Rc::downgrade(media);
    let st_b = Rc::clone(&start_state);
    drag.connect_drag_begin(move |_, x, y| {
        let (Some(pip), Some(clamp), Some(stage)) =
            (pip_b.upgrade(), clamp_b.upgrade(), stage_b.upgrade())
        else {
            return;
        };
        let stage_pt = clamp
            .compute_point(&stage, &gtk4::graphene::Point::new(x as f32, y as f32))
            .unwrap_or_else(|| gtk4::graphene::Point::new(x as f32, y as f32));
        st_b.set(PipDragStart {
            ha: pip.halign(),
            va: pip.valign(),
            ms: pip.margin_start(),
            me: pip.margin_end(),
            mt: pip.margin_top(),
            mb: pip.margin_bottom(),
            local_x: x as f32,
            local_y: y as f32,
            stage_x: stage_pt.x(),
            stage_y: stage_pt.y(),
            max_dx: 0.0,
            max_dy: 0.0,
        });
        if let Some(m_rc) = media_b.upgrade() {
            m_rc.borrow_mut().pip_drag_active = true;
        }
        clamp.set_cursor_from_name(Some("grabbing"));
    });
    let pip_u = local_preview_frame.downgrade();
    let clamp_u = local_preview_clamp.downgrade();
    let stage_u = stage_container.downgrade();
    let st_u = Rc::clone(&start_state);
    drag.connect_drag_update(move |_, dx, dy| {
        let (Some(pip), Some(clamp), Some(stage)) =
            (pip_u.upgrade(), clamp_u.upgrade(), stage_u.upgrade())
        else {
            return;
        };
        let mut st = st_u.get();
        let cur_pt = clamp
            .compute_point(
                &stage,
                &gtk4::graphene::Point::new(st.local_x + dx as f32, st.local_y + dy as f32),
            )
            .unwrap_or_else(|| {
                gtk4::graphene::Point::new(st.stage_x + dx as f32, st.stage_y + dy as f32)
            });
        let sdx = cur_pt.x() - st.stage_x;
        let sdy = cur_pt.y() - st.stage_y;
        st.max_dx = st.max_dx.max(sdx.abs());
        st.max_dy = st.max_dy.max(sdy.abs());
        st_u.set(st);
        let max_h_margin = (stage.width() - pip.width()).max(0);
        let max_v_margin = (stage.height() - pip.height()).max(0);
        let (idx, idy) = (sdx.round() as i32, sdy.round() as i32);
        if st.ha == gtk4::Align::Start {
            pip.set_margin_start((st.ms + idx).clamp(0, max_h_margin));
        } else {
            pip.set_margin_end((st.me - idx).clamp(0, max_h_margin));
        }
        if st.va == gtk4::Align::Start {
            pip.set_margin_top((st.mt + idy).clamp(0, max_v_margin));
        } else {
            pip.set_margin_bottom((st.mb - idy).clamp(0, max_v_margin));
        }
    });
    let pip_c = local_preview_frame.downgrade();
    let clamp_c = local_preview_clamp.downgrade();
    let media_c = Rc::downgrade(media);
    let st_c = Rc::clone(&start_state);
    drag.connect_cancel(move |_, _| {
        if let Some(m_rc) = media_c.upgrade() {
            m_rc.borrow_mut().pip_drag_active = false;
        }
        if let Some(clamp) = clamp_c.upgrade() {
            clamp.set_cursor_from_name(Some("grab"));
        }
        if let Some(pip) = pip_c.upgrade() {
            let st = st_c.get();
            pip.set_halign(st.ha);
            pip.set_valign(st.va);
            pip.set_margin_start(st.ms);
            pip.set_margin_end(st.me);
            pip.set_margin_top(st.mt);
            pip.set_margin_bottom(st.mb);
        }
    });
    let pip_e = local_preview_frame.downgrade();
    let clamp_e = local_preview_clamp.downgrade();
    let stage_e = stage_container.downgrade();
    let media_e = Rc::downgrade(media);
    let st_e = Rc::clone(&start_state);
    drag.connect_drag_end(move |_, _, _| {
        if let Some(clamp) = clamp_e.upgrade() {
            clamp.set_cursor_from_name(Some("grab"));
        }
        let Some(m_rc) = media_e.upgrade() else {
            return;
        };
        m_rc.borrow_mut().pip_drag_active = false;
        let (Some(pip), Some(stage)) = (pip_e.upgrade(), stage_e.upgrade()) else {
            return;
        };
        let st = st_e.get();
        if st.max_dx < 10.0 && st.max_dy < 10.0 {
            pip.set_halign(st.ha);
            pip.set_valign(st.va);
            pip.set_margin_start(st.ms);
            pip.set_margin_end(st.me);
            pip.set_margin_top(st.mt);
            pip.set_margin_bottom(st.mb);
            return;
        }
        let sw = stage.width().max(1) as f32;
        let sh = stage.height().max(1) as f32;
        let center = pip
            .compute_point(
                &stage,
                &gtk4::graphene::Point::new(pip.width() as f32 * 0.5, pip.height() as f32 * 0.5),
            )
            .unwrap_or_else(|| gtk4::graphene::Point::new(sw, sh));
        let corner = match (center.x() < sw * 0.5, center.y() < sh * 0.5) {
            (true, true) => crate::state::PipCorner::TopLeft,
            (false, true) => crate::state::PipCorner::TopRight,
            (true, false) => crate::state::PipCorner::BottomLeft,
            (false, false) => crate::state::PipCorner::BottomRight,
        };
        let (mode, has_strip, h_strip, v_strip, is_wb) = {
            let mut m = m_rc.borrow_mut();
            m.settings.self_pip_corner = Some(corner.as_key().to_string());
            if m.persist_settings {
                m.settings.save();
            }
            let (has_strip, h_strip, v_strip) = m.last_rendered_pip_strip;
            (
                m.layout_mode,
                has_strip,
                h_strip,
                v_strip,
                m.stage_is_whiteboard,
            )
        };
        position_self_pip(&pip, mode, has_strip, h_strip, v_strip, Some(corner), is_wb);
    });
    local_preview_clamp.add_controller(drag);
}
