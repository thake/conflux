//! Pure-core breakout room attendee assignment & live move planner plus GTK4 sidebar panel.

use super::context::AppContext;
use crate::i18n::{tr, tr_fmt};
use crate::state::UiMsg;
use conflux_core::BreakoutRoom;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, DropDown, Label, Orientation};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use tracing::error;

/// Pure-core pre-creation attendee-to-room assignment map (`user_id -> 1-based room sequence`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct BreakoutAssignmentPlan {
    assignments: HashMap<String, u32>,
}

impl BreakoutAssignmentPlan {
    pub(crate) fn set(&mut self, user_id: &str, room_seq: Option<u32>) {
        match room_seq.filter(|&seq| seq >= 1) {
            Some(seq) => {
                self.assignments.insert(user_id.to_string(), seq);
            }
            None => {
                self.assignments.remove(user_id);
            }
        }
    }

    pub(crate) fn get(&self, user_id: &str) -> Option<u32> {
        self.assignments.get(user_id).copied()
    }

    /// Distributes all `user_ids` evenly across `1..=room_count` in round-robin order.
    pub(crate) fn auto_assign_round_robin(&mut self, user_ids: &[String], room_count: u32) {
        self.assignments.clear();
        let count = room_count.max(1);
        for (idx, uid) in user_ids.iter().enumerate() {
            let seq = (idx as u32 % count) + 1;
            self.assignments.insert(uid.clone(), seq);
        }
    }

    /// Removes any pre-assignment targeting a room sequence higher than `room_count`.
    pub(crate) fn clamp_room_count(&mut self, room_count: u32) {
        let max_seq = room_count.max(1);
        self.assignments
            .retain(|_, seq| *seq >= 1 && *seq <= max_seq);
    }

    /// Removes pre-assignments for attendees who have left the meeting.
    pub(crate) fn prune_departed(&mut self, active_user_ids: &[String]) {
        let active: HashSet<&str> = active_user_ids.iter().map(String::as_str).collect();
        self.assignments
            .retain(|uid, _| active.contains(uid.as_str()));
    }

    pub(crate) fn clear(&mut self) {
        self.assignments.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.assignments.is_empty()
    }

    /// Builds deterministically sorted `(1_based_room_seq, user_id)` tuples for
    /// [`conflux_core::CreateBreakoutRoomsRequest::assignments`].
    pub(crate) fn to_request_assignments(&self, room_count: u32) -> Vec<(u32, String)> {
        let max_seq = room_count.max(1);
        let mut out: Vec<(u32, String)> = self
            .assignments
            .iter()
            .filter(|(_, seq)| **seq >= 1 && **seq <= max_seq)
            .map(|(uid, seq)| (*seq, uid.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        out
    }
}

/// Returns the active breakout room ID currently containing `user_id`, or `None` if in main room.
pub(crate) fn current_breakout_room_for_user<'a>(
    rooms: &'a [BreakoutRoom],
    user_id: &str,
) -> Option<&'a str> {
    rooms
        .iter()
        .find(|r| r.participants.iter().any(|p| p.user_id == user_id))
        .map(|r| r.id.as_str())
}

/// Builds `(target_room_id, display_label)` options for live moderator move dropdowns.
/// Index 0 is always `("", main_room_label)` (Main Room).
pub(crate) fn build_move_target_options(
    rooms: &[BreakoutRoom],
    main_room_label: &str,
) -> Vec<(String, String)> {
    let mut opts = Vec::with_capacity(rooms.len() + 1);
    opts.push((String::new(), main_room_label.to_string()));
    for r in rooms {
        opts.push((r.id.clone(), r.name.clone()));
    }
    opts
}

