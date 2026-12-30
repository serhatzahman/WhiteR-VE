//! Dialogs about the disks of pools, the recycle bin, plans for a disaster, the log server, and
//! updates of all hosts.

use uuid::Uuid;
use whiter_client::{ApiRequest, Guarded, Method};

use super::{Built, Maker, run};
use crate::data::{SpareDisk, Topic};
use crate::form::{Choice, Field, Form, Input, Mistake, choice, object, optional};
use crate::icons::Icon;
use crate::say;
use crate::ui::Tone;
use crate::work::{Call, Operation};

/// What has changed after a disk has joined or left a pool.
const AFTER_DISKS: [Topic; 3] = [Topic::HostPools, Topic::SpareDisks, Topic::Checkup];

impl Maker<'_> {
    /// Everything that somebody who helps would ask for, without passwords and keys.
    pub(super) fn support_bundle(&self) -> Form {
        let ui = self.ui;
        let host = self.app.host.clone();
        let name = host.as_deref().unwrap_or("host");
        let name = format!("whiter-support-{name}.tar.gz");
        let path = Input::File(String::new(), Some(name));
        let fields = vec![Field::new("path", say!(ui, "file"), path)];
        let title = say!(ui, "support-bundle");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let request = ApiRequest::new(Method::POST, &["host", "support-bundle"]);
            let path = form.required("path", &texts)?.into();
            let call = Call::Save(request.on(host.as_deref()), path);
            run(Operation::new(job.clone(), call))
        };
        Form::new(Icon::Download, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "support-bundle-about"))
    }

    /// What a disk is, so that the right one gets chosen.
    fn describe_disk(&self, disk: &SpareDisk) -> String {
        let ui = self.ui;
        let kind = match (disk.model.is_empty(), disk.rotational) {
            (false, _) => disk.model.clone(),
            (true, true) => say!(ui, "disk-rotational"),
            (true, false) => "SSD".to_owned(),
        };
        let content = if disk.content.is_empty() {
            say!(ui, "disk-blank")
        } else {
            disk.content.clone()
        };
        let size = ui.bytes(disk.size_bytes);
        format!("{}: {kind}, {size}, {content}", disk.name)
    }

    /// The free disks of the chosen host, and whether what is on the chosen one may be lost.
    fn spare_fields(&self) -> Vec<Field> {
        let ui = self.ui;
        let disks = self.app.data.spare_disks.all().iter();
        let disks: Vec<Choice> = disks
            .map(|disk| choice(disk.id.clone(), self.describe_disk(disk)))
            .collect();
        vec![
            Field::choice("disk", say!(ui, "pool-new-disk"), disks),
            Field::toggle("erase", say!(ui, "disk-erase"), false).hint(say!(ui, "disk-erase-hint")),
        ]
    }

    /// Sends the chosen disk to a pool of the chosen host: beside its disks, or in the place of
    /// `old`.
    fn disk_form(&self, pool: &str, old: Option<&str>, title: String, note: String) -> Form {
        let ui = self.ui;
        let spare = self.app.data.spare_disks.all();
        let used = spare.iter().filter(|disk| !disk.content.is_empty());
        let used: Vec<String> = used.map(|disk| disk.id.clone()).collect();
        let mut fields = Vec::new();
        let known = self.app.data.host_pools.all().iter();
        let partners = known.filter(|known| known.name == pool && old.is_none());
        let partners: Vec<Choice> = partners
            .flat_map(|known| known.partners())
            .map(|disk| {
                let label = format!("{}, {}", disk.device, disk.model);
                choice(disk.device.clone(), label)
            })
            .collect();
        if partners.len() > 1 {
            let beside = Field::choice("beside", say!(ui, "pool-beside"), partners);
            fields.push(beside.hint(say!(ui, "pool-beside-hint")));
        }
        fields.extend(self.spare_fields());
        let (verb, submit) = match old {
            Some(_) => ("replace", say!(ui, "pool-replace")),
            None => ("disks", say!(ui, "pool-mirror")),
        };
        let (texts, job, host) = (self.texts.clone(), title.clone(), self.app.host.clone());
        let (pool, old) = (pool.to_owned(), old.map(str::to_owned));
        let needs_erasing = say!(ui, "disk-erase-needed");
        let build = move |form: &Form| -> Built {
            let disk = form.required("disk", &texts)?;
            let erase = form.is_on("erase");
            if used.contains(&disk) && !erase {
                return Err(Mistake {
                    field: "erase",
                    message: needs_erasing.clone(),
                });
            }
            let other = match &old {
                Some(old) => ("device", old.as_str().into()),
                None => ("beside", optional(form.get("beside"))),
            };
            let body = object([("disk", disk.into()), ("erase", erase.into()), other]);
            let path = ["host", "pools", pool.as_str(), verb];
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let call = Call::Plain(request.on(host.as_deref()));
            run(Operation::new(job.clone(), call).outdates(&AFTER_DISKS))
        };
        let form = Form::new(Icon::HardDrive, title, submit, fields, build).dangerous();
        if spare.is_empty() {
            form.note(Tone::Warn, say!(ui, "disks-none"))
        } else {
            form.note(Tone::Accent, note)
        }
    }

    /// A second disk that holds the same data.
    pub(super) fn pool_mirror(&self, pool: &str) -> Option<Form> {
        let ui = self.ui;
        let mut known = self.app.data.host_pools.all().iter();
        let known = known.find(|known| known.name == pool)?;
        let note = if known.system {
            say!(ui, "pool-mirror-system-note")
        } else {
            say!(ui, "pool-mirror-note")
        };
        let title = say!(ui, "pool-mirror-title", name = pool);
        Some(self.disk_form(pool, None, title, note))
    }

    /// A new disk in the place of one of a pool, such as a failed one.
    pub(super) fn pool_replace(&self, pool: &str, device: &str) -> Form {
        let title = say!(self.ui, "pool-replace-title", name = device);
        let note = say!(self.ui, "pool-replace-note");
        self.disk_form(pool, Some(device), title, note)
    }

    pub(super) fn pool_detach(&self, pool: &str, device: &str) -> Form {
        let ui = self.ui;
        let title = say!(ui, "pool-detach-title", name = device);
        let request = ApiRequest::new(Method::DELETE, &["host", "pools", pool, "disks"]);
        let request = request.query("device", device);
        let call = Call::Plain(request.on(self.app.host.as_deref()));
        let operation = Operation::new(title.clone(), call).outdates(&AFTER_DISKS);
        let note = say!(ui, "pool-detach-note");
        let submit = say!(ui, "pool-detach");
        self.confirm(Icon::Trash2, title, note, submit, operation)
    }

    /// Deletes a workload of the recycle bin for good.
    pub(super) fn purge_deleted(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let mut deleted = self.app.data.deleted.all().iter();
        let deleted = deleted.find(|deleted| deleted.vmid == vmid)?;
        let title = say!(ui, "job-delete", name = deleted.name);
        let guarded = Guarded {
            request: ApiRequest::new(Method::DELETE, &["workloads", &vmid.to_string()]),
            project_id: deleted.project_id.clone(),
            action: "workload.delete".to_owned(),
            target: format!("workload:{}", deleted.workload),
        };
        let topics = [Topic::Deleted, Topic::Quotas, Topic::Pools];
        let operation = Operation::new(title.clone(), Call::Guarded(guarded)).outdates(&topics);
        let note = say!(ui, "bin-remove-note");
        let submit = say!(ui, "bin-remove");
        Some(self.confirm(Icon::Trash2, title, note, submit, operation))
    }

    /// Makes workloads out of the copies of a site that is lost.
    pub(super) fn run_recovery(&self, id: Uuid, name: &str) -> Form {
        let ui = self.ui;
        let title = say!(ui, "recovery-run-of", name = name);
        let path = ["replication", "plans", &id.to_string(), "run"];
        let body = object([("test", false.into())]);
        let call = Call::Plain(ApiRequest::new(Method::POST, &path).body(body));
        let topics = [Topic::RecoveryPlans, Topic::Quotas];
        let operation = Operation::new(title.clone(), call).outdates(&topics);
        let note = say!(ui, "recovery-run-note");
        let submit = say!(ui, "recovery-run");
        self.confirm(Icon::LifeBuoy, title, note, submit, operation)
    }

    /// Opens the pages of the web interface for the local network, or for the VPNs only.
    pub(super) fn web_access(&self, is_lan: bool) -> Form {
        let ui = self.ui;
        let (access, submit) = if is_lan {
            ("lan", say!(ui, "web-access-lan"))
        } else {
            ("vpn", say!(ui, "web-access-vpn"))
        };
        let title = say!(ui, "web-access-change");
        let body = object([("access", access.into())]);
        let call = Call::Plain(ApiRequest::new(Method::PUT, &["web", "access"]).body(body));
        let topics = [Topic::WebAccess, Topic::Checkup];
        let operation = Operation::new(format!("{title}: {submit}"), call).outdates(&topics);
        let note = say!(ui, "web-access-change-note");
        self.confirm(Icon::Globe, title, note, submit, operation)
    }

    pub(super) fn syslog(&self) -> Form {
        let ui = self.ui;
        let known = self.app.data.syslog.value.as_ref();
        let known = known.and_then(|syslog| syslog.settings.as_ref());
        let ways = vec![choice("udp", "UDP"), choice("tcp", "TCP")];
        let server = known.map_or_else(String::new, |known| known.server.clone());
        let port = known.map_or(514, |known| known.port);
        let fields = vec![
            Field::text("server", say!(ui, "syslog-server"), server)
                .placeholder("logs.example.org")
                .hint(say!(ui, "syslog-server-hint")),
            Field::text("port", say!(ui, "port"), port.to_string()),
            Field::pills("protocol", say!(ui, "syslog-protocol"), ways),
            Field::toggle(
                "audit",
                say!(ui, "syslog-audit"),
                known.is_none_or(|known| known.audit),
            )
            .hint(say!(ui, "syslog-audit-hint")),
            Field::toggle(
                "notices",
                say!(ui, "syslog-notices"),
                known.is_none_or(|known| known.notices),
            )
            .hint(say!(ui, "syslog-notices-hint")),
        ];
        let title = say!(ui, "syslog");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("server", form.required("server", &texts)?.into()),
                ("port", form.number::<u16>("port", &texts)?.into()),
                ("protocol", form.get("protocol").into()),
                ("audit", form.is_on("audit").into()),
                ("notices", form.is_on("notices").into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["syslog"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)).outdates(&[Topic::Syslog]))
        };
        Form::new(Icon::FileText, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "syslog-note"))
            .preset(
                "protocol",
                known.map_or("udp", |known| known.protocol.as_str()),
            )
    }

    /// One host after the other. `None` if no newer version is known.
    pub(super) fn update_all(&self) -> Option<Form> {
        let ui = self.ui;
        let known = self.app.data.rolling.value.as_ref()?;
        let version = known.latest.clone()?;
        let title = say!(ui, "rolling-title", version = version);
        let empty = Field::toggle("empty", say!(ui, "rolling-empty"), false);
        let fields = vec![empty.hint(say!(ui, "rolling-empty-hint"))];
        let job = title.clone();
        let build = move |form: &Form| -> Built {
            let body = object([
                ("version", version.as_str().into()),
                ("empty_first", form.is_on("empty").into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["cluster", "update"]).body(body);
            let topics = [Topic::Rolling, Topic::Update];
            run(Operation::new(job.clone(), Call::Plain(request)).outdates(&topics))
        };
        let submit = say!(ui, "rolling-start");
        let form = Form::new(Icon::Download, title, submit, fields, build);
        Some(form.note(Tone::Accent, say!(ui, "rolling-note")))
    }
}
