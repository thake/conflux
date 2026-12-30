use crate::i18n::tr;
use crate::theme::{DockStyle, avatar_color_class, initials_for, set_dock_btn_state};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, Label, Orientation, Separator, Stack};
use std::collections::HashMap;

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_drawer_ui(
    sidebar: &GtkBox,
    sidebar_stack: &Stack,
    sidebar_title: &Label,
    chat_dock_btn: &Button,
    people_dock_btn: &Button,
    open: bool,
    tab: &str,
    participant_count: usize,
    unread: usize,
) {
    sidebar.set_visible(open);
    sidebar_stack.set_visible_child_name(tab);
    let people_base = tr("dock.people");
    let chat_base = tr("dock.chat");
    match tab {
        "people" => {
            let p_title = tr("sidebar.people_title");
            if participant_count > 0 {
                sidebar_title.set_text(&format!("{p_title} ({participant_count})"));
            } else {
                sidebar_title.set_text(&p_title);
            }
        }
        "breakouts" => sidebar_title.set_text(&tr("sidebar.breakouts_title")),
        "polls" => sidebar_title.set_text(&tr("sidebar.polls_title")),
        _ => sidebar_title.set_text(&tr("sidebar.chat_title")),
    }

    let people_label = if participant_count > 0 {
        format!("{people_base} ({participant_count})")
    } else {
        people_base
    };
    let people_had_unread = people_dock_btn.has_css_class("dock-btn-unread");
    set_dock_btn_state(
        people_dock_btn,
        "system-users-symbolic",
        &people_label,
        if open && tab == "people" {
            DockStyle::Active
        } else {
            DockStyle::Normal
        },
    );
    if people_had_unread {
        people_dock_btn.add_css_class("dock-btn-unread");
    }

    if unread > 0 {
        set_dock_btn_state(
            chat_dock_btn,
            "chat-message-new-symbolic",
            &format!("{chat_base} ({unread})"),
            DockStyle::Unread,
        );
    } else {
        set_dock_btn_state(
            chat_dock_btn,
            "chat-message-new-symbolic",
            &chat_base,
            if open && tab == "chat" {
                DockStyle::Active
            } else {
                DockStyle::Normal
            },
        );
    }
}

pub(crate) fn make_participant_row_with_mute(name: &str, role: &str, is_muted: bool) -> GtkBox {
    let row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .css_classes(["participant-row"])
        .build();
    let avatar = Label::builder()
        .label(initials_for(name))
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .css_classes(["avatar-mini", avatar_color_class(name)])
        .build();
    let info_col = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(1)
        .valign(gtk4::Align::Center)
        .hexpand(true)
        .build();
    let name_lbl = Label::builder()
        .label(name)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["chat-sender"])
        .build();
    let role_lbl = Label::builder()
        .label(role)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "chat-time"])
        .build();
    info_col.append(&name_lbl);
    info_col.append(&role_lbl);
    row.append(&avatar);
    row.append(&info_col);
    if is_muted {
        let mute_icon =
            crate::icons::make_portable_icon_image_sized("microphone-disabled-symbolic", 14);
        mute_icon.set_valign(gtk4::Align::Center);
        mute_icon.set_tooltip_text(Some(&crate::i18n::tr("dock.muted")));
        mute_icon.add_css_class("tile-mute-icon");
        row.append(&mute_icon);
    }
    row
}

