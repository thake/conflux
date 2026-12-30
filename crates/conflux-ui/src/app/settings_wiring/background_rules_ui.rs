//! Settings -> Background UI section for ordered Auto-Assign Virtual Background Rules.

use crate::app::background_rules::{
    add_background_rule, background_effect_display_label, delete_background_rule,
    move_background_rule, reapply_for_current_ui_state,
};
use crate::app::context::AppContext;
use crate::config::BackgroundRuleScope;
use crate::i18n::{tr, tr_fmt};
use conflux_media::{
    BackgroundEffect, BackgroundPreset, validate_background_image, validate_background_video,
};
use gtk4::gio;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, DropDown, Entry, Label, Orientation, Separator, StringList};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

pub(crate) struct BgRulesWidgets {
    pub(crate) root: GtkBox,
    pub(crate) pattern_entry: Entry,
    pub(crate) scope_dropdown: DropDown,
    pub(crate) effect_dropdown: DropDown,
    pub(crate) browse_btn: Button,
    pub(crate) add_btn: Button,
    pub(crate) custom_path_lbl: Label,
    pub(crate) rules_list: GtkBox,
    pub(crate) pending_custom_image: Rc<RefCell<Option<PathBuf>>>,
}

pub(crate) fn build_bg_rules_section() -> BgRulesWidgets {
    let root = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();
    root.append(&Separator::new(Orientation::Horizontal));
    root.append(
        &Label::builder()
            .label(tr("settings.bg_rules_heading"))
            .css_classes(["heading"])
            .xalign(0.0)
            .margin_top(4)
            .build(),
    );
    root.append(
        &Label::builder()
            .label(tr("settings.bg_rules_hint"))
            .css_classes(["dim-label", "chat-time"])
            .wrap(true)
            .xalign(0.0)
            .build(),
    );

    let pattern_entry = Entry::builder()
        .placeholder_text(tr("settings.bg_rules_pattern_placeholder"))
        .hexpand(true)
        .build();

    let scope_labels = [
        tr("settings.bg_rule_scope_any"),
        tr("settings.bg_rule_scope_conference"),
        tr("settings.bg_rule_scope_breakout"),
    ];
    let scope_refs: Vec<&str> = scope_labels.iter().map(String::as_str).collect();
    let scope_dropdown = DropDown::new(Some(StringList::new(&scope_refs)), gtk4::Expression::NONE);
    scope_dropdown.set_selected(0);

    let eff_labels = [
        tr("settings.bg_off"),
        tr("settings.bg_soft"),
        tr("settings.bg_strong"),
        tr("settings.bg_office"),
        tr("settings.bg_studio"),
        tr("settings.bg_gradient"),
        tr("settings.bg_custom"),
        tr("settings.bg_aurora"),
        tr("settings.bg_studio_motion"),
        tr("settings.bg_custom_video"),
    ];
    let eff_refs: Vec<&str> = eff_labels.iter().map(String::as_str).collect();
    let effect_dropdown = crate::meeting_view::make_ellipsizing_dropdown(&eff_refs, 24);
    effect_dropdown.set_hexpand(true);
    effect_dropdown.set_selected(3); // Modern Office default for new rules

    let browse_btn = Button::builder()
        .label(tr("settings.bg_choose"))
        .halign(gtk4::Align::Start)
        .visible(false)
        .build();

    let add_btn = Button::builder()
        .label(tr("settings.bg_rules_add"))
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();

    let row1 = GtkBox::new(Orientation::Horizontal, 6);
    row1.append(&pattern_entry);
    row1.append(&add_btn);

    let row2 = GtkBox::new(Orientation::Horizontal, 6);
    row2.append(&scope_dropdown);
    row2.append(&effect_dropdown);

    let custom_path_lbl = Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .visible(false)
        .ellipsize(gtk4::pango::EllipsizeMode::Middle)
        .css_classes(["dim-label", "chat-time"])
        .build();

    let browse_row = GtkBox::new(Orientation::Horizontal, 6);
    browse_row.append(&browse_btn);
    browse_row.append(&custom_path_lbl);

    let rules_list = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .margin_top(4)
        .build();

    root.append(&row1);
    root.append(&row2);
    root.append(&browse_row);
    root.append(&rules_list);

    BgRulesWidgets {
        root,
        pattern_entry,
        scope_dropdown,
        effect_dropdown,
        browse_btn,
        add_btn,
        custom_path_lbl,
        rules_list,
        pending_custom_image: Rc::new(RefCell::new(None)),
    }
}

