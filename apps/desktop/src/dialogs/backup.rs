//! Dialogs about backups.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::Value;
use whiter_client::{ApiRequest, BackupRef, Guarded, Method};

use super::{Built, Dialog, Maker, calendar, run, timezone};
use crate::data::Topic;
use crate::form::{Field, Form, Input, Messages, Mistake, choice, object, optional};
use crate::icons::Icon;
use crate::say;
use crate::shell::RECOVERY_KEY;
use crate::ui::Tone;
use crate::work::{Call, Operation};

const FOLDER: &[&str] = &["folder"];
const S3: &[&str] = &["s3"];
const SFTP: &[&str] = &["sftp"];

/// Settings and login of a place that is not a directory of the host.
fn far_place(form: &Form, texts: &Messages) -> Result<(Value, Value), Mistake> {
    if form.get("place") == "s3" {
        let place = object([
            ("kind", "s3".into()),
            ("endpoint", form.required("endpoint", texts)?.into()),
            ("region", optional(form.get("region"))),
            ("bucket", form.required("bucket", texts)?.into()),
            ("prefix", form.get("prefix").into()),
        ]);
        let access = object([
            ("access_key", form.required("access", texts)?.into()),
            ("secret_key", form.required("secret", texts)?.into()),
        ]);
        return Ok((place, access));
    }
    let place = object([
        ("kind", "sftp".into()),
        ("host", form.required("server", texts)?.into()),
        ("port", form.number::<u16>("port", texts)?.into()),
        ("user", form.required("user", texts)?.into()),
        ("directory", form.required("directory", texts)?.into()),
    ]);
    if form.get("login") == "password" {
        let password = form.required("password", texts)?;
        return Ok((place, object([("password", password.into())])));
    }
    let path = form.required("key-file", texts)?;
    let key = std::fs::read_to_string(path).map_err(|err| Mistake {
        field: "key-file",
        message: err.to_string(),
    })?;
    let access = object([
        ("private_key", key.into()),
        ("passphrase", optional(form.get("passphrase"))),
    ]);
    Ok((place, access))
}

fn put_repository(job: &str, name: &str, body: Value) -> Operation {
    let request = ApiRequest::new(Method::PUT, &["backup", "repositories", name]).body(body);
    let operation = Operation::new(format!("{job}: {name}"), Call::Plain(request));
    let operation = operation.outdates(&[Topic::Repositories]);
    operation.reveals(RECOVERY_KEY, "recovery_key")
}

