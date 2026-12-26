//! Localization: string tables loaded from JSON, the player's preferred languages, plural
//! rules for the common languages, and `{name}` arguments.
//!
//! A table is a JSON object. Nested objects make dotted keys, and an object whose keys are
//! plural categories (`zero`, `one`, `two`, `few`, `many`, `other`) is a plural:
//!
//! ```json
//! { "menu": { "play": "Play", "quit": "Quit" },
//!   "colonists": { "one": "{n} colonist", "other": "{n} colonists" },
//!   "hello": "Hello, {name}" }
//! ```
//!
//! ```ignore
//! let langs = [("en", include_str!("../lang/en.json")), ("fr", include_str!("../lang/fr.json"))];
//! palmkiln::i18n::install(Strings::pick(&langs, &platform::preferred_languages())?);
//! ui.button(&tr("menu.play"));
//! tr_n("colonists", 3);                       // "3 colonists"
//! i18n::format(&tr("hello"), &[("name", "Mark")]);
//! ```
//!
//! A missing key returns the key itself and is logged once, so it shows in captures.

use crate::json::Json;
use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

/// CLDR plural category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Plural {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Plural {
    fn from_name(s: &str) -> Option<Plural> {
        Some(match s {
            "zero" => Plural::Zero,
            "one" => Plural::One,
            "two" => Plural::Two,
            "few" => Plural::Few,
            "many" => Plural::Many,
            "other" => Plural::Other,
            _ => return None,
        })
    }
}