/// Creates a compact `DropDown` whose button label ellipsizes long/emoji room names so they
/// never crush attendee display names inside the 320px sidebar.
fn make_compact_room_dropdown(items: &[&str]) -> DropDown {
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            let lbl = Label::builder()
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .max_width_chars(14)
                .build();
            item.set_child(Some(&lbl));
        }
    });
    factory.connect_bind(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>()
            && let Some(lbl) = item.child().and_downcast::<Label>()
            && let Some(so) = item.item().and_downcast::<gtk4::StringObject>()
        {
            lbl.set_text(&so.string());
        }
    });
    let list_factory = gtk4::SignalListItemFactory::new();
    list_factory.connect_setup(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>() {
            let lbl = Label::builder().xalign(0.0).build();
            item.set_child(Some(&lbl));
        }
    });
    list_factory.connect_bind(|_, obj| {
        if let Some(item) = obj.downcast_ref::<gtk4::ListItem>()
            && let Some(lbl) = item.child().and_downcast::<Label>()
            && let Some(so) = item.item().and_downcast::<gtk4::StringObject>()
        {
            lbl.set_text(&so.string());
        }
    });
    let dd = DropDown::new(Some(gtk4::StringList::new(items)), gtk4::Expression::NONE);
    dd.set_factory(Some(&factory));
    dd.set_list_factory(Some(&list_factory));
    dd
}

fn build_precreation_room_labels(ctx: &AppContext, room_count: u32) -> Vec<String> {
    let names_snap = ctx.media.borrow().breakout_room_names.clone();
    let mut labels = Vec::with_capacity(room_count as usize + 1);
    labels.push(tr("breakouts.unassigned"));
    for seq in 1..=room_count {
        let fallback = tr_fmt("breakouts.room_n", &[("n", &seq.to_string())]);
        labels.push(super::breakout_templates::display_room_label(
            seq,
            &names_snap,
            &fallback,
        ));
    }
    labels
}

/// Updates pre-creation "Assign Attendees" `DropDown` models in place when room names are edited,
/// avoiding tearing down rows or resetting scroll position on every keystroke.
pub(crate) fn sync_breakout_assignment_room_labels(ctx: &Rc<AppContext>) {
    if !ctx.can_breakout_control.get() || !ctx.media.borrow().active_breakout_rooms.is_empty() {
        return;
    }
    let room_count = ctx
        .meeting
        .breakout_room_count_spin
        .value_as_int()
        .clamp(1, 24) as u32;
    let labels = build_precreation_room_labels(ctx, room_count);
    let str_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let mut child = ctx.meeting.breakout_assign_list.first_child();
    while let Some(w) = child {
        let next = w.next_sibling();
        if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>()
            && let Some(hbox) = lbr.child().and_downcast::<GtkBox>()
            && let Some(dd) = hbox.last_child().and_downcast::<DropDown>()
        {
            let cur_sel = dd.selected().min(room_count);
            dd.set_model(Some(&gtk4::StringList::new(&str_refs)));
            dd.set_selected(cur_sel);
        }
        child = next;
    }
}

