//! Pure-core breakout room template planner, protocol-aware create-request builder,
//! and GTK4 Breakouts sidebar template/options wiring.

use super::context::AppContext;
use crate::config::BreakoutRoomTemplate;
use crate::i18n::{tr, tr_fmt};
use conflux_core::CreateBreakoutRoomsRequest;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Entry, Label, Orientation};
use std::rc::Rc;

/// Resizes `draft` to `room_count` (clamped `1..=24`), preserving existing entries.
pub(crate) fn normalize_room_names_draft(draft: &mut Vec<String>, room_count: u32) {
    let count = room_count.clamp(1, 24) as usize;
    draft.resize(count, String::new());
}

/// Returns the trimmed custom room name for 1-based `seq` if non-empty, else `fallback`.
pub(crate) fn display_room_label(seq: u32, draft: &[String], fallback: &str) -> String {
    draft
        .get(seq.saturating_sub(1) as usize)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback.to_string())
}

/// Builds the dropdown string labels (`[custom_label, "Template A (3)", ...]`).
pub(crate) fn template_dropdown_labels(
    templates: &[BreakoutRoomTemplate],
    custom_label: &str,
) -> Vec<String> {
    let mut labels = Vec::with_capacity(templates.len() + 1);
    labels.push(custom_label.to_string());
    for t in templates {
        labels.push(format!("{} ({})", t.name, t.room_count));
    }
    labels
}

/// Pure-core builder projecting UI breakout options into a protocol-compliant
/// [`CreateBreakoutRoomsRequest`].
///
/// - `record` is ALWAYS `false` (Conflux never enables meeting recording).
/// - `duration_minutes` is included only when `supports_duration` is `true` (BBB 3.0/4.0),
///   otherwise `0` (Jitsi Prosody has no breakout timer).
/// - `free_join` is respected only when `supports_free_join` is `true` (BBB 3.0/4.0),
///   otherwise `true`.
/// - `room_names` is trimmed per room; if every room name is blank, emits `Vec::new()` so
///   servers apply localized default room names (`isDefaultName: true`).
pub(crate) fn build_create_breakout_request(
    room_count: u32,
    draft_names: &[String],
    duration_minutes: u32,
    free_join: bool,
    supports_duration: bool,
    supports_free_join: bool,
    assignments: Vec<(u32, String)>,
) -> CreateBreakoutRoomsRequest {
    let count = room_count.clamp(1, 24);
    let mut names: Vec<String> = (0..count as usize)
        .map(|i| {
            draft_names
                .get(i)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        })
        .collect();
    if names.iter().all(String::is_empty) {
        names.clear();
    }
    CreateBreakoutRoomsRequest {
        room_count: count,
        duration_minutes: if supports_duration {
            duration_minutes.clamp(1, 180)
        } else {
            0
        },
        free_join: if supports_free_join { free_join } else { true },
        record: false,
        room_names: names,
        assignments,
    }
}

/// Rebuilds the saved-templates `DropDown` from `media.borrow().settings.breakout_templates`.
/// If `select_id` is `Some(id)`, selects that saved template; otherwise selects index 0 ("Custom").
pub(crate) fn rebuild_breakout_template_dropdown(ctx: &Rc<AppContext>, select_id: Option<&str>) {
    let templates = ctx.media.borrow().settings.breakout_templates.clone();
    let custom_lbl = tr("breakouts.template_custom");
    let labels = template_dropdown_labels(&templates, &custom_lbl);
    let str_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let ids: Vec<String> = templates.iter().map(|t| t.id.clone()).collect();
    let target_idx = select_id
        .and_then(|sid| ids.iter().position(|id| id == sid))
        .map(|pos| pos as u32 + 1)
        .unwrap_or(0);

    *ctx.breakout_template_ids.borrow_mut() = ids;
    ctx.programmatic_breakout_tpl.set(true);
    ctx.meeting
        .breakout_template_dropdown
        .set_model(Some(&gtk4::StringList::new(&str_refs)));
    ctx.meeting
        .breakout_template_dropdown
        .set_selected(target_idx);
    ctx.meeting
        .breakout_template_delete_btn
        .set_sensitive(target_idx > 0);
    ctx.programmatic_breakout_tpl.set(false);
}

