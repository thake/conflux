//! Pure-core multi-choice poll option planner and GTK4 Polls composer wiring
//! (shared across BigBlueButton 3.0/4.0, Jitsi Meet, and MatrixRTC / Element Call).

use super::context::AppContext;
use crate::i18n::{tr, tr_fmt};
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Entry, Orientation};
use std::rc::Rc;

pub(crate) const MIN_CUSTOM_POLL_OPTIONS: usize = 2;
pub(crate) const MAX_CUSTOM_POLL_OPTIONS: usize = 8;

/// Normalizes custom poll option inputs into a deduplicated (case-insensitive), trimmed list
/// capped at [`MAX_CUSTOM_POLL_OPTIONS`]. When fewer than 2 non-empty custom options are entered,
/// falls back to the quick Yes/No pair (`[yes_label, no_label]`).
pub(crate) fn build_poll_options(
    raw_entries: &[String],
    yes_label: &str,
    no_label: &str,
) -> Vec<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for raw in raw_entries {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if cleaned
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(t))
        {
            continue;
        }
        cleaned.push(t.to_string());
        if cleaned.len() >= MAX_CUSTOM_POLL_OPTIONS {
            break;
        }
    }
    if cleaned.len() >= MIN_CUSTOM_POLL_OPTIONS {
        cleaned
    } else {
        vec![yes_label.to_string(), no_label.to_string()]
    }
}

/// Returns `true` when at least 2 distinct non-empty custom options have been entered.
pub(crate) fn has_custom_poll_options(raw_entries: &[String]) -> bool {
    let mut unique: Vec<&str> = Vec::new();
    for raw in raw_entries {
        let t = raw.trim();
        if !t.is_empty() && !unique.iter().any(|e| e.eq_ignore_ascii_case(t)) {
            unique.push(t);
            if unique.len() >= MIN_CUSTOM_POLL_OPTIONS {
                return true;
            }
        }
    }
    false
}

/// Collects the current text values of all custom option `Entry` rows inside `poll_custom_options_list`.
pub(crate) fn collect_custom_poll_option_texts(list: &gtk4::ListBox) -> Vec<String> {
    let mut out = Vec::new();
    let mut child = list.first_child();
    while let Some(w) = child {
        if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>()
            && let Some(hbox) = lbr.child().and_downcast::<GtkBox>()
            && let Some(entry) = hbox.first_child().and_downcast::<Entry>()
        {
            out.push(entry.text().to_string());
        }
        child = w.next_sibling();
    }
    out
}

/// Synchronizes the Start Poll button label (`"Start Poll"` vs `"Start Yes/No"`),
/// `"+ Add option"` sensitivity, and per-row remove button visibility.
pub(crate) fn sync_poll_composer_ui(ctx: &AppContext) {
    let list = &ctx.meeting.poll_custom_options_list;
    let texts = collect_custom_poll_option_texts(list);
    let count = texts.len();
    let key = if has_custom_poll_options(&texts) {
        "polls.start_custom"
    } else {
        "polls.start_yn"
    };
    ctx.meeting.poll_start_yn_btn.set_label(&tr(key));
    ctx.meeting
        .poll_add_option_btn
        .set_sensitive(count < MAX_CUSTOM_POLL_OPTIONS);

    let mut idx = 1usize;
    let mut child = list.first_child();
    while let Some(w) = child {
        if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>()
            && let Some(hbox) = lbr.child().and_downcast::<GtkBox>()
        {
            let idx_s = idx.to_string();
            let ph = tr_fmt("polls.option_n", &[("n", &idx_s)]);
            if let Some(entry) = hbox.first_child().and_downcast::<Entry>() {
                entry.set_placeholder_text(Some(&ph));
                entry.update_property(&[gtk4::accessible::Property::Label(&ph)]);
            }
            if let Some(rm_btn) = hbox.last_child().and_downcast::<Button>() {
                rm_btn.set_visible(count > MIN_CUSTOM_POLL_OPTIONS);
            }
        }
        idx += 1;
        child = w.next_sibling();
    }
}

pub(crate) fn append_poll_option_row(ctx: &Rc<AppContext>, initial_text: &str) {
    append_option_row(ctx, initial_text);
}

pub(crate) fn sync_poll_start_button_label(ctx: &AppContext) {
    sync_poll_composer_ui(ctx);
}

