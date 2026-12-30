//! Shared UI helper functions for notifications, participant formatting,
//! private chat recipient dropdowns, moderator context menus, and compact header badges.

use crate::state::MediaState;
use conflux_core::MeetingBackend;
use conflux_media::{NotificationSound, play_sound_cue};
use gtk4::gio;
use gtk4::prelude::*;
use gtk4::{Application, ApplicationWindow, Box as GtkBox, Button, MenuButton, Orientation};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) type ChatRecipientList = Rc<RefCell<Vec<(Option<String>, String)>>>;

/// Pure-core focus guard: suppresses chimes/notifications when `only_when_unfocused` is true
/// and either the main window or any auxiliary Conflux window (Settings, Presenter Companion,
/// Save Room, Pop-Out) currently holds focus.
pub(crate) fn should_suppress_for_focus(
    only_when_unfocused: bool,
    main_active: bool,
    any_auxiliary_window_active: bool,
) -> bool {
    only_when_unfocused && (main_active || any_auxiliary_window_active)
}

/// Pure-core screen-share privacy guard: suppresses desktop notification popups while the local
/// user is sharing their screen (even when Conflux is visible on a second monitor without focus).
pub(crate) fn effective_desktop_notification_enabled(
    desktop_enabled: bool,
    is_local_screen_sharing: bool,
) -> bool {
    desktop_enabled && !is_local_screen_sharing
}

/// Returns `true` when ANY visible Conflux window (main window, Settings dialog, Save Room
/// dialog, Presenter Companion, pop-out screen, or child modal) currently holds focus.
pub(crate) fn is_any_app_window_active(app: &Application, main_window: &ApplicationWindow) -> bool {
    let any_aux = app.active_window().is_some_and(|w| w.is_active())
        || gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|obj| obj.downcast::<gtk4::Window>().ok())
            .any(|w| w.is_visible() && w.is_active());
    should_suppress_for_focus(true, main_window.is_active(), any_aux)
}

/// Dispatches a configurable sound chime and/or Freedesktop desktop notification according
/// to the user's [`crate::config::NotificationSettings`], active screen-share privacy state,
/// and current window focus state.
pub(crate) fn dispatch_notification(
    app: &Application,
    window: &ApplicationWindow,
    media: &Rc<RefCell<MediaState>>,
    cue: NotificationSound,
    notif_id: &str,
    title: &str,
    body: &str,
) {
    let (persist, spk, cfg, is_sharing) = {
        let m = media.borrow();
        (
            m.persist_settings,
            m.selected_speaker.clone(),
            m.settings.notifications.clone(),
            m.is_local_screen_sharing(),
        )
    };
    let event_enabled = match cue {
        NotificationSound::Chat => cfg.on_chat,
        NotificationSound::ParticipantJoined | NotificationSound::ParticipantLeft => {
            cfg.on_participant_join_leave
        }
        NotificationSound::HandRaised => cfg.on_hand_raised,
        NotificationSound::LobbyAdmitted => cfg.on_lobby_event,
        NotificationSound::ConnectionAlert => cfg.on_connection_change,
    };
    if !event_enabled {
        return;
    }
    if cfg.only_when_unfocused && is_any_app_window_active(app, window) {
        return;
    }
    let desktop_allowed = effective_desktop_notification_enabled(cfg.desktop_enabled, is_sharing);
    // Always record into `notification_test_log` (capped at 64 entries) so headless GTK4 E2E
    // tests can verify per-event notification, focus-guard, and screen-share filtering!
    {
        let mut m = media.borrow_mut();
        if m.notification_test_log.len() >= 64 {
            m.notification_test_log.remove(0);
        }
        m.notification_test_log.push(format!(
            "{notif_id}:sound={}:desktop={desktop_allowed}",
            cfg.sound_enabled
        ));
    }
    if !persist {
        return;
    }
    if cfg.sound_enabled {
        play_sound_cue(spk.as_deref(), cue);
    }
    if desktop_allowed {
        let notif = gio::Notification::new(title);
        if !body.is_empty() {
            notif.set_body(Some(body));
        }
        notif.set_icon(&gio::ThemedIcon::new("org.thake.Conflux"));
        notif.set_default_action("app.present");
        app.send_notification(Some(notif_id), &notif);
    }
}

