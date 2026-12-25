//! Descriptions in YAML, which includes JSON.
//!
//! ```yaml
//! project: web
//! workloads:
//!   - vmid: 120
//!     name: shop
//!     kind: lxc_ct
//!     vcpus: 2
//!     memory_mib: 1024
//!     container:
//!       template: debian-12.tar.zst
//!       disk: { size_gib: 8, pool: tank }
//!       nics: [{ bridge: vmbr0 }]
//!   - vmid: 119
//!     state: absent
//! settings:
//!   backup_plans:
//!     nightly: { repository: vault, calendar: "0 2 * * *", timezone: Europe/Istanbul }
//! ```

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Map, Value};
use whiter_core::Workload;

use crate::IacError;
use crate::settings::{SettingKind, SettingRef};
use crate::workload::WorkloadSpec;

const ABSENT: &str = "absent";

#[derive(Debug, Clone, PartialEq)]
pub enum WorkloadEntry {
    Present(Box<WorkloadSpec>),
    /// The name protects a workload that has got the number since then.
    Absent {
        vmid: u32,
        name: Option<String>,
    },
}

#[derive(Debug, Default)]
pub struct Document {
    pub workloads: Vec<WorkloadEntry>,
    /// `None` for those that should not exist.
    pub settings: BTreeMap<SettingRef, Option<Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDocument {
    /// For the workloads that do not name one.
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    workloads: Vec<BTreeMap<String, Value>>,
    #[serde(default)]
    settings: BTreeMap<String, BTreeMap<String, Value>>,
}

fn wrong(message: String) -> IacError {
    IacError::Description(message)
}

impl WorkloadEntry {
    pub fn vmid(&self) -> u32 {
        match self {
            Self::Present(spec) => spec.vmid,
            Self::Absent { vmid, .. } => *vmid,
        }
    }

    fn read(mut fields: BTreeMap<String, Value>, project: Option<&str>) -> Result<Self, String> {
        let state = fields.remove("state");
        let state = match &state {
            None => None,
            Some(Value::String(state)) => Some(state.as_str()),
            Some(_) => return Err("state has to be a word".to_owned()),
        };
        let running = match state {
            None => None,
            Some("running") => Some(true),
            Some("stopped") => Some(false),
            Some(ABSENT) => {
                let vmid = fields.get("vmid").and_then(Value::as_u64);
                let name = fields.get("name").and_then(Value::as_str);
                return Ok(Self::Absent {
                    vmid: vmid
                        .and_then(|vmid| u32::try_from(vmid).ok())
                        .ok_or("vmid is missing")?,
                    name: name.map(str::to_owned),
                });
            }
            Some(other) => {
                return Err(format!(
                    "state is running, stopped, or absent, but not {other}"
                ));
            }
        };
        if fields.contains_key("running") {
            return Err("use 'state: running' or 'state: stopped'".to_owned());
        }
        if let Some(running) = running {
            fields.insert("running".to_owned(), Value::from(running));
        }
        if let Some(project) = project
            && !fields.contains_key("project_id")
        {
            let entry = fields.entry("project".to_owned());
            entry.or_insert_with(|| Value::from(project));
        }
        let fields: Value = fields.into_iter().collect();
        let spec: WorkloadSpec =
            serde_path_to_error::deserialize(fields).map_err(|err| err.to_string())?;
        spec.validate()?;
        Ok(Self::Present(Box::new(spec)))
    }
}

impl Document {
    /// Describes workloads that exist, so that they can be managed with a description from then
    /// on.
    pub fn describe(workloads: &[Workload]) -> Result<Value, IacError> {
        let mut described = Vec::new();
        for workload in workloads {
            let spec = serde_json::to_value(WorkloadSpec::from(workload))
                .map_err(|err| wrong(err.to_string()))?;
            let mut fields = match spec {
                Value::Object(fields) => fields,
                _ => Map::new(),
            };
            let is_running = fields.remove("running") == Some(Value::Bool(true));
            let state = if is_running { "running" } else { "stopped" };
            fields.insert("state".to_owned(), Value::from(state));
            described.push(Value::Object(fields));
        }
        Ok(Value::from_iter([("workloads", described)]))
    }

    pub fn parse(text: &str) -> Result<Self, IacError> {
        let raw: RawDocument =
            serde_yaml_ng::from_str(text).map_err(|err| wrong(err.to_string()))?;
        let mut document = Self::default();
        for (index, fields) in raw.workloads.into_iter().enumerate() {
            let title = match (fields.get("vmid"), fields.get("name")) {
                (Some(vmid), _) => format!("workload {vmid}"),
                (None, Some(name)) => format!("workload {name}"),
                (None, None) => format!("workload number {}", index + 1),
            };
            let entry = WorkloadEntry::read(fields, raw.project.as_deref())
                .map_err(|err| wrong(format!("{title}: {err}")))?;
            document.workloads.push(entry);
        }
        for (kind, entries) in raw.settings {
            let known = SettingKind::ALL.map(SettingKind::as_str).join(", ");
            let kind = SettingKind::parse(&kind)
                .ok_or_else(|| wrong(format!("there are no '{kind}' settings, only {known}")))?;
            for (name, value) in entries {
                let setting = SettingRef { kind, name };
                let value = match value {
                    Value::String(word) if word == ABSENT => None,
                    value => {
                        kind.validate(&value)
                            .map_err(|err| wrong(format!("{setting}: {err}")))?;
                        Some(value)
                    }
                };
                document.settings.insert(setting, value);
            }
        }
        document.ensure_unambiguous()?;
        Ok(document)
    }

    /// Adds what another file describes.
    pub fn merge(&mut self, other: Self) -> Result<(), IacError> {
        for (setting, value) in other.settings {
            if self.settings.contains_key(&setting) {
                return Err(wrong(format!("{setting} is described twice")));
            }
            self.settings.insert(setting, value);
        }
        self.workloads.extend(other.workloads);
        self.ensure_unambiguous()
    }

    fn ensure_unambiguous(&self) -> Result<(), IacError> {
        let mut seen = BTreeSet::new();
        for entry in &self.workloads {
            if !seen.insert(entry.vmid()) {
                let vmid = entry.vmid();
                return Err(wrong(format!("workload {vmid} is described twice")));
            }
        }
        Ok(())
    }
}