/// Rebuilds the `1..=room_count` custom room-name `Entry` rows inside `breakout_names_list`.
pub(crate) fn rebuild_breakout_room_name_rows(ctx: &Rc<AppContext>) {
    let list = &ctx.meeting.breakout_names_list;
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let rooms_active = !ctx.active_breakout_rooms.borrow().is_empty();
    let show = ctx.can_breakout_control.get() && !rooms_active;
    ctx.meeting.breakout_names_box.set_visible(show);
    if !show {
        return;
    }

    let room_count = ctx
        .meeting
        .breakout_room_count_spin
        .value_as_int()
        .clamp(1, 24) as u32;
    {
        let mut names = ctx.breakout_room_names.borrow_mut();
        normalize_room_names_draft(&mut names, room_count);
    }
    let snapshot = ctx.breakout_room_names.borrow().clone();
    for seq in 1..=room_count {
        let idx = (seq - 1) as usize;
        let row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .margin_top(2)
            .margin_bottom(2)
            .build();
        let num_lbl = Label::builder()
            .label(format!("{seq}."))
            .width_chars(3)
            .xalign(1.0)
            .css_classes(["dim-label", "chat-time"])
            .build();
        let entry = Entry::builder()
            .placeholder_text(tr_fmt("breakouts.room_n", &[("n", &seq.to_string())]))
            .hexpand(true)
            .build();
        if let Some(val) = snapshot.get(idx)
            && !val.is_empty()
        {
            entry.set_text(val);
        }
        let ctx_w = Rc::downgrade(ctx);
        entry.connect_changed(move |e| {
            if let Some(c) = ctx_w.upgrade() {
                let mut names = c.breakout_room_names.borrow_mut();
                if idx < names.len() {
                    names[idx] = e.text().to_string();
                }
                drop(names);
                super::breakout_assign::rebuild_breakout_assignment_panel(&c);
            }
        });
        row.append(&num_lbl);
        row.append(&entry);
        list.append(&row);
    }
}

