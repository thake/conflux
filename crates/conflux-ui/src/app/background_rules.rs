//! Pure-core matcher and live applier for automatic virtual background assignment based on
//! conference room name/URL and/or breakout room name.
//!
//! Ordered pattern rules are evaluated first-match-wins without ever mutating the user's saved
//! default background (`UserSettings::background_effect`). Leaving a matched room or returning
//! from a breakout room automatically restores the main room's matched background or the default.

use super::context::AppContext;
use crate::config::{
    BackgroundRule, BackgroundRuleScope, MAX_BACKGROUND_RULES, SavedRoom, redact_url_secrets,
    suggest_room_name,
};
use crate::i18n::{tr, tr_fmt};
use conflux_media::{BackgroundEffect, BackgroundPreset};
use gtk4::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

static RULE_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_rule_id() -> String {
    let seq = RULE_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("bgrule-{}-{seq}", jiff::Timestamp::now().as_millisecond())
}

/// Result of resolving the active virtual background for the current conference/breakout context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedBackground {
    pub(crate) effect: BackgroundEffect,
    /// Pattern string of the winning rule, or `None` when using the saved default background.
    pub(crate) matched_pattern: Option<String>,
}

/// Case-insensitive substring or glob (`*` / `?`) matcher (Unicode & emoji safe, linear space).
///
/// - Patterns containing `*` or `?` match the full candidate string as a glob.
/// - Plain patterns perform a case-insensitive substring match.
/// - Empty or whitespace-only patterns never match.
pub(crate) fn glob_or_substring_matches(pattern: &str, candidate: &str) -> bool {
    let pat_trimmed = pattern.trim();
    let cand_trimmed = candidate.trim();
    if pat_trimmed.is_empty() || cand_trimmed.is_empty() {
        return false;
    }
    let pat_lc = pat_trimmed.to_lowercase();
    let cand_lc = cand_trimmed.to_lowercase();
    if !pat_lc.contains('*') && !pat_lc.contains('?') {
        return cand_lc.contains(&pat_lc);
    }

    let p: Vec<char> = pat_lc.chars().collect();
    let s: Vec<char> = cand_lc.chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_si: usize = 0;

    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_si = si;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_si += 1;
            si = star_si;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Collects candidate conference name strings from a meeting URL and saved room bookmarks
/// (Saved Room name, Saved Room tags, suggested URL room slug, and redacted URL).
pub(crate) fn extract_conference_candidates(url: &str, saved_rooms: &[SavedRoom]) -> Vec<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let redacted = redact_url_secrets(trimmed);
    for room in saved_rooms {
        let r_trimmed = room.url.trim();
        if !r_trimmed.is_empty()
            && (r_trimmed.eq_ignore_ascii_case(trimmed)
                || redact_url_secrets(r_trimmed).eq_ignore_ascii_case(&redacted))
        {
            if !room.name.trim().is_empty() {
                out.push(room.name.trim().to_string());
            }
            for tag in &room.tags {
                if !tag.trim().is_empty() {
                    out.push(tag.trim().to_string());
                }
            }
        }
    }
    let slug = suggest_room_name(trimmed);
    if !slug.trim().is_empty() && !out.iter().any(|s| s.eq_ignore_ascii_case(&slug)) {
        out.push(slug);
    }
    if !out.iter().any(|s| s.eq_ignore_ascii_case(&redacted)) {
        out.push(redacted);
    }
    out
}