/// The plural category of the whole number `n` in `lang` (a BCP 47 tag; only the language
/// part counts, except `pt-PT`). Covers English, the Germanic, Romance, Slavic, Baltic and
/// Celtic families in common use (Icelandic included), Arabic, Hebrew, and the languages
/// without plurals (Chinese, Japanese, Korean, Thai, Vietnamese, Indonesian, Malay). Turkish
/// uses the English rule, as CLDR has it. Unknown languages use the English rule.
/// Rules follow CLDR 44 for whole numbers.
pub fn plural(lang: &str, n: i64) -> Plural {
    let tag = lang.to_ascii_lowercase().replace('_', "-");
    let base = tag.split('-').next().unwrap_or("");
    let n = n.unsigned_abs();
    let (m10, m100) = (n % 10, n % 100);
    match base {
        "ja" | "zh" | "ko" | "th" | "vi" | "id" | "ms" | "my" | "lo" | "km" | "yue" => Plural::Other,
        // French, Brazilian Portuguese, Hindi and similar: 0 and 1 are singular.
        "fr" | "hi" | "bn" | "fa" | "gu" | "kn" | "zu" | "am" => {
            if n <= 1 {
                Plural::One
            } else {
                Plural::Other
            }
        }
        "pt" if tag != "pt-pt" => {
            if n <= 1 {
                Plural::One
            } else {
                Plural::Other
            }
        }
        "ru" | "uk" | "be" => {
            if m10 == 1 && m100 != 11 {
                Plural::One
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                Plural::Few
            } else {
                Plural::Many
            }
        }
        "pl" => {
            if n == 1 {
                Plural::One
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                Plural::Few
            } else {
                Plural::Many
            }
        }
        "cs" | "sk" => match n {
            1 => Plural::One,
            2..=4 => Plural::Few,
            _ => Plural::Other,
        },
        "hr" | "sr" | "bs" => {
            if m10 == 1 && m100 != 11 {
                Plural::One
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                Plural::Few
            } else {
                Plural::Other
            }
        }
        "lt" => {
            if m10 == 1 && !(11..=19).contains(&m100) {
                Plural::One
            } else if (2..=9).contains(&m10) && !(11..=19).contains(&m100) {
                Plural::Few
            } else {
                Plural::Other
            }
        }
        "lv" => {
            if m10 == 0 || (11..=19).contains(&m100) {
                Plural::Zero
            } else if m10 == 1 && m100 != 11 {
                Plural::One
            } else {
                Plural::Other
            }
        }
        "ro" | "mo" => {
            if n == 1 {
                Plural::One
            } else if n == 0 || (1..=19).contains(&m100) {
                Plural::Few
            } else {
                Plural::Other
            }
        }
        "ar" => match n {
            0 => Plural::Zero,
            1 => Plural::One,
            2 => Plural::Two,
            _ if (3..=10).contains(&m100) => Plural::Few,
            _ if (11..=99).contains(&m100) => Plural::Many,
            _ => Plural::Other,
        },
        // Icelandic: 1, 21, 31, ... but not 11, 111.
        "is" => {
            if m10 == 1 && m100 != 11 {
                Plural::One
            } else {
                Plural::Other
            }
        }
        "he" | "iw" => match n {
            1 => Plural::One,
            2 => Plural::Two,
            _ => Plural::Other,
        },
        "ga" => match n {
            1 => Plural::One,
            2 => Plural::Two,
            3..=6 => Plural::Few,
            7..=10 => Plural::Many,
            _ => Plural::Other,
        },
        "cy" => match n {
            0 => Plural::Zero,
            1 => Plural::One,
            2 => Plural::Two,
            3 => Plural::Few,
            6 => Plural::Many,
            _ => Plural::Other,
        },
        "sl" => match m100 {
            1 => Plural::One,
            2 => Plural::Two,
            3 | 4 => Plural::Few,
            _ => Plural::Other,
        },
        _ => {
            if n == 1 {
                Plural::One
            } else {
                Plural::Other
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Text(String),
    Plural(Vec<(Plural, String)>),
}

/// One language's strings.
#[derive(Clone, Debug, Default)]
pub struct Strings {
    /// The language tag the table was loaded as (`"fr"`).
    pub lang: String,
    table: HashMap<String, Entry>,
    /// Looked up when a key is missing here (`with_fallback`).
    fallback: Option<Box<Strings>>,
}

impl Strings {
    /// Parse a JSON table (see the module docs).
    pub fn from_json(lang: &str, json: &str) -> Result<Strings, String> {
        let doc = Json::parse(json).map_err(|e| format!("{lang} strings: {e}"))?;
        let mut table = HashMap::new();
        flatten("", &doc, &mut table).map_err(|e| format!("{lang} strings: {e}"))?;
        Ok(Strings { lang: lang.to_string(), table, fallback: None })
    }

    /// Use `other` for keys missing from this table (usually the language the game was
    /// written in).
    pub fn with_fallback(mut self, other: Strings) -> Strings {
        self.fallback = Some(Box::new(other));
        self
    }

    /// The table for the player's best language among `available` (tag, JSON) pairs, with
    /// the first as fallback for missing keys. `preferred` is usually
    /// `platform::preferred_languages()`.
    pub fn pick(available: &[(&str, &str)], preferred: &[String]) -> Result<Strings, String> {
        let tags: Vec<&str> = available.iter().map(|a| a.0).collect();
        let i = best_language(&tags, preferred).unwrap_or(0);
        let (lang, json) = available.get(i).ok_or("no languages given")?;
        let s = Strings::from_json(lang, json)?;
        if i == 0 {
            return Ok(s);
        }
        Ok(s.with_fallback(Strings::from_json(available[0].0, available[0].1)?))
    }

    /// Number of keys (not counting the fallback).
    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// The text for `key`, or `None`. A plural key gives its `other` form.
    pub fn get(&self, key: &str) -> Option<&str> {
        match self.table.get(key) {
            Some(Entry::Text(t)) => Some(t),
            Some(Entry::Plural(forms)) => forms.iter().find(|f| f.0 == Plural::Other).or(forms.first()).map(|f| f.1.as_str()),
            None => self.fallback.as_ref()?.get(key),
        }
    }

    /// The text for `key`, or the key itself when missing.
    pub fn tr<'s>(&'s self, key: &'s str) -> &'s str {
        match self.get(key) {
            Some(t) => t,
            None => {
                missing(key, &self.lang);
                key
            }
        }
    }

    /// The plural form of `key` for `n`, with `{n}` replaced by `n`.
    pub fn tr_n(&self, key: &str, n: i64) -> String {
        let form = match self.table.get(key) {
            Some(Entry::Plural(forms)) => {
                let want = plural(&self.lang, n);
                forms.iter().find(|f| f.0 == want).or_else(|| forms.iter().find(|f| f.0 == Plural::Other)).map(|f| f.1.as_str())
            }
            Some(Entry::Text(t)) => Some(t.as_str()),
            None => match &self.fallback {
                Some(f) => return f.tr_n(key, n),
                None => None,
            },
        };
        let form = form.unwrap_or_else(|| {
            missing(key, &self.lang);
            key
        });
        format(form, &[("n", &n.to_string())])
    }
}

fn flatten(prefix: &str, v: &Json, out: &mut HashMap<String, Entry>) -> Result<(), String> {
    let key = |k: &str| if prefix.is_empty() { k.to_string() } else { format!("{prefix}.{k}") };
    match v {
        Json::Obj(map) => {
            if !prefix.is_empty() && !map.is_empty() && map.keys().all(|k| Plural::from_name(k).is_some()) {
                let mut forms = Vec::new();
                for (k, v) in map {
                    let t = v.as_str().ok_or_else(|| format!("{prefix}.{k}: plural forms must be strings"))?;
                    forms.push((Plural::from_name(k).expect("checked"), t.to_string()));
                }
                out.insert(prefix.to_string(), Entry::Plural(forms));
                return Ok(());
            }
            for (k, v) in map {
                match v {
                    Json::Str(s) => {
                        out.insert(key(k), Entry::Text(s.clone()));
                    }
                    Json::Obj(_) => flatten(&key(k), v, out)?,
                    _ => return Err(format!("{}: expected a string or an object", key(k))),
                }
            }
            Ok(())
        }
        _ => Err("expected an object".to_string()),
    }
}

/// Index of the best of `available` tags for the `preferred` list: an exact match, then
/// the same language and script or region family (`en-GB` takes `en`, `zh-Hant-TW` takes
/// `zh-Hant`), for each preferred language in order.
pub fn best_language(available: &[&str], preferred: &[String]) -> Option<usize> {
    let norm = |s: &str| s.to_ascii_lowercase().replace('_', "-");
    let avail: Vec<String> = available.iter().map(|a| norm(a)).collect();
    for p in preferred {
        let p = norm(p);
        if let Some(i) = avail.iter().position(|a| *a == p) {
            return Some(i);
        }
        // Drop subtags from the end: zh-hant-tw, zh-hant, zh.
        let mut cut = p.as_str();
        while let Some(j) = cut.rfind('-') {
            cut = &cut[..j];
            if let Some(i) = avail.iter().position(|a| a == cut) {
                return Some(i);
            }
        }
        // Same language with another region (pt-PT for pt-BR), but never another script:
        // a zh-TW reader gets zh-Hant or zh, not zh-Hans.
        let want = script_of(&p);
        if let Some(i) = avail.iter().position(|a| a.split('-').next() == Some(cut) && script_of(a).is_none_or(|s| want.as_ref().is_none_or(|w| *w == s))) {
            return Some(i);
        }
    }
    None
}

/// The script a lowercase tag is written in: its four-letter subtag, or the usual one for
/// Chinese by region (Traditional in Taiwan, Hong Kong and Macao) and Serbian (Cyrillic).
fn script_of(tag: &str) -> Option<String> {
    let mut parts = tag.split('-');
    let lang = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    if let Some(s) = rest.iter().find(|p| p.len() == 4 && p.chars().all(|c| c.is_ascii_alphabetic())) {
        return Some(s.to_string());
    }
    match lang {
        "zh" if rest.iter().any(|r| matches!(*r, "tw" | "hk" | "mo")) => Some("hant".into()),
        "zh" if !rest.is_empty() => Some("hans".into()),
        "sr" if !rest.is_empty() => Some("cyrl".into()),
        _ => None,
    }
}

/// Replace `{name}` in `s` with each argument's value (`{{` writes `{`).
pub fn format(s: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(stripped) = after.strip_prefix('{') {
            out.push('{');
            rest = stripped;
            continue;
        }
        match after.find('}') {
            Some(j) => {
                let name = &after[..j];
                match args.iter().find(|a| a.0 == name) {
                    Some(a) => out.push_str(a.1),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

static CURRENT: RwLock<Option<Strings>> = RwLock::new(None);
static MISSING: RwLock<Option<HashSet<String>>> = RwLock::new(None);

fn missing(key: &str, lang: &str) {
    let seen = MISSING.read().ok().is_some_and(|m| m.as_ref().is_some_and(|m| m.contains(key)));
    if !seen {
        if let Ok(mut m) = MISSING.write() {
            m.get_or_insert_with(HashSet::new).insert(key.to_string());
        }
        crate::log::warn(format!("[i18n] missing string \"{key}\" ({lang})"));
    }
}

/// Make `strings` the table `tr` and `tr_n` read.
pub fn install(strings: Strings) {
    if let Ok(mut c) = CURRENT.write() {
        *c = Some(strings);
    }
}

/// The installed table's language, if any.
pub fn language() -> Option<String> {
    CURRENT.read().ok()?.as_ref().map(|s| s.lang.clone())
}

/// The installed table's text for `key` (the key itself if it, or the table, is missing).
pub fn tr(key: &str) -> String {
    match CURRENT.read().ok().as_ref().and_then(|c| c.as_ref()) {
        Some(s) => s.tr(key).to_string(),
        None => key.to_string(),
    }
}

/// The installed table's plural form of `key` for `n`, with `{n}` filled in.
pub fn tr_n(key: &str, n: i64) -> String {
    match CURRENT.read().ok().as_ref().and_then(|c| c.as_ref()) {
        Some(s) => s.tr_n(key, n),
        None => format(key, &[("n", &n.to_string())]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN: &str = r#"{ "menu": { "play": "Play", "quit": "Quit" },
        "colonists": { "one": "{n} colonist", "other": "{n} colonists" },
        "hello": "Hello, {name}", "only_en": "English only" }"#;
    const RU: &str = r#"{ "menu": { "play": "Играть" },
        "colonists": { "one": "{n} колонист", "few": "{n} колониста", "many": "{n} колонистов" } }"#;

    #[test]
    fn tables_plurals_and_fallback() {
        let en = Strings::from_json("en", EN).unwrap();
        assert_eq!(en.len(), 5);
        assert_eq!(en.tr("menu.play"), "Play");
        assert_eq!(en.tr("nope.key"), "nope.key");
        assert_eq!(en.tr_n("colonists", 1), "1 colonist");
        assert_eq!(en.tr_n("colonists", 0), "0 colonists");
        let langs = [("en", EN), ("ru", RU)];
        let ru = Strings::pick(&langs, &["ru-RU".into(), "en".into()]).unwrap();
        assert_eq!(ru.lang, "ru");
        assert_eq!(ru.tr("menu.play"), "Играть");
        assert_eq!(ru.tr("menu.quit"), "Quit", "falls back to the first language");
        assert_eq!(ru.tr_n("colonists", 21), "21 колонист");
        assert_eq!(ru.tr_n("colonists", 3), "3 колониста");
        assert_eq!(ru.tr_n("colonists", 11), "11 колонистов");
        assert_eq!(Strings::pick(&langs, &["de".into()]).unwrap().lang, "en");
        assert!(Strings::from_json("en", "[1]").is_err());
        assert!(Strings::from_json("en", r#"{"a": 3}"#).is_err());
    }

    #[test]
    fn language_matching() {
        let a = ["en", "fr", "pt-BR", "zh-Hans", "zh-Hant"];
        let p = |l: &[&str]| best_language(&a, &l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(p(&["en-GB"]), Some(0));
        assert_eq!(p(&["fr_CA"]), Some(1));
        assert_eq!(p(&["pt-PT"]), Some(2));
        assert_eq!(p(&["zh-Hant-TW"]), Some(4));
        assert_eq!(p(&["de", "fr"]), Some(1));
        assert_eq!(p(&["de"]), None);
        // Another region never crosses scripts.
        assert_eq!(p(&["zh-HK"]), Some(4));
        assert_eq!(p(&["zh-TW"]), Some(4));
        assert_eq!(p(&["zh-CN"]), Some(3));
        let only_simplified = ["en", "zh-Hans"];
        assert_eq!(best_language(&only_simplified, &["zh-TW".to_string()]), None);
        assert_eq!(best_language(&["sr-Latn"], &["sr-RS".to_string()]), None);
    }

    #[test]
    fn plural_rules() {
        let forms = |lang: &str, ns: &[i64]| ns.iter().map(|&n| plural(lang, n)).collect::<Vec<_>>();
        use Plural::*;
        assert_eq!(forms("en", &[0, 1, 2]), [Other, One, Other]);
        assert_eq!(forms("fr", &[0, 1, 2]), [One, One, Other]);
        assert_eq!(forms("pt-BR", &[0, 1]), [One, One]);
        assert_eq!(forms("pt-PT", &[0, 1]), [Other, One]);
        assert_eq!(forms("ru", &[1, 2, 5, 11, 22, 101]), [One, Few, Many, Many, Few, One]);
        assert_eq!(forms("pl", &[1, 3, 5, 22, 21]), [One, Few, Many, Few, Many]);
        assert_eq!(forms("cs", &[1, 3, 5]), [One, Few, Other]);
        assert_eq!(forms("ar", &[0, 1, 2, 5, 15, 100]), [Zero, One, Two, Few, Many, Other]);
        assert_eq!(forms("ja", &[1, 2]), [Other, Other]);
        assert_eq!(forms("ro", &[0, 1, 2, 19, 20, 101, 120]), [Few, One, Few, Few, Other, Few, Other]);
        assert_eq!(forms("is", &[1, 11, 21, 111, 2]), [One, Other, One, Other, Other]);
        assert_eq!(forms("tr", &[1, 2]), [One, Other]);
    }

    #[test]
    fn formatting() {
        assert_eq!(format("Hello, {name}! {n} left", &[("name", "Mark"), ("n", "3")]), "Hello, Mark! 3 left");
        assert_eq!(format("{{literal}} {unknown} {", &[]), "{literal}} {unknown} {");
    }

    #[test]
    fn installed_table() {
        // The only test that installs, so others running at once aren't affected.
        install(Strings::from_json("en", EN).unwrap());
        assert_eq!(tr("menu.quit"), "Quit");
        assert_eq!(tr_n("colonists", 2), "2 colonists");
        assert_eq!(language().as_deref(), Some("en"));
    }
}
