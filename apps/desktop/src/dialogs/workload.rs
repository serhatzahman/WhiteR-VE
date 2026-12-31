//! Dialogs about one workload.

use whiter_client::{ApiRequest, Guarded, Method};
use whiter_core::WorkloadKind;
use zeroize::Zeroizing;

use super::create::file;
use super::{Built, Maker, network, optional_number, run};
use crate::app::Message;
use crate::consoles::{Desktop, Target};
use crate::data::Topic;
use crate::form::{Field, Form, Input, Mistake, choice, object, optional};
use crate::icons::Icon;
use crate::say;
use crate::ui::Tone;
use crate::work::{Call, Operation};

/// Cores as people write them: numbers and ranges, such as `0-3, 6`. `None` if it is something
/// else.
fn cores(text: &str) -> Option<Vec<u16>> {
    let mut cores = Vec::new();
    for part in text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let number = |text: &str| text.trim().parse::<u16>().ok();
        let (first, last) = (number(first)?, number(last)?);
        if first > last {
            return None;
        }
        cores.extend(first..=last);
    }
    cores.sort_unstable();
    cores.dedup();
    Some(cores)
}

/// The shortest way to write some cores.
fn cores_text(cores: &[u16]) -> String {
    let mut parts: Vec<(u16, u16)> = Vec::new();
    for core in cores {
        match parts.last_mut() {
            Some((_, last)) if last.checked_add(1) == Some(*core) => *last = *core,
            _ => parts.push((*core, *core)),
        }
    }
    let parts = parts.into_iter().map(|(first, last)| {
        if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        }
    });
    parts.collect::<Vec<_>>().join(", ")
}

fn about(vmid: u32, method: Method, rest: &[&str]) -> ApiRequest {
    let vmid = vmid.to_string();
    let path: Vec<&str> = ["workloads", &vmid]
        .into_iter()
        .chain(rest.iter().copied())
        .collect();
    ApiRequest::new(method, &path)
}

