//! Turkish and English texts.

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource, FluentValue};
use serde::{Deserialize, Serialize};
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Tr,
    En,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::Tr, Self::En];

    /// That of the operating system, if it is one of the two.
    pub fn of_system() -> Self {
        let locale = sys_locale::get_locale().unwrap_or_default();
        if locale.to_ascii_lowercase().starts_with("tr") {
            Self::Tr
        } else {
            Self::En
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Tr => "TR",
            Self::En => "EN",
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::Tr => include_str!("i18n/tr.ftl"),
            Self::En => include_str!("i18n/en.ftl"),
        }
    }
}

/// Marks the name of a text, so that a test can find it.
#[macro_export]
macro_rules! key {
    ($key:literal) => {
        $key
    };
}

/// A text of the user interface, with values that are filled in.
#[macro_export]
macro_rules! say {
    ($ui:expr, $key:literal $(,)?) => {
        $ui.text.get($key)
    };
    ($ui:expr, $key:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $ui.text.with($key, &[$((stringify!($name), ($value).to_string().as_str())),+])
    };
}

pub struct Translator {
    language: Language,
    bundle: FluentBundle<FluentResource>,
}

impl Translator {
    pub fn new(language: Language) -> Self {
        let id = match language {
            Language::Tr => unic_langid::langid!("tr"),
            Language::En => unic_langid::langid!("en"),
        };
        let mut bundle = FluentBundle::new(vec![id]);
        // Everything is written from left to right here.
        bundle.set_use_isolating(false);
        let resource = FluentResource::try_new(language.source().to_owned());
        let resource = resource.unwrap_or_else(|(partial, errors)| {
            warn!(?errors, "a text has an error");
            partial
        });
        if let Err(errors) = bundle.add_resource(resource) {
            warn!(?errors, "a text is there twice");
        }
        Self { language, bundle }
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn get(&self, key: &str) -> String {
        self.with(key, &[])
    }

    /// Fills in values, which are not translated.
    pub fn with(&self, key: &str, values: &[(&str, &str)]) -> String {
        let pattern = self.bundle.get_message(key).and_then(|text| text.value());
        let Some(pattern) = pattern else {
            return key.to_owned();
        };
        let args: FluentArgs = values
            .iter()
            .map(|&(name, value)| (name, counted(value)))
            .collect();
        let mut errors = Vec::new();
        self.bundle
            .format_pattern(pattern, Some(&args), &mut errors)
            .into_owned()
    }

    #[cfg(test)]
    fn keys(&self) -> std::collections::BTreeSet<String> {
        let parsed = fluent_bundle::FluentResource::try_new(self.language.source().to_owned());
        let resource = parsed.unwrap_or_else(|(partial, _)| partial);
        let entries = resource.entries().filter_map(|entry| match entry {
            fluent_syntax::ast::Entry::Message(message) => Some(message.id.name.to_owned()),
            _ => None,
        });
        entries.collect()
    }
}

/// Whole numbers choose between singular and plural. Everything else, such as the name "007",
/// stays as it is.
fn counted(value: &str) -> FluentValue<'_> {
    match value.parse::<u32>() {
        Ok(number) if number.to_string() == value => FluentValue::from(number),
        _ => FluentValue::from(value),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Text keys that appear in the program, together with the file.
    fn used_keys() -> Result<BTreeSet<(String, String)>, std::io::Error> {
        let mut used = BTreeSet::new();
        let mut directories =
            vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(directory)? {
                let path = entry?.path();
                if path.is_dir() {
                    directories.push(path);
                    continue;
                }
                if path.extension().is_none_or(|extension| extension != "rs") {
                    continue;
                }
                let content = std::fs::read_to_string(&path)?;
                // The tests of this file contain the marks themselves.
                let content = match content.split_once("#[cfg(test)]\nmod tests") {
                    Some((program, _)) if path.ends_with("i18n.rs") => program,
                    _ => content.as_str(),
                };
                // Keys are marked, so that none is missed and nothing else is taken for one.
                let marks = ["say!(", "key!("].into_iter();
                for part in marks.flat_map(|mark| content.split(mark).skip(1)) {
                    let key = part.split('"').nth(1).unwrap_or_default();
                    used.insert((key.to_owned(), path.display().to_string()));
                }
            }
        }
        Ok(used)
    }

    #[test]
    fn both_languages_have_the_same_texts_and_every_used_one() -> TestResult {
        let [turkish, english] = Language::ALL.map(|language| Translator::new(language).keys());
        assert!(!turkish.is_empty());
        let missing: Vec<_> = turkish.symmetric_difference(&english).collect();
        assert!(missing.is_empty(), "only in one language: {missing:?}");
        let used = used_keys()?;
        let unknown: Vec<_> = used
            .iter()
            .filter(|(key, _)| !english.contains(key))
            .collect();
        assert!(unknown.is_empty(), "no text for {unknown:#?}");
        let used: BTreeSet<_> = used.into_iter().map(|(key, _)| key).collect();
        let unused: Vec<_> = english.difference(&used).collect();
        assert!(unused.is_empty(), "nobody uses {unused:#?}");
        Ok(())
    }

    #[test]
    fn values_are_filled_in() {
        let translator = Translator::new(Language::En);
        let text = translator.with(crate::key!("tasks-running"), &[("count", "3")]);
        assert!(text.contains('3'), "{text}");
        assert_eq!(translator.get("no-such-key"), "no-such-key");
        for (days, expected) in [
            ("1", "Full in about 1 day at this rate"),
            ("12", "Full in about 12 days at this rate"),
            ("007", "Full in about 007 days at this rate"),
        ] {
            assert_eq!(
                translator.with(crate::key!("forecast-full"), &[("days", days)]),
                expected
            );
        }
    }

    #[test]
    fn no_text_has_an_emoji() {
        for language in Language::ALL {
            let emoji = language
                .source()
                .chars()
                .find(|c| matches!(u32::from(*c), 0x2600..=0x27BF | 0x1F000..=0x1FAFF | 0xFE0F));
            assert_eq!(emoji, None);
        }
    }
}
