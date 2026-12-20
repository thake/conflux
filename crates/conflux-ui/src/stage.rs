use crate::i18n::tr;
use crate::state::{LayoutMode, MediaState, RemoteTileData};
use crate::theme::{avatar_color_class, initials_for};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, ContentFit, EventControllerMotion, EventControllerScroll,
    EventControllerScrollFlags, GestureClick, GestureZoom, Grid, Label, MenuButton, Orientation,
    Overflow, Overlay, Paned, Picture, ScrolledWindow, Window,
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
    let (should_popout, existing_win) = {
        let mut m = media.borrow_mut();
        let want = m.screen_popped_out && m.rdp_active;
        let existing = if !want { m.popout_window.take() } else { None };
        (want, existing)
    };

    if let Some(w) = existing_win {
        w.set_child(None::<&gtk4::Widget>);
        w.destroy();
    }

    if should_popout {
        let needs_window = media.borrow().popout_window.is_none();
        if needs_window {
            detach_picture(screen_picture);
            // Reset any inline zoom minimum size so the pop-out window remains freely resizable
            screen_picture.set_size_request(-1, -1);
            let pop = Window::builder()
                .title(tr("stage.shared_screen_title"))
                .default_width(1024)
                .default_height(640)
                .child(screen_picture)
                .build();
            let media_c = Rc::clone(media);
            let stage_c = stage_container.clone();
            let screen_p = screen_picture.clone();
            let pip_c = local_preview_frame.clone();
            let layout_b = layout_btn.clone();
            let check_c = popout_check.clone();
            pop.connect_close_request(move |w| {
                w.set_child(None::<&gtk4::Widget>);
                {
                    let mut m = media_c.borrow_mut();
                    m.popout_window = None;
                    m.screen_popped_out = false;
                }
                check_c.set_active(false);
                rebuild_stage(&stage_c, &screen_p, &pip_c, &media_c, &layout_b);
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

/// Compact pill chip for audio-only (camera-off) participants so they stay visible
/// without stealing space from active video feeds.
fn make_compact_audio_chip(name: &str, is_speaking: bool) -> GtkBox {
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
        .css_classes(["audio-chip-name"])
        .build();
    chip.append(&avatar);
    chip.append(&lbl);
    chip
}

fn make_avatar_tile(name: &str, is_speaking: bool) -> Overlay {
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

    let pill = Label::builder()
        .label(name)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::End)
        .margin_start(6)
        .margin_bottom(6)
        .css_classes(["name-pill"])
        .build();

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
    card
}

fn make_screen_card(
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
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .margin_start(10)
        .margin_top(10)
        .visible(zoom > 1.05)
        .css_classes(["zoom-pill"])
        .build();
    let zoom_out_btn = Button::builder()
        .label("−")
        .tooltip_text("Zoom out")
        .focus_on_click(false)
        .css_classes(["zoom-btn"])
        .build();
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
    zoom_bar.append(&zoom_out_btn);
    zoom_bar.append(&zoom_reset_btn);
    zoom_bar.append(&zoom_in_btn);

    let wire_zoom = |btn: &Button, delta: Option<f64>| {
        let media = Rc::clone(media);
        let stage_c = stage_container.clone();
        let screen_p = screen_picture.clone();
        let pip_c = local_preview_frame.clone();
        let layout_b = layout_btn.clone();
        btn.connect_clicked(move |_| {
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
        let (base_w, base_h) = media.borrow().rdp_resolution.unwrap_or((1280, 720));
        screen_picture.set_width_request(((base_w as f64) * zoom * 0.85) as i32);
        screen_picture.set_height_request(((base_h as f64) * zoom * 0.85) as i32);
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
    card.add_overlay(&zoom_bar);

    // Ctrl + Scroll wheel zooming on the shared screen / whiteboard card:
    // resizes in-place when staying on the same side of the 105% ScrolledWindow threshold
    // so smooth-scrolling trackpads never tear down all live 30fps video tiles per tick.
    {
        let scroll_ctrl = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        scroll_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let media_s = Rc::clone(media);
        let stage_s = stage_container.clone();
        let screen_s = screen_picture.clone();
        let pip_s = local_preview_frame.clone();
        let layout_s = layout_btn.clone();
        let reset_s = zoom_reset_btn.clone();
        let bar_s = zoom_bar.clone();
        scroll_ctrl.connect_scroll(move |ctrl, _dx, dy| {
            if !ctrl
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
            {
                return glib::Propagation::Proceed;
            }
            let step = if dy < 0.0 { 0.25 } else { -0.25 };
            let (changed, prev_zoom, next_zoom, res) = {
                let mut m = media_s.borrow_mut();
                let prev = m.screen_zoom;
                let next = (prev + step).clamp(1.0, 3.0);
                let diff = (next - prev).abs() > 0.01;
                m.screen_zoom = next;
                (diff, prev, next, m.rdp_resolution.unwrap_or((1280, 720)))
            };
            if changed {
                let crossed_threshold = (prev_zoom > 1.05) != (next_zoom > 1.05);
                if crossed_threshold {
                    rebuild_stage(&stage_s, &screen_s, &pip_s, &media_s, &layout_s);
                } else {
                    if next_zoom > 1.05 {
                        screen_s
                            .set_width_request((res.0 as f64 * next_zoom * 0.85).round() as i32);
                        screen_s
                            .set_height_request((res.1 as f64 * next_zoom * 0.85).round() as i32);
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
        let media_b = Rc::clone(media);
        pinch.connect_begin(move |_, _| {
            *base_zoom_b.borrow_mut() = media_b.borrow().screen_zoom;
        });
        let base_zoom_s = Rc::clone(&base_zoom);
        let media_z = Rc::clone(media);
        let screen_z = screen_picture.clone();
        let zoom_bar_z = zoom_bar.clone();
        let zoom_reset_z = zoom_reset_btn.clone();
        pinch.connect_scale_changed(move |_, scale| {
            let target = ((*base_zoom_s.borrow()) * scale).clamp(1.0, 3.0);
            let (base_w, base_h) = {
                let mut m = media_z.borrow_mut();
                m.screen_zoom = target;
                m.rdp_resolution.unwrap_or((1280, 720))
            };
            if target > 1.05 {
                screen_z.set_width_request(((base_w as f64) * target * 0.85) as i32);
                screen_z.set_height_request(((base_h as f64) * target * 0.85) as i32);
                zoom_reset_z.set_label(&format!("{}%", (target * 100.0).round() as i32));
                zoom_bar_z.set_visible(true);
            } else {
                screen_z.set_size_request(-1, -1);
                zoom_reset_z.set_label("Fit");
                zoom_bar_z.set_visible(false);
            }
        });
        let media_e = Rc::clone(media);
        let stage_e = stage_container.clone();
        let screen_e = screen_picture.clone();
        let pip_e = local_preview_frame.clone();
        let layout_e = layout_btn.clone();
        pinch.connect_end(move |_, _| {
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

fn position_self_pip(pip: &Overlay, mode: LayoutMode, has_strip: bool) {
    match mode {
        LayoutMode::Speaker if has_strip => {
            pip.set_halign(gtk4::Align::End);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(0);
            pip.set_margin_end(16);
            pip.set_margin_bottom(216);
        }
        LayoutMode::SideBySide if has_strip => {
            // Place PiP at bottom-left above the floating dock so it never obscures the dock or right strip
            pip.set_halign(gtk4::Align::Start);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(16);
            pip.set_margin_end(0);
            pip.set_margin_bottom(72);
        }
        _ => {
            // Sit cleanly above the bottom-center floating dock
            pip.set_halign(gtk4::Align::End);
            pip.set_valign(gtk4::Align::End);
            pip.set_margin_start(0);
            pip.set_margin_end(16);
            pip.set_margin_bottom(72);
        }
    }
}

/// Rebuilds the meeting stage container for the active [`LayoutMode`]
/// (`Gallery`, `Speaker`, `TopStrip`, `SideBySide`, or `Focus`), supporting
/// balanced multi-column Grid layout, multi-pin spotlight (up to 4 participants),
/// colored audio-only avatar cards, resizable Side-by-Side split, hover pin badge,
/// smart non-occluding self-view PiP positioning, and dual-monitor pop-out screen sharing.
pub(crate) fn rebuild_stage(
    stage_container: &GtkBox,
    screen_picture: &Picture,
    local_preview_frame: &Overlay,
    media: &Rc<RefCell<MediaState>>,
    layout_btn: &MenuButton,
) {
    let (mode, pinned, rdp_inline, tiles, audio_only_names, active_speaker) = {
        let m = media.borrow();
        let rdp_inline = m.rdp_active
            && m.popout_window.is_none()
            && !(m.stage_is_whiteboard && m.hide_whiteboard);
        let audio_only: Vec<String> = if m.hide_non_video {
            Vec::new()
        } else {
            m.roster_participants
                .iter()
                .filter(|(_, name)| {
                    !m.remote_tiles
                        .iter()
                        .any(|t| t.label.eq_ignore_ascii_case(name))
                })
                .map(|(_, name)| name.clone())
                .collect()
        };
        (
            m.layout_mode,
            m.pinned_ssrcs.clone(),
            rdp_inline,
            m.remote_tiles.clone(),
            audio_only,
            m.active_speaker_name.clone(),
        )
    };
    let is_speaking_name = |name: &str| -> bool {
        active_speaker
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    };

    // Only detach screen_picture if it is not currently hosted in the pop-out window
    if rdp_inline || media.borrow().popout_window.is_none() {
        detach_picture(screen_picture);
    }
    while let Some(child) = stage_container.first_child() {
        stage_container.remove(&child);
    }

    layout_btn.set_label(&mode.label());

    let make_tile =
        |t: &RemoteTileData, is_pinned: bool, strip_size: Option<(i32, i32)>| -> Overlay {
            let is_speaking = is_speaking_name(&t.label);
            let pic = Picture::builder()
                .paintable(&t.paintable)
                .hexpand(true)
                .vexpand(true)
                .can_shrink(true)
                .content_fit(ContentFit::Contain)
                .build();
            let pill_margin = if strip_size.is_some() { 4 } else { 6 };
            let pill = Label::builder()
                .label(&t.label)
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::End)
                .margin_start(pill_margin)
                .margin_bottom(pill_margin)
                .css_classes(["name-pill"])
                .build();
            let pin_badge = Label::builder()
                .label(if is_pinned { "Pinned" } else { "Pin" })
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::Start)
                .margin_end(10)
                .margin_top(10)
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
            card.add_overlay(&pin_badge);

            // Reveal subtle "Pin" badge on pointer hover
            if !is_pinned {
                let motion = EventControllerMotion::new();
                let badge_enter = pin_badge.clone();
                motion.connect_enter(move |_, _, _| badge_enter.set_visible(true));
                let badge_leave = pin_badge.clone();
                motion.connect_leave(move |_| badge_leave.set_visible(false));
                card.add_controller(motion);
            }

            // Click any participant tile to toggle multi-pin (up to 4 pinned spotlight tiles)
            let click = GestureClick::new();
            let ssrc = t.ssrc;
            let media = Rc::clone(media);
            let stage_c = stage_container.clone();
            let screen_p = screen_picture.clone();
            let pip_c = local_preview_frame.clone();
            let layout_b = layout_btn.clone();
            click.connect_released(move |_, _, _, _| {
                {
                    let mut m = media.borrow_mut();
                    if let Some(pos) = m.pinned_ssrcs.iter().position(|&s| s == ssrc) {
                        m.pinned_ssrcs.remove(pos);
                    } else {
                        if m.pinned_ssrcs.len() >= 4 {
                            m.pinned_ssrcs.remove(0);
                        }
                        m.pinned_ssrcs.push(ssrc);
                        if m.layout_mode == LayoutMode::Gallery {
                            m.layout_mode = LayoutMode::Speaker;
                        }
                    }
                }
                rebuild_stage(&stage_c, &screen_p, &pip_c, &media, &layout_b);
            });
            card.add_controller(click);
            card
        };

    let empty_placeholder = || {
        Label::builder()
            .label("Waiting for participant video...")
            .hexpand(true)
            .vexpand(true)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes(["stage-placeholder"])
            .build()
    };

    // Build main stage widget (either Shared Screen, 1-4 Multi-Pinned tiles, or first active tile)
    // and return the remaining tiles for the filmstrip.
    let build_spotlight =
        |tiles: &[RemoteTileData]| -> Option<(gtk4::Widget, Vec<RemoteTileData>)> {
            let pinned_tiles: Vec<RemoteTileData> = pinned
                .iter()
                .filter_map(|&ssrc| tiles.iter().find(|t| t.ssrc == ssrc).cloned())
                .collect();

            if rdp_inline && pinned_tiles.is_empty() {
                let stage_label = if media.borrow().stage_is_whiteboard {
                    "Whiteboard"
                } else {
                    "Shared Screen"
                };
                return Some((
                    make_screen_card(
                        screen_picture,
                        stage_label,
                        stage_container,
                        local_preview_frame,
                        media,
                        layout_btn,
                    )
                    .upcast(),
                    tiles.to_vec(),
                ));
            }

            if !pinned_tiles.is_empty() {
                let strip: Vec<RemoteTileData> = tiles
                    .iter()
                    .filter(|t| !pinned.contains(&t.ssrc))
                    .cloned()
                    .collect();
                if pinned_tiles.len() == 1 {
                    let main = &pinned_tiles[0];
                    return Some((make_tile(main, true, None).upcast(), strip));
                }
                let multi_box = GtkBox::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(10)
                    .homogeneous(true)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                for pt in &pinned_tiles {
                    multi_box.append(&make_tile(pt, true, None));
                }
                return Some((multi_box.upcast(), strip));
            }

            if let Some(first) = tiles.first() {
                let strip: Vec<RemoteTileData> = tiles[1..].to_vec();
                return Some((make_tile(first, false, None).upcast(), strip));
            }
            None
        };

    let build_horizontal_strip =
        |strip_tiles: &[RemoteTileData], avatars: &[String]| -> Option<ScrolledWindow> {
            if strip_tiles.is_empty() && avatars.is_empty() {
                return None;
            }
            const MAX_STRIP_AVATARS: usize = 6;
            let has_video_tiles = !strip_tiles.is_empty();
            let strip = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .valign(gtk4::Align::Center)
                .height_request(if has_video_tiles { 118 } else { 44 })
                .build();
            for t in strip_tiles {
                strip.append(&make_tile(t, pinned.contains(&t.ssrc), Some((196, 114))));
            }
            if has_video_tiles && !avatars.is_empty() {
                // Pack audio-only chips 2-per-column vertically so they fit inside the video
                // thumbnail height with zero wasted vertical space and half the width.
                let mut chip_widgets: Vec<gtk4::Widget> = avatars
                    .iter()
                    .take(MAX_STRIP_AVATARS)
                    .map(|name| make_compact_audio_chip(name, is_speaking_name(name)).upcast())
                    .collect();
                if avatars.len() > MAX_STRIP_AVATARS {
                    let extra = avatars.len() - MAX_STRIP_AVATARS;
                    chip_widgets.push(
                        Label::builder()
                            .label(format!("+{extra} others"))
                            .css_classes(["audio-chip", "audio-chip-name"])
                            .build()
                            .upcast(),
                    );
                }
                for pair in chip_widgets.chunks(2) {
                    let col = GtkBox::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(6)
                        .valign(gtk4::Align::Center)
                        .build();
                    for w in pair {
                        col.append(w);
                    }
                    strip.append(&col);
                }
            } else {
                for name in avatars.iter().take(MAX_STRIP_AVATARS) {
                    let chip = make_compact_audio_chip(name, is_speaking_name(name));
                    chip.set_hexpand(false);
                    chip.set_vexpand(false);
                    strip.append(&chip);
                }
                if avatars.len() > MAX_STRIP_AVATARS {
                    let extra = avatars.len() - MAX_STRIP_AVATARS;
                    strip.append(
                        &Label::builder()
                            .label(format!("+{extra} others"))
                            .css_classes(["audio-chip", "audio-chip-name"])
                            .build(),
                    );
                }
            }
            Some(
                ScrolledWindow::builder()
                    .hexpand(true)
                    .vexpand(false)
                    .hscrollbar_policy(gtk4::PolicyType::Automatic)
                    .vscrollbar_policy(gtk4::PolicyType::Never)
                    .height_request(if has_video_tiles { 124 } else { 48 })
                    .child(&strip)
                    .build(),
            )
        };

    let has_anything = rdp_inline || !tiles.is_empty() || !audio_only_names.is_empty();

    match mode {
        LayoutMode::Gallery => {
            position_self_pip(local_preview_frame, mode, false);
            if !has_anything {
                stage_container.append(&empty_placeholder());
                return;
            }
            let mut video_items: Vec<gtk4::Widget> = Vec::new();
            if rdp_inline {
                let stage_label = if media.borrow().stage_is_whiteboard {
                    "Whiteboard"
                } else {
                    "Shared Screen"
                };
                video_items.push(
                    make_screen_card(
                        screen_picture,
                        stage_label,
                        stage_container,
                        local_preview_frame,
                        media,
                        layout_btn,
                    )
                    .upcast(),
                );
            }
            for t in &tiles {
                video_items.push(make_tile(t, pinned.contains(&t.ssrc), None).upcast());
            }

            // If nobody has video on, render full avatar tiles; otherwise give video tiles
            // the entire primary grid and place camera-off attendees in a compact bottom chip row.
            if video_items.is_empty() {
                let items: Vec<gtk4::Widget> = audio_only_names
                    .iter()
                    .map(|name| make_avatar_tile(name, is_speaking_name(name)).upcast())
                    .collect();
                let cols: i32 = match items.len() {
                    0 | 1 => 1,
                    2..=4 => 2,
                    _ => 3,
                };
                let grid = Grid::builder()
                    .row_homogeneous(true)
                    .column_homogeneous(true)
                    .row_spacing(6)
                    .column_spacing(6)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                for (idx, widget) in items.into_iter().enumerate() {
                    grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
                }
                stage_container.append(&grid);
            } else {
                let vbox = GtkBox::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(6)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                let cols: i32 = match video_items.len() {
                    0 | 1 => 1,
                    2..=4 => 2,
                    _ => 3,
                };
                let grid = Grid::builder()
                    .row_homogeneous(true)
                    .column_homogeneous(true)
                    .row_spacing(6)
                    .column_spacing(6)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                for (idx, widget) in video_items.into_iter().enumerate() {
                    grid.attach(&widget, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
                }
                vbox.append(&grid);

                if !audio_only_names.is_empty() {
                    const MAX_VISIBLE_CHIPS: usize = 5;
                    let chip_row = GtkBox::builder()
                        .orientation(Orientation::Horizontal)
                        .spacing(8)
                        .halign(gtk4::Align::Start)
                        .margin_bottom(52)
                        .build();
                    for name in audio_only_names.iter().take(MAX_VISIBLE_CHIPS) {
                        chip_row.append(&make_compact_audio_chip(name, is_speaking_name(name)));
                    }
                    if audio_only_names.len() > MAX_VISIBLE_CHIPS {
                        let extra = audio_only_names.len() - MAX_VISIBLE_CHIPS;
                        let overflow = Label::builder()
                            .label(format!("+{extra} others"))
                            .css_classes(["audio-chip", "audio-chip-name"])
                            .build();
                        chip_row.append(&overflow);
                    }
                    let chip_scroll = ScrolledWindow::builder()
                        .hexpand(true)
                        .vexpand(false)
                        .hscrollbar_policy(gtk4::PolicyType::Automatic)
                        .vscrollbar_policy(gtk4::PolicyType::Never)
                        .child(&chip_row)
                        .build();
                    vbox.append(&chip_scroll);
                }
                stage_container.append(&vbox);
            }
        }
        LayoutMode::Speaker => {
            if !has_anything {
                position_self_pip(local_preview_frame, mode, false);
                stage_container.append(&empty_placeholder());
                return;
            }
            let vbox = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(6)
                .margin_end(6)
                .hexpand(true)
                .vexpand(true)
                .build();
            let mut has_strip = false;
            if let Some((main_widget, strip_tiles)) = build_spotlight(&tiles) {
                vbox.append(&main_widget);
                if let Some(strip) = build_horizontal_strip(&strip_tiles, &audio_only_names) {
                    has_strip = true;
                    vbox.append(&strip);
                }
            } else if let Some(first_name) = audio_only_names.first() {
                vbox.append(&make_avatar_tile(first_name, is_speaking_name(first_name)));
                if let Some(strip) = build_horizontal_strip(&[], &audio_only_names[1..]) {
                    has_strip = true;
                    vbox.append(&strip);
                }
            }
            if has_strip {
                // Keep the bottom participant strip cleanly above the bottom-center floating dock
                vbox.set_margin_bottom(72);
            }
            position_self_pip(local_preview_frame, mode, has_strip);
            stage_container.append(&vbox);
        }
        LayoutMode::TopStrip => {
            position_self_pip(local_preview_frame, mode, false);
            if !has_anything {
                stage_container.append(&empty_placeholder());
                return;
            }
            let vbox = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(6)
                .margin_end(6)
                .hexpand(true)
                .vexpand(true)
                .build();
            if let Some((main_widget, strip_tiles)) = build_spotlight(&tiles) {
                if let Some(strip) = build_horizontal_strip(&strip_tiles, &audio_only_names) {
                    vbox.append(&strip);
                }
                vbox.append(&main_widget);
            } else if let Some(first_name) = audio_only_names.first() {
                if let Some(strip) = build_horizontal_strip(&[], &audio_only_names[1..]) {
                    vbox.append(&strip);
                }
                vbox.append(&make_avatar_tile(first_name, is_speaking_name(first_name)));
            }
            stage_container.append(&vbox);
        }
        LayoutMode::SideBySide => {
            if !has_anything {
                position_self_pip(local_preview_frame, mode, false);
                stage_container.append(&empty_placeholder());
                return;
            }
            let (main_widget, strip_tiles, remaining_avatars): (
                gtk4::Widget,
                Vec<RemoteTileData>,
                Vec<String>,
            ) = if let Some((w, st)) = build_spotlight(&tiles) {
                (w, st, audio_only_names)
            } else {
                let first = audio_only_names
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Participant".into());
                let rest = if audio_only_names.len() > 1 {
                    audio_only_names[1..].to_vec()
                } else {
                    Vec::new()
                };
                (
                    make_avatar_tile(&first, is_speaking_name(&first)).upcast(),
                    Vec::new(),
                    rest,
                )
            };

            if strip_tiles.is_empty() && remaining_avatars.is_empty() {
                position_self_pip(local_preview_frame, mode, false);
                main_widget.set_margin_top(6);
                main_widget.set_margin_bottom(6);
                main_widget.set_margin_start(6);
                main_widget.set_margin_end(6);
                stage_container.append(&main_widget);
                return;
            }

            position_self_pip(local_preview_frame, mode, true);

            let strip = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .margin_start(4)
                .build();
            for t in &strip_tiles {
                strip.append(&make_tile(t, pinned.contains(&t.ssrc), Some((196, 118))));
            }
            for name in &remaining_avatars {
                let chip = make_compact_audio_chip(name, is_speaking_name(name));
                chip.set_vexpand(false);
                strip.append(&chip);
            }
            let scroll = ScrolledWindow::builder()
                .hexpand(false)
                .vexpand(true)
                .width_request(214)
                .child(&strip)
                .build();

            let split = Paned::builder()
                .orientation(Orientation::Horizontal)
                .hexpand(true)
                .vexpand(true)
                .wide_handle(true)
                .resize_start_child(true)
                .resize_end_child(false)
                .shrink_start_child(true)
                .shrink_end_child(true)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(6)
                .margin_end(6)
                .start_child(&main_widget)
                .end_child(&scroll)
                .build();
            stage_container.append(&split);
        }
        LayoutMode::Focus => {
            position_self_pip(local_preview_frame, mode, false);
            if let Some((main_widget, _)) = build_spotlight(&tiles) {
                main_widget.set_margin_top(6);
                main_widget.set_margin_bottom(6);
                main_widget.set_margin_start(6);
                main_widget.set_margin_end(6);
                stage_container.append(&main_widget);
            } else if let Some(first_name) = audio_only_names.first() {
                let av = make_avatar_tile(first_name, is_speaking_name(first_name));
                av.set_margin_top(6);
                av.set_margin_bottom(6);
                av.set_margin_start(6);
                av.set_margin_end(6);
                stage_container.append(&av);
            } else {
                stage_container.append(&empty_placeholder());
            }
        }
    }
    crate::presenter_window::refresh_presenter_window(media);
}