pub(crate) fn format_participant_status_label(p: &conflux_core::ConferenceParticipant) -> String {
    let mut parts = Vec::with_capacity(4);
    if p.in_lobby {
        parts.push("In Lobby".to_string());
    } else {
        let role_str = match p.role {
            conflux_core::ConferenceRole::Organizer => "Moderator",
            conflux_core::ConferenceRole::Presenter => "Presenter",
            conflux_core::ConferenceRole::Attendee => "Attendee",
            conflux_core::ConferenceRole::Guest => "Guest",
        };
        parts.push(role_str.to_string());
    }
    if p.screen_sharing {
        parts.push("Sharing".to_string());
    } else if p.video_active {
        parts.push("Cam".to_string());
    }
    if p.audio_muted {
        parts.push(crate::i18n::tr("dock.muted"));
    }
    if p.hand_raised {
        parts.push("✋ Hand".to_string());
    }
    if let Some(ref emoji) = p.reaction_emoji {
        let trimmed = emoji.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none") {
            parts.push(trimmed.to_string());
        }
    }
    parts.join(" · ")
}

/// Sentinel ID placed in `ChatRecipientList` when the currently selected private-chat
/// recipient leaves the call, preventing accidental fallback to `"Everyone (Public)"`.
pub(crate) const DEPARTED_RECIPIENT_SENTINEL: &str = "__conflux_departed__";

