//! Pure-core breakout room template planner, protocol-aware create-request builder,
//! localized breakout room metadata formatter, and GTK4 Breakouts sidebar template/options wiring.

use super::context::AppContext;
use crate::config::BreakoutRoomTemplate;
use crate::i18n::{tr, tr_fmt};
use crate::state::format_breakout_countdown;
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

/// Generates a unique copy name (`"{base} ({suffix})"`, `"{base} ({suffix} 2)"`, ...)
/// that does not collide (case-insensitively) with any existing template name.
pub(crate) fn next_copy_template_name(
    base: &str,
    suffix: &str,
    existing: &[BreakoutRoomTemplate],
) -> String {
    let clean_base = base.trim();
    let clean_suffix = suffix.trim();
    let first = format!("{clean_base} ({clean_suffix})");
    if !existing.iter().any(|t| t.name.eq_ignore_ascii_case(&first)) {
        return first;
    }
    for n in 2u32..=99 {
        let cand = format!("{clean_base} ({clean_suffix} {n})");
        if !existing.iter().any(|t| t.name.eq_ignore_ascii_case(&cand)) {
            return cand;
        }
    }
    format!("{clean_base} ({clean_suffix} +)")
}

/// Pure-core decision for the template Save/Update button:
/// returns `(is_sensitive, is_update)`.
///
/// - Sensitive when `entry_text` is non-empty OR a saved template is currently selected.
/// - `is_update == true` when the effective target name matches an existing saved template
///   (case-insensitive), signaling an in-place update rather than creating a brand-new template.
pub(crate) fn template_save_action_state(
    entry_text: &str,
    selected_template_name: Option<&str>,
    existing_templates: &[BreakoutRoomTemplate],
) -> (bool, bool) {
    let trimmed = entry_text.trim();
    let effective = if !trimmed.is_empty() {
        trimmed
    } else if let Some(sel) = selected_template_name {
        sel.trim()
    } else {
        ""
    };
    if effective.is_empty() {
        return (false, false);
    }
    let matches_existing = existing_templates
        .iter()
        .any(|t| t.name.eq_ignore_ascii_case(effective));
    (true, matches_existing)
}

/// Pure-core formatter for a breakout room's participant count and optional timer suffix.
pub(crate) fn format_breakout_room_meta_with(
    participant_count: usize,
    rem_secs: Option<u64>,
    duration_secs: u32,
    one_label: &str,
    many_template: &str,
    time_left_template: &str,
    closing_label: &str,
) -> String {
    let people = if participant_count == 1 {
        one_label.to_string()
    } else {
        many_template.replace("{n}", &participant_count.to_string())
    };
    let time_part = match rem_secs {
        Some(0) => closing_label.to_string(),
        Some(s) => time_left_template.replace("{time}", &format_breakout_countdown(s)),
        None if duration_secs > 0 => format!("{}m", duration_secs / 60),
        None => String::new(),
    };
    if time_part.is_empty() {
        people
    } else {
        format!("{people} · {time_part}")
    }
}

/// Formats localized participant count + optional remaining countdown / duration for a breakout
/// room row (shared by initial render in `collaboration.rs` and 1s ticker in `polling.rs`).
pub(crate) fn format_breakout_room_meta(
    participant_count: usize,
    rem_secs: Option<u64>,
    duration_secs: u32,
) -> String {
    format_breakout_room_meta_with(
        participant_count,
        rem_secs,
        duration_secs,
        &tr("breakouts.participant_one"),
        &tr("breakouts.participant_many"),
        &tr("breakouts.time_left"),
        &tr("breakouts.closing"),
    )
}

/// Pure-core builder projecting UI breakout options into a protocol-compliant
/// [`CreateBreakoutRoomsRequest`].
///
/// - `record` is ALWAYS `false` (Conflux never enables meeting recording).
/// - `duration_minutes` is included only when `supports_duration` is `true` (BBB 3.0/4.0),
///   otherwise `0` (Jitsi Prosody has no breakout timer).
/// - `free_join` is respected only when `supports_free_join` is `true` (BBB 3.0/4.0),
///   otherwise `true`.
/// - `room_names` is trimmed per room (preserving full UTF-8 / emojis); if every room name is
///   blank, emits `Vec::new()` so servers apply localized default room names (`isDefaultName: true`).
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
            duration_minutes.min(1440)
        } else {
            0
        },
        free_join: if supports_free_join { free_join } else { true },
        record: false,
        room_names: names,
        assignments,
    }
}

