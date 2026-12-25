//! Values as Terraform encodes them. All attributes of this provider are strings, numbers, or
//! truth values. More complex settings are JSON in a string.

use std::collections::BTreeMap;

use serde_json::Value;

use super::messages::DynamicValue;
use crate::IacError;

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) enum Attr {
    #[default]
    Null,
    /// Only known once something else has been created.
    Unknown,
    Bool(bool),
    Number(f64),
    Text(String),
}

/// Attributes of a resource.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Attrs(BTreeMap<String, Attr>);

fn wrong(message: &str) -> IacError {
    IacError::Provider(format!("unexpected value of Terraform: {message}"))
}

impl Attr {
    pub(super) fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    pub(super) fn number(value: impl Into<f64>) -> Self {
        Self::Number(value.into())
    }

    fn encode(&self) -> rmpv::Value {
        match self {
            Self::Null => rmpv::Value::Nil,
            Self::Unknown => rmpv::Value::Ext(0, vec![0]),
            Self::Bool(value) => (*value).into(),
            Self::Text(value) => value.as_str().into(),
            Self::Number(value) => match whole(*value) {
                Some(value) => value.into(),
                None => (*value).into(),
            },
        }
    }

    fn decode(value: rmpv::Value) -> Result<Self, IacError> {
        Ok(match value {
            rmpv::Value::Nil => Self::Null,
            // Anything else in there only narrows down what the value could be.
            rmpv::Value::Ext(..) => Self::Unknown,
            rmpv::Value::Boolean(value) => Self::Bool(value),
            rmpv::Value::String(value) => {
                Self::Text(value.into_str().ok_or_else(|| wrong("text is not UTF-8"))?)
            }
            other => Self::Number(other.as_f64().ok_or_else(|| wrong("an unknown type"))?),
        })
    }
}

/// The whole number that a `f64` stands for, if it is one that it can hold exactly.
pub(super) fn whole(value: f64) -> Option<i64> {
    const LIMIT: f64 = 9_007_199_254_740_992.0;
    if value.fract() != 0.0 || value.abs() > LIMIT {
        return None;
    }
    format!("{value:.0}").parse().ok()
}

impl Attrs {
    pub(super) fn get(&self, name: &str) -> &Attr {
        self.0.get(name).unwrap_or(&Attr::Null)
    }

    pub(super) fn set(&mut self, name: &str, value: Attr) {
        self.0.insert(name.to_owned(), value);
    }

    /// `None` if it is not set, or not known yet.
    pub(super) fn text(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Attr::Text(value) => Some(value),
            _ => None,
        }
    }

    pub(super) fn has_unknown(&self) -> bool {
        self.0.values().any(|value| *value == Attr::Unknown)
    }

    /// `None` if there is no resource.
    pub(super) fn decode(value: Option<&DynamicValue>) -> Result<Option<Self>, IacError> {
        let Some(value) = value else {
            return Ok(None);
        };
        if value.msgpack.is_empty() {
            return match value.json.is_empty() {
                true => Ok(None),
                false => Self::decode_json(&value.json),
            };
        }
        let mut content = value.msgpack.as_slice();
        let decoded = rmpv::decode::read_value(&mut content).map_err(|e| wrong(&e.to_string()))?;
        let entries = match decoded {
            rmpv::Value::Nil => return Ok(None),
            rmpv::Value::Map(entries) => entries,
            _ => return Err(wrong("not an object")),
        };
        let mut attrs = Self::default();
        for (name, value) in entries {
            let name = name.as_str().ok_or_else(|| wrong("a name is not text"))?;
            attrs.0.insert(name.to_owned(), Attr::decode(value)?);
        }
        Ok(Some(attrs))
    }

    pub(super) fn decode_json(json: &[u8]) -> Result<Option<Self>, IacError> {
        let decoded = serde_json::from_slice(json).map_err(|err| wrong(&err.to_string()))?;
        let entries = match decoded {
            Value::Null => return Ok(None),
            Value::Object(entries) => entries,
            _ => return Err(wrong("not an object")),
        };
        let mut attrs = Self::default();
        for (name, value) in entries {
            let value = match value {
                Value::Null => Attr::Null,
                Value::Bool(value) => Attr::Bool(value),
                Value::String(value) => Attr::Text(value),
                Value::Number(value) => Attr::Number(
                    value
                        .as_f64()
                        .ok_or_else(|| wrong("a number is too large"))?,
                ),
                Value::Array(_) | Value::Object(_) => return Err(wrong("an unknown type")),
            };
            attrs.0.insert(name, value);
        }
        Ok(Some(attrs))
    }

    /// Terraform wants to see all attributes that the schema names, and no others.
    pub(super) fn encode(
        &self,
        names: impl Iterator<Item = &'static str>,
    ) -> Result<DynamicValue, IacError> {
        let entries = names.map(|name| (name.into(), self.get(name).encode()));
        encode(&rmpv::Value::Map(entries.collect()))
    }
}

pub(super) fn encode_absent() -> Result<DynamicValue, IacError> {
    encode(&rmpv::Value::Nil)
}

fn encode(value: &rmpv::Value) -> Result<DynamicValue, IacError> {
    let mut msgpack = Vec::new();
    rmpv::encode::write_value(&mut msgpack, value).map_err(|err| wrong(&err.to_string()))?;
    Ok(DynamicValue {
        msgpack,
        json: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_survive_both_encodings() -> Result<(), IacError> {
        let mut attrs = Attrs::default();
        attrs.set("a", Attr::text("x"));
        attrs.set("b", Attr::number(4096u32));
        attrs.set("c", Attr::Bool(true));
        attrs.set("d", Attr::Unknown);
        attrs.set("e", Attr::number(0.5));
        attrs.set("f", Attr::Null);
        let names = ["a", "b", "c", "d", "e", "f"];
        let encoded = attrs.encode(names.into_iter())?;
        assert_eq!(Attrs::decode(Some(&encoded))?, Some(attrs));
        // Whole numbers have to look like some.
        assert!(
            encoded
                .msgpack
                .windows(3)
                .any(|bytes| bytes == [0xcd, 0x10, 0x00])
        );
        assert_eq!(Attrs::decode(Some(&encode_absent()?))?, None);

        let json = br#"{"a": "x", "b": 7, "c": null}"#;
        let decoded = Attrs::decode_json(json)?.unwrap_or_default();
        assert_eq!(decoded.text("a"), Some("x"));
        assert_eq!(decoded.get("b"), &Attr::number(7u8));
        assert_eq!(decoded.get("c"), &Attr::Null);
        Ok(())
    }
}