/// Resolves the effective virtual background for the current conference and optional breakout room.
///
/// Priority (first matching rule in `rules` wins within each tier):
/// 1. When inside a breakout room (`breakout_name == Some(name)`), rules scoped to
///    [`BackgroundRuleScope::Breakout`] or [`BackgroundRuleScope::Any`] matching `name`.
/// 2. Rules scoped to [`BackgroundRuleScope::Conference`] or [`BackgroundRuleScope::Any`]
///    matching any candidate in `conference_candidates`.
/// 3. Fallback to `BackgroundEffect::from_key(default_effect_key)`.
pub(crate) fn resolve_background_for_context(
    rules: &[BackgroundRule],
    default_effect_key: &str,
    conference_candidates: &[String],
    breakout_name: Option<&str>,
) -> ResolvedBackground {
    if let Some(br_name) = breakout_name.map(str::trim).filter(|s| !s.is_empty()) {
        for rule in rules {
            if matches!(
                rule.scope,
                BackgroundRuleScope::Breakout | BackgroundRuleScope::Any
            ) && glob_or_substring_matches(&rule.pattern, br_name)
            {
                return ResolvedBackground {
                    effect: BackgroundEffect::from_key(&rule.background_effect),
                    matched_pattern: Some(rule.pattern.clone()),
                };
            }
        }
    }

    if !conference_candidates.is_empty() {
        for rule in rules {
            if matches!(
                rule.scope,
                BackgroundRuleScope::Conference | BackgroundRuleScope::Any
            ) && conference_candidates
                .iter()
                .any(|cand| glob_or_substring_matches(&rule.pattern, cand))
            {
                return ResolvedBackground {
                    effect: BackgroundEffect::from_key(&rule.background_effect),
                    matched_pattern: Some(rule.pattern.clone()),
                };
            }
        }
    }

    ResolvedBackground {
        effect: BackgroundEffect::from_key(default_effect_key),
        matched_pattern: None,
    }
}

/// Human-readable label for a serialized `BackgroundEffect` key.
pub(crate) fn background_effect_display_label(key: &str) -> String {
    match BackgroundEffect::from_key(key) {
        BackgroundEffect::Off => tr("settings.bg_off"),
        BackgroundEffect::SoftBlur => tr("settings.bg_soft"),
        BackgroundEffect::StrongBlur => tr("settings.bg_strong"),
        BackgroundEffect::Preset(BackgroundPreset::ModernOffice) => tr("settings.bg_office"),
        BackgroundEffect::Preset(BackgroundPreset::WarmStudio) => tr("settings.bg_studio"),
        BackgroundEffect::Preset(BackgroundPreset::MinimalGradient) => tr("settings.bg_gradient"),
        BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora) => tr("settings.bg_aurora"),
        BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio) => {
            tr("settings.bg_studio_motion")
        }
        BackgroundEffect::Image(path) => path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| tr("settings.bg_custom")),
        BackgroundEffect::Video(path) => path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| tr("settings.bg_custom_video")),
    }
}

/// Pure helper: appends a validated rule (capped at `MAX_BACKGROUND_RULES`).
pub(crate) fn add_background_rule(
    rules: &mut Vec<BackgroundRule>,
    pattern: &str,
    scope: BackgroundRuleScope,
    effect_key: &str,
) -> Option<BackgroundRule> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || rules.len() >= MAX_BACKGROUND_RULES {
        return None;
    }
    let rule = BackgroundRule {
        id: next_rule_id(),
        pattern: trimmed.to_string(),
        scope,
        background_effect: BackgroundEffect::from_key(effect_key).as_key(),
    };
    rules.push(rule.clone());
    Some(rule)
}

/// Pure helper: moves rule at `index` up (`delta = -1`) or down (`delta = 1`).
pub(crate) fn move_background_rule(
    rules: &mut [BackgroundRule],
    index: usize,
    delta: isize,
) -> bool {
    let target = index as isize + delta;
    if index >= rules.len() || target < 0 || (target as usize) >= rules.len() {
        return false;
    }
    rules.swap(index, target as usize);
    true
}

/// Pure helper: removes rule by `id`.
pub(crate) fn delete_background_rule(rules: &mut Vec<BackgroundRule>, id: &str) -> bool {
    let before = rules.len();
    rules.retain(|r| r.id != id);
    rules.len() != before
}