thread_local! {
    static SYNCING_CHAT_RECIPIENTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn is_syncing_chat_recipients() -> bool {
    SYNCING_CHAT_RECIPIENTS.with(std::cell::Cell::get)
}

pub(crate) fn sync_chat_recipient_dropdown(
    dd: &gtk4::DropDown,
    recipients_slot: &ChatRecipientList,
    roster: &[(String, String)],
    preserve_departed: bool,
) {
    let prev_sel = {
        let idx = dd.selected() as usize;
        recipients_slot.borrow().get(idx).cloned()
    };
    let prev_id = prev_sel.as_ref().and_then(|(id, _)| id.clone());
    let mut entries: Vec<(Option<String>, String)> = vec![(None, crate::i18n::tr("chat.everyone"))];
    for (id, name) in roster {
        entries.push((Some(id.clone()), name.clone()));
    }
    let next_idx = if let Some(pid) = prev_id.as_deref() {
        if let Some(pos) = entries
            .iter()
            .position(|(id, _)| id.as_deref() == Some(pid))
        {
            pos
        } else if preserve_departed && pid != DEPARTED_RECIPIENT_SENTINEL {
            // Privacy guard: never silently switch a private DM back to "Everyone (Public)"
            // when the recipient disconnects (even in a 1-on-1 meeting)!
            let prev_name = prev_sel
                .as_ref()
                .map(|(_, n)| n.as_str())
                .unwrap_or("Participant");
            entries.push((
                Some(DEPARTED_RECIPIENT_SENTINEL.to_string()),
                format!("{prev_name} (left — choose recipient)"),
            ));
            entries.len() - 1
        } else if preserve_departed && pid == DEPARTED_RECIPIENT_SENTINEL {
            if let Some((_, prev_lbl)) = prev_sel {
                entries.push((Some(DEPARTED_RECIPIENT_SENTINEL.to_string()), prev_lbl));
                entries.len() - 1
            } else {
                0
            }
        } else {
            0
        }
    } else {
        0
    };
    let model = {
        let labels: Vec<&str> = entries.iter().map(|(_, n)| n.as_str()).collect();
        gtk4::StringList::new(&labels)
    };
    // Update the backing list before replacing the GTK model and guard `notify::selected`
    // against re-entrant pruning while `set_model` momentarily resets selection to 0.
    SYNCING_CHAT_RECIPIENTS.with(|f| f.set(true));
    *recipients_slot.borrow_mut() = entries;
    dd.set_model(Some(&model));
    dd.set_selected(next_idx as u32);
    SYNCING_CHAT_RECIPIENTS.with(|f| f.set(false));
}

/// Updates the moderator waiting-room badge on `people_dock_btn` and `more_btn`.
pub(crate) fn sync_lobby_guest_badge(
    people_dock_btn: &Button,
    more_btn: &gtk4::MenuButton,
    can_moderate: bool,
    lobby_count: usize,
    has_unread_poll: bool,
) {
    if can_moderate && lobby_count > 0 {
        people_dock_btn.add_css_class("dock-btn-unread");
        more_btn.add_css_class("dock-btn-unread");
        people_dock_btn.set_tooltip_text(Some(&format!(
            "{} ({lobby_count} waiting in lobby)",
            crate::i18n::tr("dock.people")
        )));
    } else {
        people_dock_btn.remove_css_class("dock-btn-unread");
        people_dock_btn.set_tooltip_text(Some(&crate::i18n::tr("dock.people_tooltip")));
        if !has_unread_poll {
            more_btn.remove_css_class("dock-btn-unread");
        }
    }
}

/// Replaces `lbr`'s child immediately, OR if its moderator popover is open, stores only the
/// latest pending row and installs a single `connect_closed` swap (preventing closure stacking
/// and re-applying active reactions on close).
pub(crate) fn replace_or_defer_participant_row(
    lbr: &gtk4::ListBoxRow,
    row_widget: GtkBox,
    media: &Rc<RefCell<MediaState>>,
    participants_list: &gtk4::ListBox,
    participant_id: &str,
    display_name: &str,
    on_swapped: impl Fn(&gtk4::ListBox, &MediaState, &str, &str) + 'static,
) {
    if let Some(open_pop) = lbr.child().and_then(|c| row_open_moderator_popover(&c)) {
        media
            .borrow_mut()
            .pending_participant_row_swaps
            .insert(participant_id.to_string(), row_widget);
        if open_pop.widget_name() != "conflux-swap-hooked" {
            open_pop.set_widget_name("conflux-swap-hooked");
            let lbr_w = lbr.downgrade();
            let media_sw = Rc::clone(media);
            let plist_sw = participants_list.clone();
            let pid_sw = participant_id.to_string();
            let dname_sw = display_name.to_string();
            open_pop.connect_closed(move |_| {
                let swapped = media_sw
                    .borrow_mut()
                    .pending_participant_row_swaps
                    .remove(&pid_sw);
                if let (Some(row), Some(new_child)) = (lbr_w.upgrade(), swapped) {
                    row.set_child(Some(&new_child));
                    on_swapped(&plist_sw, &media_sw.borrow(), &pid_sw, &dname_sw);
                }
            });
        }
    } else {
        media
            .borrow_mut()
            .pending_participant_row_swaps
            .remove(participant_id);
        lbr.set_child(Some(&row_widget));
    }
}

/// Returns the active [`gtk4::Popover`] if a participant row currently has an open moderator
/// `MenuButton` popover, so live `ParticipantUpdated` refreshes can defer replacing the row until
/// the menu closes instead of tearing it down mid-click.
pub(crate) fn row_open_moderator_popover(row_widget: &gtk4::Widget) -> Option<gtk4::Popover> {
    let mut child = row_widget.first_child();
    while let Some(w) = child {
        if let Some(mb) = w.downcast_ref::<gtk4::MenuButton>()
            && let Some(pop) = mb.popover()
            && pop.is_visible()
        {
            return Some(pop);
        }
        child = w.next_sibling();
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn attach_moderator_menu(
    row_widget: &GtkBox,
    user_id: &str,
    in_lobby: bool,
    is_muted: bool,
    can_assign_presenter: bool,
    backend_slot: &Arc<Mutex<Option<Box<dyn MeetingBackend>>>>,
    rt: &Arc<tokio::runtime::Runtime>,
    ui_tx: &async_channel::Sender<crate::state::UiMsg>,
    session_gen: &Arc<std::sync::atomic::AtomicU64>,
) {
    let pop = gtk4::Popover::builder()
        .position(gtk4::PositionType::Left)
        .autohide(true)
        .build();
    let vbox = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();

    if in_lobby {
        for (label, ok_msg, allow) in [
            ("Admit", "Guest admitted", true),
            ("Deny", "Guest denied", false),
        ] {
            let b = Button::with_label(label);
            let bs = Arc::clone(backend_slot);
            let rt_c = Arc::clone(rt);
            let uid = user_id.to_string();
            let pop_c = pop.clone();
            let tx_c = ui_tx.clone();
            let sgen_c = Arc::clone(session_gen);
            b.connect_clicked(move |_| {
                pop_c.popdown();
                let bs2 = Arc::clone(&bs);
                let uid2 = uid.clone();
                let tx2 = tx_c.clone();
                let expected_gen = sgen_c.load(std::sync::atomic::Ordering::SeqCst);
                rt_c.spawn(async move {
                    if let Some(backend) = bs2.lock().await.as_ref() {
                        let res = backend
                            .send_command(conflux_core::MeetingCommand::AdmitGuest {
                                user_id: uid2,
                                allow,
                            })
                            .await;
                        if matches!(
                            res,
                            Err(conflux_core::CoreError::UnsupportedCapability { .. })
                        ) {
                            return;
                        }
                        let msg = match res {
                            Ok(()) => crate::state::UiMsg::ActionStatusToast(ok_msg.to_string()),
                            Err(e) => crate::state::UiMsg::ActionErrorToast(format!(
                                "{label} failed: {e}"
                            )),
                        };
                        let _ = tx2
                            .send(crate::state::UiMsg::SessionScoped {
                                session_gen: expected_gen,
                                msg: Box::new(msg),
                            })
                            .await;
                    }
                });
            });
            vbox.append(&b);
        }
    } else {
        let mute_lbl = if is_muted { "Muted" } else { "Mute" };
        let mut actions: Vec<(&str, &str, u8, bool)> =
            vec![(mute_lbl, "Participant muted", 0u8, !is_muted)];
        if can_assign_presenter {
            actions.push(("Make Presenter", "Presenter assigned", 1u8, true));
        }
        actions.push(("Remove from Meeting", "Participant removed", 2u8, true));
        for (label, ok_msg, action, enabled) in actions {
            let b = Button::builder().label(label).sensitive(enabled).build();
            if action == 2 {
                b.add_css_class("destructive-action");
            }
            let bs = Arc::clone(backend_slot);
            let rt_c = Arc::clone(rt);
            let uid = user_id.to_string();
            let pop_c = pop.clone();
            let tx_c = ui_tx.clone();
            let sgen_c = Arc::clone(session_gen);
            b.connect_clicked(move |_| {
                pop_c.popdown();
                let bs2 = Arc::clone(&bs);
                let uid2 = uid.clone();
                let tx2 = tx_c.clone();
                let expected_gen = sgen_c.load(std::sync::atomic::Ordering::SeqCst);
                rt_c.spawn(async move {
                    if let Some(backend) = bs2.lock().await.as_ref() {
                        let cmd = match action {
                            0 => conflux_core::MeetingCommand::MuteParticipant {
                                user_id: uid2,
                                muted: true,
                            },
                            1 => conflux_core::MeetingCommand::AssignPresenter { user_id: uid2 },
                            _ => conflux_core::MeetingCommand::KickParticipant { user_id: uid2 },
                        };
                        let res = backend.send_command(cmd).await;
                        if matches!(
                            res,
                            Err(conflux_core::CoreError::UnsupportedCapability { .. })
                        ) {
                            return;
                        }
                        let msg = match res {
                            Ok(()) => crate::state::UiMsg::ActionStatusToast(ok_msg.to_string()),
                            Err(e) => crate::state::UiMsg::ActionErrorToast(format!(
                                "{label} failed: {e}"
                            )),
                        };
                        let _ = tx2
                            .send(crate::state::UiMsg::SessionScoped {
                                session_gen: expected_gen,
                                msg: Box::new(msg),
                            })
                            .await;
                    }
                });
            });
            vbox.append(&b);
        }
    }

    pop.set_child(Some(&vbox));
    let btn = MenuButton::builder()
        .popover(&pop)
        .tooltip_text("Moderator actions")
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    crate::icons::set_menu_button_portable_icon(&btn, "view-more-symbolic");
    btn.update_property(&[gtk4::accessible::Property::Label("Moderator actions")]);
    row_widget.append(&btn);
}

/// Formats verbose `ConferenceEvent::ServerInfo` detail strings into a compact header badge
/// (e.g. `"BigBlueButton 4.0.7 · Media: LiveKit (LiveKit ready)"` -> `"BBB 4.0.7 · LiveKit"`).
pub(crate) fn format_compact_protocol_badge(detail: &str) -> String {
    let trimmed = detail.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("matrixrtc") || lower.contains("element call") {
        return "MatrixRTC · LiveKit".to_string();
    }
    if lower.contains("cisco meeting server") || lower.starts_with("cms ") {
        if trimmed.ends_with(" · Recording") {
            return "CMS · Recording".to_string();
        }
        return "CMS Web Bridge 3".to_string();
    }
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("bigbluebutton") {
        let ver = trimmed
            .split('·')
            .next()
            .unwrap_or("BBB")
            .trim()
            .replace("BigBlueButton", "BBB");
        let transport = if lower.contains("livekit") {
            "LiveKit"
        } else if lower.contains("sfu") || lower.contains("mediasoup") {
            "SFU"
        } else {
            "WebRTC"
        };
        return format!("{ver} · {transport}");
    }
    if lower.starts_with("livekit") {
        return "LiveKit Meet".to_string();
    }
    trimmed.chars().take(28).collect()
}

/// Updates the visible text and tooltip of a [`Button`] whose child is a custom ellipsizing
/// [`gtk4::Label`] without replacing the child widget (which `Button::set_label` would do).
pub(crate) fn set_ellipsizing_button_text(btn: &Button, text: &str) {
    if let Some(lbl) = btn.child().and_downcast::<gtk4::Label>() {
        lbl.set_text(text);
    } else {
        btn.set_label(text);
    }
    btn.set_tooltip_text(Some(text));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_guard_suppresses_notifications_when_settings_or_any_app_window_is_active() {
        assert!(should_suppress_for_focus(true, true, false));
        assert!(should_suppress_for_focus(true, false, true));
        assert!(!should_suppress_for_focus(true, false, false));
        assert!(!should_suppress_for_focus(false, true, true));
    }
}