fn scope_from_idx(idx: u32) -> BackgroundRuleScope {
    match idx {
        1 => BackgroundRuleScope::Conference,
        2 => BackgroundRuleScope::Breakout,
        _ => BackgroundRuleScope::Any,
    }
}

fn scope_label(scope: BackgroundRuleScope) -> String {
    match scope {
        BackgroundRuleScope::Any => tr("settings.bg_rule_scope_any"),
        BackgroundRuleScope::Conference => tr("settings.bg_rule_scope_conference"),
        BackgroundRuleScope::Breakout => tr("settings.bg_rule_scope_breakout"),
    }
}

fn effect_key_from_composer(idx: u32, custom: Option<&PathBuf>) -> Option<String> {
    let eff = match idx {
        0 => BackgroundEffect::Off,
        1 => BackgroundEffect::SoftBlur,
        2 => BackgroundEffect::StrongBlur,
        3 => BackgroundEffect::Preset(BackgroundPreset::ModernOffice),
        4 => BackgroundEffect::Preset(BackgroundPreset::WarmStudio),
        5 => BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
        6 => BackgroundEffect::Image(custom?.clone()),
        7 => BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora),
        8 => BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio),
        9 => BackgroundEffect::Video(custom?.clone()),
        _ => return None,
    };
    Some(eff.as_key())
}

pub(crate) fn rebuild_bg_rules_list(ctx: &Rc<AppContext>) {
    let list = &ctx.settings.bg_rules.rules_list;
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    let rules = ctx.media.borrow().settings.background_rules.clone();
    if rules.is_empty() {
        list.append(
            &Label::builder()
                .label(tr("settings.bg_rules_empty"))
                .xalign(0.0)
                .css_classes(["dim-label", "chat-time"])
                .build(),
        );
        return;
    }

    let total = rules.len();
    for (idx, rule) in rules.into_iter().enumerate() {
        let row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .css_classes(["help-protocol-card"])
            .build();
        let text_col = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .build();
        text_col.append(
            &Label::builder()
                .label(format!(
                    "{}  →  {}",
                    rule.pattern,
                    background_effect_display_label(&rule.background_effect)
                ))
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build(),
        );
        text_col.append(
            &Label::builder()
                .label(scope_label(rule.scope))
                .xalign(0.0)
                .css_classes(["dim-label", "chat-time"])
                .build(),
        );

        let up_tip = tr("settings.bg_rule_move_up");
        let up_btn = Button::builder()
            .tooltip_text(&up_tip)
            .sensitive(idx > 0)
            .valign(gtk4::Align::Center)
            .build();
        crate::icons::set_button_portable_icon(&up_btn, "go-up-symbolic");
        up_btn.update_property(&[gtk4::accessible::Property::Label(&up_tip)]);
        let down_tip = tr("settings.bg_rule_move_down");
        let down_btn = Button::builder()
            .tooltip_text(&down_tip)
            .sensitive(idx + 1 < total)
            .valign(gtk4::Align::Center)
            .build();
        crate::icons::set_button_portable_icon(&down_btn, "go-down-symbolic");
        down_btn.update_property(&[gtk4::accessible::Property::Label(&down_tip)]);
        let del_tip = tr("settings.bg_rule_delete");
        let del_btn = Button::builder()
            .tooltip_text(&del_tip)
            .valign(gtk4::Align::Center)
            .build();
        crate::icons::set_button_portable_icon(&del_btn, "user-trash-symbolic");
        del_btn.update_property(&[gtk4::accessible::Property::Label(&del_tip)]);

        {
            let ctx_c = Rc::clone(ctx);
            up_btn.connect_clicked(move |_| {
                {
                    let mut m = ctx_c.media.borrow_mut();
                    if move_background_rule(&mut m.settings.background_rules, idx, -1)
                        && m.persist_settings
                    {
                        m.settings.save();
                    }
                }
                rebuild_bg_rules_list(&ctx_c);
                reapply_for_current_ui_state(&ctx_c, false);
            });
        }
        {
            let ctx_c = Rc::clone(ctx);
            down_btn.connect_clicked(move |_| {
                {
                    let mut m = ctx_c.media.borrow_mut();
                    if move_background_rule(&mut m.settings.background_rules, idx, 1)
                        && m.persist_settings
                    {
                        m.settings.save();
                    }
                }
                rebuild_bg_rules_list(&ctx_c);
                reapply_for_current_ui_state(&ctx_c, false);
            });
        }
        {
            let ctx_c = Rc::clone(ctx);
            let rule_id = rule.id.clone();
            del_btn.connect_clicked(move |_| {
                {
                    let mut m = ctx_c.media.borrow_mut();
                    if delete_background_rule(&mut m.settings.background_rules, &rule_id)
                        && m.persist_settings
                    {
                        m.settings.save();
                    }
                }
                rebuild_bg_rules_list(&ctx_c);
                reapply_for_current_ui_state(&ctx_c, false);
            });
        }

        row.append(&text_col);
        row.append(&up_btn);
        row.append(&down_btn);
        row.append(&del_btn);
        list.append(&row);
    }
}

