//! From where the web interface can be opened.

use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::CoreResult;
use crate::store::{Record, Records, StateStore};

const KEY: &str = "access";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebAccess {
    /// Through Tailscale or WireGuard, and on the host itself.
    #[default]
    Vpn,
    /// From wherever the API can be reached.
    Lan,
    /// Not at all.
    Off,
}

impl WebAccess {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vpn => "vpn",
            Self::Lan => "lan",
            Self::Off => "off",
        }
    }

    /// What applies on a host that was started with `configured`. Its administrators can choose
    /// between the network at home and a VPN in the clients. Only the options of the host switch
    /// the pages off, and then they stay off.
    pub fn in_effect<S: StateStore + ?Sized>(configured: Self, store: &S) -> CoreResult<Self> {
        if configured == Self::Off {
            return Ok(Self::Off);
        }
        let chosen: Option<WebSettings> = store.record(KEY)?;
        Ok(chosen.map_or(configured, |settings| settings.access))
    }

    /// Keeps the choice of the administrators for all hosts of the cluster.
    pub fn choose<S: StateStore + ?Sized>(self, store: &S) -> CoreResult<()> {
        store.put_record(&WebSettings { access: self })
    }
}

impl FromStr for WebAccess {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        [Self::Vpn, Self::Lan, Self::Off]
            .into_iter()
            .find(|access| access.name() == text)
            .ok_or_else(|| "expected vpn, lan, or off".to_owned())
    }
}

/// What the administrators have chosen instead of the option of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSettings {
    pub access: WebAccess,
}

impl Record for WebSettings {
    const KIND: &'static str = "web";

    fn key(&self) -> String {
        KEY.to_owned()
    }
}
