//! Dialogs about backups.

use std::collections::BTreeSet;

use serde_json::Value;
use whiter_client::{ApiRequest, BackupRef, Guarded, Method};

use super::{Built, Maker, calendar, run, timezone};
use crate::data::Topic;
use crate::form::{Field, Form, Input, choice, object, optional};
use crate::icons::Icon;
use crate::say;
use crate::shell::RECOVERY_KEY;
use crate::ui::Tone;
use crate::work::{Call, Operation};

impl Maker<'_> {
    pub(super) fn repository(&self) -> Form {
        let ui = self.ui;
        let kept = |name, label, value: &str| Field::text(name, label, value);
        let fields = vec![
            Field::text("name", say!(ui, "name"), "").placeholder("nas-01"),
            Field::text("path", say!(ui, "repository-path"), "")
                .placeholder("/mnt/backup/whiter")
                .hint(say!(ui, "repository-path-hint")),
            Field::toggle("shared", say!(ui, "repository-shared"), false),
            kept("last", say!(ui, "keep-last"), "3"),
            kept("daily", say!(ui, "keep-daily"), "7"),
            kept("weekly", say!(ui, "keep-weekly"), "4"),
            kept("monthly", say!(ui, "keep-monthly"), "6"),
            Field::text("protect", say!(ui, "protect-days"), "0")
                .hint(say!(ui, "protect-days-hint")),
            Field::toggle("immutable", say!(ui, "immutable"), false)
                .hint(say!(ui, "immutable-hint")),
            Field::text("removable", say!(ui, "removable"), "")
                .placeholder(&say!(ui, "optional"))
                .hint(say!(ui, "removable-hint")),
            Field::secret("key", say!(ui, "recovery-key")).hint(say!(ui, "recovery-key-hint")),
        ];
        let title = say!(ui, "repository-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let retention = object([
                ("last", form.number::<u16>("last", &texts)?.into()),
                ("daily", form.number::<u16>("daily", &texts)?.into()),
                ("weekly", form.number::<u16>("weekly", &texts)?.into()),
                ("monthly", form.number::<u16>("monthly", &texts)?.into()),
            ]);
            let body = object([
                ("path", form.required("path", &texts)?.into()),
                ("shared", form.is_on("shared").into()),
                ("retention", retention),
                (
                    "protect_days",
                    form.number::<u16>("protect", &texts)?.into(),
                ),
                ("immutable", form.is_on("immutable").into()),
                ("removable", optional(form.get("removable"))),
                ("recovery_key", optional(form.get("key"))),
            ]);
            let request =
                ApiRequest::new(Method::PUT, &["backup", "repositories", &name]).body(body);
            let operation = Operation::new(format!("{job}: {name}"), Call::Plain(request));
            let operation = operation.outdates(&[Topic::Repositories]);
            run(operation.reveals(RECOVERY_KEY, "recovery_key"))
        };
        Form::new(Icon::Database, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn forget_repository(&self, name: &str) -> Form {
        let title = say!(self.ui, "repository-forget", name = name);
        let call = Call::Guarded(Guarded::forget_repository(name));
        let operation = Operation::new(title.clone(), call).outdates(&[Topic::Repositories]);
        let note = say!(self.ui, "repository-forget-note");
        self.confirm(
            Icon::Trash2,
            title,
            note,
            say!(self.ui, "remove"),
            operation,
        )
    }

    pub(super) fn copy_repository(&self, name: &str) -> Form {
        let ui = self.ui;
        let mut others = self.repositories();
        others.retain(|other| other.value != name);
        let fields = vec![
            Field::choice("to", say!(ui, "copy-to"), others),
            Field::toggle("all", say!(ui, "copy-all"), false).hint(say!(ui, "copy-all-hint")),
        ];
        let title = say!(ui, "repository-copy", name = name);
        let (texts, job, name) = (self.texts.clone(), title.clone(), name.to_owned());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("to", form.required("to", &texts)?.into()),
                ("all_points", form.is_on("all").into()),
            ]);
            let path = ["backup", "repositories", &name, "copy"];
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Repositories]))
        };
        Form::new(Icon::Copy, title, say!(ui, "copy"), fields, build)
    }

    pub(super) fn plan(&self) -> Form {
        let ui = self.ui;
        let mut second = vec![choice("", say!(ui, "none"))];
        second.extend(self.repositories());
        let which = vec![
            choice("all", say!(ui, "plan-all")),
            choice("projects", say!(ui, "plan-projects")),
            choice("vmids", say!(ui, "plan-workloads")),
        ];
        let workloads = self.app.data.workloads.all().iter().map(|workload| {
            choice(
                workload.vmid.to_string(),
                format!("{} {}", workload.vmid, workload.name),
            )
        });
        let mut fields = vec![
            Field::text("name", say!(ui, "name"), "").placeholder("nightly"),
            Field::choice("repository", say!(ui, "repository"), self.repositories()),
        ];
        fields.extend(self.calendar_fields());
        fields.extend([
            Field::pills("which", say!(ui, "plan-which"), which),
            Field::new(
                "projects",
                say!(ui, "plan-projects"),
                Input::Many(self.projects(), BTreeSet::new()),
            )
            .when("which", &["projects"]),
            Field::new(
                "vmids",
                say!(ui, "plan-workloads"),
                Input::Many(workloads.collect(), BTreeSet::new()),
            )
            .when("which", &["vmids"]),
            Field::choice("copy", say!(ui, "copy-to"), second).hint(say!(ui, "plan-copy-hint")),
            Field::toggle("test", say!(ui, "backup-test"), true).hint(say!(ui, "backup-test-hint")),
            Field::toggle("config", say!(ui, "plan-config"), true),
        ]);
        let title = say!(ui, "plan-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let which = form.get("which");
            let select = match which.as_str() {
                "projects" => object([("projects", form.many("projects").into())]),
                "vmids" => {
                    let vmids = form.many("vmids").into_iter();
                    let vmids: Vec<u32> = vmids.filter_map(|vmid| vmid.parse().ok()).collect();
                    object([("vmids", vmids.into())])
                }
                _ => object([("all", true.into())]),
            };
            let test = object([("wait_secs", 180.into())]);
            let body = object([
                ("repository", form.required("repository", &texts)?.into()),
                ("calendar", calendar(form, &texts)?.into()),
                ("timezone", timezone().into()),
                ("select", select),
                ("copy_to", optional(form.get("copy"))),
                (
                    "test",
                    if form.is_on("test") {
                        test
                    } else {
                        Value::Null
                    },
                ),
                ("host_config", form.is_on("config").into()),
                ("enabled", true.into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["backup", "plans", &name]).body(body);
            let operation = Operation::new(format!("{job}: {name}"), Call::Plain(request));
            run(operation.outdates(&[Topic::Plans]))
        };
        Form::new(Icon::Calendar, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn delete_plan(&self, name: &str) -> Form {
        self.remove(&["backup", "plans", name], name, Topic::Plans)
    }

    pub(super) fn restore(&self, backup: &BackupRef, vmid: u32, name: &str) -> Form {
        let ui = self.ui;
        // As long as the original is there, only a copy can stand next to it.
        let exists = self.workload(vmid).is_some();
        let vmid = if exists {
            self.app.data.free_vmid()
        } else {
            vmid
        };
        let new_name = if exists {
            format!("{name}-copy")
        } else {
            name.to_owned()
        };
        let fields = vec![
            Field::text("vmid", say!(ui, "vmid"), vmid.to_string()),
            Field::text("name", say!(ui, "name"), new_name),
            Field::toggle("copy", say!(ui, "restore-copy"), exists)
                .hint(say!(ui, "restore-copy-hint")),
            Field::toggle("instant", say!(ui, "restore-instant"), false)
                .hint(say!(ui, "restore-instant-hint")),
            Field::toggle("start", say!(ui, "start-now"), false),
        ];
        let title = say!(ui, "job-restore", name = name);
        let (texts, job, path) = (self.texts.clone(), title.clone(), backup.path("restore"));
        let build = move |form: &Form| -> Built {
            let is_copy = form.is_on("copy");
            let name = if is_copy {
                optional(form.get("name"))
            } else {
                Value::Null
            };
            let is_instant = form.is_on("instant");
            let body = object([
                ("vmid", form.number::<u32>("vmid", &texts)?.into()),
                ("name", name),
                ("as_copy", is_copy.into()),
                ("instant", is_instant.into()),
                ("start", (is_instant || form.is_on("start")).into()),
                ("settle", is_instant.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Recoveries, Topic::Pools, Topic::Quotas]))
        };
        Form::new(
            Icon::ArchiveRestore,
            title,
            say!(ui, "restore"),
            fields,
            build,
        )
        .note(Tone::Accent, say!(ui, "restore-note"))
    }

    pub(super) fn delete_backup(&self, backup: &BackupRef, name: &str) -> Form {
        let title = say!(self.ui, "job-delete-backup", name = name);
        let guarded = Guarded::delete_backup(&backup.repository, backup.workload, backup.point);
        let operation = Operation::new(title.clone(), Call::Guarded(guarded));
        let operation = operation.outdates(&[Topic::Repositories]);
        let note = say!(self.ui, "delete-backup-note");
        self.confirm(
            Icon::Trash2,
            title,
            note,
            say!(self.ui, "delete"),
            operation,
        )
    }
}
