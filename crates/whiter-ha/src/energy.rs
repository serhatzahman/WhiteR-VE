//! What the hosts consume and what that costs.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use whiter_core::{CoreError, CoreResult, Record};

const MAX_PRICE: f64 = 1000.0;

/// Energy a host has used on one day (UTC).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyDay {
    pub node: String,
    pub day: NaiveDate,
    pub watt_hours: f64,
    /// Time the measurements cover.
    pub measured_secs: u64,
}

impl EnergyDay {
    pub fn new(node: &str, day: NaiveDate) -> Self {
        Self {
            node: node.to_owned(),
            day,
            watt_hours: 0.0,
            measured_secs: 0,
        }
    }

    pub fn add(&mut self, watt_hours: f64, secs: u64) {
        self.watt_hours += watt_hours;
        self.measured_secs = self.measured_secs.saturating_add(secs);
    }

    pub fn kwh(&self) -> f64 {
        self.watt_hours / 1000.0
    }
}

impl Record for EnergyDay {
    const KIND: &'static str = "energy_day";

    fn key(&self) -> String {
        format!("{}.{}", self.day, self.node)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnergyPrice {
    pub per_kwh: f64,
    /// Three letters, such as TRY.
    pub currency: String,
}

impl EnergyPrice {
    pub const KEY: &'static str = "cluster";

    pub fn validate(&self) -> CoreResult<()> {
        if !self.per_kwh.is_finite() || !(0.0..=MAX_PRICE).contains(&self.per_kwh) {
            return Err(CoreError::Validation(format!(
                "the price of a kilowatt hour must be between 0 and {MAX_PRICE}"
            )));
        }
        if self.currency.len() != 3 || !self.currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(CoreError::Validation(
                "currencies are written with three capital letters, such as EUR".to_owned(),
            ));
        }
        Ok(())
    }
}

impl Record for EnergyPrice {
    const KIND: &'static str = "energy_price";

    fn key(&self) -> String {
        Self::KEY.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energy_adds_up_and_prices_are_checked() {
        let mut day = EnergyDay::new("n1", NaiveDate::default());
        day.add(125.0, 1800);
        day.add(125.0, 1800);
        assert!((day.kwh() - 0.25).abs() < 1e-9);
        assert_eq!(day.measured_secs, 3600);
        let price = |per_kwh, currency: &str| EnergyPrice {
            per_kwh,
            currency: currency.to_owned(),
        };
        assert!(price(2.6, "TRY").validate().is_ok());
        for bad in [price(-1.0, "TRY"), price(f64::NAN, "TRY"), price(1.0, "tl")] {
            assert!(bad.validate().is_err());
        }
    }
}
