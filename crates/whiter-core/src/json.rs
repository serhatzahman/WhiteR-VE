//! Building JSON without `serde_json::json!`, whose expansion can panic.

use serde_json::{Map, Value};

pub fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(Map::from_iter(
        entries.map(|(key, value)| (key.to_owned(), value)),
    ))
}
