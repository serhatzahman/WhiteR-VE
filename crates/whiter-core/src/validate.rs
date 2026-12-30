//! Strict input validation for identifiers that end up in hypervisor command lines and configs.
//!
//! QEMU option strings treat `,`, `=` and line breaks as syntax, so names and identifiers are
//! limited to a small ASCII allowlist instead of being escaped.

use std::net::IpAddr;
use std::ops::RangeInclusive;

use crate::container::validate_container;
use crate::network::validate_network_policy;
use crate::vm::validate_vm;
use crate::{CoreError, CoreResult, Workload};

/// Numbers a workload can have.
pub const VMID_RANGE: RangeInclusive<u32> = 100..=999_999_999;
const MAX_IDENTIFIER_LEN: usize = 63;
const MAX_DNS_NAME_LEN: usize = 253;

/// Validates a workload name (see [`validate_identifier`] for the accepted form).
pub fn validate_workload_name(name: &str) -> CoreResult<()> {
    validate_identifier(name, "workload name")
}

/// Validates a project identifier (see [`validate_identifier`] for the accepted form).
pub fn validate_project_id(project_id: &str) -> CoreResult<()> {
    validate_identifier(project_id, "project_id")
}

/// Validates a cluster node name (see [`validate_identifier`] for the accepted form).
pub fn validate_node_name(name: &str) -> CoreResult<()> {
    validate_identifier(name, "node name")
}

/// Validates that a VMID lies in `100..=999_999_999`.
pub fn validate_vmid(vmid: u32) -> CoreResult<()> {
    if VMID_RANGE.contains(&vmid) {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "vmid must be between {} and {}",
        VMID_RANGE.start(),
        VMID_RANGE.end()
    )))
}

/// Validates a bare IPv4 or IPv6 address (no CIDR suffix, port, or zone).
pub fn validate_ip_address(address: &str) -> CoreResult<()> {
    address
        .parse::<IpAddr>()
        .map(|_| ())
        .map_err(|_| CoreError::Validation("ip_address is not a valid IP address".to_owned()))
}

/// Validates a Tailscale MagicDNS name as dot-separated DNS labels without a trailing dot.
pub fn validate_tailscale_dns(name: &str) -> CoreResult<()> {
    let valid = name.len() <= MAX_DNS_NAME_LEN
        && name.split('.').all(|label| {
            has_identifier_shape(label)
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if valid {
        return Ok(());
    }
    Err(CoreError::Validation(
        "tailscale_dns is not a valid DNS name".to_owned(),
    ))
}

/// Validates every caller-controlled field of a workload before it is stored or defined.
pub fn validate_workload(workload: &Workload) -> CoreResult<()> {
    validate_vmid(workload.vmid)?;
    validate_workload_name(&workload.name)?;
    validate_project_id(&workload.project_id)?;
    validate_node_name(&workload.node)?;
    if let Some(address) = &workload.ip_address {
        validate_ip_address(address)?;
    }
    if let Some(name) = &workload.tailscale_dns {
        validate_tailscale_dns(name)?;
    }
    if workload.vcpus == 0 {
        return Err(CoreError::Validation(
            "workload vcpus must be greater than zero".to_owned(),
        ));
    }
    if workload.memory.value == 0 {
        return Err(CoreError::Validation(
            "workload memory must be greater than zero".to_owned(),
        ));
    }
    workload.cpu_control.validate(workload.vcpus)?;
    validate_vm(workload)?;
    validate_container(workload)?;
    workload.labels.validate()?;
    validate_network_policy(workload)
}

/// Accepts 1 to 63 ASCII characters from `[A-Za-z0-9._-]`, starting and ending alphanumeric.
/// The rejected value is not echoed back because it may contain control characters.
fn validate_identifier(value: &str, label: &str) -> CoreResult<()> {
    let allowed = value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if allowed && has_identifier_shape(value) {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "{label} must be 1 to {MAX_IDENTIFIER_LEN} ASCII letters, digits, '.', '_' or '-', \
         starting and ending with a letter or digit"
    )))
}

