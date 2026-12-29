//! The language of the window. The code says every text in English, which is also its key: `locales/<language>.yml`
//! says it in another language, and a text that is missing there stays English. A new language is one more file.

use std::{
    borrow::Cow,
    cell::Cell,
    fmt::{self, Display},
    sync::RwLock,
};

pub const ENGLISH: &str = "en";

/// Of the window. English until the settings say something else, so `swale mcp` and the tests stay English.
static CHOSEN: RwLock<Cow<'static, str>> = RwLock::new(Cow::Borrowed(ENGLISH));

thread_local! {
    static STAYS_ENGLISH: Cell<bool> = const { Cell::new(false) };
}

/// A text for a person, in the language of the window: `tr!("Drop %{table}", table = name)`.
macro_rules! tr {
    ($english:expr $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::language::translate(
            $english,
            &[$((stringify!($name), $crate::language::value!($name $(= $value)?))),*],
        )
    };
}

/// `name` alone stands for `name = name`, as in a struct.
macro_rules! value {
    ($name:ident) => {
        $name.to_string()
    };
    ($name:ident = $value:expr) => {
        $value.to_string()
    };
}

/// Like `tr!` for a number of things, which picks between the text for one and the text for more.
// shortcut: two forms, which English, German and Turkish need. Polish or Arabic have more, so add them by the rules
// of Unicode (CLDR) before such a language comes.
macro_rules! counted {
    ($count:expr, $one:literal, $more:literal $(, $name:ident $(= $value:expr)?)* $(,)?) => {{
        let english = if $count == 1 { $one } else { $more };
        $crate::language::tr!(english $(, $name $(= $value)?)*)
    }};
}

/// A text for an error. It is translated when it is shown, so that Claude and files can still get it in English.
macro_rules! said {
    ($english:expr $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::language::Said::new(
            $english,
            vec![$((stringify!($name), $crate::language::value!($name $(= $value)?))),*],
        )
    };
}

/// Marks a text that `tr!` gets later out of a table, so that the test finds it.
macro_rules! phrase {
    ($english:literal) => {
        $english
    };
}

pub(crate) use {tr, value};

/// The languages there are, each with its own name for itself.
pub fn all() -> Vec<(String, String)> {
    let translated = rust_i18n::available_locales!().into_iter().map(|language| {
        let own_name = in_language(&language, "English", &[]);
        (language.into_owned(), own_name)
    });
    std::iter::once((ENGLISH.to_owned(), "English".to_owned())).chain(translated).collect()
}

/// Gives the components their texts in the languages that they do not bring along. Once, before the first window.
pub fn init() {
    use gpui_kit::component as gpui_component;
    rust_i18n::extend!(gpui_component);
}

/// None follows the system. What Swale does not speak becomes English.
pub fn choose(language: Option<&str>) {
    let wanted = language.map(str::to_owned).or_else(sys_locale::get_locale).unwrap_or_default();
    let spoken = all().into_iter().map(|(language, _)| language).find(|language| speaks(&wanted, language));
    let spoken = spoken.unwrap_or_else(|| ENGLISH.to_owned());
    // For the texts of the kit.
    rust_i18n::set_locale(&spoken);
    *CHOSEN.write().unwrap_or_else(|broken| broken.into_inner()) = Cow::Owned(spoken);
}

/// Whether "de-AT" or "de_AT" is "de".
fn speaks(wanted: &str, language: &str) -> bool {
    wanted.split(['-', '_']).next() == Some(language)
}

/// For what goes to Claude and into files.
pub fn in_english<T>(act: impl FnOnce() -> T) -> T {
    let before = STAYS_ENGLISH.replace(true);
    let result = act();
    STAYS_ENGLISH.set(before);
    result
}

pub fn translate(english: &str, values: &[(&str, String)]) -> String {
    if STAYS_ENGLISH.get() {
        return in_language(ENGLISH, english, values);
    }
    let language = CHOSEN.read().unwrap_or_else(|broken| broken.into_inner());
    in_language(&language, english, values)
}

fn in_language(language: &str, english: &str, values: &[(&str, String)]) -> String {
    let text = rust_i18n::t!(english, locale = language);
    let (names, values): (Vec<&str>, Vec<String>) = values.iter().cloned().unzip();
    rust_i18n::replace_patterns(&text, &names, &values)
}

#[derive(Debug, Clone)]
pub struct Said {
    english: &'static str,
    values: Vec<(&'static str, String)>,
}

impl Said {
    pub fn new(english: &'static str, values: Vec<(&'static str, String)>) -> Self {
        Self { english, values }
    }
}

