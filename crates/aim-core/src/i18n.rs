use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

const EN_JSON: &str = include_str!("../locales/en.json");
const TR_JSON: &str = include_str!("../locales/tr.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    En,
    Tr,
}

impl Language {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Tr => "tr",
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Tr => "Türkçe",
        }
    }

    #[must_use]
    pub fn from_setting(setting: &str) -> Self {
        match setting.trim().to_ascii_lowercase().as_str() {
            "tr" | "tr_tr" | "tr-tr" => Self::Tr,
            "en" | "en_us" | "en-us" | "en_gb" => Self::En,
            _ => Self::detect_system(),
        }
    }

    #[must_use]
    pub fn detect_system() -> Self {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(var) {
                let lower = val.to_ascii_lowercase();
                if lower.starts_with("tr") {
                    return Self::Tr;
                }
                if !lower.is_empty() && lower != "c" && lower != "posix" {
                    return Self::En;
                }
            }
        }
        Self::En
    }
}

struct Catalogs {
    en: HashMap<String, String>,
    tr: HashMap<String, String>,
}

static CATALOGS: LazyLock<Catalogs> = LazyLock::new(|| Catalogs {
    en: serde_json::from_str(EN_JSON).unwrap_or_default(),
    tr: serde_json::from_str(TR_JSON).unwrap_or_default(),
});

static CURRENT_LANG: LazyLock<RwLock<Language>> =
    LazyLock::new(|| RwLock::new(Language::detect_system()));

/// Sets the active application language.
pub fn set_language(lang: Language) {
    if let Ok(mut guard) = CURRENT_LANG.write() {
        *guard = lang;
    }
}

/// Sets the active language from a config string (`"auto"`, `"en"`, `"tr"`).
pub fn set_language_from_setting(setting: &str) {
    set_language(Language::from_setting(setting));
}

/// Returns the currently active language.
#[must_use]
pub fn current_language() -> Language {
    CURRENT_LANG.read().map_or(Language::En, |guard| *guard)
}

/// Looks up a translation key in the active language, falling back to English, then the key itself.
#[must_use]
pub fn t(key: &str) -> String {
    tf_in(current_language(), key, &[])
}

/// Looks up a translation key and substitutes `{name}` placeholders.
#[must_use]
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    tf_in(current_language(), key, args)
}

/// Like [`tf`], but in a given language instead of the active one.
#[must_use]
pub fn tf_in(lang: Language, key: &str, args: &[(&str, &str)]) -> String {
    let catalog = match lang {
        Language::En => &CATALOGS.en,
        Language::Tr => &CATALOGS.tr,
    };
    let mut text = catalog
        .get(key)
        .or_else(|| CATALOGS.en.get(key))
        .cloned()
        .unwrap_or_else(|| key.to_owned());
    for (name, value) in args {
        let placeholder = format!("{{{name}}}");
        text = text.replace(&placeholder, value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn en_and_tr_catalogs_are_valid_and_complete() {
        let en: HashMap<String, String> =
            serde_json::from_str(EN_JSON).unwrap_or_else(|e| panic!("invalid en.json: {e}"));
        let tr: HashMap<String, String> =
            serde_json::from_str(TR_JSON).unwrap_or_else(|e| panic!("invalid tr.json: {e}"));

        assert!(!en.is_empty());
        let en_keys: BTreeSet<&String> = en.keys().collect();
        let tr_keys: BTreeSet<&String> = tr.keys().collect();
        assert_eq!(
            en_keys, tr_keys,
            "EN and TR translation keys must match exactly"
        );
    }

    #[test]
    fn interpolation_replaces_placeholders() {
        set_language(Language::En);
        let msg = tf("toast_installed", &[("name", "Obsidian")]);
        assert!(msg.contains("Obsidian"));
    }
}
