//! What people note about a workload. Nothing of it changes how the workload runs.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult};

const MAX_TAGS: usize = 16;
const MAX_TAG_CHARS: usize = 32;
const MAX_NOTES_CHARS: usize = 4096;

/// Tags to find workloads by, and free text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Labels {
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

impl Labels {
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty() && self.notes.is_empty()
    }

    /// Without what people type by accident: spaces around tags, and the line ends of Windows.
    pub fn tidied(&self) -> Self {
        let tags = self.tags.iter().map(|tag| tag.trim().to_owned());
        Self {
            tags: tags.filter(|tag| !tag.is_empty()).collect(),
            notes: self.notes.replace("\r\n", "\n").trim_end().to_owned(),
        }
    }

    pub fn validate(&self) -> CoreResult<()> {
        let invalid = |message: String| Err(CoreError::Validation(message));
        if self.tags.len() > MAX_TAGS {
            return invalid(format!("a workload can have at most {MAX_TAGS} tags"));
        }
        // The rejected tag is not repeated, because it may contain control characters.
        if !self.tags.iter().all(|tag| is_tag(tag)) {
            return invalid(format!(
                "a tag must be 1 to {MAX_TAG_CHARS} letters, digits, spaces, '.', '_' or '-', \
                 starting and ending with a letter or digit"
            ));
        }
        if self.notes.chars().count() > MAX_NOTES_CHARS {
            return invalid(format!(
                "notes can have at most {MAX_NOTES_CHARS} characters"
            ));
        }
        let is_control = |c: char| c.is_control() && !matches!(c, '\n' | '\t');
        if self.notes.contains(is_control) {
            return invalid("notes must not contain control characters".to_owned());
        }
        Ok(())
    }
}

/// Letters of every language are fine: tags are only ever shown and compared.
fn is_tag(tag: &str) -> bool {
    tag.chars().count() <= MAX_TAG_CHARS
        && tag.starts_with(char::is_alphanumeric)
        && tag.ends_with(char::is_alphanumeric)
        && tag
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tagged<const N: usize>(tags: [&str; N]) -> Labels {
        Labels {
            tags: tags.map(str::to_owned).into(),
            notes: String::new(),
        }
    }

    fn noted(notes: &str) -> Labels {
        Labels {
            notes: notes.to_owned(),
            ..Labels::default()
        }
    }

    #[test]
    fn accepts_tags_of_any_language_but_no_syntax() {
        assert!(tagged(["ev", "iş", "test 2", "日本"]).validate().is_ok());
        assert!(tagged(["x".repeat(32).as_str()]).validate().is_ok());
        for bad in ["", " a", "a ", "-a", "a,b", "a\nb", "<b>", &"x".repeat(33)] {
            assert!(tagged([bad]).validate().is_err(), "{bad:?}");
        }
        let many: BTreeSet<String> = (0..17).map(|n| n.to_string()).collect();
        let many = Labels {
            tags: many,
            ..Labels::default()
        };
        assert!(many.validate().is_err());
    }

    #[test]
    fn notes_are_plain_text_of_limited_length() {
        assert!(noted("Line one\n\tLine two").validate().is_ok());
        assert!(noted("\u{1b}[31m").validate().is_err());
        assert!(noted(&"ş".repeat(4096)).validate().is_ok());
        assert!(noted(&"ş".repeat(4097)).validate().is_err());
    }

    #[test]
    fn tidying_makes_equal_tags_one() {
        let labels = Labels {
            tags: ["ev ", "ev", "  "].map(str::to_owned).into(),
            notes: "a\r\nb\n\n".to_owned(),
        };
        let tidied = labels.tidied();
        assert_eq!(tidied.tags, tagged(["ev"]).tags);
        assert_eq!(tidied.notes, "a\nb");
        assert!(tidied.validate().is_ok());
    }
}
