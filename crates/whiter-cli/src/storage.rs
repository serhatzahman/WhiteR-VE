//! Storage pools and how they become full.

use anyhow::Result;
use serde_json::Value;
use whiter_client::ApiRequest;
use whiter_core::{StorageForecast, StoragePoolStatus};

use crate::Session;
use crate::output::{Format, size};

fn growth(forecast: &StorageForecast) -> String {
    let change = size(forecast.bytes_per_day.unsigned_abs());
    let sign = if forecast.bytes_per_day < 0 { "-" } else { "" };
    format!("{sign}{change}")
}

fn row(pool: &StoragePoolStatus) -> Value {
    let forecast = pool.forecast.as_ref();
    let full = forecast
        .and_then(|forecast| forecast.full_in_days)
        .map(|days| format!("{days} {}", if days == 1 { "day" } else { "days" }));
    Value::from_iter([
        ("name", Value::from(pool.name.as_str())),
        ("online", Value::from(pool.online)),
        ("used", Value::from(size(pool.used_bytes()))),
        ("free", Value::from(size(pool.available_bytes))),
        ("total", Value::from(size(pool.total_bytes))),
        ("growth", Value::from(forecast.map(growth))),
        ("full", Value::from(full)),
    ])
}

pub async fn run(session: &Session, node: Option<&str>) -> Result<()> {
    let request = ApiRequest::get(&["storage", "pools"]).on(node);
    let answer = session.client.call(&request).await?;
    if session.format == Format::Json {
        return session.format.show(&answer);
    }
    let pools: Vec<StoragePoolStatus> = serde_json::from_value(answer)?;
    let columns = [
        ("POOL", "/name"),
        ("ONLINE", "/online"),
        ("USED", "/used"),
        ("FREE", "/free"),
        ("TOTAL", "/total"),
        ("GROWTH PER DAY", "/growth"),
        ("FULL IN ABOUT", "/full"),
    ];
    let rows: Vec<Value> = pools.iter().map(row).collect();
    session.format.list(&columns, &Value::from(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_can_be_negative() {
        for (bytes_per_day, expected) in [(2 << 30, "2.0 GiB"), (-(3 << 20), "-3.0 MiB")] {
            let forecast = StorageForecast {
                bytes_per_day,
                full_in_days: None,
            };
            assert_eq!(growth(&forecast), expected);
        }
    }
}