/// Wires the saved breakout templates dropdown, Save/Delete buttons, and initial state.
pub(crate) fn wire_breakout_templates_and_options(ctx: &Rc<AppContext>) {
    let default_mins = ctx
        .media
        .borrow()
        .settings
        .breakout_default_minutes
        .clamp(1, 180);
    ctx.meeting
        .breakout_duration_spin
        .set_value(f64::from(default_mins));
    rebuild_breakout_template_dropdown(ctx, None);
    rebuild_breakout_room_name_rows(ctx);

    // Selecting a saved template applies its room count + room names immediately.
    {
        let ctx_w = Rc::downgrade(ctx);
        ctx.meeting
            .breakout_template_dropdown
            .connect_selected_notify(move |dd| {
                let Some(c) = ctx_w.upgrade() else {
                    return;
                };
                if c.programmatic_breakout_tpl.get() {
                    return;
                }
                let sel = dd.selected();
                c.meeting
                    .breakout_template_delete_btn
                    .set_sensitive(sel > 0);
                if sel == 0 {
                    return;
                }
                let tpl_id = c
                    .breakout_template_ids
                    .borrow()
                    .get((sel - 1) as usize)
                    .cloned();
                let Some(tid) = tpl_id else {
                    return;
                };
                let found = c
                    .media
                    .borrow()
                    .settings
                    .breakout_templates
                    .iter()
                    .find(|t| t.id == tid)
                    .cloned();
                if let Some(tpl) = found {
                    c.meeting.breakout_template_name_entry.set_text(&tpl.name);
                    {
                        let mut names = c.breakout_room_names.borrow_mut();
                        *names = tpl.room_names.clone();
                        normalize_room_names_draft(&mut names, tpl.room_count);
                    }
                    c.meeting
                        .breakout_room_count_spin
                        .set_value(f64::from(tpl.room_count.clamp(1, 24)));
                    rebuild_breakout_room_name_rows(&c);
                    super::breakout_assign::rebuild_breakout_assignment_panel(&c);
                }
            });
    }

    // Save button: upserts current room count + custom room names into UserSettings.
    {
        let ctx_w = Rc::downgrade(ctx);
        ctx.meeting
            .breakout_template_save_btn
            .connect_clicked(move |_| {
                let Some(c) = ctx_w.upgrade() else {
                    return;
                };
                let mut name = c
                    .meeting
                    .breakout_template_name_entry
                    .text()
                    .trim()
                    .to_string();
                if name.is_empty() {
                    // If a saved template is selected, update it in place; else prompt focus.
                    let sel = c.meeting.breakout_template_dropdown.selected();
                    if sel > 0
                        && let Some(tid) = c
                            .breakout_template_ids
                            .borrow()
                            .get((sel - 1) as usize)
                            .cloned()
                        && let Some(existing) = c
                            .media
                            .borrow()
                            .settings
                            .breakout_templates
                            .iter()
                            .find(|t| t.id == tid)
                            .map(|t| t.name.clone())
                    {
                        name = existing;
                    } else {
                        c.meeting.breakout_template_name_entry.grab_focus();
                        return;
                    }
                }
                let count = c
                    .meeting
                    .breakout_room_count_spin
                    .value_as_int()
                    .clamp(1, 24) as u32;
                let names = c.breakout_room_names.borrow().clone();
                let saved = {
                    let mut m = c.media.borrow_mut();
                    let res = m.settings.save_breakout_template(&name, count, &names);
                    if res.is_some() && m.persist_settings {
                        m.settings.save();
                    }
                    res
                };
                if let Some(tpl) = saved {
                    c.meeting.breakout_template_name_entry.set_text(&tpl.name);
                    rebuild_breakout_template_dropdown(&c, Some(&tpl.id));
                    c.show_toast(
                        &tr_fmt("breakouts.template_saved", &[("name", &tpl.name)]),
                        3,
                    );
                }
            });
        let save_btn_enter = ctx.meeting.breakout_template_save_btn.clone();
        ctx.meeting
            .breakout_template_name_entry
            .connect_activate(move |_| {
                save_btn_enter.emit_clicked();
            });
    }

    // Delete button: removes currently selected saved template.
    {
        let ctx_w = Rc::downgrade(ctx);
        ctx.meeting
            .breakout_template_delete_btn
            .connect_clicked(move |_| {
                let Some(c) = ctx_w.upgrade() else {
                    return;
                };
                let sel = c.meeting.breakout_template_dropdown.selected();
                if sel == 0 {
                    return;
                }
                let Some(tid) = c
                    .breakout_template_ids
                    .borrow()
                    .get((sel - 1) as usize)
                    .cloned()
                else {
                    return;
                };
                let deleted = {
                    let mut m = c.media.borrow_mut();
                    let ok = m.settings.delete_breakout_template(&tid);
                    if ok && m.persist_settings {
                        m.settings.save();
                    }
                    ok
                };
                if deleted {
                    c.meeting.breakout_template_name_entry.set_text("");
                    rebuild_breakout_template_dropdown(&c, None);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_protocol_aware_breakout_requests_for_bbb_vs_jitsi() {
        let draft = vec![" Design ".into(), "".into(), "Backend".into()];
        let assignments = vec![(1, "u1".into()), (3, "u2".into())];

        // BBB supports duration & free_join
        let bbb_req =
            build_create_breakout_request(3, &draft, 25, false, true, true, assignments.clone());
        assert_eq!(bbb_req.room_count, 3);
        assert_eq!(bbb_req.duration_minutes, 25);
        assert!(!bbb_req.free_join);
        assert!(!bbb_req.record);
        assert_eq!(bbb_req.room_names, vec!["Design", "", "Backend"]);
        assert_eq!(bbb_req.assignments, assignments);

        // Jitsi supports room_count, room_names, assignments, but NOT duration or free_join
        let jitsi_req =
            build_create_breakout_request(3, &draft, 25, false, false, false, assignments.clone());
        assert_eq!(jitsi_req.room_count, 3);
        assert_eq!(jitsi_req.duration_minutes, 0);
        assert!(jitsi_req.free_join);
        assert!(!jitsi_req.record);
        assert_eq!(jitsi_req.room_names, vec!["Design", "", "Backend"]);

        // All-blank draft emits empty room_names so servers use default room naming
        let blank_req = build_create_breakout_request(
            2,
            &["  ".into(), "".into()],
            15,
            true,
            true,
            true,
            vec![],
        );
        assert!(blank_req.room_names.is_empty());
    }

    #[test]
    fn display_room_label_uses_custom_name_or_fallback() {
        let draft = vec!["Design".into(), "   ".into(), "QA".into()];
        assert_eq!(display_room_label(1, &draft, "Room 1"), "Design");
        assert_eq!(display_room_label(2, &draft, "Room 2"), "Room 2");
        assert_eq!(display_room_label(3, &draft, "Room 3"), "QA");
        assert_eq!(display_room_label(4, &draft, "Room 4"), "Room 4");
    }
}