impl Maker<'_> {
    fn repository_fields(&self) -> Vec<Field> {
        let ui = self.ui;
        let kept = |name, label, value: &str| Field::text(name, label, value);
        let places = vec![
            choice("folder", say!(ui, "repository-path")),
            choice("s3", say!(ui, "repository-s3")),
            choice("sftp", say!(ui, "repository-sftp")),
        ];
        let logins = vec![
            choice("password", say!(ui, "password")),
            choice("key", say!(ui, "private-key")),
        ];
        vec![
            Field::text("name", say!(ui, "name"), "").placeholder("nas-01"),
            Field::pills("place", say!(ui, "repository-place"), places),
            Field::text("path", say!(ui, "repository-path"), "")
                .placeholder("/mnt/backup/whiter")
                .hint(say!(ui, "repository-path-hint"))
                .when("place", FOLDER),
            Field::toggle("shared", say!(ui, "repository-shared"), false).when("place", FOLDER),
            Field::text("endpoint", say!(ui, "s3-endpoint"), "")
                .placeholder("https://s3.eu-central-1.amazonaws.com")
                .hint(say!(ui, "s3-endpoint-hint"))
                .when("place", S3),
            Field::text("bucket", say!(ui, "s3-bucket"), "")
                .hint(say!(ui, "s3-bucket-hint"))
                .when("place", S3),
            Field::text("prefix", say!(ui, "s3-prefix"), "")
                .placeholder(&say!(ui, "optional"))
                .when("place", S3),
            Field::text("region", say!(ui, "s3-region"), "")
                .placeholder(&say!(ui, "optional"))
                .hint(say!(ui, "s3-region-hint"))
                .when("place", S3),
            Field::text("access", say!(ui, "s3-access"), "").when("place", S3),
            Field::secret("secret", say!(ui, "s3-secret")).when("place", S3),
            Field::text("server", say!(ui, "server"), "")
                .placeholder("nas.lan")
                .when("place", SFTP),
            Field::text("port", say!(ui, "port"), "22").when("place", SFTP),
            Field::text("user", say!(ui, "username"), "").when("place", SFTP),
            Field::text("directory", say!(ui, "repository-path"), "")
                .placeholder("backups/whiter")
                .hint(say!(ui, "sftp-directory-hint"))
                .when("place", SFTP),
            Field::pills("login", say!(ui, "sftp-login"), logins).when("place", SFTP),
            Field::secret("password", say!(ui, "password"))
                .when("place", SFTP)
                .when("login", &["password"]),
            Field::new(
                "key-file",
                say!(ui, "private-key"),
                Input::File(String::new(), None),
            )
            .placeholder("~/.ssh/id_ed25519")
            .when("place", SFTP)
            .when("login", &["key"]),
            Field::secret("passphrase", say!(ui, "key-passphrase"))
                .placeholder(&say!(ui, "optional"))
                .when("place", SFTP)
                .when("login", &["key"]),
            kept("last", say!(ui, "keep-last"), "3"),
            kept("daily", say!(ui, "keep-daily"), "7"),
            kept("weekly", say!(ui, "keep-weekly"), "4"),
            kept("monthly", say!(ui, "keep-monthly"), "6"),
            Field::text("protect", say!(ui, "protect-days"), "0")
                .hint(say!(ui, "protect-days-hint")),
            Field::toggle("immutable", say!(ui, "immutable"), false)
                .hint(say!(ui, "immutable-hint"))
                .when("place", FOLDER),
            Field::text("removable", say!(ui, "removable"), "")
                .placeholder(&say!(ui, "optional"))
                .hint(say!(ui, "removable-hint"))
                .when("place", FOLDER),
            Field::secret("key", say!(ui, "recovery-key")).hint(say!(ui, "recovery-key-hint")),
        ]
    }

    pub(super) fn repository(&self) -> Form {
        let ui = self.ui;
        let title = say!(ui, "repository-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let look = say!(ui, "sftp-look");
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let retention = object([
                ("last", form.number::<u16>("last", &texts)?.into()),
                ("daily", form.number::<u16>("daily", &texts)?.into()),
                ("weekly", form.number::<u16>("weekly", &texts)?.into()),
                ("monthly", form.number::<u16>("monthly", &texts)?.into()),
            ]);
            let place = form.get("place");
            let (remote, access) = match place.as_str() {
                "folder" => (Value::Null, Value::Null),
                _ => far_place(form, &texts)?,
            };
            let path = match place.as_str() {
                "folder" => form.required("path", &texts)?.into(),
                _ => Value::Null,
            };
            let body = object([
                ("path", path),
                ("remote", remote.clone()),
                ("access", access),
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
            if place != "sftp" {
                return run(put_repository(&job, &name, body));
            }
            // Nothing is sent to a server before a person has compared its key.
            let part = |field: &str| remote.get(field).cloned().unwrap_or_default();
            let server = object([("host", part("host")), ("port", part("port"))]);
            let request = ApiRequest::new(Method::POST, &["backup", "host-key"]).body(server);
            let ask = move |answer: &Value| {
                let key = answer.get("host_key").and_then(Value::as_str)?.to_owned();
                Some(Dialog::TrustHost(name.clone(), body.clone(), key))
            };
            run(Operation::new(look.clone(), Call::Plain(request)).asks(Arc::new(ask)))
        };
        let fields = self.repository_fields();
        Form::new(Icon::Database, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn trust_host(&self, name: &str, settings: &Value, key: &str) -> Form {
        let ui = self.ui;
        let mut settings = settings.clone();
        if let Some(remote) = settings.get_mut("remote").and_then(Value::as_object_mut) {
            remote.insert("host_key".to_owned(), key.into());
        }
        let host = settings.pointer("/remote/host").and_then(Value::as_str);
        let title = say!(ui, "sftp-trust", host = host.unwrap_or_default());
        let note = say!(ui, "sftp-trust-note", key = key);
        let operation = put_repository(&say!(ui, "repository-add"), name, settings);
        let build = move |_: &Form| run(operation.clone());
        Form::new(Icon::FileKey, title, say!(ui, "accept"), Vec::new(), build)
            .note(Tone::Warn, note)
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
        let mut which = vec![
            choice("all", say!(ui, "plan-all")),
            choice("projects", say!(ui, "plan-projects")),
            choice("vmids", say!(ui, "plan-workloads")),
        ];
        let tags = self.app.data.tags().into_iter();
        let tags: Vec<_> = tags.map(|tag| choice(tag.clone(), tag)).collect();
        if !tags.is_empty() {
            which.insert(2, choice("tags", say!(ui, "tags")));
        }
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
            Field::new("tags", say!(ui, "tags"), Input::Many(tags, BTreeSet::new()))
                .when("which", &["tags"]),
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
                "tags" => object([("tags", form.many("tags").into())]),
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
