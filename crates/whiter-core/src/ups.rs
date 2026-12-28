//! Batteries that keep a host running for a while when the power fails.

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult, Record};

const MAX_WAIT_SECS: u32 = 4 * 3600;
const MIN_WAIT_SECS: u32 = 10;
const MAX_CHARGE: u8 = 95;
/// Programs of Network UPS Tools for devices with a USB cable.
const USB_DRIVERS: [&str; 8] = [
    "usbhid-ups",
    "nutdrv_qx",
    "blazer_usb",
    "bcmxcp_usb",
    "richcomm_usb",
    "riello_usb",
    "tripplite_usb",
    "nutdrv_atcl_usb",
];

fn usual_driver() -> String {
    "usbhid-ups".to_owned()
}

fn usual_name() -> String {
    "ups".to_owned()
}

/// How a host learns about its battery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum UpsSource {
    /// The device is connected to this host.
    Usb {
        #[serde(default = "usual_driver")]
        driver: String,
    },
    /// Another computer or a network storage device watches it with Network UPS Tools.
    Server {
        /// Host name or IP address, with a port unless it is the usual one.
        address: String,
        #[serde(default = "usual_name")]
        name: String,
    },
}

/// When a host switches itself off. Each host has settings of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsSettings {
    pub node: String,
    pub source: UpsSource,
    /// Without power for so long. Never because of the time if it is missing.
    #[serde(default)]
    pub after_secs: Option<u32>,
    /// With so little charge left. A device that calls its battery low counts in any case.
    pub min_charge_pct: u8,
    /// Lets the device switch its outlets off once the host is down, so that the host starts again
    /// when the power returns. Affects everything that is connected to them.
    #[serde(default)]
    pub cut_outlets: bool,
}

impl Record for UpsSettings {
    const KIND: &'static str = "ups";

    fn key(&self) -> String {
        self.node.clone()
    }
}

fn invalid<T>(reason: impl Into<String>) -> CoreResult<T> {
    Err(CoreError::Validation(reason.into()))
}

impl UpsSource {
    pub fn validate(&self) -> CoreResult<()> {
        match self {
            Self::Usb { driver } if USB_DRIVERS.contains(&driver.as_str()) => Ok(()),
            Self::Usb { .. } => invalid(format!("the driver is one of {}", USB_DRIVERS.join(", "))),
            Self::Server { address, name } => {
                let is_address = |b: u8| b.is_ascii_alphanumeric() || b".-:[]".contains(&b);
                let is_name = |b: u8| b.is_ascii_alphanumeric() || b".-_".contains(&b);
                if !(1..=255).contains(&address.len()) || !address.bytes().all(is_address) {
                    return invalid("the address of the server is a name or an IP address");
                }
                if !(1..=64).contains(&name.len()) || !name.bytes().all(is_name) {
                    return invalid(
                        "the name of the device has letters, digits, '.', '-', and '_'",
                    );
                }
                Ok(())
            }
        }
    }
}

impl UpsSettings {
    pub fn validate(&self) -> CoreResult<()> {
        crate::validate_node_name(&self.node)?;
        self.source.validate()?;
        let waits = MIN_WAIT_SECS..=MAX_WAIT_SECS;
        if self.after_secs.is_some_and(|secs| !waits.contains(&secs)) {
            return invalid(format!(
                "after_secs is a number from {MIN_WAIT_SECS} to {MAX_WAIT_SECS}"
            ));
        }
        if self.min_charge_pct > MAX_CHARGE {
            return invalid(format!("min_charge_pct is at most {MAX_CHARGE}"));
        }
        if self.cut_outlets && !matches!(self.source, UpsSource::Usb { .. }) {
            return invalid(
                "only a host that the device is connected to can switch its outlets off",
            );
        }
        Ok(())
    }
}

/// What the device says.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpsStatus {
    pub on_battery: bool,
    /// The device itself considers its battery almost empty.
    pub is_low: bool,
    /// Another computer has asked everybody to end.
    #[serde(default)]
    pub asks_to_end: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charge_pct: Option<u8>,
    /// How long the battery would last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The battery has to be replaced.
    #[serde(default)]
    pub needs_battery: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sensible_settings_are_accepted() {
        let usual = UpsSettings {
            node: "a".to_owned(),
            source: UpsSource::Usb {
                driver: usual_driver(),
            },
            after_secs: Some(300),
            min_charge_pct: 30,
            cut_outlets: true,
        };
        assert!(usual.validate().is_ok());
        let server = |address: &str, name: &str| UpsSettings {
            source: UpsSource::Server {
                address: address.to_owned(),
                name: name.to_owned(),
            },
            cut_outlets: false,
            ..usual.clone()
        };
        assert!(server("nas.lan:3493", "ups").validate().is_ok());
        assert!(server("[fd00::1]:3493", "ups").validate().is_ok());
        for wrong in [
            server("", "ups"),
            server("a b", "ups"),
            server("nas", "ups\nLIST"),
            UpsSettings {
                after_secs: Some(1),
                ..usual.clone()
            },
            UpsSettings {
                min_charge_pct: 100,
                ..usual.clone()
            },
            UpsSettings {
                source: UpsSource::Usb {
                    driver: "../sh".to_owned(),
                },
                ..usual.clone()
            },
            UpsSettings {
                cut_outlets: true,
                ..server("nas", "ups")
            },
        ] {
            assert!(wrong.validate().is_err(), "{wrong:?}");
        }
    }
}