fn selected_template_name(ctx: &AppContext) -> Option<String> {
    let sel = ctx.meeting.breakout_template_dropdown.selected();
    if sel == 0 {
        return None;
    }
    let tid = ctx
        .breakout_template_ids
        .borrow()
        .get((sel - 1) as usize)
        .cloned()?;
    ctx.media
        .borrow()
        .settings
        .breakout_templates
        .iter()
        .find(|t| t.id == tid)
        .map(|t| t.name.clone())
}

/// Keeps the template Save/Update button label & sensitivity aligned with the name entry
/// and currently selected template.
pub(crate) fn sync_template_save_button_state(ctx: &AppContext) {
    let entry_txt = ctx.meeting.breakout_template_name_entry.text().to_string();
    let sel_name = selected_template_name(ctx);
    let templates = ctx.media.borrow().settings.breakout_templates.clone();
    let (sensitive, is_update) =
        template_save_action_state(&entry_txt, sel_name.as_deref(), &templates);
    ctx.meeting
        .breakout_template_save_btn
        .set_sensitive(sensitive);
    crate::ui_helpers::set_ellipsizing_button_text(
        &ctx.meeting.breakout_template_save_btn,
        &tr(if is_update {
            "breakouts.template_update"
        } else {
            "breakouts.template_save"
        }),
    );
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
        .breakout_template_duplicate_btn
        .set_sensitive(target_idx > 0);
    ctx.meeting
        .breakout_template_delete_btn
        .set_sensitive(target_idx > 0);
    ctx.programmatic_breakout_tpl.set(false);
    sync_template_save_button_state(ctx);
}

/// Rebuilds the `1..=room_count` custom room-name `Entry` rows inside `breakout_names_list`.
pub(crate) fn rebuild_breakout_room_name_rows(ctx: &Rc<AppContext>) {
    let list = &ctx.meeting.breakout_names_list;
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    ctx.sync_breakout_phase_visibility();
    let rooms_active = !ctx.media.borrow().active_breakout_rooms.is_empty();
    if !ctx.can_breakout_control.get() || rooms_active {
        return;
    }

    let room_count = ctx
        .meeting
        .breakout_room_count_spin
        .value_as_int()
        .clamp(1, 24) as u32;
    let snapshot = {
        let mut m = ctx.media.borrow_mut();
        normalize_room_names_draft(&mut m.breakout_room_names, room_count);
        m.breakout_room_names.clone()
    };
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
        let seq_s = seq.to_string();
        let entry = Entry::builder()
            .placeholder_text(tr_fmt("breakouts.room_n", &[("n", &seq_s)]))
            .enable_emoji_completion(true)
            .width_chars(8)
            .hexpand(true)
            .build();
        entry.update_property(&[gtk4::accessible::Property::Label(&tr_fmt(
            "breakouts.room_name_a11y",
            &[("n", &seq_s)],
        ))]);
        if let Some(val) = snapshot.get(idx)
            && !val.is_empty()
        {
            entry.set_text(val);
        }
        let ctx_w = Rc::downgrade(ctx);
        entry.connect_changed(move |e| {
            if let Some(c) = ctx_w.upgrade() {
                {
                    let mut m = c.media.borrow_mut();
                    if idx < m.breakout_room_names.len() {
                        m.breakout_room_names[idx] = e.text().to_string();
                    }
                }
                // In-place DropDown model sync avoids tearing down Assign Attendees rows on every keystroke.
                super::breakout_assign::sync_breakout_assignment_room_labels(&c);
            }
        });
        row.append(&num_lbl);
        row.append(&entry);
        list.append(&row);
    }
}