fn effect_to_dropdown_idx(eff: &BackgroundEffect) -> u32 {
    match eff {
        BackgroundEffect::Off => 0,
        BackgroundEffect::SoftBlur => 1,
        BackgroundEffect::StrongBlur => 2,
        BackgroundEffect::Preset(BackgroundPreset::ModernOffice) => 3,
        BackgroundEffect::Preset(BackgroundPreset::WarmStudio) => 4,
        BackgroundEffect::Preset(BackgroundPreset::MinimalGradient) => 5,
        BackgroundEffect::Image(_) => 6,
        BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora) => 7,
        BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio) => 8,
        BackgroundEffect::Video(_) => 9,
    }
}

/// Resolves and applies the live virtual background for `(conference_url, breakout_name)` without
/// overwriting `UserSettings::background_effect`.
pub(crate) fn apply_for_context(
    ctx: &AppContext,
    conference_url: Option<&str>,
    breakout_name: Option<&str>,
    notify_in_meeting: bool,
) -> ResolvedBackground {
    let resolved = {
        let m = ctx.media.borrow();
        let candidates = conference_url
            .map(|u| extract_conference_candidates(u, &m.settings.saved_rooms))
            .unwrap_or_default();
        resolve_background_for_context(
            &m.settings.background_rules,
            &m.settings.background_effect,
            &candidates,
            breakout_name,
        )
    };

    let changed = {
        let m = ctx.media.borrow();
        let mut guard = m
            .background_effect
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let prev_changed = *guard != resolved.effect;
        *guard = resolved.effect.clone();
        prev_changed
    };

    // Visually sync the Pre-Join dropdown without overwriting the saved default preference
    let dd_idx = effect_to_dropdown_idx(&resolved.effect);
    ctx.programmatic_bg_sync.set(true);
    if ctx.prejoin.prejoin_bg_dropdown.selected() != dd_idx {
        ctx.prejoin.prejoin_bg_dropdown.set_selected(dd_idx);
    }
    ctx.prejoin
        .prejoin_bg_browse_btn
        .set_visible(dd_idx == 6 || dd_idx == 9);
    ctx.programmatic_bg_sync.set(false);

    if let Some(ref pat) = resolved.matched_pattern {
        let eff_lbl = background_effect_display_label(&resolved.effect.as_key());
        ctx.prejoin
            .prejoin_bg_dropdown
            .set_tooltip_text(Some(&tr_fmt(
                "settings.bg_rule_active_toast",
                &[("effect", &eff_lbl), ("pattern", pat)],
            )));
        if notify_in_meeting
            && changed
            && ctx.stack.visible_child_name().as_deref() == Some("meeting")
        {
            ctx.show_toast(
                &tr_fmt(
                    "settings.bg_rule_active_toast",
                    &[("effect", &eff_lbl), ("pattern", pat)],
                ),
                4,
            );
        }
    } else {
        ctx.prejoin.prejoin_bg_dropdown.set_tooltip_text(None);
    }

    resolved
}

/// Returns the active conference URL (falling back to the current Pre-Join URL entry if present).
pub(crate) fn current_conference_url(ctx: &AppContext) -> Option<String> {
    ctx.active_conference_url
        .borrow()
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let txt = ctx.prejoin.url_entry.text().to_string();
            (!txt.trim().is_empty()).then_some(txt)
        })
}