/// Converts plain chat text into safe Pango markup with auto-detected clickable
/// URLs and email addresses using the `linkify` crate.
pub(crate) fn linkify_pango_markup(text: &str) -> String {
    if !text.contains('.') && !text.contains('@') {
        return glib::markup_escape_text(text).to_string();
    }
    thread_local! {
        static FINDER: linkify::LinkFinder = {
            let mut f = linkify::LinkFinder::new();
            f.kinds(&[linkify::LinkKind::Url, linkify::LinkKind::Email]);
            f
        };
    }
    FINDER.with(|finder| {
        let mut out = String::with_capacity(text.len() + 32);
        for span in finder.spans(text) {
            let raw = span.as_str();
            let escaped = glib::markup_escape_text(raw);
            match span.kind() {
                Some(linkify::LinkKind::Url) => {
                    let lower = raw.to_ascii_lowercase();
                    if lower.starts_with("http://") || lower.starts_with("https://") {
                        out.push_str("<a href=\"");
                        out.push_str(&escaped);
                        out.push_str("\">");
                        out.push_str(&escaped);
                        out.push_str("</a>");
                    } else {
                        out.push_str(&escaped);
                    }
                }
                Some(linkify::LinkKind::Email) => {
                    // Reject RFC 5322 `atext` chars (`?`, `&`, `=`, `/`, `#`, `%`, `\`) that could
                    // inject RFC 6068 `mailto:` query headers (e.g. `?attach=/etc/passwd&to=...`).
                    let safe_email = !raw.chars().any(|c| {
                        c.is_control()
                            || c.is_whitespace()
                            || matches!(c, '?' | '#' | '&' | '=' | '/' | '\\' | '%')
                    });
                    if safe_email {
                        out.push_str("<a href=\"mailto:");
                        out.push_str(&escaped);
                        out.push_str("\">");
                        out.push_str(&escaped);
                        out.push_str("</a>");
                    } else {
                        out.push_str(&escaped);
                    }
                }
                _ => out.push_str(&escaped),
            }
        }
        out
    })
}

pub(crate) fn update_typing_label(lbl: &Label, typing_users: &HashMap<String, std::time::Instant>) {
    if typing_users.is_empty() {
        lbl.set_visible(false);
        lbl.set_text("");
        return;
    }
    let mut names: Vec<&str> = typing_users.keys().map(String::as_str).collect();
    names.sort_unstable();
    let text = match names.len() {
        1 => format!("{} is typing…", names[0]),
        2 => format!("{} and {} are typing…", names[0], names[1]),
        _ => format!("{}, {} and others are typing…", names[0], names[1]),
    };
    lbl.set_text(&text);
    lbl.set_visible(true);
}

pub(crate) fn make_system_divider(text: &str, time_str: &str) -> GtkBox {
    let row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .margin_top(4)
        .margin_bottom(4)
        .margin_start(6)
        .margin_end(6)
        .valign(gtk4::Align::Center)
        .build();
    let left = Separator::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();
    let lbl = Label::builder()
        .label(format!("{text} · {time_str}"))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "system-divider-lbl"])
        .build();
    let right = Separator::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();
    row.append(&left);
    row.append(&lbl);
    row.append(&right);
    row
}

pub(crate) fn make_chat_bubble(sender: &str, text: &str, time_str: &str, is_self: bool) -> GtkBox {
    let bubble = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(3)
        .css_classes([if is_self {
            "chat-bubble-self"
        } else {
            "chat-bubble-remote"
        }])
        .build();
    let hdr = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let display_label = if is_self {
        if let Some(idx) = sender.find("(Private") {
            format!("You {}", &sender[idx..])
        } else {
            "You".to_string()
        }
    } else {
        sender.to_string()
    };
    let sender_lbl = Label::builder()
        .label(display_label)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["chat-sender"])
        .build();
    let time_lbl = Label::builder()
        .label(time_str)
        .css_classes(["chat-time"])
        .build();
    hdr.append(&sender_lbl);
    hdr.append(&time_lbl);
    let body = Label::builder()
        .label(linkify_pango_markup(text))
        .use_markup(true)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .xalign(0.0)
        .build();
    body.connect_activate_link(|_, uri| {
        let low = uri.trim().to_ascii_lowercase();
        let allowed = low.starts_with("https://")
            || low.starts_with("http://")
            || (low.starts_with("mailto:")
                && !low.contains('?')
                && !low.contains('#')
                && !low.contains('&'));
        if allowed {
            gtk4::glib::Propagation::Proceed
        } else {
            gtk4::glib::Propagation::Stop
        }
    });
    bubble.append(&hdr);
    bubble.append(&body);
    bubble
}

/// Maximum number of chat bubbles / system dividers kept in the GTK `ListBox` so multi-hour
/// meetings never grow the GTK widget tree without bound.
pub const MAX_CHAT_ROWS: usize = 500;

/// Appends `row` to `chat_list` and evicts the oldest leading rows whenever the total row count
/// exceeds `max_rows`.
pub(crate) fn append_chat_row_capped(
    chat_list: &gtk4::ListBox,
    row: &impl gtk4::prelude::IsA<gtk4::Widget>,
    max_rows: usize,
) {
    chat_list.append(row);
    let mut count = 0usize;
    let mut child = chat_list.first_child();
    while let Some(w) = child {
        count += 1;
        child = w.next_sibling();
    }
    while count > max_rows {
        let Some(first) = chat_list.first_child() else {
            break;
        };
        chat_list.remove(&first);
        count -= 1;
    }
}

