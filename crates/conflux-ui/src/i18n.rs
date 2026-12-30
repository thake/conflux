//! Compile-time embedded internationalization (i18n) for Conflux UI.
//!
//! Supports 8 languages (`en`, `de`, `fr`, `es`, `it`, `pt`, `nl`, `pl`) with POSIX system
//! locale auto-detection (`CONFLUX_LANG` -> `LC_ALL` -> `LC_MESSAGES` -> `LANG`), explicit
//! override via Settings (`UserSettings.language`), and automatic fallback to English.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Language {
    En = 0,
    De = 1,
    Fr = 2,
    Es = 3,
    It = 4,
    Pt = 5,
    Nl = 6,
    Pl = 7,
}

impl Language {
    pub const ALL: &'static [Self] = &[
        Self::En,
        Self::De,
        Self::Fr,
        Self::Es,
        Self::It,
        Self::Pt,
        Self::Nl,
        Self::Pl,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::De => "de",
            Self::Fr => "fr",
            Self::Es => "es",
            Self::It => "it",
            Self::Pt => "pt",
            Self::Nl => "nl",
            Self::Pl => "pl",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::De => "Deutsch",
            Self::Fr => "Français",
            Self::Es => "Español",
            Self::It => "Italiano",
            Self::Pt => "Português",
            Self::Nl => "Nederlands",
            Self::Pl => "Polski",
        }
    }

    pub fn from_code(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        let primary = lower.split(['_', '-', '.', '@']).next().unwrap_or("");
        match primary {
            "en" => Some(Self::En),
            "de" => Some(Self::De),
            "fr" => Some(Self::Fr),
            "es" => Some(Self::Es),
            "it" => Some(Self::It),
            "pt" => Some(Self::Pt),
            "nl" => Some(Self::Nl),
            "pl" => Some(Self::Pl),
            _ => None,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::De,
            2 => Self::Fr,
            3 => Self::Es,
            4 => Self::It,
            5 => Self::Pt,
            6 => Self::Nl,
            7 => Self::Pl,
            _ => Self::En,
        }
    }

    fn raw_json(self) -> &'static str {
        match self {
            Self::En => include_str!("../locales/en.json"),
            Self::De => include_str!("../locales/de.json"),
            Self::Fr => include_str!("../locales/fr.json"),
            Self::Es => include_str!("../locales/es.json"),
            Self::It => include_str!("../locales/it.json"),
            Self::Pt => include_str!("../locales/pt.json"),
            Self::Nl => include_str!("../locales/nl.json"),
            Self::Pl => include_str!("../locales/pl.json"),
        }
    }
}

static ACTIVE_LANG: AtomicU8 = AtomicU8::new(Language::En as u8);
static CATALOGS: OnceLock<[HashMap<String, String>; 8]> = OnceLock::new();

fn catalogs() -> &'static [HashMap<String, String>; 8] {
    CATALOGS.get_or_init(|| {
        std::array::from_fn(|idx| {
            let lang = Language::from_u8(idx as u8);
            serde_json::from_str::<HashMap<String, String>>(lang.raw_json())
                .unwrap_or_else(|e| panic!("Invalid locale JSON for {}: {e}", lang.code()))
        })
    })
}

fn detect_language_from_env(
    conflux_lang: Option<&str>,
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
    language: Option<&str>,
) -> Language {
    fn non_empty(v: Option<&str>) -> Option<&str> {
        let s = v?.trim();
        (!s.is_empty()).then_some(s)
    }
    if let Some(val) = non_empty(conflux_lang)
        && let Some(parsed) = Language::from_code(val)
    {
        return parsed;
    }
    let posix_locale = non_empty(lc_all)
        .or_else(|| non_empty(lc_messages))
        .or_else(|| non_empty(lang));
    if let Some(loc) = posix_locale {
        let base = loc.split('.').next().unwrap_or(loc).trim();
        if base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
            return Language::En;
        }
    }
    if let Some(lang_list) = non_empty(language) {
        for entry in lang_list.split(':') {
            let trimmed = entry.trim();
            if trimmed.eq_ignore_ascii_case("C") || trimmed.eq_ignore_ascii_case("POSIX") {
                return Language::En;
            }
            if let Some(parsed) = Language::from_code(trimmed) {
                return parsed;
            }
        }
    }
    if let Some(loc) = posix_locale
        && let Some(parsed) = Language::from_code(loc)
    {
        return parsed;
    }
    Language::En
}