pub(crate) fn wire_bg_rules_ui(ctx: &Rc<AppContext>) {
    rebuild_bg_rules_list(ctx);

    let sync_add_sensitivity = {
        let ctx_c = Rc::clone(ctx);
        Rc::new(move || {
            let w = &ctx_c.settings.bg_rules;
            let has_pat = !w.pattern_entry.text().trim().is_empty();
            let sel = w.effect_dropdown.selected();
            let needs_file = sel == 6 || sel == 9;
            let has_file = w.pending_custom_image.borrow().is_some();
            w.add_btn
                .set_sensitive(has_pat && (!needs_file || has_file));
        })
    };

    {
        let sync = Rc::clone(&sync_add_sensitivity);
        ctx.settings
            .bg_rules
            .pattern_entry
            .connect_changed(move |_| {
                sync();
            });
    }

    let open_rule_file_picker = {
        let ctx_c = Rc::clone(ctx);
        let sync = Rc::clone(&sync_add_sensitivity);
        Rc::new(move |is_video: bool| {
            let filter = gtk4::FileFilter::new();
            if is_video {
                filter.set_name(Some(&tr("settings.bg_video_filter")));
                filter.add_mime_type("video/mp4");
                filter.add_mime_type("video/webm");
                filter.add_mime_type("video/quicktime");
                filter.add_mime_type("video/x-matroska");
            } else {
                filter.set_name(Some(&tr("settings.bg_image_filter")));
                filter.add_mime_type("image/png");
                filter.add_mime_type("image/jpeg");
                filter.add_mime_type("image/webp");
            }
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            let dialog = gtk4::FileDialog::builder()
                .title(if is_video {
                    tr("settings.bg_video_dialog_title")
                } else {
                    tr("settings.bg_dialog_title")
                })
                .filters(&filters)
                .build();
            let ctx_cb = Rc::clone(&ctx_c);
            let sync_cb = Rc::clone(&sync);
            let parent_win: gtk4::Window = if ctx_c.settings.window.is_visible() {
                ctx_c.settings.window.clone()
            } else {
                ctx_c.window.clone().upcast()
            };
            dialog.open(Some(&parent_win), gio::Cancellable::NONE, move |res| {
                let mut validation_err: Option<String> = None;
                let valid = if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    let check = if is_video {
                        validate_background_video(&path)
                    } else {
                        validate_background_image(&path)
                    };
                    match check {
                        Ok(_) => {
                            let fname = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(if is_video { "video" } else { "image" })
                                .to_string();
                            *ctx_cb.settings.bg_rules.pending_custom_image.borrow_mut() =
                                Some(path);
                            ctx_cb
                                .settings
                                .bg_rules
                                .custom_path_lbl
                                .remove_css_class("error");
                            ctx_cb.settings.bg_rules.custom_path_lbl.set_text(&fname);
                            ctx_cb.settings.bg_rules.custom_path_lbl.set_visible(true);
                            true
                        }
                        Err(e) => {
                            let key = if is_video {
                                "settings.bg_invalid_video"
                            } else {
                                "settings.bg_invalid_image"
                            };
                            validation_err = Some(tr_fmt(key, &[("err", &e)]));
                            false
                        }
                    }
                } else {
                    false
                };
                if let Some(err_msg) = validation_err {
                    *ctx_cb.settings.bg_rules.pending_custom_image.borrow_mut() = None;
                    ctx_cb
                        .settings
                        .bg_rules
                        .custom_path_lbl
                        .add_css_class("error");
                    ctx_cb.settings.bg_rules.custom_path_lbl.set_text(&err_msg);
                    ctx_cb.settings.bg_rules.custom_path_lbl.set_visible(true);
                } else if !valid
                    && ctx_cb
                        .settings
                        .bg_rules
                        .pending_custom_image
                        .borrow()
                        .is_none()
                {
                    ctx_cb.settings.bg_rules.effect_dropdown.set_selected(3);
                    ctx_cb.settings.bg_rules.browse_btn.set_visible(false);
                    ctx_cb.settings.bg_rules.custom_path_lbl.set_visible(false);
                }
                sync_cb();
            });
        })
    };

    {
        let open_picker = Rc::clone(&open_rule_file_picker);
        let dd = ctx.settings.bg_rules.effect_dropdown.clone();
        ctx.settings.bg_rules.browse_btn.connect_clicked(move |_| {
            open_picker(dd.selected() == 9);
        });
    }

    {
        let ctx_c = Rc::clone(ctx);
        let sync = Rc::clone(&sync_add_sensitivity);
        let open_picker = Rc::clone(&open_rule_file_picker);
        let last_file_sel = std::cell::Cell::new(0u32);
        ctx.settings
            .bg_rules
            .effect_dropdown
            .connect_selected_notify(move |dd| {
                let sel = dd.selected();
                if sel != 6 && sel != 9 {
                    ctx_c.settings.bg_rules.browse_btn.set_visible(false);
                    ctx_c.settings.bg_rules.custom_path_lbl.set_visible(false);
                    sync();
                    return;
                }
                let is_video = sel == 9;
                if last_file_sel.get() != 0 && last_file_sel.get() != sel {
                    *ctx_c.settings.bg_rules.pending_custom_image.borrow_mut() = None;
                }
                last_file_sel.set(sel);
                ctx_c.settings.bg_rules.browse_btn.set_label(&if is_video {
                    tr("settings.bg_choose_video")
                } else {
                    tr("settings.bg_choose")
                });
                ctx_c.settings.bg_rules.browse_btn.set_visible(true);
                if let Some(ref p) = *ctx_c.settings.bg_rules.pending_custom_image.borrow() {
                    let fname = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(if is_video { "video" } else { "image" });
                    ctx_c.settings.bg_rules.custom_path_lbl.set_text(fname);
                    ctx_c.settings.bg_rules.custom_path_lbl.set_visible(true);
                    sync();
                    return;
                }
                open_picker(is_video);
            });
    }

    {
        let ctx_c = Rc::clone(ctx);
        let sync = Rc::clone(&sync_add_sensitivity);
        ctx.settings.bg_rules.add_btn.connect_clicked(move |_| {
            let w = &ctx_c.settings.bg_rules;
            let pat = w.pattern_entry.text().to_string();
            let scope = scope_from_idx(w.scope_dropdown.selected());
            let eff_key = effect_key_from_composer(
                w.effect_dropdown.selected(),
                w.pending_custom_image.borrow().as_ref(),
            );
            let Some(eff_key) = eff_key else {
                return;
            };
            let added = {
                let mut m = ctx_c.media.borrow_mut();
                let ok =
                    add_background_rule(&mut m.settings.background_rules, &pat, scope, &eff_key)
                        .is_some();
                if ok && m.persist_settings {
                    m.settings.save();
                }
                ok
            };
            if added {
                w.pattern_entry.set_text("");
                let sel = w.effect_dropdown.selected();
                if sel == 6 || sel == 9 {
                    // Clear the pending custom image/video so the next rule prompts cleanly.
                    *w.pending_custom_image.borrow_mut() = None;
                    w.custom_path_lbl.set_text("");
                    w.custom_path_lbl.set_visible(false);
                }
                rebuild_bg_rules_list(&ctx_c);
                reapply_for_current_ui_state(&ctx_c, false);
                sync();
            }
        });
    }

    // Pressing Enter inside the pattern entry adds the rule if valid
    {
        let add_btn = ctx.settings.bg_rules.add_btn.clone();
        ctx.settings
            .bg_rules
            .pattern_entry
            .connect_activate(move |_| {
                if add_btn.is_sensitive() {
                    add_btn.emit_clicked();
                }
            });
    }
}
