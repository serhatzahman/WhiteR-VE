//! The wizard for machines, containers, and stacks.

use serde_json::Value;
use whiter_client::{ApiRequest, Method};
use whiter_core::SecretKind;

use super::{Built, Maker, New, network, optional_number, run};
use crate::data::Topic;
use crate::form::{Choice, Field, Form, Input, Messages, Mistake, choice, object, optional};
use crate::icons::Icon;
use crate::say;
use crate::work::{Call, Operation};

/// Processors, MiB of memory, and GiB of disk.
const SIZES: [(&str, u64, u64, u64); 3] = [
    ("small", 1, 2048, 20),
    ("medium", 2, 4096, 40),
    ("large", 4, 8192, 80),
];
const CUSTOM: &[&str] = &["custom"];

impl Maker<'_> {
    pub(super) fn create(&self, new: New) -> Form {
        let ui = self.ui;
        let (icon, title) = match new {
            New::Vm => (Icon::Monitor, say!(ui, "create-vm")),
            New::Container => (Icon::Container, say!(ui, "create-ct")),
            New::Stack => (Icon::Layers, say!(ui, "create-stack")),
        };
        let mut nodes = vec![choice("", say!(ui, "node-automatic"))];
        nodes.extend(self.nodes());
        let vmid = self.app.data.free_vmid().to_string();
        let mut fields = vec![
            Field::text("name", say!(ui, "name"), "").placeholder("web-01"),
            Field::text("vmid", say!(ui, "vmid"), vmid),
            Field::choice("project", say!(ui, "project"), self.projects()),
            Field::choice("node", say!(ui, "node"), nodes),
        ];
        match new {
            New::Vm => fields.extend(self.vm_sources()),
            New::Container => {
                let templates = self.files("container_template");
                fields.push(
                    Field::choice("file", say!(ui, "template-system"), templates)
                        .hint(say!(ui, "catalog-hint")),
                );
            }
            New::Stack => {
                let compose = Input::Area(iced::widget::text_editor::Content::with_text(
                    "services:\n  web:\n    image: docker.io/library/nginx:1.29\n    ports:\n      - \"8080:80\"\n",
                ));
                fields.push(Field::new("compose", "Compose".to_owned(), compose));
            }
        }
        fields.push(self.tag_field(say!(ui, "tags"), String::new()));
        fields.extend(self.size_fields(new));
        fields.extend(self.access_fields(new));
        let steps = [
            say!(ui, "step-source"),
            say!(ui, "step-size"),
            say!(ui, "step-access"),
        ];
        let texts = self.texts.clone();
        let job = say!(ui, "job-create");
        let unreachable = say!(ui, "access-missing");
        let build = move |form: &Form| build(form, new, &texts, &job, &unreachable);
        Form::new(icon, title, say!(ui, "create"), fields, build).with_steps(steps.into())
    }

    /// What the catalog and the library offer. Files of the catalog are checked while they are
    /// loaded.
    pub(super) fn files(&self, kind: &str) -> Vec<Choice> {
        let data = &self.app.data;
        let mut files = Vec::new();
        for item in data.catalog.all().iter().filter(|item| item.kind == kind) {
            let label = if item.in_library {
                say!(
                    self.ui,
                    "catalog-ready",
                    name = item.name,
                    version = item.version
                )
            } else {
                let size = self.ui.bytes(item.size_bytes);
                say!(
                    self.ui,
                    "catalog-download",
                    name = item.name,
                    version = item.version,
                    size = size
                )
            };
            files.push(choice(
                format!("catalog:{}:{}", item.id, item.file_name),
                label,
            ));
        }
        let is_listed = |name: &str| data.catalog.all().iter().any(|item| item.file_name == name);
        for item in data.library.all().iter().filter(|item| item.kind == kind) {
            if !is_listed(&item.name) {
                files.push(choice(format!("library:{}", item.name), item.name.clone()));
            }
        }
        files
    }

    fn vm_sources(&self) -> Vec<Field> {
        let ui = self.ui;
        let sources = vec![
            choice("image", say!(ui, "source-image")),
            choice("iso", say!(ui, "source-iso")),
            choice("empty", say!(ui, "source-empty")),
        ];
        let systems = vec![choice("linux", "Linux"), choice("windows", "Windows")];
        let mut drivers = vec![choice("", say!(ui, "none"))];
        drivers.extend(self.files("iso"));
        vec![
            Field::pills("source", say!(ui, "source"), sources),
            Field::choice("file", say!(ui, "source-image-file"), self.files("image"))
                .hint(say!(ui, "catalog-hint"))
                .when("source", &["image"]),
            Field::choice("iso", say!(ui, "source-iso-file"), self.files("iso"))
                .hint(say!(ui, "catalog-hint"))
                .when("source", &["iso"]),
            Field::pills("guest", say!(ui, "guest-system"), systems),
            Field::choice("drivers", say!(ui, "driver-iso"), drivers).when("guest", &["windows"]),
        ]
    }

    fn size_fields(&self, new: New) -> Vec<Field> {
        let ui = self.ui;
        let names = [
            say!(ui, "size-small"),
            say!(ui, "size-medium"),
            say!(ui, "size-large"),
        ];
        let mut sizes: Vec<Choice> = SIZES
            .iter()
            .zip(names)
            .map(|((value, cpus, memory, disk), name)| {
                let memory = self.ui.mebibytes(*memory);
                choice(*value, format!("{name}: {cpus} vCPU, {memory}, {disk} GB"))
            })
            .collect();
        sizes.push(choice("custom", say!(ui, "custom")));
        let mut fields = vec![
            Field::choice("size", say!(ui, "size"), sizes),
            Field::text("vcpus", say!(ui, "vcpus"), "2").when("size", CUSTOM),
            Field::new(
                "memory",
                say!(ui, "memory"),
                Input::Memory("4".to_owned(), true),
            )
            .when("size", CUSTOM),
            Field::text("disk", say!(ui, "disk-gib"), "40").when("size", CUSTOM),
            Field::choice("pool", say!(ui, "storage-pool"), self.pools()),
        ];
        if new == New::Vm {
            let firmware = vec![
                choice("", say!(ui, "automatic")),
                choice("uefi", "UEFI"),
                choice("uefi_secure_boot", "UEFI Secure Boot"),
                choice("bios", "BIOS"),
            ];
            fields.extend([
                Field::choice("firmware", say!(ui, "firmware"), firmware),
                Field::toggle("vtpm", say!(ui, "vtpm"), false),
                Field::toggle("dynamic", say!(ui, "dynamic-memory"), false)
                    .hint(say!(ui, "dynamic-memory-hint")),
            ]);
        }
        fields.push(Field::toggle("encrypt", say!(ui, "encrypt-disks"), false));
        if new == New::Container {
            fields.push(Field::toggle("nesting", say!(ui, "nesting"), false));
        }
        fields.into_iter().map(|field| field.on_step(1)).collect()
    }

    fn access_fields(&self, new: New) -> Vec<Field> {
        let ui = self.ui;
        let mut fields = Vec::new();
        if new != New::Stack {
            fields.extend(self.network_fields(2));
        }
        if new == New::Vm {
            fields.push(
                Field::text("user", say!(ui, "guest-user"), "whiter")
                    .hint(say!(ui, "guest-user-hint")),
            );
        }
        if new != New::Stack {
            let keys = Input::Many(self.keys(SecretKind::SshKey), Default::default());
            let passwords = self.secrets(SecretKind::GuestPassword);
            let tailscale = self.secrets(SecretKind::TailscaleAuthKey);
            fields.extend([
                Field::new("keys", say!(ui, "ssh-keys"), keys).hint(say!(ui, "from-vault")),
                Field::choice("password", say!(ui, "password"), passwords)
                    .hint(say!(ui, "from-vault")),
                Field::choice("tailscale", say!(ui, "tailscale-key"), tailscale)
                    .hint(say!(ui, "tailscale-key-hint")),
            ]);
        }
        fields.push(Field::toggle("start", say!(ui, "start-now"), true));
        fields.into_iter().map(|field| field.on_step(2)).collect()
    }
}

