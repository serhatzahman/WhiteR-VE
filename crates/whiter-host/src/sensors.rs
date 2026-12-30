//! Condition of the disks, temperatures, and power draw.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};

use crate::command::{output, run};

const TIMEOUT: Duration = Duration::from_secs(30);

/// What a disk says about itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskHealth {
    /// `/dev/nvme0`
    pub device: String,
    pub model: String,
    pub serial: String,
    pub capacity_bytes: u64,
    /// The disk itself expects to fail soon.
    pub failing: bool,
    /// Expected remaining life, for disks that wear out.
    pub remaining_pct: Option<u8>,
    pub temperature_c: Option<i32>,
    pub power_on_hours: Option<u64>,
    /// Sectors that were replaced, or are waiting for it, and other unrecoverable errors.
    pub media_errors: u64,
}

impl DiskHealth {
    /// One number for lists, from 0 to 100.
    pub fn score(&self) -> u8 {
        if self.failing {
            return 0;
        }
        let life = self.remaining_pct.unwrap_or(100);
        // Any bad sector is a warning, whatever the disk thinks about it.
        if self.media_errors > 0 {
            life.min(50)
        } else {
            life
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Temperature {
    /// Such as `coretemp` or `nvme`.
    pub sensor: String,
    pub label: String,
    pub celsius: f32,
}

/// Asks all disks. Those that do not support it are left out.
pub(crate) async fn disks() -> CoreResult<Vec<DiskHealth>> {
    let scan = run("smartctl", &["--json", "--scan"], TIMEOUT).await?;
    let mut disks = Vec::new();
    for (name, kind) in parse_scan(&scan)? {
        let mut command = Command::new("smartctl");
        // A sleeping disk is not worth waking up for this.
        command.args(["--json", "--all", "--nocheck=standby"]);
        command.args(device_option(&kind));
        command.arg(&name);
        // The exit status also reports conditions of the disk.
        let answer = output(&mut command, TIMEOUT).await?;
        disks.extend(parse_disk(&name, &answer.stdout));
    }
    Ok(disks)
}

/// A scan that opens no device calls every SATA disk `scsi`, and asked as that, such a disk
/// answers nothing. Without the option, `smartctl` finds out by itself that it is behind SAT.
fn device_option(kind: &str) -> Option<String> {
    (kind != "scsi").then(|| format!("--device={kind}"))
}

fn parse_scan(text: &str) -> CoreResult<Vec<(String, String)>> {
    let scan: Value = serde_json::from_str(text)
        .map_err(|err| CoreError::Hypervisor(format!("unexpected answer of smartctl: {err}")))?;
    let devices = scan.get("devices").and_then(Value::as_array);
    let devices = devices.into_iter().flatten().filter_map(|device| {
        let text = |key: &str| device.get(key)?.as_str().map(str::to_owned);
        Some((text("name")?, text("type")?))
    });
    Ok(devices
        .filter(|(name, kind)| name.starts_with("/dev/") && !kind.starts_with('-'))
        .collect())
}

fn parse_disk(device: &str, text: &str) -> Option<DiskHealth> {
    let info: Value = serde_json::from_str(text).ok()?;
    let number = |pointer: &str| info.pointer(pointer).and_then(Value::as_u64);
    let string = |pointer: &str| {
        let text = info.pointer(pointer).and_then(Value::as_str);
        text.unwrap_or_default().trim().to_owned()
    };
    let passed = info
        .pointer("/smart_status/passed")
        .and_then(Value::as_bool)?;
    let mut disk = DiskHealth {
        device: device.to_owned(),
        model: string("/model_name"),
        serial: string("/serial_number"),
        capacity_bytes: number("/user_capacity/bytes").unwrap_or(0),
        failing: !passed,
        temperature_c: number("/temperature/current").and_then(|t| i32::try_from(t).ok()),
        power_on_hours: number("/power_on_time/hours"),
        ..DiskHealth::default()
    };
    let nvme = "/nvme_smart_health_information_log";
    if let Some(used) = number(&format!("{nvme}/percentage_used")) {
        disk.remaining_pct = Some(remaining(used));
        disk.media_errors = number(&format!("{nvme}/media_errors")).unwrap_or(0);
    }
    let attributes = info.pointer("/ata_smart_attributes/table");
    for attribute in attributes.and_then(Value::as_array).into_iter().flatten() {
        let raw = attribute.pointer("/raw/value").and_then(Value::as_u64);
        let normalized = attribute.get("value").and_then(Value::as_u64);
        match attribute.get("id").and_then(Value::as_u64) {
            // Reallocated, pending, and uncorrectable sectors.
            Some(5 | 197 | 198) => disk.media_errors += raw.unwrap_or(0),
            // Wear, as different manufacturers call it. All count down from 100.
            Some(177 | 202 | 231 | 233) => {
                let left = normalized.and_then(|value| u8::try_from(value.min(100)).ok());
                disk.remaining_pct = disk.remaining_pct.or(left);
            }
            _ => {}
        }
    }
    Some(disk)
}

fn remaining(used_pct: u64) -> u8 {
    u8::try_from(100u64.saturating_sub(used_pct)).unwrap_or(0)
}

fn read_number(path: &Path) -> Option<f64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_text(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.trim().to_owned())
}

fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten();
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

/// All temperatures the kernel knows about, below `/sys/class/hwmon`.
pub(crate) fn temperatures(root: &Path) -> Vec<Temperature> {
    let mut found = Vec::new();
    for chip in subdirectories(root) {
        let sensor = read_text(&chip.join("name")).unwrap_or_default();
        for file in subdirectories(&chip) {
            let name = file.file_name().and_then(|name| name.to_str());
            let Some(input) = name.and_then(|name| name.strip_suffix("_input")) else {
                continue;
            };
            if !input.starts_with("temp") {
                continue;
            }
            // Sensors that are not connected report nonsense.
            let celsius = read_number(&file).map(|milli| (milli / 1000.0) as f32);
            if let Some(celsius) = celsius.filter(|celsius| (1.0..150.0).contains(celsius)) {
                let label = read_text(&chip.join(format!("{input}_label")));
                found.push(Temperature {
                    sensor: sensor.clone(),
                    label: label.unwrap_or_else(|| input.to_owned()),
                    celsius,
                });
            }
        }
    }
    found
}

/// Measures the power draw with the best source the host has.
#[derive(Default)]
pub(crate) struct PowerMeter {
    /// Energy counters of the processors, in microjoules.
    last: Option<(Instant, BTreeMap<PathBuf, f64>)>,
    has_no_controller: bool,
}

impl PowerMeter {
    /// The management controller measures the whole machine, the processors only themselves.
    /// `None` without any source, and the first time for counters.
    pub(crate) async fn watts(&mut self) -> Option<f32> {
        if !self.has_no_controller {
            let args = ["dcmi", "power", "reading"];
            match run("ipmitool", &args, TIMEOUT).await {
                Ok(text) if parse_dcmi(&text).is_some() => return parse_dcmi(&text),
                _ => self.has_no_controller = true,
            }
        }
        power_supplies(Path::new("/sys/class/hwmon"))
            .or_else(|| self.processors(Path::new("/sys/class/powercap")))
    }

    fn processors(&mut self, root: &Path) -> Option<f32> {
        let mut counters = BTreeMap::new();
        for domain in subdirectories(root) {
            let name = domain.file_name()?.to_str()?;
            // `intel-rapl:0` is a processor, `intel-rapl:0:1` a part of it.
            let is_package = name.starts_with("intel-rapl:") && name.matches(':').count() == 1;
            if is_package && let Some(energy) = read_number(&domain.join("energy_uj")) {
                counters.insert(domain, energy);
            }
        }
        if counters.is_empty() {
            return None;
        }
        let now = Instant::now();
        let (then, before) = self.last.replace((now, counters.clone()))?;
        let seconds = now.duration_since(then).as_secs_f64();
        let mut joules = 0.0;
        for (domain, energy) in counters {
            let used = energy - before.get(&domain)?;
            // The counter starts again at its limit.
            let limit = read_number(&domain.join("max_energy_range_uj")).unwrap_or(0.0);
            joules += if used < 0.0 { used + limit } else { used } / 1e6;
        }
        (seconds > 0.0).then(|| (joules / seconds) as f32)
    }
}

fn parse_dcmi(text: &str) -> Option<f32> {
    let line = text
        .lines()
        .find(|line| line.contains("Instantaneous power reading"))?;
    let (_, value) = line.split_once(':')?;
    let watts: f32 = value.split_ascii_whitespace().next()?.parse().ok()?;
    (watts > 0.0).then_some(watts)
}

/// Meters of the whole machine, which some mainboards have.
fn power_supplies(root: &Path) -> Option<f32> {
    let watts: f64 = subdirectories(root)
        .iter()
        .filter(|chip| {
            let name = read_text(&chip.join("name"));
            name.is_some_and(|name| name.starts_with("power_meter"))
        })
        .filter_map(|chip| {
            let average = read_number(&chip.join("power1_average"));
            average.or_else(|| read_number(&chip.join("power1_input")))
        })
        .map(|microwatts| microwatts / 1e6)
        .sum();
    (watts > 0.0).then_some(watts as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn nvme_and_sata_disks_are_understood() -> TestResult {
        let scan = r#"{"devices":[{"name":"/dev/nvme0","type":"nvme"},
            {"name":"-rf","type":"sat"},{"name":"/dev/sda","type":"sat"}]}"#;
        assert_eq!(parse_scan(scan)?.len(), 2);
        // What a scan calls `scsi` is asked without a type, as a SATA disk answers nothing to it.
        assert_eq!(device_option("scsi"), None);
        assert_eq!(device_option("nvme").as_deref(), Some("--device=nvme"));

        let nvme = r#"{"model_name":"Fast 1","serial_number":"N1",
            "user_capacity":{"bytes":1000},"smart_status":{"passed":true},
            "temperature":{"current":41},"power_on_time":{"hours":900},
            "nvme_smart_health_information_log":{"percentage_used":7,"media_errors":0}}"#;
        let disk = parse_disk("/dev/nvme0", nvme).ok_or("nvme")?;
        assert_eq!((disk.score(), disk.temperature_c), (93, Some(41)));

        let sata = r#"{"model_name":"Old 2","smart_status":{"passed":true},
            "ata_smart_attributes":{"table":[
                {"id":5,"value":100,"raw":{"value":2}},
                {"id":197,"value":100,"raw":{"value":1}},
                {"id":9,"value":50,"raw":{"value":5}},
                {"id":231,"value":88,"raw":{"value":0}}]}}"#;
        let disk = parse_disk("/dev/sda", sata).ok_or("sata")?;
        assert_eq!((disk.media_errors, disk.remaining_pct), (3, Some(88)));
        assert_eq!(disk.score(), 50);
        let failing = sata.replace("true", "false");
        assert_eq!(parse_disk("d", &failing).ok_or("failing")?.score(), 0);
        // A controller or a sleeping disk says nothing about itself.
        assert!(parse_disk("d", "{}").is_none());
        Ok(())
    }

    #[test]
    fn sensors_and_meters_are_read() -> TestResult {
        let dir = tempfile::tempdir()?;
        let write = |path: &str, text: &str| -> std::io::Result<()> {
            let path = dir.path().join(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, text)
        };
        write("hwmon/hwmon0/name", "coretemp\n")?;
        write("hwmon/hwmon0/temp1_input", "45500\n")?;
        write("hwmon/hwmon0/temp1_label", "Package id 0\n")?;
        write("hwmon/hwmon0/temp2_input", "-128000\n")?;
        write("hwmon/hwmon1/name", "power_meter\n")?;
        write("hwmon/hwmon1/power1_average", "87500000\n")?;
        let found = temperatures(&dir.path().join("hwmon"));
        assert_eq!(found.len(), 1);
        let first = found.first().ok_or("nothing")?;
        assert_eq!(
            (first.label.as_str(), first.celsius),
            ("Package id 0", 45.5)
        );
        assert_eq!(power_supplies(&dir.path().join("hwmon")), Some(87.5));

        // Sub-domains are part of the processor and must not count twice.
        write("cap/intel-rapl_0/energy_uj", "9")?;
        let mut meter = PowerMeter::default();
        assert_eq!(meter.processors(&dir.path().join("cap")), None);
        assert!(meter.last.is_none());
        assert_eq!(
            parse_dcmi("  Instantaneous power reading:   121 Watts\n"),
            Some(121.0)
        );
        assert_eq!(parse_dcmi("no permission"), None);
        Ok(())
    }
}
