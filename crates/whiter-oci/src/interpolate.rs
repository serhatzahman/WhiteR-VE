//! Variables in Compose files.

use std::collections::BTreeMap;

use serde_yaml_ng::Value;
use whiter_core::{CoreError, CoreResult};

/// Replaces variables in all values. Like in Docker Compose, keys are left alone.
pub fn interpolate(value: &mut Value, variables: &BTreeMap<String, String>) -> CoreResult<()> {
    match value {
        Value::String(text) if text.contains('$') => *text = expand(text, variables)?,
        Value::Sequence(items) => {
            for item in items {
                interpolate(item, variables)?;
            }
        }
        Value::Mapping(entries) => {
            for (_, item) in entries.iter_mut() {
                interpolate(item, variables)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn expand(text: &str, variables: &BTreeMap<String, String>) -> CoreResult<String> {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('$') {
        result.push_str(before);
        if let Some(after) = after.strip_prefix('$') {
            result.push('$');
            rest = after;
        } else if let Some(after) = after.strip_prefix('{') {
            let (expression, after) = split_expression(after).ok_or_else(|| {
                CoreError::Validation(format!("'{text}' has a '${{' without a matching '}}'"))
            })?;
            result.push_str(&evaluate(expression, variables)?);
            rest = after;
        } else if after.starts_with(is_name_start) {
            let end = after.find(|c| !is_name(c)).unwrap_or(after.len());
            let (name, after) = after.split_at(end);
            result.push_str(lookup(name, variables)?);
            rest = after;
        } else {
            return Err(CoreError::Validation(format!(
                "'{text}' has a '$' that is not followed by a variable, write '$$' instead"
            )));
        }
    }
    result.push_str(rest);
    Ok(result)
}

/// Splits at the closing brace, skipping nested expressions.
fn split_expression(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0_u32;
    let mut previous = ' ';
    for (index, c) in text.char_indices() {
        match c {
            '{' if previous == '$' => depth += 1,
            '}' if depth == 0 => return Some((text.get(..index)?, text.get(index + 1..)?)),
            '}' => depth -= 1,
            _ => {}
        }
        previous = c;
    }
    None
}

fn lookup<'a>(name: &str, variables: &'a BTreeMap<String, String>) -> CoreResult<&'a str> {
    // Docker Compose only warns and continues with an empty value.
    variables
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| CoreError::Validation(format!("the variable {name} has no value")))
}

/// Evaluates what is between the braces.
fn evaluate(expression: &str, variables: &BTreeMap<String, String>) -> CoreResult<String> {
    let end = expression.find(|c| !is_name(c)).unwrap_or(expression.len());
    let (name, operation) = expression.split_at(end);
    if !name.starts_with(is_name_start) {
        return Err(CoreError::Validation(format!(
            "'${{{expression}}}' does not name a variable"
        )));
    }
    if operation.is_empty() {
        return lookup(name, variables).map(str::to_owned);
    }
    let value = variables.get(name);
    let (operator, argument, value) = match operation.strip_prefix(':') {
        // With a colon, empty values count as missing.
        Some(operation) => (
            operation.chars().next(),
            operation.get(1..),
            value.filter(|value| !value.is_empty()),
        ),
        None => (operation.chars().next(), operation.get(1..), value),
    };
    let argument = argument.unwrap_or_default();
    match (operator, value) {
        (Some('-' | '?'), Some(value)) => Ok(value.clone()),
        (Some('-'), None) => expand(argument, variables),
        (Some('?'), None) => Err(CoreError::Validation(format!(
            "the variable {name} is required: {argument}"
        ))),
        (Some('+'), Some(_)) => expand(argument, variables),
        (Some('+'), None) => Ok(String::new()),
        _ => Err(CoreError::Validation(format!(
            "'${{{expression}}}' is not understood"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variables() -> BTreeMap<String, String> {
        [("A", "1"), ("EMPTY", ""), ("MONEY", "$A")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into()
    }

    #[test]
    fn expressions_follow_the_compose_specification() -> CoreResult<()> {
        for (text, expected) in [
            ("x$A-${A}y", "x1-1y"),
            ("$$A 5$$", "$A 5$"),
            ("${B:-d}${B-e}${A:-d}", "de1"),
            ("${EMPTY:-d}[${EMPTY-d}]", "d[]"),
            ("${B:-${C:-deep}}!", "deep!"),
            ("${A:+set}${B:+set}", "set"),
            // Values are not expanded again.
            ("$MONEY", "$A"),
            ("${A:?needed}", "1"),
        ] {
            assert_eq!(expand(text, &variables())?, expected, "{text}");
        }
        Ok(())
    }

    #[test]
    fn mistakes_are_reported() {
        for text in [
            "$B",
            "${B}",
            "${B:?x}",
            "${EMPTY:?x}",
            "${A",
            "5$",
            "$ 5",
            "${}",
            "${1}",
            "${A!x}",
            "${A:}",
        ] {
            assert!(expand(text, &variables()).is_err(), "{text}");
        }
    }

    #[test]
    fn only_values_are_replaced() -> Result<(), Box<dyn std::error::Error>> {
        let mut value: Value = serde_yaml_ng::from_str("$A: [$A, {x: '${A}0'}, 5]")?;
        interpolate(&mut value, &variables())?;
        let expected: Value = serde_yaml_ng::from_str("$A: ['1', {x: '10'}, 5]")?;
        assert_eq!(value, expected);
        Ok(())
    }
}