/// Re-evaluates background rules for whatever view is currently active (active meeting/breakout
/// or Pre-Join URL).
pub(crate) fn reapply_for_current_ui_state(ctx: &AppContext, notify_in_meeting: bool) {
    let in_meeting = ctx.stack.visible_child_name().as_deref() == Some("meeting");
    if in_meeting {
        let url = current_conference_url(ctx);
        let br = ctx.media.borrow().breakout_active_name.clone();
        let _ = apply_for_context(ctx, url.as_deref(), br.as_deref(), notify_in_meeting);
    } else {
        let url = ctx.prejoin.url_entry.text().to_string();
        let _ = apply_for_context(ctx, Some(url.as_str()), None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str, scope: BackgroundRuleScope, effect: &str) -> BackgroundRule {
        BackgroundRule {
            id: next_rule_id(),
            pattern: pattern.into(),
            scope,
            background_effect: effect.into(),
        }
    }

    #[test]
    fn glob_and_substring_matching_handles_case_wildcards_and_emoji() {
        assert!(glob_or_substring_matches("standup", "Daily Standup Team"));
        assert!(glob_or_substring_matches("🚀 Design", "🚀 Design Review"));
        assert!(glob_or_substring_matches("client-*", "Client-Acme-Q4"));
        assert!(!glob_or_substring_matches(
            "client-*",
            "Internal-Client-Acme"
        ));
        assert!(glob_or_substring_matches(
            "*client*",
            "Internal-Client-Acme"
        ));
        assert!(glob_or_substring_matches("room-?", "Room-3"));
        assert!(!glob_or_substring_matches("room-?", "Room-30"));
        assert!(!glob_or_substring_matches("   ", "Standup"));
        assert!(!glob_or_substring_matches("standup", ""));
    }

    #[test]
    fn resolution_prioritizes_breakout_over_conference_over_default_with_first_match_wins() {
        let rules = vec![
            rule("design", BackgroundRuleScope::Breakout, "preset:studio"),
            rule("client*", BackgroundRuleScope::Conference, "preset:office"),
            rule("client*", BackgroundRuleScope::Any, "blur_strong"),
        ];
        let conf = vec![
            "Client Sync".to_string(),
            "https://bbb.example/b/client".to_string(),
        ];

        // 1. Main conference matches first Conference rule (ModernOffice, NOT StrongBlur)
        let main_res = resolve_background_for_context(&rules, "blur_soft", &conf, None);
        assert_eq!(
            main_res.effect,
            BackgroundEffect::Preset(BackgroundPreset::ModernOffice)
        );
        assert_eq!(main_res.matched_pattern.as_deref(), Some("client*"));

        // 2. Entering matching breakout overrides main conference rule
        let br_res =
            resolve_background_for_context(&rules, "blur_soft", &conf, Some("🚀 Design Room"));
        assert_eq!(
            br_res.effect,
            BackgroundEffect::Preset(BackgroundPreset::WarmStudio)
        );
        assert_eq!(br_res.matched_pattern.as_deref(), Some("design"));

        // 3. Entering non-matching breakout falls back to main conference rule
        let br_other =
            resolve_background_for_context(&rules, "blur_soft", &conf, Some("Backend Room"));
        assert_eq!(
            br_other.effect,
            BackgroundEffect::Preset(BackgroundPreset::ModernOffice)
        );

        // 4. Leaving to unmatched conference restores saved default ("blur_soft")
        let unmatched = resolve_background_for_context(
            &rules,
            "blur_soft",
            &["Weekly All-Hands".to_string()],
            None,
        );
        assert_eq!(unmatched.effect, BackgroundEffect::SoftBlur);
        assert_eq!(unmatched.matched_pattern, None);
    }

    #[test]
    fn rule_crud_add_reorder_delete_work_cleanly() {
        let mut rules = Vec::new();
        assert!(
            add_background_rule(&mut rules, "   ", BackgroundRuleScope::Any, "blur_soft").is_none()
        );
        let r1 = add_background_rule(
            &mut rules,
            "Alpha",
            BackgroundRuleScope::Conference,
            "blur_soft",
        )
        .unwrap();
        let r2 = add_background_rule(
            &mut rules,
            "Beta",
            BackgroundRuleScope::Breakout,
            "preset:office",
        )
        .unwrap();
        assert_eq!(rules.len(), 2);

        assert!(!move_background_rule(&mut rules, 0, -1));
        assert!(move_background_rule(&mut rules, 1, -1));
        assert_eq!(rules[0].id, r2.id);
        assert_eq!(rules[1].id, r1.id);

        assert!(delete_background_rule(&mut rules, &r2.id));
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, r1.id);
    }
}