fn append_option_row(ctx: &Rc<AppContext>, initial_text: &str) {
    let list = &ctx.meeting.poll_custom_options_list;
    let row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .margin_top(2)
        .margin_bottom(2)
        .build();
    let entry = Entry::builder()
        .enable_emoji_completion(true)
        .hexpand(true)
        .build();
    if !initial_text.is_empty() {
        entry.set_text(initial_text);
    }
    let rm_btn = Button::builder()
        .tooltip_text("Remove option")
        .css_classes(["flat"])
        .visible(false)
        .build();
    crate::icons::set_button_portable_icon(&rm_btn, "window-close-symbolic");
    rm_btn.update_property(&[gtk4::accessible::Property::Label("Remove option")]);
    row.append(&entry);
    row.append(&rm_btn);
    list.append(&row);

    let ctx_ch = Rc::downgrade(ctx);
    entry.connect_changed(move |_| {
        if let Some(c) = ctx_ch.upgrade() {
            sync_poll_composer_ui(&c);
        }
    });
    let start_btn = ctx.meeting.poll_start_yn_btn.clone();
    let ctx_act = Rc::downgrade(ctx);
    let row_act = row.downgrade();
    entry.connect_activate(move |_| {
        let Some(c) = ctx_act.upgrade() else {
            return;
        };
        let raw = collect_custom_poll_option_texts(&c.meeting.poll_custom_options_list);
        let filled_count = raw.iter().filter(|s| !s.trim().is_empty()).count();
        // Pressing Enter while only 1 custom option is filled should advance focus to the
        // first blank option entry instead of silently discarding it and starting Yes/No.
        if filled_count == 1 {
            let mut ch = c.meeting.poll_custom_options_list.first_child();
            while let Some(w) = ch {
                if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>()
                    && let Some(hbox) = lbr.child().and_downcast::<GtkBox>()
                    && let Some(e) = hbox.first_child().and_downcast::<Entry>()
                    && e.text().trim().is_empty()
                {
                    e.grab_focus();
                    return;
                }
                ch = w.next_sibling();
            }
            let _ = &row_act;
        }
        start_btn.emit_clicked();
    });

    let ctx_rm = Rc::downgrade(ctx);
    let row_w = row.downgrade();
    rm_btn.connect_clicked(move |_| {
        let Some(c) = ctx_rm.upgrade() else {
            return;
        };
        if let Some(hbox) = row_w.upgrade()
            && let Some(lbr) = hbox.parent()
        {
            c.meeting.poll_custom_options_list.remove(&lbr);
            sync_poll_composer_ui(&c);
        }
    });
}

/// Resets the custom poll option inputs back to 2 blank rows and collapses the expander.
pub(crate) fn reset_poll_composer_options(ctx: &Rc<AppContext>) {
    let list = &ctx.meeting.poll_custom_options_list;
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    for _ in 0..MIN_CUSTOM_POLL_OPTIONS {
        append_option_row(ctx, "");
    }
    ctx.meeting.poll_options_expander.set_expanded(false);
    sync_poll_composer_ui(ctx);
}

/// Wires the custom poll options list and `"+ Add option"` button.
pub(crate) fn wire_poll_composer(ctx: &Rc<AppContext>) {
    reset_poll_composer_options(ctx);
    let ctx_w = Rc::downgrade(ctx);
    ctx.meeting.poll_add_option_btn.connect_clicked(move |_| {
        let Some(c) = ctx_w.upgrade() else {
            return;
        };
        let cur = collect_custom_poll_option_texts(&c.meeting.poll_custom_options_list).len();
        if cur < MAX_CUSTOM_POLL_OPTIONS {
            append_option_row(&c, "");
            sync_poll_composer_ui(&c);
            if let Some(last) = c.meeting.poll_custom_options_list.last_child()
                && let Some(lbr) = last.downcast_ref::<gtk4::ListBoxRow>()
                && let Some(hbox) = lbr.child().and_downcast::<GtkBox>()
                && let Some(entry) = hbox.first_child().and_downcast::<Entry>()
            {
                entry.grab_focus();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_options_builder_dedups_trims_caps_and_falls_back_to_yes_no() {
        assert_eq!(
            build_poll_options(&["".into(), "  ".into()], "Yes", "No"),
            vec!["Yes", "No"]
        );
        assert_eq!(
            build_poll_options(&["Only One".into(), "only one".into()], "Yes", "No"),
            vec!["Yes", "No"]
        );
        assert!(!has_custom_poll_options(&["Only One".into()]));

        let opts = build_poll_options(
            &[
                " 🚀 Ship today ".into(),
                "🧪 More testing".into(),
                "🚀 ship today".into(),
                "  ".into(),
                "📅 Next week".into(),
            ],
            "Yes",
            "No",
        );
        assert_eq!(
            opts,
            vec!["🚀 Ship today", "🧪 More testing", "📅 Next week"]
        );
        assert!(has_custom_poll_options(&opts));

        let many: Vec<String> = (1..=12).map(|i| format!("Choice {i}")).collect();
        assert_eq!(
            build_poll_options(&many, "Yes", "No").len(),
            MAX_CUSTOM_POLL_OPTIONS
        );
    }
}