/// Rebuilds the moderator's "Assign Attendees" (pre-creation) or "Move Attendees" (active rooms)
/// panel inside the Breakouts sidebar drawer. Safe to call on roster, room-count, capability, or
/// breakout room list changes.
pub(crate) fn rebuild_breakout_assignment_panel(ctx: &Rc<AppContext>) {
    let list = &ctx.meeting.breakout_assign_list;
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    if !ctx.can_breakout_control.get() {
        ctx.meeting.breakout_assign_box.set_visible(false);
        return;
    }
    ctx.meeting.breakout_assign_box.set_visible(true);

    let rooms = ctx.media.borrow().active_breakout_rooms.clone();
    let roster: Vec<(String, String)> = ctx.media.borrow().roster_participants.clone();
    let active_ids: Vec<String> = roster.iter().map(|(id, _)| id.clone()).collect();
    let room_count = ctx
        .meeting
        .breakout_room_count_spin
        .value_as_int()
        .clamp(1, 24) as u32;
    let plan_is_empty = {
        let mut m = ctx.media.borrow_mut();
        m.breakout_plan.prune_departed(&active_ids);
        m.breakout_plan.clamp_room_count(room_count);
        m.breakout_plan.is_empty()
    };

    if rooms.is_empty() {
        ctx.meeting
            .breakout_assign_title
            .set_text(&tr("breakouts.assign_heading"));
        ctx.meeting
            .breakout_auto_assign_btn
            .set_visible(!roster.is_empty());
        ctx.meeting
            .breakout_clear_assign_btn
            .set_visible(!roster.is_empty());
        ctx.meeting
            .breakout_clear_assign_btn
            .set_sensitive(!plan_is_empty);
        if roster.is_empty() {
            list.append(
                &Label::builder()
                    .label(tr("breakouts.no_attendees"))
                    .css_classes(["dim-label", "chat-time"])
                    .wrap(true)
                    .xalign(0.0)
                    .margin_top(4)
                    .margin_bottom(4)
                    .build(),
            );
            return;
        }
        let labels = build_precreation_room_labels(ctx, room_count);
        let str_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        for (uid, dname) in roster {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .margin_top(2)
                .margin_bottom(2)
                .build();
            let name_lbl = Label::builder()
                .label(&dname)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            let dd = make_compact_room_dropdown(&str_refs);
            let cur_idx = ctx.media.borrow().breakout_plan.get(&uid).unwrap_or(0);
            dd.set_selected(cur_idx.min(room_count));
            let media_w = Rc::downgrade(&ctx.media);
            let clear_btn_w = ctx.meeting.breakout_clear_assign_btn.downgrade();
            let uid_c = uid.clone();
            dd.connect_selected_notify(move |d| {
                if let Some(media_rc) = media_w.upgrade() {
                    let sel = d.selected();
                    let target = (sel > 0).then_some(sel);
                    let mut m = media_rc.borrow_mut();
                    m.breakout_plan.set(&uid_c, target);
                    if let Some(btn) = clear_btn_w.upgrade() {
                        btn.set_sensitive(!m.breakout_plan.is_empty());
                    }
                }
            });
            row.append(&name_lbl);
            row.append(&dd);
            list.append(&row);
        }
    } else {
        ctx.meeting
            .breakout_assign_title
            .set_text(&tr("breakouts.move_heading"));
        ctx.meeting.breakout_auto_assign_btn.set_visible(false);
        ctx.meeting.breakout_clear_assign_btn.set_visible(false);
        let self_pid = ctx.media.borrow().self_participant_id.clone();
        let main_self_pid = ctx.main_room_self_participant_id.borrow().clone();
        let in_breakout = ctx
            .in_breakout_mode
            .load(std::sync::atomic::Ordering::SeqCst);
        let mut move_roster = if in_breakout { Vec::new() } else { roster };
        let mut seen_ids: std::collections::HashSet<String> =
            move_roster.iter().map(|(id, _)| id.clone()).collect();
        for r in &rooms {
            for p in &r.participants {
                if self_pid.as_deref() == Some(p.user_id.as_str())
                    || main_self_pid.as_deref() == Some(p.user_id.as_str())
                {
                    continue;
                }
                if seen_ids.insert(p.user_id.clone()) {
                    move_roster.push((p.user_id.clone(), p.display_name.clone()));
                }
            }
        }
        if move_roster.is_empty() {
            list.append(
                &Label::builder()
                    .label(tr("breakouts.no_attendees"))
                    .css_classes(["dim-label", "chat-time"])
                    .wrap(true)
                    .xalign(0.0)
                    .margin_top(4)
                    .margin_bottom(4)
                    .build(),
            );
            return;
        }
        let main_lbl = tr("breakouts.main_room");
        let opts = build_move_target_options(&rooms, &main_lbl);
        let str_refs: Vec<&str> = opts.iter().map(|(_, lbl)| lbl.as_str()).collect();
        let target_ids: Rc<Vec<String>> = Rc::new(opts.iter().map(|(id, _)| id.clone()).collect());
        for (uid, dname) in move_roster {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .margin_top(2)
                .margin_bottom(2)
                .build();
            let name_lbl = Label::builder()
                .label(&dname)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            let dd = make_compact_room_dropdown(&str_refs);
            let cur_room = current_breakout_room_for_user(&rooms, &uid);
            let cur_idx = cur_room
                .and_then(|rid| target_ids.iter().position(|id| id == rid))
                .unwrap_or(0) as u32;
            dd.set_selected(cur_idx);
            let backend_slot = Arc::clone(&ctx.active_backend);
            let parked_slot = Arc::clone(&ctx.parked_main_backend);
            let rt_c = Arc::clone(&ctx.rt);
            let tx_err = ctx.ui_tx.clone();
            let sgen_ref = Arc::clone(&ctx.session_gen);
            let tids = Rc::clone(&target_ids);
            let uid_c = uid.clone();
            let prev_idx = Rc::new(std::cell::Cell::new(cur_idx));
            dd.connect_selected_notify(move |d| {
                let sel = d.selected();
                let old_idx = prev_idx.get();
                if sel == old_idx {
                    return;
                }
                prev_idx.set(sel);
                let Some(target_id) = tids.get(sel as usize).cloned() else {
                    return;
                };
                let backend_slot = Arc::clone(&backend_slot);
                let parked_slot = Arc::clone(&parked_slot);
                let tx_err = tx_err.clone();
                let sgen = sgen_ref.load(std::sync::atomic::Ordering::SeqCst);
                let uid_bg = uid_c.clone();
                let dd_w = d.downgrade();
                let prev_c = Rc::clone(&prev_idx);
                let (res_tx, res_rx) = tokio::sync::oneshot::channel::<bool>();
                rt_c.spawn(async move {
                    let mut ok = true;
                    if let Some(Err(e)) = super::context::dispatch_main_room_breakout_command(
                        &backend_slot,
                        &parked_slot,
                        conflux_core::MeetingCommand::MoveParticipantToBreakout {
                            user_id: uid_bg.clone(),
                            room_id: target_id.clone(),
                        },
                    )
                    .await
                    {
                        ok = false;
                        error!(error = %e, user_id = %uid_bg, target_room = %target_id, "Failed to move breakout attendee");
                        let _ = tx_err
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                                    "breakouts.err_move",
                                    &[("err", &e.to_string())],
                                ))),
                            })
                            .await;
                    }
                    let _ = res_tx.send(ok);
                });
                gtk4::glib::spawn_future_local(async move {
                    if !res_rx.await.unwrap_or(true)
                        && prev_c.get() == sel
                        && let Some(dd_rev) = dd_w.upgrade()
                    {
                        prev_c.set(old_idx);
                        dd_rev.set_selected(old_idx);
                    }
                });
            });
            row.append(&name_lbl);
            row.append(&dd);
            list.append(&row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use conflux_core::BreakoutParticipant;

    #[test]
    fn breakout_assignment_plan_auto_assign_clamps_prunes_and_exports_deterministically() {
        let mut plan = BreakoutAssignmentPlan::default();
        let users: Vec<String> = ["u3", "u1", "u2", "u4"]
            .into_iter()
            .map(String::from)
            .collect();
        plan.auto_assign_round_robin(&users, 2);
        assert_eq!(plan.get("u3"), Some(1));
        assert_eq!(plan.get("u1"), Some(2));
        assert_eq!(plan.get("u2"), Some(1));
        assert_eq!(plan.get("u4"), Some(2));
        assert_eq!(
            plan.to_request_assignments(2),
            vec![
                (1, "u2".into()),
                (1, "u3".into()),
                (2, "u1".into()),
                (2, "u4".into()),
            ]
        );

        // Moving u1 to room 3, then clamping room_count down to 2 drops u1 cleanly
        plan.set("u1", Some(3));
        plan.clamp_room_count(2);
        assert_eq!(plan.get("u1"), None);

        // Departed u4 is pruned
        plan.prune_departed(&["u2".into(), "u3".into()]);
        assert_eq!(plan.get("u4"), None);
        assert_eq!(
            plan.to_request_assignments(2),
            vec![(1, "u2".into()), (1, "u3".into())]
        );

        // Unassigning u2 removes it
        plan.set("u2", None);
        assert_eq!(plan.to_request_assignments(2), vec![(1, "u3".into())]);
    }

    #[test]
    fn live_move_target_options_and_current_room_lookup() {
        let rooms = vec![
            BreakoutRoom {
                id: "br-1".into(),
                name: "Room 1".into(),
                sequence: 1,
                duration_secs: 900,
                remaining_secs: Some(600),
                is_free_join: true,
                join_url: None,
                participants: vec![BreakoutParticipant {
                    user_id: "bob".into(),
                    display_name: "Bob".into(),
                }],
            },
            BreakoutRoom {
                id: "br-2".into(),
                name: "Room 2".into(),
                sequence: 2,
                duration_secs: 900,
                remaining_secs: Some(600),
                is_free_join: true,
                join_url: None,
                participants: vec![],
            },
        ];
        assert_eq!(current_breakout_room_for_user(&rooms, "bob"), Some("br-1"));
        assert_eq!(current_breakout_room_for_user(&rooms, "carol"), None);
        assert_eq!(
            build_move_target_options(&rooms, "Main Room"),
            vec![
                ("".into(), "Main Room".into()),
                ("br-1".into(), "Room 1".into()),
                ("br-2".into(), "Room 2".into()),
            ]
        );
    }
}