fn has_identifier_shape(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() <= MAX_IDENTIFIER_LEN
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::{MemorySpec, MemoryUnit, WorkloadKind, WorkloadStatus};

    fn valid_workload() -> Workload {
        Workload {
            id: Uuid::new_v4(),
            vmid: 100,
            project_id: "prod-core".to_owned(),
            name: "debian-13_core.a".to_owned(),
            kind: WorkloadKind::KvmVm,
            status: WorkloadStatus::Stopped,
            node: "whiter-node-01".to_owned(),
            vcpus: 1,
            memory: MemorySpec {
                value: 512,
                unit: MemoryUnit::Mb,
            },
            ip_address: Some("10.10.0.100".to_owned()),
            tailscale_dns: Some("debian-13-core.tailnet.ts.net".to_owned()),
            shielded_vtpm: false,
            vm: None,
            container: None,
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 0,
        }
    }

    #[test]
    fn identifiers_reject_qemu_option_injection() {
        let too_long = "a".repeat(64);
        let rejected = [
            "x,debug-threads=on\n",
            "x,y",
            "x=y",
            "x\n",
            "x\r",
            "x\0",
            "x/y",
            "",
            " ",
            "a b",
            " a",
            "a ",
            "-a",
            "a-",
            ".a",
            "a.",
            "_a",
            "makin\u{0131}",
            too_long.as_str(),
        ];
        for value in rejected {
            assert!(validate_workload_name(value).is_err(), "{value:?}");
            assert!(validate_project_id(value).is_err(), "{value:?}");
            assert!(validate_node_name(value).is_err(), "{value:?}");
        }
        let max_len = "a".repeat(63);
        for value in ["a", "vm-100", "A.b_c-9", max_len.as_str()] {
            assert!(validate_workload_name(value).is_ok(), "{value:?}");
        }
    }

    #[test]
    fn vmid_ip_and_dns_boundaries_are_enforced() {
        for vmid in [0, 99, 1_000_000_000, u32::MAX] {
            assert!(validate_vmid(vmid).is_err(), "{vmid}");
        }
        for vmid in [100, 999_999_999] {
            assert!(validate_vmid(vmid).is_ok(), "{vmid}");
        }
        for ip in [
            "",
            "10.0.0",
            "10.0.0.256",
            "10.0.0.1/24",
            "10.0.0.1,x=y",
            "host",
        ] {
            assert!(validate_ip_address(ip).is_err(), "{ip:?}");
        }
        for ip in ["10.0.0.1", "fd7a:115c:a1e0::1"] {
            assert!(validate_ip_address(ip).is_ok(), "{ip:?}");
        }
        let too_long = ["a".repeat(63).as_str(); 4].join(".");
        for dns in [
            "", "a..b", "a.", ".a", "-a.b", "a_b.c", "a,b", "a\n", &too_long,
        ] {
            assert!(validate_tailscale_dns(dns).is_err(), "{dns:?}");
        }
        assert!(validate_tailscale_dns("vm-1.tailnet.ts.net").is_ok());
    }

    #[test]
    fn workload_validation_covers_every_untrusted_field() {
        assert!(validate_workload(&valid_workload()).is_ok());

        let mutations: [fn(&mut Workload); 8] = [
            |w| w.name = "x,debug-threads=on\n".to_owned(),
            |w| w.vmid = 0,
            |w| w.project_id = "a b".to_owned(),
            |w| w.node = "n,x".to_owned(),
            |w| w.ip_address = Some("999.1.1.1".to_owned()),
            |w| w.tailscale_dns = Some("a,b".to_owned()),
            |w| w.vcpus = 0,
            |w| w.memory.value = 0,
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let mut workload = valid_workload();
            mutate(&mut workload);
            assert!(
                matches!(validate_workload(&workload), Err(CoreError::Validation(_))),
                "mutation {index}"
            );
        }
    }
}