/// Name of a file in the library, and how it gets there.
pub(super) fn file(chosen: &str, node: Option<&str>) -> (String, Option<Call>) {
    let mut parts = chosen.splitn(3, ':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("catalog"), Some(id), Some(name)) => {
            let request = ApiRequest::new(Method::POST, &["catalog", id, "download"]);
            (name.to_owned(), Some(Call::Fetch(request.on(node))))
        }
        _ => (chosen.trim_start_matches("library:").to_owned(), None),
    }
}

fn size(form: &Form, texts: &Messages) -> Result<(u16, Value, u64), Mistake> {
    let chosen = form.get("size");
    if let Some((_, cpus, memory, disk)) = SIZES.iter().find(|(value, ..)| *value == chosen) {
        let memory = object([("value", (*memory).into()), ("unit", "MB".into())]);
        return Ok((u16::try_from(*cpus).unwrap_or(1), memory, *disk));
    }
    let cpus = form.number("vcpus", texts)?;
    Ok((
        cpus,
        form.memory("memory", texts)?,
        form.number("disk", texts)?,
    ))
}

fn provisioning(form: &Form, user: Value) -> Value {
    let keys = form.many("keys");
    let tailscale = form.get("tailscale");
    let tailscale = if tailscale.is_empty() {
        Value::Null
    } else {
        object([("auth_key_secret_id", tailscale.into())])
    };
    object([
        ("admin_user", user),
        ("password_secret_id", optional(form.get("password"))),
        ("ssh_key_secret_ids", keys.into()),
        ("tailscale", tailscale),
    ])
}