impl Display for Said {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&translate(self.english, &self.values))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, BTreeSet},
        fs,
        path::Path,
    };

    use super::{Said, all, in_english, in_language, speaks};

    /// The texts of the components have keys of their own.
    const OF_THE_KIT: &str = "gpui_component.";

    fn languages() -> Vec<String> {
        all().into_iter().map(|(language, _)| language).skip(1).collect()
    }

    fn texts_of(language: &str) -> BTreeMap<String, String> {
        let texts =
            crate::_rust_i18n_backend().messages_for_locale(language).expect("the language has a file");
        texts.into_iter().map(|(key, text)| (key.into_owned(), text.into_owned())).collect()
    }

    /// The text of the literal that `code` starts with, and what comes after it.
    fn read_literal(code: &str) -> Option<(String, &str)> {
        let mut rest = code.trim_start().strip_prefix('"')?.chars();
        let mut text = String::new();
        loop {
            match rest.next()? {
                '"' => return Some((text, rest.as_str())),
                '\\' => match rest.next()? {
                    'n' => text.push('\n'),
                    '\n' => rest = rest.as_str().trim_start().chars(),
                    other => text.push(other),
                },
                other => text.push(other),
            }
        }
    }

    fn collect_texts(folder: &Path, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_texts(&path, found);
                continue;
            }
            if path.ends_with("language.rs") {
                continue;
            }
            // Git on Windows ends lines with \r\n, which the compiler reads as \n.
            let code = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            // It ends like `tr!` and names a file.
            let code = code.replace("include_str!(", "");
            for name in ["tr!(", "said!(", "phrase!("] {
                let calls = code.split(name).skip(1);
                found.extend(calls.filter_map(read_literal).map(|(text, _)| text));
            }
            for call in code.split("counted!(").skip(1) {
                let one_at = call.find('"').expect("a text for one");
                let (one, rest) = read_literal(&call[one_at..]).expect("a text for one");
                let rest = rest.trim_start().strip_prefix(',').expect("a text for more");
                let (more, _) = read_literal(rest).expect("a text for more");
                found.extend([one, more]);
            }
        }
    }

    fn placeholders(text: &str) -> BTreeSet<&str> {
        text.split("%{").skip(1).filter_map(|rest| rest.split_once('}')).map(|(name, _)| name).collect()
    }

    #[test]
    fn every_language_has_every_text_and_no_other() {
        let mut in_code = BTreeSet::from(["English".to_owned()]);
        collect_texts(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut in_code);
        assert!(in_code.len() > 1000, "only {} texts were found", in_code.len());
        for language in languages() {
            let texts = texts_of(&language);
            let translated: BTreeSet<_> =
                texts.keys().filter(|key| !key.starts_with(OF_THE_KIT)).cloned().collect();
            let missing: Vec<_> = in_code.difference(&translated).collect();
            let unused: Vec<_> = translated.difference(&in_code).collect();
            assert!(missing.is_empty(), "{language} lacks {missing:#?}");
            assert!(unused.is_empty(), "{language} has texts that the code does not: {unused:#?}");
        }
    }

    #[test]
    fn a_translation_keeps_the_placeholders() {
        for language in languages() {
            for (key, text) in texts_of(&language).iter().filter(|(key, _)| !key.starts_with(OF_THE_KIT)) {
                assert_eq!(placeholders(key), placeholders(text), "{language}: {key}");
                assert!(!text.trim().is_empty(), "{language}: {key}");
            }
        }
    }

    #[test]
    fn the_components_have_the_same_texts_in_every_language() {
        let of_the_kit = |language: &String| -> Vec<_> {
            texts_of(language).into_keys().filter(|key| key.starts_with(OF_THE_KIT)).collect()
        };
        let first = of_the_kit(&languages()[0]);
        assert!(!first.is_empty());
        for language in &languages()[1..] {
            assert_eq!(of_the_kit(language), first, "{language}");
        }
    }

    #[test]
    fn a_text_is_filled_in_and_falls_back_to_english() {
        let rows = [("count", "3".to_owned())];
        assert_eq!(in_language("de", "%{count} rows deleted", &rows), "3 Zeilen gelöscht");
        assert_eq!(in_language("tr", "%{count} rows deleted", &rows), "3 satır silindi");
        assert_eq!(in_language("en", "%{count} rows deleted", &rows), "3 rows deleted");
        assert_eq!(in_language("tr", "Nobody translated %{count}.", &rows), "Nobody translated 3.");
        // What a person typed is not a placeholder.
        let name = [("table", "%{count}".to_owned())];
        assert_eq!(in_language("de", "Drop table %{table}", &name), "Tabelle %{count} löschen");
    }

    #[test]
    fn the_language_of_the_system_is_found_with_or_without_its_country() {
        assert!(speaks("de-AT", "de") && speaks("tr_TR", "tr") && speaks("en", "en"));
        assert!(!speaks("den", "de") && !speaks("", "de"));
    }

    #[test]
    fn claude_gets_english() {
        let error = Said::new("Drop table %{table}", vec![("table", "orders".to_owned())]);
        assert_eq!(in_english(|| error.to_string()), "Drop table orders");
    }
}
