//! Dialogs about accounts, projects, and the hosts themselves.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use whiter_client::{ApiRequest, Guarded, Method};
use whiter_core::Workload;

use super::{Built, Dialog, Maker, calendar, run, timezone};
use crate::data::Topic;
use crate::form::{Field, Form, Input, Mistake, choice, object};
use crate::icons::Icon;
use crate::say;
use crate::shell::TOTP;
use crate::ui::Tone;
use crate::work::{Call, Operation};

impl Maker<'_> {
    pub(super) fn password(&self) -> Form {
        let ui = self.ui;
        let fields = vec![
            Field::secret("old", say!(ui, "password-old")),
            Field::secret("new", say!(ui, "password-new")).hint(say!(ui, "password-hint")),
            Field::secret("again", say!(ui, "password-again")),
        ];
        let title = say!(ui, "change-password");
        let (texts, job, differs) = (
            self.texts.clone(),
            title.clone(),
            say!(ui, "password-differs"),
        );
        let build = move |form: &Form| -> Built {
            let new = form.required("new", &texts)?;
            if form.get("again") != new {
                return Err(Mistake {
                    field: "again",
                    message: differs.clone(),
                });
            }
            let body = object([
                ("current_password", form.required("old", &texts)?.into()),
                ("new_password", new.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["auth", "password"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)))
        };
        Form::new(Icon::KeyRound, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "password-note"))
    }

    pub(super) fn second_factor(&self) -> Form {
        let ui = self.ui;
        let field = Field::secret("password", say!(ui, "password-old"));
        let title = say!(ui, "second-factor");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let password = form.required("password", &texts)?;
            let body = object([("current_password", password.into())]);
            let request = ApiRequest::new(Method::POST, &["auth", "totp", "enroll"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            let mut operation = operation.reveals(TOTP, "secret_base32");
            if let Some(reveal) = &mut operation.reveal {
                reveal.next = Some(Dialog::ConfirmSecondFactor);
            }
            run(operation)
        };
        Form::new(
            Icon::ShieldCheck,
            title,
            say!(ui, "next"),
            vec![field],
            build,
        )
        .note(Tone::Accent, say!(ui, "second-factor-note"))
    }

    pub(super) fn confirm_second_factor(&self) -> Form {
        let ui = self.ui;
        let field = Field::text("code", say!(ui, "login-code"), "").placeholder("123456");
        let title = say!(ui, "second-factor-confirm");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let body = object([("code", form.required("code", &texts)?.into())]);
            let request = ApiRequest::new(Method::POST, &["auth", "totp", "confirm"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)))
        };
        Form::new(
            Icon::ShieldCheck,
            title,
            say!(ui, "save"),
            vec![field],
            build,
        )
    }

    pub(super) fn user(&self) -> Form {
        let ui = self.ui;
        let roles = vec![
            choice("operator", say!(ui, "role-operator")),
            choice("read_only", say!(ui, "role-read-only")),
            choice("admin", say!(ui, "role-admin")),
        ];
        let projects = Input::Many(self.projects(), BTreeSet::new());
        let fields = vec![
            Field::text("name", say!(ui, "username"), ""),
            Field::secret("password", say!(ui, "password")).hint(say!(ui, "password-hint")),
            Field::pills("role", say!(ui, "role"), roles),
            Field::new("projects", say!(ui, "token-projects"), projects)
                .when("role", &["operator", "read_only"]),
            Field::toggle("change", say!(ui, "user-must-change"), true),
        ];
        let title = say!(ui, "user-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let title = format!("{job}: {name}");
            let role = form.get("role");
            let projects = if role == "admin" {
                vec!["*".to_owned()]
            } else {
                form.many("projects")
            };
            let body = object([
                ("username", name.into()),
                ("password", form.required("password", &texts)?.into()),
                ("role", role.into()),
                ("allowed_projects", projects.into()),
                ("must_change_password", form.is_on("change").into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["auth", "users"]).body(body);
            run(Operation::new(title, Call::Plain(request)))
        };
        Form::new(Icon::Users, title, say!(ui, "create"), fields, build)
    }

    pub(super) fn disable_user(&self) -> Form {
        let ui = self.ui;
        let field = Field::text("name", say!(ui, "username"), "");
        let title = say!(ui, "user-disable");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let path = ["auth", "users", &name, "disable"];
            let request = ApiRequest::new(Method::POST, &path);
            run(Operation::new(
                format!("{job}: {name}"),
                Call::Plain(request),
            ))
        };
        Form::new(
            Icon::Ban,
            title,
            say!(ui, "user-disable"),
            vec![field],
            build,
        )
        .note(Tone::Warn, say!(ui, "user-disable-note"))
        .dangerous()
    }

    pub(super) fn quota(&self, project: Option<&str>) -> Form {
        let ui = self.ui;
        let quotas = self.app.data.quotas.all().iter();
        let known = project.and_then(|name| quotas.clone().find(|quota| quota.project_id == name));
        let text = |value: u64| value.to_string();
        let vlans = known.map(|known| {
            let vlans = known.allowed_vlans.iter().map(ToString::to_string);
            vlans.collect::<Vec<_>>().join(", ")
        });
        let fields = vec![
            Field::text("id", say!(ui, "project-id"), project.unwrap_or_default())
                .placeholder("web-team"),
            Field::text(
                "name",
                say!(ui, "name"),
                known
                    .map(|known| known.display_name.clone())
                    .unwrap_or_default(),
            ),
            Field::text(
                "vcpus",
                say!(ui, "vcpus"),
                known.map_or_else(|| text(16), |known| text(known.max_vcpus.into())),
            ),
            Field::new(
                "memory",
                say!(ui, "memory"),
                known.map_or(Input::Memory(text(32), true), |known| {
                    Input::Memory(text(known.max_memory_mib), false)
                }),
            ),
            Field::text(
                "storage",
                say!(ui, "disk-gib"),
                known.map_or_else(|| text(500), |known| text(known.max_storage_gib)),
            ),
            Field::text("vlans", say!(ui, "quota-vlans"), vlans.unwrap_or_default())
                .hint(say!(ui, "quota-vlans-hint")),
        ];
        let title = say!(ui, "quota-edit");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let id = form.required("id", &texts)?;
            let title = format!("{job}: {id}");
            let memory = form.memory("memory", &texts)?;
            let amount = memory.get("value").and_then(Value::as_u64).unwrap_or(0);
            let is_gib = memory.get("unit") == Some(&Value::from("GB"));
            let vlans = form.many("vlans").into_iter();
            let vlans: Vec<u16> = vlans.filter_map(|vlan| vlan.parse().ok()).collect();
            let name = form.get("name");
            let body = object([
                (
                    "display_name",
                    if name.is_empty() { id.clone() } else { name }.into(),
                ),
                ("project_id", id.into()),
                ("max_vcpus", form.number::<u32>("vcpus", &texts)?.into()),
                (
                    "max_memory_mib",
                    (amount * if is_gib { 1024 } else { 1 }).into(),
                ),
                (
                    "max_storage_gib",
                    form.number::<u64>("storage", &texts)?.into(),
                ),
                ("allowed_vlans", vlans.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["quotas"]).body(body);
            run(Operation::new(title, Call::Plain(request)).outdates(&[Topic::Quotas]))
        };
        Form::new(Icon::FolderKanban, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn secret(&self) -> Form {
        let ui = self.ui;
        let kinds = vec![
            choice("ssh_key", say!(ui, "secret-ssh-key")),
            choice("guest_password", say!(ui, "secret-guest-password")),
            choice("tailscale_auth_key", say!(ui, "tailscale-key")),
            choice("registry_password", say!(ui, "secret-registry")),
            choice("stack_secret", say!(ui, "secret-stack")),
            choice("hypervisor_password", say!(ui, "secret-hypervisor")),
            choice("s3_credential", "S3".to_owned()),
            choice("webhook_token", "Webhook".to_owned()),
        ];
        let key = Input::Area(iced::widget::text_editor::Content::new());
        let fields = vec![
            Field::text("name", say!(ui, "name"), "").placeholder("laptop"),
            Field::choice("project", say!(ui, "project"), self.projects()),
            Field::choice("kind", say!(ui, "secret-kind"), kinds),
            Field::new("key", say!(ui, "secret-public-key"), key)
                .placeholder("ssh-ed25519 AAAA...")
                .hint(say!(ui, "secret-public-key-hint"))
                .when("kind", &["ssh_key"]),
            Field::secret("value", say!(ui, "secret-value")).when(
                "kind",
                &[
                    "guest_password",
                    "tailscale_auth_key",
                    "registry_password",
                    "stack_secret",
                    "hypervisor_password",
                    "s3_credential",
                    "webhook_token",
                ],
            ),
        ];
        let title = say!(ui, "secret-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let title = format!("{job}: {name}");
            let kind = form.get("kind");
            let field = if kind == "ssh_key" { "key" } else { "value" };
            let value = form.required(field, &texts)?;
            let value = if kind == "ssh_key" {
                value.trim().to_owned()
            } else {
                value
            };
            let body = object([
                ("name", name.into()),
                ("project_id", form.required("project", &texts)?.into()),
                ("kind", kind.into()),
                ("secret_value", value.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["vault"]).body(body);
            run(Operation::new(title, Call::Plain(request)).outdates(&[Topic::Secrets]))
        };
        Form::new(Icon::FileKey, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn alert(&self) -> Form {
        let ui = self.ui;
        let metrics = vec![
            choice("cpu_pct", say!(ui, "metric-cpu")),
            choice("zfs_capacity_pct", say!(ui, "metric-storage")),
            choice("nvme_temp_c", say!(ui, "metric-temperature")),
        ];
        let fields = vec![
            Field::choice("metric", say!(ui, "metric"), metrics),
            Field::text("threshold", say!(ui, "threshold"), "85"),
            Field::text("duration", say!(ui, "alert-duration"), "300"),
            Field::choice("project", say!(ui, "project"), self.projects()),
        ];
        let title = say!(ui, "alert-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("project_id", form.required("project", &texts)?.into()),
                ("metric", form.get("metric").into()),
                ("threshold", form.number::<f64>("threshold", &texts)?.into()),
                (
                    "duration_secs",
                    form.number::<u32>("duration", &texts)?.into(),
                ),
                ("enabled", true.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["alerts"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Alerts]))
        };
        Form::new(Icon::Bell, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn schedule(&self) -> Form {
        let ui = self.ui;
        let mut actions = vec![
            choice("start_workloads", say!(ui, "do-start-workloads")),
            choice("stop_workloads", say!(ui, "do-stop-workloads")),
        ];
        if self.app.is_admin() {
            actions.extend([
                choice("enter_maintenance", say!(ui, "maintenance-enter")),
                choice("leave_maintenance", say!(ui, "maintenance-leave")),
                choice("power_off_node", say!(ui, "do-power-off")),
                choice("power_on_node", say!(ui, "do-power-on")),
            ]);
        }
        const ON_WORKLOADS: &[&str] = &["start_workloads", "stop_workloads"];
        const ON_NODES: &[&str] = &[
            "enter_maintenance",
            "leave_maintenance",
            "power_off_node",
            "power_on_node",
        ];
        let workloads = self.app.data.workloads.all();
        let projects: BTreeMap<u32, String> = workloads
            .iter()
            .map(|workload| (workload.vmid, workload.project_id.clone()))
            .collect();
        let workloads = workloads.iter().map(|workload| {
            let Workload {
                vmid,
                name,
                project_id,
                ..
            } = workload;
            choice(vmid.to_string(), format!("{vmid} {name} ({project_id})"))
        });
        let workloads = Input::Many(workloads.collect(), BTreeSet::new());
        let mut fields = vec![
            Field::text("name", say!(ui, "name"), ""),
            Field::choice("do", say!(ui, "schedule-action"), actions),
            Field::new("vmids", say!(ui, "workloads"), workloads)
                .hint(say!(ui, "schedule-workloads-hint"))
                .when("do", ON_WORKLOADS),
            Field::choice("node", say!(ui, "node"), self.nodes()).when("do", ON_NODES),
        ];
        fields.extend(self.calendar_fields());
        let title = say!(ui, "schedule-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let title = format!("{job}: {name}");
            let what = form.get("do");
            let mut project = None;
            let action = if ON_WORKLOADS.contains(&what.as_str()) {
                form.required("vmids", &texts)?;
                let vmids = form.many("vmids").into_iter();
                let vmids: Vec<u32> = vmids.filter_map(|vmid| vmid.parse().ok()).collect();
                let owner = vmids.first().and_then(|vmid| projects.get(vmid));
                project = owner.cloned();
                object([("do", what.into()), ("vmids", vmids.into())])
            } else {
                object([
                    ("do", what.into()),
                    ("node", form.required("node", &texts)?.into()),
                ])
            };
            let body = object([
                ("project_id", project.clone().into()),
                ("name", name.clone().into()),
                ("calendar", calendar(form, &texts)?.into()),
                ("timezone", timezone().into()),
                ("action", action),
            ]);
            let request = ApiRequest::new(Method::POST, &["cluster", "schedules"]).body(body);
            let guarded = Guarded::create_schedule(&name, project.as_deref(), request);
            run(Operation::new(title, Call::Guarded(guarded)).outdates(&[Topic::Schedules]))
        };
        Form::new(Icon::Calendar, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn energy_price(&self) -> Form {
        let ui = self.ui;
        let known = self
            .app
            .data
            .energy
            .value
            .as_ref()
            .and_then(|known| known.price.as_ref());
        let price = known.map_or_else(String::new, |known| known.per_kwh.to_string());
        let currency = known.map_or("TRY", |known| known.currency.as_str());
        let fields = vec![
            Field::text("price", say!(ui, "energy-per-kwh"), price).placeholder("2.60"),
            Field::text("currency", say!(ui, "currency"), currency),
        ];
        let title = say!(ui, "energy-price");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("per_kwh", form.number::<f64>("price", &texts)?.into()),
                (
                    "currency",
                    form.required("currency", &texts)?.to_uppercase().into(),
                ),
            ]);
            let request = ApiRequest::new(Method::PUT, &["cluster", "energy", "price"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Energy]))
        };
        Form::new(Icon::Zap, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn config_backup(&self) -> Form {
        let ui = self.ui;
        let host = self.app.host.clone();
        let name = format!("{}-config.whiter", host.as_deref().unwrap_or("whiter"));
        let fields = vec![
            Field::secret("passphrase", say!(ui, "passphrase")).hint(say!(ui, "passphrase-hint")),
            Field::new(
                "path",
                say!(ui, "file"),
                Input::File(String::new(), Some(name)),
            ),
        ];
        let title = say!(ui, "config-backup");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let body = object([("passphrase", form.required("passphrase", &texts)?.into())]);
            let request = ApiRequest::new(Method::POST, &["host", "config-backup"]).body(body);
            let path = form.required("path", &texts)?.into();
            run(Operation::new(
                job.clone(),
                Call::Save(request.on(host.as_deref()), path),
            ))
        };
        Form::new(Icon::Download, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "config-backup-note"))
    }

    pub(super) fn boot_environment(&self) -> Form {
        let ui = self.ui;
        let name = chrono::Local::now().format("before-%Y-%m-%d").to_string();
        let fields = vec![
            Field::text("name", say!(ui, "name"), name),
            Field::toggle("update", say!(ui, "boot-environment-update"), false)
                .hint(say!(ui, "boot-environment-update-hint")),
        ];
        let title = say!(ui, "boot-environment-add");
        let (texts, job, host) = (self.texts.clone(), title.clone(), self.app.host.clone());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("name", form.required("name", &texts)?.into()),
                ("update", form.is_on("update").into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["host", "boot-environments"]).body(body);
            let call = Call::Plain(request.on(host.as_deref()));
            run(Operation::new(job.clone(), call).outdates(&[Topic::Environments]))
        };
        Form::new(Icon::History, title, say!(ui, "create"), fields, build)
    }
}