/// `unreachable` says that nobody could log in.
fn build(form: &Form, new: New, texts: &Messages, job: &str, unreachable: &str) -> Built {
    let name = form.required("name", texts)?;
    let vmid: u32 = form.number("vmid", texts)?;
    let node = form.get("node");
    let node = (!node.is_empty()).then_some(node);
    let (vcpus, memory, disk) = size(form, texts)?;
    let pool = form.required("pool", texts)?;
    let root_disk = || {
        object([
            ("size_gib", disk.into()),
            ("pool", pool.clone().into()),
            ("encrypted", form.is_on("encrypt").into()),
        ])
    };
    let mut before = Vec::new();
    let mut fetch = |chosen: String| {
        let (name, call) = file(&chosen, node.as_deref());
        before.extend(call);
        name
    };
    let (kind, part, content, setup) = match new {
        New::Vm => {
            let source = form.get("source");
            let is_windows = form.get("guest") == "windows";
            let (mut image, mut iso) = (Value::Null, Value::Null);
            match source.as_str() {
                "image" => image = fetch(form.required("file", texts)?).into(),
                "iso" => iso = fetch(form.required("iso", texts)?).into(),
                _ => {}
            }
            let drivers = form.get("drivers");
            let drivers = if drivers.is_empty() {
                Value::Null
            } else {
                fetch(drivers).into()
            };
            let boot = object([
                ("type", "disk".into()),
                ("size_gib", disk.into()),
                ("pool", pool.clone().into()),
                ("source_image", image),
            ]);
            let nic = object([("type", "nic".into()), ("network", network(form, texts)?)]);
            let is_dynamic = form.is_on("dynamic");
            let mebibytes = memory.get("value").and_then(Value::as_u64).unwrap_or(0)
                * if memory.get("unit") == Some(&Value::from("GB")) {
                    1024
                } else {
                    1
                };
            // Twice as much, if the host has it to spare.
            let dynamic = object([
                ("max_mib", (mebibytes * 2).into()),
                ("target_mib", mebibytes.into()),
            ]);
            let vm = object([
                ("guest_os", form.get("guest").into()),
                ("firmware", optional(form.get("firmware"))),
                ("encrypt_disks", form.is_on("encrypt").into()),
                (
                    "dynamic_memory",
                    if is_dynamic { dynamic } else { Value::Null },
                ),
                ("devices", vec![boot, nic].into()),
                ("install_iso", iso),
                ("driver_iso", drivers),
            ]);
            // Only images and the setup of Windows look for it.
            let is_ready = source == "image" || (is_windows && source == "iso");
            let user = form.get("user");
            let is_reachable = !form.many("keys").is_empty() || !form.get("password").is_empty();
            let setup = match (is_ready, is_reachable) {
                (true, true) => provisioning(form, optional(user)),
                (true, false) if !is_windows && !user.is_empty() => {
                    return Err(Mistake {
                        field: "password",
                        message: unreachable.to_owned(),
                    });
                }
                _ => Value::Null,
            };
            ("kvm_vm", "vm", vm, setup)
        }
        New::Container => {
            let template = fetch(form.required("file", texts)?);
            let chosen = network(form, texts)?;
            let nics = match chosen.get("bridge") {
                Some(bridge) => vec![object([
                    ("bridge", bridge.clone()),
                    ("vlan", optional_number(form, "vlan", texts)?),
                ])],
                None => Vec::new(),
            };
            let container = object([
                ("template", template.into()),
                ("disk", root_disk()),
                ("nics", nics.into()),
                ("nesting", form.is_on("nesting").into()),
                ("tun", (!form.get("tailscale").is_empty()).into()),
            ]);
            (
                "lxc_ct",
                "container",
                container,
                provisioning(form, Value::Null),
            )
        }
        New::Stack => {
            let compose = form.required("compose", texts)?;
            let stack = object([("compose", compose.into()), ("disk", root_disk())]);
            ("oci_compose", "stack", stack, Value::Null)
        }
    };
    let tags = super::labels::tags(form, texts)?;
    let labels = whiter_core::Labels {
        tags,
        ..Default::default()
    };
    let labels = if labels.is_empty() {
        Value::Null
    } else {
        super::labels::as_json(&labels)
    };
    let body = object([
        ("vmid", vmid.into()),
        ("project_id", form.required("project", texts)?.into()),
        ("name", name.clone().into()),
        ("kind", kind.into()),
        ("node", node.into()),
        ("vcpus", vcpus.into()),
        ("memory", memory),
        ("shielded_vtpm", form.is_on("vtpm").into()),
        ("auto_start", form.is_on("start").into()),
        (part, content),
        ("provisioning", setup),
        ("labels", labels),
    ]);
    let request = ApiRequest::new(Method::POST, &["workloads"]).body(body);
    let mut operation = Operation::new(format!("{job}: {name}"), Call::Plain(request));
    operation.calls.splice(0..0, before);
    run(operation.outdates(&[Topic::Quotas, Topic::Library, Topic::Catalog, Topic::Pools]))
}
