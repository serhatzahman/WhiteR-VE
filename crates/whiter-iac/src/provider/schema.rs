//! What Terraform can set and read.

use super::messages::{Attribute, Block, Schema};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Number,
    Bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Required,
    Optional,
    /// Chosen by the server if it is not set.
    Defaulted,
    /// Only told by the server.
    Computed,
}

pub(super) struct Field {
    pub(super) name: &'static str,
    kind: Kind,
    usage: Use,
    sensitive: bool,
    description: &'static str,
}

const fn field(name: &'static str, kind: Kind, usage: Use, description: &'static str) -> Field {
    Field {
        name,
        kind,
        usage,
        sensitive: false,
        description,
    }
}

impl Field {
    const fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }
}

pub(super) const PROVIDER: &[Field] = &[
    field(
        "cluster",
        Kind::Text,
        Use::Optional,
        "Name of a cluster saved by `whiterctl login`. Also WHITER_CLUSTER.",
    ),
    field(
        "endpoint",
        Kind::Text,
        Use::Optional,
        "Address such as https://node-1:8443. Also WHITER_ENDPOINT.",
    ),
    field(
        "token",
        Kind::Text,
        Use::Optional,
        "Access token. Prefer WHITER_TOKEN, which does not end up in files.",
    )
    .sensitive(),
    field(
        "tls_sha256_pin",
        Kind::Text,
        Use::Optional,
        "SHA-256 fingerprint of the server certificate. Also WHITER_TLS_SHA256_PIN.",
    ),
    field(
        "approval_wait_minutes",
        Kind::Number,
        Use::Optional,
        "How long to wait until somebody approves the destruction of something: 15 if not set, \
         or 0 to fail right away.",
    ),
];

pub(super) const WORKLOAD: &[Field] = &[
    field("id", Kind::Text, Use::Computed, "Unique id."),
    field(
        "vmid",
        Kind::Number,
        Use::Required,
        "Number of the workload.",
    ),
    field(
        "project_id",
        Kind::Text,
        Use::Required,
        "Project it belongs to.",
    ),
    field("name", Kind::Text, Use::Required, "Name."),
    field(
        "kind",
        Kind::Text,
        Use::Required,
        "kvm_vm, lxc_ct, or oci_compose.",
    ),
    field(
        "node",
        Kind::Text,
        Use::Defaulted,
        "Host. The workload is moved if this changes.",
    ),
    field("vcpus", Kind::Number, Use::Required, "Virtual CPUs."),
    field("memory_mib", Kind::Number, Use::Required, "Memory in MiB."),
    field("ip_address", Kind::Text, Use::Optional, "Address to show."),
    field(
        "tailscale_dns",
        Kind::Text,
        Use::Optional,
        "Name in the tailnet to show.",
    ),
    field(
        "shielded_vtpm",
        Kind::Bool,
        Use::Optional,
        "Gives a VM a TPM.",
    ),
    field(
        "running",
        Kind::Bool,
        Use::Optional,
        "Whether it should run. New workloads are started if this is not set.",
    ),
    field("vm", Kind::Text, Use::Optional, "Hardware of a VM as JSON."),
    field(
        "container",
        Kind::Text,
        Use::Optional,
        "Settings of a system container as JSON.",
    ),
    field(
        "stack",
        Kind::Text,
        Use::Optional,
        "Compose file and settings of a stack as JSON.",
    ),
    field("firewall", Kind::Text, Use::Optional, "Firewall as JSON."),
    field(
        "labels",
        Kind::Text,
        Use::Optional,
        "Tags and notes as JSON.",
    ),
    field(
        "provisioning",
        Kind::Text,
        Use::Optional,
        "First-boot configuration as JSON. Only used when the workload is created.",
    ),
];

pub(super) const SETTING: &[Field] = &[
    field("id", Kind::Text, Use::Computed, "Kind and name."),
    field(
        "kind",
        Kind::Text,
        Use::Required,
        "quotas, networks, host_profiles, backup_repositories, or backup_plans.",
    ),
    field("name", Kind::Text, Use::Required, "Name."),
    field("settings", Kind::Text, Use::Required, "Settings as JSON."),
    field(
        "recovery_key",
        Kind::Text,
        Use::Computed,
        "Opens a new backup repository without the cluster.",
    )
    .sensitive(),
];

pub(super) const QUERY: &[Field] = &[
    field(
        "path",
        Kind::Text,
        Use::Required,
        "What to read, for example storage/pools for /api/v1/storage/pools.",
    ),
    field(
        "node",
        Kind::Text,
        Use::Optional,
        "Host that has to answer.",
    ),
    field("result", Kind::Text, Use::Computed, "Answer as JSON."),
];

pub(super) fn schema(fields: &[Field], description: &str) -> Schema {
    let attributes = fields.iter().map(|field| Attribute {
        name: field.name.to_owned(),
        r#type: match field.kind {
            Kind::Text => br#""string""#.to_vec(),
            Kind::Number => br#""number""#.to_vec(),
            Kind::Bool => br#""bool""#.to_vec(),
        },
        description: field.description.to_owned(),
        required: field.usage == Use::Required,
        optional: matches!(field.usage, Use::Optional | Use::Defaulted),
        computed: matches!(field.usage, Use::Computed | Use::Defaulted),
        sensitive: field.sensitive,
    });
    Schema {
        version: 0,
        block: Some(Block {
            version: 0,
            attributes: attributes.collect(),
            description: description.to_owned(),
        }),
    }
}

pub(super) fn names(fields: &'static [Field]) -> impl Iterator<Item = &'static str> {
    fields.iter().map(|field| field.name)
}