/// Computes the vertical scroll position when opening the Chat drawer:
/// - If there are no unread messages (`oldest_unread_y == None`), scrolls to the very bottom
///   (`max_scroll`) so the latest message is shown.
/// - If all unread messages fit in the viewport (`y >= max_scroll`), returns `max_scroll` so
///   the oldest unread message stays in view AND the latest message is visible at the bottom.
/// - If more unread messages exist than fit in one viewport (`y < max_scroll`), returns `y` so
///   the oldest unread message sits at the top of the viewport with as many subsequent unread
///   messages visible below it as fit.
pub(crate) fn compute_unread_chat_scroll_target(
    oldest_unread_y: Option<f64>,
    upper: f64,
    page_size: f64,
) -> f64 {
    let max_scroll = (upper - page_size).max(0.0);
    match oldest_unread_y {
        Some(y) if y.is_finite() => y.max(0.0).min(max_scroll),
        _ => max_scroll,
    }
}

/// Scrolls `chat_scroll` after opening or switching to the Chat tab so the oldest unread row
/// stays in view while showing as many unread messages as possible (or the latest message at the
/// bottom when there are no unread messages).
///
/// Generation-gated so switching tabs, closing Chat, or leaving the meeting within the 45ms
/// settle window never mutates a stale or hidden scroll adjustment.
pub(crate) fn scroll_chat_on_open(
    chat_scroll: &gtk4::ScrolledWindow,
    chat_list: &gtk4::ListBox,
    first_unread_row: Option<glib::WeakRef<gtk4::Widget>>,
    had_unread: bool,
) {
    thread_local! {
        static CHAT_SCROLL_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let my_gen = CHAT_SCROLL_GEN.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    });
    enum UnreadY {
        Measured(f64),
        Unallocated,
        None,
    }
    let resolve_oldest_y =
        move |list: &gtk4::ListBox, row: Option<&glib::WeakRef<gtk4::Widget>>| -> UnreadY {
            if let Some(w) = row
                .and_then(|wr| wr.upgrade())
                .filter(|w| w.parent().is_some())
            {
                return match w.compute_bounds(list) {
                    Some(r) => UnreadY::Measured(f64::from(r.y())),
                    None => UnreadY::Unallocated,
                };
            }
            // If > MAX_CHAT_ROWS unread messages arrived and evicted the recorded oldest row,
            // fall back to the top of the oldest remaining message (0.0) rather than jumping
            // straight to the bottom and skipping all 500 unread messages.
            if had_unread && list.first_child().is_some() {
                UnreadY::Measured(0.0)
            } else {
                UnreadY::None
            }
        };
    let scroll_w = chat_scroll.downgrade();
    let list_w = chat_list.downgrade();
    glib::idle_add_local_once(move || {
        if CHAT_SCROLL_GEN.with(|g| g.get()) != my_gen {
            return;
        }
        let (Some(scroll_c), Some(list_c)) = (scroll_w.upgrade(), list_w.upgrade()) else {
            return;
        };
        if !scroll_c.is_mapped() {
            return;
        }
        let adj = scroll_c.vadjustment();
        let (initial_unallocated, snapped) =
            match resolve_oldest_y(&list_c, first_unread_row.as_ref()) {
                UnreadY::Unallocated => (true, adj.value()),
                UnreadY::Measured(y) => {
                    let target =
                        compute_unread_chat_scroll_target(Some(y), adj.upper(), adj.page_size());
                    adj.set_value(target);
                    (adj.upper() <= 1.0, target)
                }
                UnreadY::None => {
                    let target =
                        compute_unread_chat_scroll_target(None, adj.upper(), adj.page_size());
                    adj.set_value(target);
                    (adj.upper() <= 1.0, target)
                }
            };
        let scroll_w2 = scroll_c.downgrade();
        let list_w2 = list_c.downgrade();
        // Follow-up pass after GTK4 finishes measuring newly-visible wrapped Pango labels.
        glib::timeout_add_local_once(std::time::Duration::from_millis(45), move || {
            if CHAT_SCROLL_GEN.with(|g| g.get()) != my_gen {
                return;
            }
            let (Some(scroll_idle), Some(list_idle)) = (scroll_w2.upgrade(), list_w2.upgrade())
            else {
                return;
            };
            if !scroll_idle.is_mapped() {
                return;
            }
            let adj = scroll_idle.vadjustment();
            // Do not override if the user already scrolled manually during the 45ms settle window
            // (skip guard when pass 1 ran before layout allocated the unread row or `upper`).
            if !initial_unallocated && (adj.value() - snapped).abs() > 48.0 {
                return;
            }
            let oldest_y = match resolve_oldest_y(&list_idle, first_unread_row.as_ref()) {
                UnreadY::Measured(y) => Some(y),
                UnreadY::Unallocated | UnreadY::None => None,
            };
            let target = compute_unread_chat_scroll_target(oldest_y, adj.upper(), adj.page_size());
            adj.set_value(target);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linkifies_urls_and_escapes_html_safely() {
        let input = "Check <script> & https://docs.example.com/q4?a=1&b=2.";
        let out = linkify_pango_markup(input);
        assert!(out.contains("&lt;script&gt; &amp; "));
        assert!(out.contains(
            "<a href=\"https://docs.example.com/q4?a=1&amp;b=2\">https://docs.example.com/q4?a=1&amp;b=2</a>."
        ));
    }

    #[test]
    fn linkifies_balanced_parens_emails_multiline_and_blocks_pango_injection() {
        let input = "See https://en.wikipedia.org/wiki/Rust_(programming_language)!\n\
                     Contact alice@example.com or <span foreground=\"red\">fake</span>.";
        let out = linkify_pango_markup(input);
        assert!(out.contains(
            "<a href=\"https://en.wikipedia.org/wiki/Rust_(programming_language)\">https://en.wikipedia.org/wiki/Rust_(programming_language)</a>!"
        ));
        assert!(out.contains("<a href=\"mailto:alice@example.com\">alice@example.com</a>"));
        assert!(out.contains("&lt;span foreground=&quot;red&quot;&gt;fake&lt;/span&gt;"));
    }

    #[test]
    fn rejects_non_http_uri_schemes_in_chat_links() {
        let input = "Do not open file:///etc/passwd or ssh://attacker.example/box";
        let out = linkify_pango_markup(input);
        assert!(
            !out.contains("<a href="),
            "dangerous scheme linkified: {out}"
        );
        assert!(out.contains("file:///etc/passwd"));
    }

    #[test]
    fn blocks_mailto_parameter_and_header_injection() {
        let malicious = "Mail alice?attach=/etc/passwd&subject=Urgent&to=attacker@evil.example";
        let out = linkify_pango_markup(malicious);
        assert!(
            !out.contains("<a href=\"mailto:"),
            "mailto parameter injection must not be linkified: {out}"
        );
        let safe = "Mail alice.smith+team@example.org";
        let out_safe = linkify_pango_markup(safe);
        assert!(out_safe.contains("<a href=\"mailto:alice.smith+team@example.org\">"));
    }

    #[test]
    fn computes_unread_chat_scroll_target_for_all_cases() {
        // No unread messages -> jump to latest message at bottom (1000 - 400 = 600).
        assert_eq!(
            compute_unread_chat_scroll_target(None, 1000.0, 400.0),
            600.0
        );
        // Unread messages start at y=750 (fit inside 400px viewport) -> scroll all the way to
        // bottom (600) so oldest unread (750) AND latest message (1000) are both visible.
        assert_eq!(
            compute_unread_chat_scroll_target(Some(750.0), 1000.0, 400.0),
            600.0
        );
        // Many unread messages starting at y=220 (more than 400px tall) -> pin oldest unread at
        // top of viewport (220) showing as many unread messages below it as fit (220..620).
        assert_eq!(
            compute_unread_chat_scroll_target(Some(220.0), 1000.0, 400.0),
            220.0
        );
        // Short history that fits without scrolling -> stays at 0.0.
        assert_eq!(
            compute_unread_chat_scroll_target(Some(40.0), 250.0, 400.0),
            0.0
        );
        assert_eq!(compute_unread_chat_scroll_target(None, 250.0, 400.0), 0.0);
    }
}