impl Maker<'_> {
    pub(super) fn stop(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?.clone();
        let title = say!(ui, "job-stop", name = workload.name);
        let ways = vec![
            choice("graceful", say!(ui, "stop-graceful")),
            choice("force", say!(ui, "stop-force")),
        ];
        let field = Field::pills("way", say!(ui, "stop-way"), ways).hint(say!(ui, "stop-hint"));
        let job = title.clone();
        let build = move |form: &Form| -> Built {
            let guarded = Guarded::stop(&workload, form.get("way") == "force");
            run(Operation::new(job.clone(), Call::Guarded(guarded)))
        };
        let submit = say!(ui, "stop");
        Some(Form::new(Icon::Power, title, submit, vec![field], build).dangerous())
    }

    pub(super) fn isolate(&self, vmid: u32) -> Option<Form> {
        let workload = self.workload(vmid)?;
        let title = say!(self.ui, "job-isolate", name = workload.name);
        let call = Call::Guarded(Guarded::isolate(workload));
        let operation = Operation::new(title.clone(), call);
        let note = say!(self.ui, "isolate-note");
        let submit = say!(self.ui, "isolate");
        Some(self.confirm(Icon::ShieldAlert, title, note, submit, operation))
    }

    /// Into the recycle bin for some days, or for good at once. Templates have no way back,
    /// because other machines may share blocks with them.
    pub(super) fn delete(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-delete", name = workload.name);
        let guarded = Guarded::delete(workload);
        let is_template = workload.vm.as_ref().is_some_and(|vm| vm.template);
        let keep = Field::text("keep", say!(ui, "bin-keep"), "7").hint(say!(ui, "bin-keep-hint"));
        let (fields, note) = if is_template {
            (Vec::new(), say!(ui, "bin-remove-note"))
        } else {
            (vec![keep], say!(ui, "delete-note"))
        };
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let days = if is_template {
                0
            } else {
                form.number::<u8>("keep", &texts)?
            };
            let mut guarded = guarded.clone();
            if days > 0 {
                guarded.request = guarded.request.query("keep_days", days.to_string());
            }
            let topics = [Topic::Quotas, Topic::Deleted];
            run(Operation::new(job.clone(), Call::Guarded(guarded)).outdates(&topics))
        };
        let form = Form::new(Icon::Trash2, title, say!(ui, "delete"), fields, build);
        Some(form.note(Tone::Warn, note).dangerous())
    }

    pub(super) fn template(&self, vmid: u32) -> Option<Form> {
        let workload = self.workload(vmid)?;
        let title = say!(self.ui, "job-template", name = workload.name);
        let request = about(vmid, Method::POST, &["template"]);
        let operation = Operation::new(title.clone(), Call::Plain(request));
        let note = say!(self.ui, "template-note");
        let submit = say!(self.ui, "to-template");
        Some(self.confirm(Icon::Layers, title, note, submit, operation))
    }

    pub(super) fn rescue(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let title = say!(ui, "job-rescue", name = self.workload(vmid)?.name);
        let field = Field::choice("iso", say!(ui, "source-iso-file"), self.files("iso"));
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let (iso, download) = file(&form.required("iso", &texts)?, None);
            let body = object([("iso", iso.into())]);
            let request = about(vmid, Method::POST, &["rescue"]).body(body);
            let mut operation = Operation::new(job.clone(), Call::Plain(request));
            operation.calls.splice(0..0, download);
            run(operation.outdates(&[Topic::Library, Topic::Catalog]))
        };
        let form = Form::new(
            Icon::LifeBuoy,
            title,
            say!(ui, "rescue"),
            vec![field],
            build,
        );
        Some(form.note(Tone::Accent, say!(ui, "rescue-note")))
    }

    /// Begins with its present content, or with that of a snapshot.
    pub(super) fn clone_workload(&self, vmid: u32, snapshot: Option<&str>) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-clone", name = workload.name);
        let is_template = workload.vm.as_ref().is_some_and(|vm| vm.template);
        let mut installed = self.app.data.installed.all().iter();
        let is_app = installed.any(|app| app.vmid == vmid);
        let stack = workload.stack.as_ref();
        let suffix = if is_template { "01" } else { "copy" };
        let vmid_free = self.app.data.free_vmid().to_string();
        let mut fields = vec![
            Field::text(
                "name",
                say!(ui, "name"),
                format!("{}-{suffix}", workload.name),
            ),
            Field::text("vmid", say!(ui, "vmid"), vmid_free),
            Field::choice("project", say!(ui, "project"), self.projects()),
        ];
        if is_template {
            let ways = vec![
                choice("true", say!(ui, "clone-linked")),
                choice("false", say!(ui, "clone-full")),
            ];
            let way = Field::pills("linked", say!(ui, "clone-way"), ways);
            fields.push(way.hint(say!(ui, "clone-hint")));
        }
        // Two stacks cannot answer at the same ports. Applications get other ones by themselves.
        if let Some(stack) = stack.filter(|_| !is_app) {
            let compose = iced::widget::text_editor::Content::with_text(&stack.compose);
            fields.push(Field::new(
                "compose",
                "Compose".to_owned(),
                Input::Area(compose),
            ));
        }
        fields.push(Field::toggle("start", say!(ui, "start-now"), is_template));
        let note = match (snapshot, stack) {
            (Some(name), _) => Some(say!(ui, "clone-snapshot", snapshot = name)),
            (None, Some(_)) if is_app => Some(say!(ui, "clone-app")),
            (None, Some(_)) => Some(say!(ui, "clone-stack")),
            (None, None) => None,
        };
        let (texts, job) = (self.texts.clone(), title.clone());
        let (has_compose, snapshot) = (stack.is_some() && !is_app, snapshot.map(str::to_owned));
        let build = move |form: &Form| -> Built {
            let linked = is_template.then(|| form.is_on("linked"));
            let compose = if has_compose {
                Some(form.required("compose", &texts)?)
            } else {
                None
            };
            let body = object([
                ("vmid", form.number::<u32>("vmid", &texts)?.into()),
                ("name", form.required("name", &texts)?.into()),
                ("project_id", form.required("project", &texts)?.into()),
                ("snapshot", snapshot.clone().into()),
                ("linked", linked.into()),
                ("compose", compose.into()),
                ("auto_start", form.is_on("start").into()),
            ]);
            let request = about(vmid, Method::POST, &["clone"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Quotas, Topic::Pools, Topic::Installed]))
        };
        let form = Form::new(Icon::Copy, title, say!(ui, "clone"), fields, build);
        let form = form.preset("project", &workload.project_id);
        Some(match note {
            Some(note) => form.note(Tone::Accent, note),
            None => form,
        })
    }

    /// Disks only ever get larger.
    pub(super) fn grow_disk(&self, vmid: u32, disk: &str) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let size = match &workload.vm {
            Some(vm) => vm.disks.iter().find(|known| known.id == disk)?.size_gib,
            None => {
                let container = workload.container.as_ref().map(|known| &known.disk);
                let stack = workload.stack.as_ref().map(|known| &known.disk);
                container.or(stack)?.size_gib
            }
        };
        let title = say!(ui, "job-grow", name = workload.name);
        let next = size.saturating_add(10).to_string();
        let field = Field::text("size", say!(ui, "grow-size"), next);
        let note = if workload.vm.is_some() {
            say!(ui, "grow-note-vm")
        } else {
            say!(ui, "grow-note")
        };
        let too_small = say!(ui, "grow-larger", size = size);
        let (texts, job, disk) = (self.texts.clone(), title.clone(), disk.to_owned());
        let build = move |form: &Form| -> Built {
            let wanted = form.number::<u32>("size", &texts)?;
            if wanted <= size {
                return Err(Mistake {
                    field: "size",
                    message: too_small.clone(),
                });
            }
            let body = object([("size_gib", wanted.into())]);
            let request = about(vmid, Method::PUT, &["disks", &disk, "size"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Pools, Topic::Quotas]))
        };
        let submit = say!(ui, "grow");
        let form = Form::new(Icon::HardDrive, title, submit, vec![field], build);
        Some(form.note(Tone::Accent, note))
    }

    pub(super) fn migrate(&self, vmid: u32, to: Option<&str>) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-migrate", name = workload.name);
        let mut nodes = self.nodes();
        nodes.retain(|node| node.value != workload.node);
        let is_vm = workload.kind == WorkloadKind::KvmVm;
        let fields = vec![
            Field::choice("to", say!(ui, "migrate-to"), nodes),
            Field::toggle("restart", say!(ui, "migrate-restart"), !is_vm)
                .hint(say!(ui, "migrate-restart-hint")),
        ];
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let to = form.required("to", &texts)?;
            let title = format!("{job} -> {to}");
            let body = object([
                ("to", to.into()),
                ("allow_restart", form.is_on("restart").into()),
            ]);
            let request = about(vmid, Method::POST, &["migrate"]).body(body);
            run(Operation::new(title, Call::Plain(request)).outdates(&[Topic::Cluster]))
        };
        let form = Form::new(
            Icon::ArrowRightLeft,
            title,
            say!(ui, "migrate"),
            fields,
            build,
        );
        let form = form.note(Tone::Accent, say!(ui, "migrate-note", node = workload.node));
        Some(form.preset("to", to.unwrap_or_default()))
    }

    pub(super) fn policy(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let title = say!(ui, "job-policy", name = self.workload(vmid)?.name);
        let known = self
            .app
            .details
            .as_ref()
            .filter(|(known, _)| *known == vmid);
        let known = known.and_then(|(_, details)| details.policy.as_ref());
        let priorities = vec![
            choice("normal", say!(ui, "priority-normal")),
            choice("high", say!(ui, "priority-high")),
            choice("low", say!(ui, "priority-low")),
        ];
        let is_on = |read: fn(&crate::data::Policy) -> bool| known.is_some_and(read);
        let fields = vec![
            Field::toggle(
                "ha",
                say!(ui, "high-availability"),
                is_on(|known| known.high_availability),
            )
            .hint(say!(ui, "high-availability-hint")),
            Field::toggle(
                "autostart",
                say!(ui, "autostart"),
                is_on(|known| known.autostart),
            ),
            Field::toggle("pinned", say!(ui, "pinned"), is_on(|known| known.pinned))
                .hint(say!(ui, "pinned-hint")),
            Field::pills("priority", say!(ui, "priority"), priorities),
            Field::text(
                "order",
                say!(ui, "start-order"),
                known.map_or(0, |known| known.start_order).to_string(),
            )
            .hint(say!(ui, "start-order-hint")),
            Field::text(
                "delay",
                say!(ui, "start-delay"),
                known.map_or(0, |known| known.start_delay_secs).to_string(),
            )
            .hint(say!(ui, "start-delay-hint")),
        ];
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("high_availability", form.is_on("ha").into()),
                ("autostart", form.is_on("autostart").into()),
                ("priority", form.get("priority").into()),
                ("pinned", form.is_on("pinned").into()),
                ("start_order", form.number::<u16>("order", &texts)?.into()),
                (
                    "start_delay_secs",
                    form.number::<u32>("delay", &texts)?.into(),
                ),
            ]);
            let request = about(vmid, Method::PUT, &["policy"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)))
        };
        let form = Form::new(Icon::Settings, title, say!(ui, "save"), fields, build);
        Some(form.preset(
            "priority",
            known.map_or("normal", |known| known.priority.as_str()),
        ))
    }

    pub(super) fn attach(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-attach", name = workload.name);
        let kinds = vec![
            choice("disk", say!(ui, "device-disk")),
            choice("nic", say!(ui, "device-nic")),
            choice("pci", "PCI"),
            choice("usb", "USB"),
            choice("folder", say!(ui, "device-folder")),
        ];
        // Only folders of its project on its host can be given to it.
        let shares = self.app.data.shares.all().iter().map(|known| &known.share);
        let shares = shares
            .filter(|share| share.node == workload.node && share.project_id == workload.project_id);
        let shares = shares.map(|share| choice(share.name.clone(), share.name.clone()));
        let mut fields = vec![
            Field::pills("type", say!(ui, "device"), kinds),
            Field::text("size", say!(ui, "disk-gib"), "20").when("type", &["disk"]),
            Field::choice("pool", say!(ui, "storage-pool"), self.pools()).when("type", &["disk"]),
        ];
        let nic = self.network_fields(0).into_iter();
        fields.extend(nic.map(|field| field.when("type", &["nic"])));
        fields.extend([
            Field::text("address", say!(ui, "pci-address"), "")
                .placeholder("0000:01:00.0")
                .when("type", &["pci"]),
            Field::text("usb", say!(ui, "usb-id"), "")
                .placeholder("046d:c52b")
                .hint(say!(ui, "usb-id-hint"))
                .when("type", &["usb"]),
            Field::choice("share", say!(ui, "device-folder"), shares.collect())
                .hint(say!(ui, "device-folder-hint"))
                .when("type", &["folder"]),
            Field::toggle("read_only", say!(ui, "share-read-only"), false)
                .when("type", &["folder"]),
        ]);
        let (texts, job) = (self.texts.clone(), title.clone());
        let mistaken = say!(ui, "usb-id-hint");
        let build = move |form: &Form| -> Built {
            let kind = form.get("type");
            let body = match kind.as_str() {
                "disk" => object([
                    ("type", kind.into()),
                    ("size_gib", form.number::<u32>("size", &texts)?.into()),
                    ("pool", form.required("pool", &texts)?.into()),
                ]),
                "nic" => object([("type", kind.into()), ("network", network(form, &texts)?)]),
                "pci" => object([
                    ("type", kind.into()),
                    ("address", form.required("address", &texts)?.into()),
                ]),
                "folder" => object([
                    ("type", kind.into()),
                    ("share", form.required("share", &texts)?.into()),
                    ("read_only", form.is_on("read_only").into()),
                ]),
                _ => {
                    let id = form.required("usb", &texts)?;
                    let number = |text: &str| u16::from_str_radix(text.trim(), 16).ok();
                    let parts = id.split_once(':');
                    let ids = parts.and_then(|(left, right)| Some((number(left)?, number(right)?)));
                    let (vendor, product) = ids.ok_or_else(|| Mistake {
                        field: "usb",
                        message: mistaken.clone(),
                    })?;
                    object([
                        ("type", kind.into()),
                        ("vendor_id", vendor.into()),
                        ("product_id", product.into()),
                    ])
                }
            };
            let request = about(vmid, Method::POST, &["devices"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)).outdates(&[Topic::Pools]))
        };
        let submit = say!(ui, "attach");
        Some(Form::new(Icon::Plug, title, submit, fields, build))
    }

    pub(super) fn detach(&self, vmid: u32, device: &str, is_disk: bool) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-detach", device = device, name = workload.name);
        let (call, note) = if is_disk {
            let guarded = Guarded::detach_disk(workload, device);
            (Call::Guarded(guarded), say!(ui, "detach-disk-note"))
        } else {
            let request = about(vmid, Method::DELETE, &["devices", device]);
            (Call::Plain(request), say!(ui, "detach-note"))
        };
        let operation = Operation::new(title.clone(), call).outdates(&[Topic::Pools]);
        Some(self.confirm(Icon::Trash2, title, note, say!(ui, "detach"), operation))
    }

    pub(super) fn move_disk(&self, vmid: u32, disk: &str) -> Option<Form> {
        let ui = self.ui;
        let title = say!(
            ui,
            "job-move-disk",
            device = disk,
            name = self.workload(vmid)?.name
        );
        let field = Field::choice("pool", say!(ui, "storage-pool"), self.pools());
        let (texts, job, disk) = (self.texts.clone(), title.clone(), disk.to_owned());
        let build = move |form: &Form| -> Built {
            let body = object([("target_pool", form.required("pool", &texts)?.into())]);
            let request = about(vmid, Method::POST, &["disks", &disk, "move"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)).outdates(&[Topic::Pools]))
        };
        let submit = say!(ui, "move-disk");
        Some(Form::new(
            Icon::HardDrive,
            title,
            submit,
            vec![field],
            build,
        ))
    }

    pub(super) fn memory(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-memory", name = workload.name);
        let dynamic = workload.vm.as_ref()?.dynamic_memory.as_ref()?;
        let current = Input::Memory(dynamic.target_mib.to_string(), false);
        let most = ui.mebibytes(dynamic.max_mib);
        let field = Field::new("memory", say!(ui, "memory"), current).hint(say!(
            ui,
            "memory-most",
            most = most
        ));
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let memory = form.memory("memory", &texts)?;
            let amount = memory
                .get("value")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let is_gib = memory.get("unit") == Some(&serde_json::Value::from("GB"));
            let target = if is_gib { amount * 1024 } else { amount };
            let body = object([("target_mib", target.into())]);
            let request = about(vmid, Method::PUT, &["memory"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)))
        };
        let submit = say!(ui, "save");
        Some(Form::new(
            Icon::MemoryStick,
            title,
            submit,
            vec![field],
            build,
        ))
    }

    pub(super) fn limits(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-limits", name = workload.name);
        let memory = Input::Memory(workload.memory.to_mib().to_string(), false);
        let control = workload.cpu_control.clone();
        let number = |value: Option<u32>| value.map_or_else(String::new, |value| value.to_string());
        let mut fields = vec![
            Field::text("vcpus", say!(ui, "vcpus"), workload.vcpus.to_string()),
            Field::new("memory", say!(ui, "memory"), memory),
            Field::text(
                "cpu_limit",
                say!(ui, "cpu-limit"),
                number(control.limit_percent),
            )
            .placeholder("150")
            .hint(say!(ui, "cpu-limit-hint")),
        ];
        // Only administrators decide who comes first and who runs where.
        let is_admin = self.app.is_admin();
        if is_admin {
            fields.extend([
                Field::text("cpu_weight", say!(ui, "cpu-weight"), number(control.weight))
                    .placeholder("100")
                    .hint(say!(ui, "cpu-weight-hint")),
                Field::text(
                    "cpu_cores",
                    say!(ui, "cpu-cores"),
                    cores_text(&control.cores),
                )
                .placeholder("0-3, 6")
                .hint(say!(ui, "cpu-cores-hint")),
            ]);
        }
        let (texts, job) = (self.texts.clone(), title.clone());
        let mistaken = say!(ui, "cpu-cores-hint");
        let build = move |form: &Form| -> Built {
            let body = object([
                ("vcpus", form.number::<u16>("vcpus", &texts)?.into()),
                ("memory", form.memory("memory", &texts)?),
            ]);
            let request = about(vmid, Method::PUT, &["limits"]).body(body);
            let mut wanted = control.clone();
            wanted.limit_percent = optional_number(form, "cpu_limit", &texts)?
                .as_u64()
                .and_then(|limit| u32::try_from(limit).ok());
            if is_admin {
                wanted.weight = optional_number(form, "cpu_weight", &texts)?
                    .as_u64()
                    .and_then(|weight| u32::try_from(weight).ok());
                wanted.cores = cores(&form.get("cpu_cores")).ok_or_else(|| Mistake {
                    field: "cpu_cores",
                    message: mistaken.clone(),
                })?;
            }
            let mut operation = Operation::new(job.clone(), Call::Plain(request));
            // Hosts that cannot limit processors are not asked to, unless somebody wants it.
            if wanted != control {
                let body = object([
                    ("limit_percent", wanted.limit_percent.into()),
                    ("weight", wanted.weight.into()),
                    ("cores", wanted.cores.into()),
                ]);
                let request = about(vmid, Method::PUT, &["cpu"]).body(body);
                operation = operation.then(Call::Plain(request));
            }
            run(operation.outdates(&[Topic::Quotas]))
        };
        Some(Form::new(
            Icon::Gauge,
            title,
            say!(ui, "save"),
            fields,
            build,
        ))
    }

    pub(super) fn back_up(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let title = say!(ui, "job-back-up", name = self.workload(vmid)?.name);
        let fields = vec![
            Field::choice("repository", say!(ui, "repository"), self.repositories()),
            Field::toggle("test", say!(ui, "backup-test"), false)
                .hint(say!(ui, "backup-test-hint")),
        ];
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let test = object([("wait_secs", 180.into())]);
            let body = object([
                ("repository", form.required("repository", &texts)?.into()),
                (
                    "test",
                    if form.is_on("test") {
                        test
                    } else {
                        serde_json::Value::Null
                    },
                ),
            ]);
            let request = about(vmid, Method::POST, &["backup"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Repositories]))
        };
        let form = Form::new(Icon::Archive, title, say!(ui, "back-up"), fields, build);
        Some(form.note(Tone::Accent, say!(ui, "back-up-note")))
    }

    pub(super) fn snapshot(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let title = say!(ui, "job-snapshot", name = self.workload(vmid)?.name);
        let fields = vec![
            Field::text("name", say!(ui, "name"), "")
                .placeholder(&say!(ui, "automatic"))
                .hint(say!(ui, "snapshot-name-hint")),
            Field::text("about", say!(ui, "description"), "").placeholder(&say!(ui, "optional")),
        ];
        let job = title.clone();
        let build = move |form: &Form| -> Built {
            let body = object([
                ("name", optional(form.get("name"))),
                ("description", form.get("about").into()),
            ]);
            let request = about(vmid, Method::POST, &["snapshots"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Pools]))
        };
        let form = Form::new(Icon::Camera, title, say!(ui, "snapshot"), fields, build);
        Some(form.note(Tone::Accent, say!(ui, "snapshot-note")))
    }

    pub(super) fn restore_snapshot(&self, vmid: u32, name: &str) -> Option<Form> {
        let workload = self.workload(vmid)?;
        let title = say!(
            self.ui,
            "job-restore-snapshot",
            name = workload.name,
            snapshot = name
        );
        let call = Call::Guarded(Guarded::restore_snapshot(workload, name));
        let operation = Operation::new(title.clone(), call);
        let note = say!(self.ui, "snapshot-restore-note");
        let submit = say!(self.ui, "snapshot-restore");
        Some(self.confirm(Icon::RotateCcw, title, note, submit, operation))
    }

    pub(super) fn delete_snapshot(&self, vmid: u32, name: &str) -> Option<Form> {
        let workload = self.workload(vmid)?;
        let title = say!(
            self.ui,
            "job-delete-snapshot",
            name = workload.name,
            snapshot = name
        );
        let call = Call::Guarded(Guarded::delete_snapshot(workload, name));
        let operation = Operation::new(title.clone(), call).outdates(&[Topic::Pools]);
        let note = say!(self.ui, "snapshot-delete-note");
        Some(self.confirm(
            Icon::Trash2,
            title,
            note,
            say!(self.ui, "delete"),
            operation,
        ))
    }

    pub(super) fn desktop(&self, vmid: Option<u32>, host: Option<&str>) -> Form {
        let ui = self.ui;
        let workload = vmid.and_then(|vmid| self.workload(vmid));
        let key = workload.map(|workload| workload.id.to_string());
        let known = key
            .as_ref()
            .and_then(|key| self.app.prefs.desktops.get(key));
        let known = known.cloned().unwrap_or_default();
        let address = host.map(str::to_owned).filter(|host| !host.is_empty());
        let sizes = [
            (1280, 800),
            (1600, 900),
            (1920, 1080),
            (2560, 1440),
            (3440, 1440),
        ];
        let sizes = sizes.map(|(width, height)| {
            choice(format!("{width}x{height}"), format!("{width} x {height}"))
        });
        let fields = vec![
            Field::text("host", say!(ui, "address"), address.unwrap_or(known.host))
                .placeholder("10.0.0.20")
                .hint(say!(ui, "desktop-host-hint")),
            Field::text("port", say!(ui, "port"), "3389"),
            Field::text("user", say!(ui, "username"), known.username),
            Field::secret("password", say!(ui, "password")),
            Field::text("domain", say!(ui, "domain"), "").placeholder(&say!(ui, "optional")),
            Field::choice("size", say!(ui, "resolution"), sizes.into()),
        ];
        let texts = self.texts.clone();
        let title = say!(ui, "remote-desktop");
        let name = workload.map(|workload| workload.name.clone());
        let prefs = self.app.prefs.desktops.clone();
        let build = move |form: &Form| -> Built {
            let host = form.required("host", &texts)?;
            let key = key.clone().unwrap_or_else(|| host.clone());
            // A certificate belongs to the address where it was seen.
            let known = prefs.get(&key).filter(|known| known.host == host);
            let size = form.get("size");
            let (width, height) = size.split_once('x').unwrap_or(("1280", "800"));
            let domain = form.get("domain");
            Ok(Message::Open(Target::Desktop(Desktop {
                title: name.clone().unwrap_or_else(|| host.clone()),
                port: form.number("port", &texts)?,
                username: form.required("user", &texts)?,
                password: Zeroizing::new(form.get("password")),
                domain: (!domain.is_empty()).then_some(domain),
                size: (width.parse().unwrap_or(1280), height.parse().unwrap_or(800)),
                certificate: known.and_then(|known| known.certificate.clone()),
                key,
                host,
            })))
        };
        Form::new(
            Icon::ExternalLink,
            title,
            say!(ui, "connect"),
            fields,
            build,
        )
    }

    pub(super) fn maintenance(&self, node: &str) -> Form {
        let ui = self.ui;
        let title = say!(ui, "job-maintenance-enter", name = node);
        let request = ApiRequest::new(Method::PUT, &["cluster", "nodes", node, "maintenance"])
            .body(object([("enabled", true.into())]));
        let operation =
            Operation::new(title.clone(), Call::Plain(request)).outdates(&[Topic::Cluster]);
        let note = say!(ui, "maintenance-note");
        self.confirm(
            Icon::Wrench,
            title,
            note,
            say!(ui, "maintenance-enter"),
            operation,
        )
    }

    pub(super) fn benchmark(&self, node: &str) -> Form {
        let ui = self.ui;
        let kinds = vec![
            choice("disk", say!(ui, "benchmark-disk")),
            choice("network", say!(ui, "benchmark-network")),
        ];
        let mut others = self.nodes();
        others.retain(|other| other.value != node);
        let fields = vec![
            Field::pills("kind", say!(ui, "benchmark"), kinds),
            Field::choice("pool", say!(ui, "storage-pool"), self.pools()).when("kind", &["disk"]),
            Field::choice("to", say!(ui, "benchmark-to"), others).when("kind", &["network"]),
        ];
        let title = say!(ui, "job-benchmark", name = node);
        let (texts, job, node) = (self.texts.clone(), title.clone(), node.to_owned());
        let build = move |form: &Form| -> Built {
            let kind = form.get("kind");
            let field = if kind == "disk" { "pool" } else { "to" };
            let body = object([(field, form.required(field, &texts)?.into())]);
            let request = ApiRequest::new(Method::POST, &["host", "benchmarks", &kind]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request.on(Some(&node))));
            run(operation.summed_up(describe_benchmark))
        };
        let form = Form::new(
            Icon::Gauge,
            title,
            say!(ui, "benchmark-start"),
            fields,
            build,
        );
        form.note(Tone::Warn, say!(ui, "benchmark-note"))
    }

    pub(super) fn upload(&self) -> Form {
        let ui = self.ui;
        let kinds = vec![
            choice("iso", "ISO"),
            choice("image", say!(ui, "file-image")),
            choice("container_template", say!(ui, "file-template")),
            choice("container_image", say!(ui, "file-container-image")),
        ];
        let fields = vec![
            Field::pills("kind", say!(ui, "file-kind"), kinds),
            Field::new("path", say!(ui, "file"), Input::File(String::new(), None)),
            Field::text("name", say!(ui, "name"), "").placeholder(&say!(ui, "file-name-hint")),
        ];
        let (texts, host) = (self.texts.clone(), self.app.host.clone());
        let title = say!(ui, "upload");
        let job = title.clone();
        let build = move |form: &Form| -> Built {
            let path = std::path::PathBuf::from(form.required("path", &texts)?);
            let own = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            let name = Some(form.get("name"))
                .filter(|name| !name.is_empty())
                .or(own);
            let name = name.unwrap_or_default();
            let request = ApiRequest::new(Method::PUT, &["library", &form.get("kind"), &name]);
            let call = Call::Upload(request.on(host.as_deref()), path);
            run(Operation::new(format!("{job}: {name}"), call).outdates(&[Topic::Library]))
        };
        Form::new(Icon::Upload, title, say!(ui, "upload"), fields, build)
    }
}

