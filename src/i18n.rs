use serde_json::Value;
use std::{collections::BTreeMap, fs, sync::OnceLock};

const EN_RAW: &str = include_str!("../locales/en.json");
const RU_RAW: &str = include_str!("../locales/ru.json");

fn en_map() -> &'static BTreeMap<String, String> {
    static MAP: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| serde_json::from_str(EN_RAW).expect("valid locales/en.json"))
}

fn ru_map() -> &'static BTreeMap<String, String> {
    static MAP: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| serde_json::from_str(RU_RAW).expect("valid locales/ru.json"))
}

pub fn detect_system_language() -> &'static str {
    if let Ok(value) = std::env::var("LANGUAGE") {
        for part in value.split(':') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.to_ascii_lowercase().starts_with("ru") {
                return "ru";
            }
            return "en";
        }
    }
    for variable in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(variable) {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.to_ascii_lowercase().starts_with("ru") {
                return "ru";
            }
            return "en";
        }
    }
    "en"
}

pub fn resolve_language(setting: &str) -> &'static str {
    match setting {
        "ru" => "ru",
        "en" => "en",
        _ => detect_system_language(),
    }
}

pub fn configured_language() -> &'static str {
    if let Some(config_dir) = dirs::config_dir() {
        let settings_path = config_dir.join("downloads-triage/settings.json");
        if let Ok(bytes) = fs::read(settings_path) {
            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(language) = value.get("language").and_then(Value::as_str) {
                    return resolve_language(language);
                }
            }
        }
    }
    detect_system_language()
}

pub fn text(language: &str, key: &str) -> String {
    let resolved = resolve_language(language);
    if resolved == "ru" {
        if let Some(value) = ru_map().get(key) {
            if !value.is_empty() {
                return value.clone();
            }
        }
    }
    en_map().get(key).cloned().unwrap_or_else(|| key.to_owned())
}

pub fn format(language: &str, key: &str, args: &[(&str, String)]) -> String {
    let template = text(language, key);
    let mut output = String::with_capacity(template.len());
    let mut rest = template.as_str();
    while let Some((before, after_open)) = rest.split_once('{') {
        output.push_str(before);
        let Some((name, after_close)) = after_open.split_once('}') else {
            output.push('{');
            output.push_str(after_open);
            return output;
        };
        if let Some((_, value)) = args.iter().find(|(arg, _)| *arg == name) {
            output.push_str(value);
        } else {
            output.push('{');
            output.push_str(name);
            output.push('}');
        }
        rest = after_close;
    }
    output.push_str(rest);
    output
}

pub fn catalog(language: &str) -> Value {
    let mut merged = en_map().clone();
    if resolve_language(language) == "ru" {
        for (key, value) in ru_map() {
            if !value.is_empty() {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    serde_json::to_value(merged).unwrap_or_else(|_| Value::Object(Default::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(template: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut rest = template;
        while let Some((_, after_open)) = rest.split_once('{') {
            let Some((name, after_close)) = after_open.split_once('}') else {
                panic!("unclosed placeholder in {template:?}");
            };
            assert!(!name.is_empty(), "empty placeholder in {template:?}");
            names.insert(name.to_owned());
            rest = after_close;
        }
        names
    }

    #[test]
    fn catalogs_have_matching_keys_and_placeholders() {
        let en = en_map();
        let ru = ru_map();
        assert!(!en.is_empty());
        assert_eq!(
            en.keys().collect::<BTreeSet<_>>(),
            ru.keys().collect::<BTreeSet<_>>()
        );
        for (key, en_value) in en {
            let ru_value = &ru[key];
            assert!(!en_value.trim().is_empty(), "empty English string: {key}");
            assert!(!ru_value.trim().is_empty(), "empty Russian string: {key}");
            assert_eq!(
                placeholders(en_value),
                placeholders(ru_value),
                "placeholder mismatch for key {key}"
            );
        }
    }

    #[test]
    fn resolves_language_and_falls_back_to_english() {
        assert_eq!(resolve_language("en"), "en");
        assert_eq!(resolve_language("ru"), "ru");
        assert_eq!(text("en", "nav.queue"), "Queue");
        assert_eq!(text("ru", "nav.queue"), "Очередь");
        assert_eq!(
            format("en", "notice.moved", &[("count", "3".into())]),
            "Moved: 3"
        );
        assert_eq!(
            format("ru", "notice.moved", &[("count", "3".into())]),
            "Перемещено: 3"
        );
    }
}