/// Wires the saved breakout templates dropdown, Save/Update & Delete buttons, and initial state.
pub(crate) fn wire_breakout_templates_and_options(ctx: &Rc<AppContext>) {
    let default_mins = ctx
        .media
        .borrow()
        .settings
        .breakout_default_minutes
        .min(1440);
    ctx.meeting
        .breakout_duration_spin
        .set_value(f64::from(default_mins));
    rebuild_breakout_template_dropdown(ctx, None);
    rebuild_breakout_room_name_rows(ctx);

    // Keep Save/Update button label & sensitivity live as the user types a template name.
    {
        let ctx_w = Rc::downgrade(ctx);
        ctx.meeting
            .breakout_template_name_entry
            .connect_changed(move |_| {
                if let Some(c) = ctx_w.upgrade() {
                    sync_template_save_button_state(&c);
                }
            });
    }

    // Selecting a saved template applies its room count + room names immediately;
    // selecting "Custom Rooms" (0) clears the template name so the previous template isn't
    // accidentally overwritten on Save.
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
                    .breakout_template_duplicate_btn
                    .set_sensitive(sel > 0);
                c.meeting
                    .breakout_template_delete_btn
                    .set_sensitive(sel > 0);
                if sel == 0 {
                    c.meeting.breakout_template_name_entry.set_text("");
                    sync_template_save_button_state(&c);
                    return;
                }
                let tpl_id = c
                    .breakout_template_ids
                    .borrow()
                    .get((sel - 1) as usize)
                    .cloned();
                let Some(tid) = tpl_id else {
                    sync_template_save_button_state(&c);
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
                    let has_custom_names = tpl.room_names.iter().any(|n| !n.trim().is_empty());
                    {
                        let mut m = c.media.borrow_mut();
                        m.breakout_room_names = tpl.room_names.clone();
                        normalize_room_names_draft(&mut m.breakout_room_names, tpl.room_count);
                    }
                    c.meeting
                        .breakout_room_count_spin
                        .set_value(f64::from(tpl.room_count.clamp(1, 24)));
                    if has_custom_names {
                        c.meeting.breakout_names_expander.set_expanded(true);
                    }
                    rebuild_breakout_room_name_rows(&c);
                    super::breakout_assign::rebuild_breakout_assignment_panel(&c);
                }
                sync_template_save_button_state(&c);
            });
    }

    // Save/Update button: upserts current room count + custom room names into UserSettings.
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
                    if let Some(existing) = selected_template_name(&c) {
                        name = existing;
                    } else {
                        c.meeting.breakout_template_name_entry.grab_focus();
                        return;
                    }
                }
                c.meeting.breakout_room_count_spin.update();
                let count = c
                    .meeting
                    .breakout_room_count_spin
                    .value_as_int()
                    .clamp(1, 24) as u32;
                let names = c.media.borrow().breakout_room_names.clone();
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
                if save_btn_enter.is_sensitive() {
                    save_btn_enter.emit_clicked();
                }
            });
    }

    // Duplicate button: clones the currently selected saved template under a unique Copy name.
    {
        let ctx_w = Rc::downgrade(ctx);
        ctx.meeting
            .breakout_template_duplicate_btn
            .connect_clicked(move |_| {
                let Some(c) = ctx_w.upgrade() else {
                    return;
                };
                let Some(src_name) = selected_template_name(&c) else {
                    return;
                };
                c.meeting.breakout_room_count_spin.update();
                let count = c
                    .meeting
                    .breakout_room_count_spin
                    .value_as_int()
                    .clamp(1, 24) as u32;
                let names = c.media.borrow().breakout_room_names.clone();
                let copy_suffix = tr("breakouts.template_copy_suffix");
                let copied = {
                    let mut m = c.media.borrow_mut();
                    let new_name = next_copy_template_name(
                        &src_name,
                        &copy_suffix,
                        &m.settings.breakout_templates,
                    );
                    let res = m.settings.save_breakout_template(&new_name, count, &names);
                    if res.is_some() && m.persist_settings {
                        m.settings.save();
                    }
                    res
                };
                if let Some(tpl) = copied {
                    c.meeting.breakout_template_name_entry.set_text(&tpl.name);
                    rebuild_breakout_template_dropdown(&c, Some(&tpl.id));
                    c.meeting.breakout_template_name_entry.grab_focus();
                    c.show_toast(
                        &tr_fmt("breakouts.template_saved", &[("name", &tpl.name)]),
                        3,
                    );
                }
            });
    }

    // Delete button: removes currently selected saved template (keeps draft names so user can
    // re-save immediately on misclick) and shows a confirmation toast.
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
                let deleted_name = {
                    let mut m = c.media.borrow_mut();
                    let name = m
                        .settings
                        .breakout_templates
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| t.name.clone());
                    let ok = m.settings.delete_breakout_template(&tid);
                    if ok && m.persist_settings {
                        m.settings.save();
                    }
                    ok.then_some(name).flatten()
                };
                if let Some(name) = deleted_name {
                    c.meeting.breakout_template_name_entry.set_text("");
                    rebuild_breakout_template_dropdown(&c, None);
                    c.show_toast(&tr_fmt("breakouts.template_deleted", &[("name", &name)]), 3);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_protocol_aware_breakout_requests_for_bbb_vs_jitsi_including_emojis() {
        let draft = vec![" 🚀 Design ".into(), "".into(), "👩‍💻 Backend".into()];
        let assignments = vec![(1, "u1".into()), (3, "u2".into())];

        // BBB supports duration & free_join
        let bbb_req =
            build_create_breakout_request(3, &draft, 25, false, true, true, assignments.clone());
        assert_eq!(bbb_req.room_count, 3);
        assert_eq!(bbb_req.duration_minutes, 25);
        assert!(!bbb_req.free_join);
        assert!(!bbb_req.record);
        assert_eq!(bbb_req.room_names, vec!["🚀 Design", "", "👩‍💻 Backend"]);
        assert_eq!(bbb_req.assignments, assignments);

        // Jitsi supports room_count, room_names (with emojis), assignments, but NOT duration/free_join
        let jitsi_req =
            build_create_breakout_request(3, &draft, 25, false, false, false, assignments.clone());
        assert_eq!(jitsi_req.room_count, 3);
        assert_eq!(jitsi_req.duration_minutes, 0);
        assert!(jitsi_req.free_join);
        assert!(!jitsi_req.record);
        assert_eq!(jitsi_req.room_names, vec!["🚀 Design", "", "👩‍💻 Backend"]);

        // Unlimited duration (0) is preserved for protocol-level maximum resolution
        let unlimited_req = build_create_breakout_request(2, &[], 0, true, true, true, vec![]);
        assert_eq!(unlimited_req.duration_minutes, 0);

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
    fn display_room_label_uses_custom_emoji_name_or_fallback() {
        let draft = vec!["🎨 Design".into(), "   ".into(), "🧪 QA".into()];
        assert_eq!(display_room_label(1, &draft, "Room 1"), "🎨 Design");
        assert_eq!(display_room_label(2, &draft, "Room 2"), "Room 2");
        assert_eq!(display_room_label(3, &draft, "Room 3"), "🧪 QA");
        assert_eq!(display_room_label(4, &draft, "Room 4"), "Room 4");
    }

    #[test]
    fn template_save_action_state_distinguishes_disabled_save_and_update() {
        let existing = vec![BreakoutRoomTemplate {
            id: "t1".into(),
            name: "🚀 Sprint".into(),
            room_count: 3,
            room_names: vec![],
        }];
        assert_eq!(
            template_save_action_state("", None, &existing),
            (false, false)
        );
        assert_eq!(
            template_save_action_state("   ", None, &existing),
            (false, false)
        );
        assert_eq!(
            template_save_action_state("New Plan", None, &existing),
            (true, false)
        );
        assert_eq!(
            template_save_action_state("🚀 sprint", None, &existing),
            (true, true)
        );
        assert_eq!(
            template_save_action_state("", Some("🚀 Sprint"), &existing),
            (true, true)
        );
    }

    #[test]
    fn format_breakout_room_meta_handles_singular_plural_countdown_and_untimed() {
        let fmt = |n, rem, dur| {
            format_breakout_room_meta_with(
                n,
                rem,
                dur,
                "1 participant",
                "{n} participants",
                "{time} left",
                "Closing…",
            )
        };
        // Untimed (Jitsi): no "0m" suffix
        assert_eq!(fmt(1, None, 0), "1 participant");
        assert_eq!(fmt(0, None, 0), "0 participants");
        assert_eq!(fmt(3, None, 0), "3 participants");
        // Timed (BBB)
        assert_eq!(fmt(1, Some(125), 300), "1 participant · 02:05 left");
        assert_eq!(fmt(2, Some(0), 300), "2 participants · Closing…");
        assert_eq!(fmt(4, None, 900), "4 participants · 15m");
    }

    #[test]
    fn next_copy_template_name_avoids_case_insensitive_collisions() {
        let mut existing = vec![BreakoutRoomTemplate {
            id: "t1".into(),
            name: "🚀 Sprint".into(),
            room_count: 3,
            room_names: vec![],
        }];
        let c1 = next_copy_template_name("🚀 Sprint", "Copy", &existing);
        assert_eq!(c1, "🚀 Sprint (Copy)");
        existing.push(BreakoutRoomTemplate {
            id: "t2".into(),
            name: "🚀 sprint (copy)".into(),
            room_count: 3,
            room_names: vec![],
        });
        let c2 = next_copy_template_name("🚀 Sprint", "Copy", &existing);
        assert_eq!(c2, "🚀 Sprint (Copy 2)");
    }
}