/// Detects the preferred language following POSIX & GNU gettext precedence:
/// 1. `CONFLUX_LANG` explicit override
/// 2. Effective POSIX locale (`LC_ALL` -> `LC_MESSAGES` -> `LANG`): if `C` or `POSIX`, return `En`
/// 3. Colon-separated GNU `LANGUAGE` preference list (e.g. `de:fr:en` on KDE/Ubuntu/Debian)
/// 4. Effective POSIX locale, falling back to `Language::En`.
pub fn detect_system_language() -> Language {
    let env_lossy = |key: &str| -> Option<String> {
        let s = std::env::var_os(key)?.to_string_lossy().trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    detect_language_from_env(
        env_lossy("CONFLUX_LANG").as_deref(),
        env_lossy("LC_ALL").as_deref(),
        env_lossy("LC_MESSAGES").as_deref(),
        env_lossy("LANG").as_deref(),
        env_lossy("LANGUAGE").as_deref(),
    )
}

/// Resolves a `UserSettings.language` setting (`"auto"` or ISO 639-1 code) without mutating
/// the live `ACTIVE_LANG` atomic (used when changing the language preference mid-session).
pub fn resolve_from_setting(setting: &str) -> Language {
    if let Ok(env_lang) = std::env::var("CONFLUX_LANG")
        && let Some(parsed) = Language::from_code(&env_lang)
    {
        parsed
    } else if setting.is_empty() || setting.eq_ignore_ascii_case("auto") {
        detect_system_language()
    } else {
        Language::from_code(setting).unwrap_or_else(detect_system_language)
    }
}

/// Initializes the active language from `CONFLUX_LANG` (if set) or the saved `UserSettings.language`
/// (`"auto"` -> system locale, otherwise explicit ISO 639-1 code).
pub fn init_from_setting(setting: &str) -> Language {
    let lang = resolve_from_setting(setting);
    set_language(lang);
    lang
}

pub fn set_language(lang: Language) {
    ACTIVE_LANG.store(lang as u8, Ordering::Relaxed);
}

pub fn current_language() -> Language {
    Language::from_u8(ACTIVE_LANG.load(Ordering::Relaxed))
}

/// Translates `key` in the active language, falling back to English and then `key` itself.
pub fn tr(key: &str) -> String {
    tr_for(current_language(), key)
}

/// Translates `key` for an explicit [`Language`], falling back to English.
pub fn tr_for(lang: Language, key: &str) -> String {
    let cats = catalogs();
    if let Some(val) = cats[lang as usize].get(key) {
        return val.clone();
    }
    if let Some(val) = cats[Language::En as usize].get(key) {
        return val.clone();
    }
    key.to_string()
}

/// Translates `key` and substitutes `{placeholder}` tokens.
pub fn tr_fmt(key: &str, args: &[(&str, &str)]) -> String {
    let mut out = tr(key);
    for (k, v) in args {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

/// Returns `(settings_key, display_label)` entries for the Settings language dropdown.
pub fn language_dropdown_options() -> Vec<(&'static str, String)> {
    let mut opts = vec![("auto", tr("settings.language_auto"))];
    for &lang in Language::ALL {
        opts.push((lang.code(), lang.native_name().to_string()));
    }
    opts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn extract_placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            rest = &rest[start + 1..];
            if let Some(end) = rest.find('}') {
                out.insert(rest[..end].to_string());
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }
        out
    }

    #[test]
    fn all_locales_parse_and_have_100_percent_key_and_placeholder_parity() {
        let cats = catalogs();
        let en = &cats[Language::En as usize];
        assert!(
            en.len() >= 100,
            "expected full English catalog, got {}",
            en.len()
        );

        for &lang in Language::ALL {
            let map = &cats[lang as usize];
            for (k, en_val) in en {
                let Some(val) = map.get(k) else {
                    panic!("Locale '{}' is missing key '{k}'", lang.code());
                };
                assert!(
                    !val.trim().is_empty(),
                    "Locale '{}' has empty translation for '{k}'",
                    lang.code()
                );
                assert_eq!(
                    extract_placeholders(val),
                    extract_placeholders(en_val),
                    "Locale '{}' placeholder mismatch for key '{k}'",
                    lang.code()
                );
            }
            for k in map.keys() {
                assert!(
                    en.contains_key(k),
                    "Locale '{}' has orphaned key '{k}' not in en.json",
                    lang.code()
                );
            }
        }
    }

    #[test]
    fn parses_posix_locale_codes_cleanly() {
        assert_eq!(Language::from_code("de_DE.UTF-8"), Some(Language::De));
        assert_eq!(Language::from_code("fr-CA"), Some(Language::Fr));
        assert_eq!(Language::from_code("es_ES@euro"), Some(Language::Es));
        assert_eq!(Language::from_code("it_IT.UTF-8"), Some(Language::It));
        assert_eq!(Language::from_code("pt_BR.UTF-8"), Some(Language::Pt));
        assert_eq!(Language::from_code("nl_NL"), Some(Language::Nl));
        assert_eq!(Language::from_code("pl_PL.UTF-8"), Some(Language::Pl));
        assert_eq!(Language::from_code("C"), None);
        assert_eq!(Language::from_code("POSIX"), None);
    }

    #[test]
    fn posix_and_gnu_language_precedence_rules_are_respected() {
        // Explicit CONFLUX_LANG overrides everything (including LC_ALL=C and LANGUAGE)
        assert_eq!(
            detect_language_from_env(Some("fr"), Some("C"), None, Some("de_DE"), Some("es:it")),
            Language::Fr
        );
        // POSIX LC_ALL=C / POSIX forces English even when GNU LANGUAGE is set
        assert_eq!(
            detect_language_from_env(None, Some("C.UTF-8"), None, Some("de_DE"), Some("de:fr")),
            Language::En
        );
        assert_eq!(
            detect_language_from_env(None, Some("POSIX"), None, Some("de_DE"), Some("de:fr")),
            Language::En
        );
        // GNU LANGUAGE list skips unsupported locales (uk) and selects first supported (de)
        assert_eq!(
            detect_language_from_env(None, None, None, Some("en_US.UTF-8"), Some("uk:de:fr")),
            Language::De
        );
        // GNU LANGUAGE stops at C/POSIX before later fallbacks
        assert_eq!(
            detect_language_from_env(None, None, None, Some("de_DE.UTF-8"), Some("uk:C:fr")),
            Language::En
        );
        // LC_MESSAGES beats LANG when LANGUAGE is unset
        assert_eq!(
            detect_language_from_env(None, None, Some("es_ES.UTF-8"), Some("fr_FR.UTF-8"), None),
            Language::Es
        );
        // Falls back to English when nothing matches
        assert_eq!(
            detect_language_from_env(None, None, None, Some("ja_JP.UTF-8"), Some("ko:zh")),
            Language::En
        );
    }

    #[test]
    fn translates_and_formats_across_all_languages() {
        assert_eq!(tr_for(Language::En, "prejoin.join_now"), "Join Now");
        assert_eq!(tr_for(Language::De, "prejoin.join_now"), "Jetzt beitreten");
        assert_eq!(tr_for(Language::Fr, "prejoin.join_now"), "Rejoindre");
        assert_eq!(tr_for(Language::Es, "prejoin.join_now"), "Unirse ahora");
        assert_eq!(tr_for(Language::It, "prejoin.join_now"), "Partecipa ora");
        assert_eq!(tr_for(Language::Pt, "prejoin.join_now"), "Entrar agora");
        assert_eq!(tr_for(Language::Nl, "prejoin.join_now"), "Nu deelnemen");
        assert_eq!(tr_for(Language::Pl, "prejoin.join_now"), "Dołącz teraz");

        set_language(Language::De);
        assert_eq!(
            tr_fmt("presenter.more_on_camera", &[("count", "3")]),
            "+3 weitere mit Kamera"
        );
        set_language(Language::En);
    }
}
