use super::*;

pub(super) fn wire_shortcuts_and_close(ctx: &Rc<AppContext>) {
    let capturing_shortcut = Rc::clone(&ctx.capturing_shortcut);
    let media = Rc::clone(&ctx.media);
    let mic_level_bar = ctx.settings.mic_level_bar.clone();
    let prejoin_mic_bar = ctx.prejoin.prejoin_mic_bar.clone();
    let prejoin_mic_test_btn = ctx.prejoin.prejoin_mic_test_btn.clone();
    let settings_stack = ctx.settings.stack.clone();
    let settings_window = ctx.settings.window.clone();
    let shortcut_buttons = ctx.settings.shortcut_buttons.clone();
    let shortcuts_reset_btn = ctx.settings.shortcuts_reset_btn.clone();
    let stats_keys_lbl = ctx.header.stats_keys_lbl.clone();
    let test_mic_btn = ctx.settings.test_mic_btn.clone();
    let test_video_btn = ctx.settings.test_video_btn.clone();
    let test_video_preview = ctx.settings.test_video_preview.clone();
    // Wire Settings -> Shortcuts live key capture, conflict resolution & Reset to Defaults
    // (using WeakRefs to buttons & settings_window so destroying settings_window breaks all cycles)
    {
        let shortcut_btns_weak: Rc<Vec<(ShortcutAction, glib::WeakRef<Button>)>> = Rc::new(
            shortcut_buttons
                .iter()
                .map(|(act, btn)| (*act, btn.downgrade()))
                .collect(),
        );
        let refresh_shortcut_labels = {
            let btns = Rc::clone(&shortcut_btns_weak);
            let cap = Rc::clone(&capturing_shortcut);
            let media_r = Rc::downgrade(&media);
            let stats_keys_r = stats_keys_lbl.downgrade();
            Rc::new(move || {
                let Some(media_rc) = media_r.upgrade() else {
                    return;
                };
                let active_cap = *cap.borrow();
                let cfg = media_rc.borrow().settings.shortcuts.clone();
                if let Some(lbl) = stats_keys_r.upgrade() {
                    lbl.set_text(&format_shortcut_hint(&cfg));
                }
                for (act, btn_weak) in btns.iter() {
                    let Some(btn) = btn_weak.upgrade() else {
                        continue;
                    };
                    if active_cap == Some(*act) {
                        btn.set_label(&tr("shortcuts.press_keys"));
                    } else {
                        let cur = act.get(&cfg);
                        if cur.is_empty() {
                            btn.set_label(&tr("shortcuts.disabled"));
                        } else {
                            btn.set_label(cur);
                        }
                    }
                }
            })
        };
        for (act, btn) in &shortcut_buttons {
            let cap_c = Rc::clone(&capturing_shortcut);
            let refresh_c = Rc::clone(&refresh_shortcut_labels);
            let action = *act;
            btn.connect_clicked(move |_| {
                let mut cur = cap_c.borrow_mut();
                if *cur == Some(action) {
                    *cur = None;
                } else {
                    *cur = Some(action);
                }
                drop(cur);
                refresh_c();
            });
        }
        {
            let media_rst = Rc::downgrade(&media);
            let cap_rst = Rc::clone(&capturing_shortcut);
            let refresh_rst = Rc::clone(&refresh_shortcut_labels);
            shortcuts_reset_btn.connect_clicked(move |_| {
                *cap_rst.borrow_mut() = None;
                if let Some(media_rc) = media_rst.upgrade() {
                    let mut m = media_rc.borrow_mut();
                    m.settings.shortcuts = ShortcutSettings::default();
                    if m.persist_settings {
                        m.settings.save();
                    }
                }
                refresh_rst();
            });
        }
        {
            let sw_key = settings_window.downgrade();
            let cap_key = Rc::clone(&capturing_shortcut);
            let media_key_s = Rc::downgrade(&media);
            let refresh_key = Rc::clone(&refresh_shortcut_labels);
            let sw_ctrl = EventControllerKey::new();
            // Capture phase ensures Space, Enter, and Tab are captured during shortcut rebinding
            // before the focused shortcut Button consumes them.
            sw_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            sw_ctrl.connect_key_pressed(move |_, key, _, mods| {
                let maybe_action = *cap_key.borrow();
                if let Some(action) = maybe_action {
                    if key == gdk::Key::Escape {
                        *cap_key.borrow_mut() = None;
                        refresh_key();
                        return glib::Propagation::Stop;
                    }
                    if (key == gdk::Key::BackSpace || key == gdk::Key::Delete)
                        && crate::shortcuts::normalize_mods(mods).is_empty()
                    {
                        *cap_key.borrow_mut() = None;
                        if let Some(media_rc) = media_key_s.upgrade() {
                            let mut m = media_rc.borrow_mut();
                            action.set(&mut m.settings.shortcuts, String::new());
                            if m.persist_settings {
                                m.settings.save();
                            }
                        }
                        refresh_key();
                        return glib::Propagation::Stop;
                    }
                    if let Some(formatted) = format_binding(key, mods) {
                        *cap_key.borrow_mut() = None;
                        if let Some(media_rc) = media_key_s.upgrade() {
                            let mut m = media_rc.borrow_mut();
                            assign_binding_resolving_conflicts(
                                &mut m.settings.shortcuts,
                                action,
                                formatted,
                            );
                            if m.persist_settings {
                                m.settings.save();
                            }
                        }
                        refresh_key();
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            settings_window.add_controller(sw_ctrl);

            // Bubble-phase Escape closes Settings only if no open DropDown popover consumed it.
            let sw_esc_ctrl = EventControllerKey::new();
            let sw_esc_win = sw_key;
            sw_esc_ctrl.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let Some(sw) = sw_esc_win.upgrade() {
                        sw.close();
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            settings_window.add_controller(sw_esc_ctrl);
        }
        // UX Fix #7 + R26.3: Cancel active shortcut capture and stop Settings test video on tab switch
        {
            let cap_tab = Rc::clone(&capturing_shortcut);
            let refresh_tab = Rc::clone(&refresh_shortcut_labels);
            let media_tab = Rc::clone(&media);
            let test_vid_btn_tab = test_video_btn.clone();
            let test_vid_prev_tab = test_video_preview.clone();
            settings_stack.connect_visible_child_name_notify(move |st| {
                if cap_tab.borrow_mut().take().is_some() {
                    refresh_tab();
                }
                if st.visible_child_name().as_deref() != Some("video")
                    && media_tab.borrow_mut().settings_test_video.take().is_some()
                {
                    test_vid_prev_tab.set_paintable(None::<&gdk::Paintable>);
                    test_vid_prev_tab.set_visible(false);
                    test_vid_btn_tab.set_label(&tr("settings.test_video"));
                }
            });
            let cap_close = Rc::clone(&capturing_shortcut);
            let refresh_close = Rc::clone(&refresh_shortcut_labels);
            let media_close = Rc::clone(&media);
            let test_mic_close = test_mic_btn.clone();
            let prejoin_test_close = prejoin_mic_test_btn.clone();
            let mic_bar_close = mic_level_bar.clone();
            let prejoin_bar_close = prejoin_mic_bar.clone();
            let test_vid_btn_close = test_video_btn.clone();
            let test_vid_prev_close = test_video_preview.clone();
            let stack_close = ctx.stack.clone();
            settings_window.connect_close_request(move |_| {
                if cap_close.borrow_mut().take().is_some() {
                    refresh_close();
                }
                // Stop active Test Local Video preview when Settings dialog closes, and stop
                // Settings' MicLevelMonitor unless the user is on the Join screen (where the
                // Pre-Join mic meter stays always-on).
                let on_join = stack_close.visible_child_name().as_deref() == Some("join");
                let mut m = media_close.borrow_mut();
                if !on_join && m.mic_monitor.take().is_some() {
                    mic_bar_close.set_fraction(0.0);
                    prejoin_bar_close.set_fraction(0.0);
                    test_mic_close.set_label(&tr("settings.test_mic"));
                    prejoin_test_close.set_label(&tr("prejoin.mic_test"));
                }
                if m.settings_test_video.take().is_some() {
                    test_vid_prev_close.set_paintable(None::<&gdk::Paintable>);
                    test_vid_prev_close.set_visible(false);
                    test_vid_btn_close.set_label(&tr("settings.test_video"));
                }
                glib::Propagation::Proceed
            });
        }
    }
}