/// What was measured, in the units that people compare.
fn describe_benchmark(text: &crate::i18n::Translator, answer: &serde_json::Value) -> String {
    let number = |name: &str| answer.get(name).and_then(serde_json::Value::as_f64);
    if let (Some(read), Some(write)) = (
        number("sequential_read_mib_per_sec"),
        number("sequential_write_mib_per_sec"),
    ) {
        let iops = |name| format!("{:.0}", number(name).unwrap_or(0.0));
        let (read, write) = (format!("{read:.0}"), format!("{write:.0}"));
        let values = [
            ("read", read.as_str()),
            ("write", write.as_str()),
            ("read_iops", &iops("random_read_iops")),
            ("write_iops", &iops("random_write_iops")),
        ];
        return text.with(crate::key!("benchmark-disk-result"), &values);
    }
    let one = |name| format!("{:.0}", number(name).unwrap_or(0.0));
    let trip = format!("{:.2}", number("round_trip_ms").unwrap_or(0.0));
    let values = [
        ("sent", one("sent_mbit_per_sec")),
        ("received", one("received_mbit_per_sec")),
        ("trip", trip),
    ];
    let values = values
        .each_ref()
        .map(|(name, value)| (*name, value.as_str()));
    text.with(crate::key!("benchmark-network-result"), &values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cores_are_read_as_people_write_them() {
        assert_eq!(cores("0-3, 6"), Some(vec![0, 1, 2, 3, 6]));
        assert_eq!(cores(" 2,1 , 1"), Some(vec![1, 2]));
        assert_eq!(cores(""), Some(Vec::new()));
        for wrong in ["a", "3-1", "1-", "-1", "1.5"] {
            assert_eq!(cores(wrong), None, "{wrong}");
        }
        assert_eq!(cores_text(&[0, 1, 2, 3, 6]), "0-3, 6");
        assert_eq!(cores_text(&[]), "");
        assert_eq!(cores(&cores_text(&[4, 5, 9])), Some(vec![4, 5, 9]));
    }
}
