//! Dialogs about folders that are shared, e-mails, the battery, and new versions of the server.

use std::collections::BTreeSet;

use whiter_client::{ApiRequest, Method};
use whiter_core::UpsSource;

use super::{Built, Maker, optional_number, run};
use crate::data::Topic;
use crate::form::{Field, Form, Input, choice, object, optional};
use crate::icons::Icon;
use crate::say;
use crate::ui::Tone;
use crate::work::{Call, Operation};

/// Drivers of Network UPS Tools for devices with a USB cable.
const DRIVERS: [&str; 8] = [
    "usbhid-ups",
    "nutdrv_qx",
    "blazer_usb",
    "bcmxcp_usb",
    "richcomm_usb",
    "riello_usb",
    "tripplite_usb",
    "nutdrv_atcl_usb",
];

fn usual_port(security: &str) -> u16 {
    match security {
        "tls" => 465,
        "start_tls" => 587,
        _ => 25,
    }
}

impl Maker<'_> {
    /// Only if there is a choice.
    fn node_field(&self) -> Option<Field> {
        let nodes = self.nodes();
        (nodes.len() > 1).then(|| Field::choice("node", say!(self.ui, "node"), nodes))
    }

    /// A new one, or the one with this name on this host.
    pub(super) fn share(&self, known: Option<(&str, &str)>) -> Option<Form> {
        let ui = self.ui;
        let shares = self.app.data.shares.all().iter().map(|known| &known.share);
        let known = match known {
            Some((node, name)) => {
                let mut shares = shares.filter(|share| share.node == node);
                Some(shares.find(|share| share.name == name)?.clone())
            }
            None => None,
        };
        // Those of another host cannot open it.
        let accounts = self.app.data.share_accounts.all().iter();
        let accounts = accounts.filter(|account| {
            let node = known.as_ref().map(|share| &share.node);
            node.is_none_or(|node| *node == account.node)
        });
        let accounts: BTreeSet<&str> = accounts.map(|account| account.name.as_str()).collect();
        let marked = accounts.iter().enumerate().filter(|(_, account)| {
            let share = known.as_ref();
            share.is_some_and(|share| share.accounts.iter().any(|one| one == *account))
        });
        let marked = marked.map(|(at, _)| at).collect();
        let accounts = accounts.into_iter().map(|name| choice(name, name));
        let accounts = Input::Many(accounts.collect(), marked);

        let mut fields = Vec::new();
        if known.is_none() {
            fields.extend([
                Field::text("name", say!(ui, "name"), "")
                    .placeholder("films")
                    .hint(say!(ui, "share-name-hint")),
                Field::choice("project", say!(ui, "project"), self.projects()),
            ]);
            fields.extend(self.node_field());
            fields.extend([
                Field::text("path", say!(ui, "share-path"), "")
                    .placeholder("/mnt/films")
                    .hint(say!(ui, "share-path-hint")),
                Field::toggle("open", say!(ui, "share-open"), false)
                    .hint(say!(ui, "share-open-hint"))
                    .unless("path", &[""]),
            ]);
        }
        let is_read_only = known.as_ref().is_some_and(|share| share.read_only);
        fields.extend([
            Field::new("accounts", say!(ui, "share-accounts"), accounts)
                .hint(say!(ui, "share-accounts-hint")),
            Field::toggle("read_only", say!(ui, "share-read-only"), is_read_only),
        ]);

        let (title, submit) = match &known {
            Some(share) => {
                let title = format!("{}: {}", say!(ui, "share-edit"), share.name);
                (title, say!(ui, "save"))
            }
            None => (say!(ui, "share-add"), say!(ui, "create")),
        };
        let (texts, job, is_new) = (self.texts.clone(), title.clone(), known.is_none());
        let build = move |form: &Form| -> Built {
            let (name, node, project, path) = match &known {
                Some(share) => (
                    share.name.clone(),
                    Some(share.node.clone()),
                    share.project_id.clone(),
                    share.path.display().to_string(),
                ),
                None => (
                    form.required("name", &texts)?,
                    Some(form.get("node")).filter(|node| !node.is_empty()),
                    form.required("project", &texts)?,
                    form.get("path"),
                ),
            };
            let title = if known.is_some() {
                job.clone()
            } else {
                format!("{job}: {name}")
            };
            let body = object([
                ("project_id", project.into()),
                ("path", optional(path)),
                ("open", form.is_on("open").into()),
                ("accounts", form.many("accounts").into()),
                ("read_only", form.is_on("read_only").into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["shares", &name]).body(body);
            let request = request.on(node.as_deref());
            run(Operation::new(title, Call::Plain(request)).outdates(&[Topic::Shares]))
        };
        let form = Form::new(Icon::FolderOpen, title, submit, fields, build);
        Some(if is_new {
            form.note(Tone::Accent, say!(ui, "share-note"))
        } else {
            form
        })
    }

    pub(super) fn remove_share(&self, node: &str, name: &str) -> Form {
        let request = ApiRequest::new(Method::DELETE, &["shares", name]).on(Some(node));
        let note = say!(self.ui, "share-remove-note");
        self.drop(name, note, request, &[Topic::Shares])
    }

    /// A new one, or another password for the one with this name on this host.
    pub(super) fn share_account(&self, known: Option<(&str, &str)>) -> Form {
        let ui = self.ui;
        let mut fields = Vec::new();
        let title = match known {
            Some((_, name)) => format!("{}: {name}", say!(ui, "change-password")),
            None => {
                fields.push(Field::text("name", say!(ui, "username"), "").placeholder("ayse"));
                fields.extend(self.node_field());
                say!(ui, "share-account-add")
            }
        };
        let password = Field::secret("password", say!(ui, "password"));
        fields.push(password.hint(say!(ui, "password-hint")));
        let known = known.map(|(node, name)| (node.to_owned(), name.to_owned()));
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let (node, name) = match &known {
                Some((node, name)) => (node.clone(), name.clone()),
                None => (form.get("node"), form.required("name", &texts)?),
            };
            let body = object([("password", form.required("password", &texts)?.into())]);
            let node = Some(node).filter(|node| !node.is_empty());
            let request = ApiRequest::new(Method::PUT, &["share-accounts", &name]).body(body);
            let call = Call::Plain(request.on(node.as_deref()));
            run(Operation::new(job.clone(), call).outdates(&[Topic::ShareAccounts]))
        };
        Form::new(Icon::KeyRound, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "share-account-note"))
    }

    pub(super) fn remove_share_account(&self, node: &str, name: &str) -> Form {
        let request = ApiRequest::new(Method::DELETE, &["share-accounts", name]).on(Some(node));
        let note = say!(self.ui, "share-account-remove-note");
        self.drop(name, note, request, &[Topic::ShareAccounts, Topic::Shares])
    }

    pub(super) fn mail(&self) -> Form {
        let ui = self.ui;
        let known = self.app.data.mail.value.as_ref();
        let known = known.and_then(|mail| mail.settings.as_ref());
        let ways = vec![
            choice("tls", "TLS"),
            choice("start_tls", "STARTTLS"),
            choice("none", say!(ui, "mail-unprotected")),
        ];
        let username = known.and_then(|known| known.username.clone());
        let password = if username.is_some() {
            say!(ui, "secret-keep-hint")
        } else {
            say!(ui, "mail-password-hint")
        };
        let text = |value: Option<&String>| value.cloned().unwrap_or_default();
        let port = known.map_or_else(String::new, |known| known.port.to_string());
        let to = known.map_or_else(String::new, |known| known.to.join(", "));
        let fields = vec![
            Field::text(
                "server",
                say!(ui, "mail-server"),
                text(known.map(|known| &known.server)),
            )
            .placeholder("smtp.example.com"),
            Field::pills("security", say!(ui, "mail-security"), ways),
            Field::text("port", say!(ui, "port"), port)
                .placeholder("465")
                .hint(say!(ui, "mail-port-hint")),
            Field::text(
                "username",
                say!(ui, "username"),
                username.unwrap_or_default(),
            )
            .hint(say!(ui, "mail-user-hint"))
            .unless("security", &["none"]),
            Field::secret("password", say!(ui, "password"))
                .hint(password)
                .unless("security", &["none"])
                .unless("username", &[""]),
            Field::text(
                "from",
                say!(ui, "mail-from"),
                text(known.map(|known| &known.from)),
            )
            .placeholder("whiter@example.com"),
            Field::text("to", say!(ui, "mail-to"), to)
                .placeholder("you@example.com")
                .hint(say!(ui, "mail-to-hint")),
            Field::toggle(
                "critical",
                say!(ui, "mail-critical"),
                known.is_some_and(|known| known.critical_only),
            ),
        ];
        let title = say!(ui, "mail");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let security = form.get("security");
            let port = if form.get("port").is_empty() {
                usual_port(&security)
            } else {
                form.number::<u16>("port", &texts)?
            };
            form.required("to", &texts)?;
            let mut body = object([
                ("server", form.required("server", &texts)?.into()),
                ("port", port.into()),
                ("security", security.into()),
                ("username", optional(form.get("username"))),
                ("from", form.required("from", &texts)?.into()),
                ("to", form.many("to").into()),
                ("critical_only", form.is_on("critical").into()),
            ]);
            // Without it, the present one stays.
            let password = form.get("password");
            if let (Some(body), false) = (body.as_object_mut(), password.is_empty()) {
                body.insert("password".to_owned(), password.into());
            }
            let request = ApiRequest::new(Method::PUT, &["notices", "mail"]).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)).outdates(&[Topic::Mail]))
        };
        Form::new(Icon::Mail, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "mail-note"))
            .preset(
                "security",
                known.map_or("tls", |known| known.security.as_str()),
            )
    }

    pub(super) fn ups(&self) -> Form {
        let ui = self.ui;
        let known = self.app.data.ups.value.as_ref();
        let known = known.and_then(|ups| ups.settings.as_ref());
        let ways = vec![
            choice("usb", say!(ui, "ups-usb")),
            choice("server", say!(ui, "ups-server")),
        ];
        let drivers = DRIVERS.map(|driver| choice(driver, driver)).into();
        let (way, driver, address, name) = match known.map(|known| &known.source) {
            Some(UpsSource::Usb { driver }) => ("usb", driver.as_str(), "", "ups"),
            Some(UpsSource::Server { address, name }) => {
                ("server", DRIVERS[0], address.as_str(), name.as_str())
            }
            None => ("usb", DRIVERS[0], "", "ups"),
        };
        let charge = known.map_or(30, |known| known.min_charge_pct);
        let minutes = known.and_then(|known| known.after_secs);
        let minutes = minutes.map_or_else(String::new, |secs| secs.div_ceil(60).to_string());
        let fields = vec![
            Field::pills("way", say!(ui, "ups-where"), ways),
            Field::choice("driver", say!(ui, "ups-driver"), drivers)
                .hint(say!(ui, "ups-driver-hint"))
                .when("way", &["usb"]),
            Field::text("address", say!(ui, "ups-address"), address)
                .placeholder("192.168.1.5")
                .hint(say!(ui, "ups-address-hint"))
                .when("way", &["server"]),
            Field::text("name", say!(ui, "ups-name"), name)
                .hint(say!(ui, "ups-name-hint"))
                .when("way", &["server"]),
            Field::text("charge", say!(ui, "ups-charge"), charge.to_string())
                .hint(say!(ui, "ups-charge-hint")),
            Field::text("minutes", say!(ui, "ups-minutes"), minutes)
                .hint(say!(ui, "ups-minutes-hint")),
            Field::toggle(
                "cut",
                say!(ui, "ups-cut"),
                known.is_some_and(|known| known.cut_outlets),
            )
            .hint(say!(ui, "ups-cut-hint"))
            .when("way", &["usb"]),
        ];
        let title = say!(ui, "ups");
        let (texts, job, host) = (self.texts.clone(), title.clone(), self.app.host.clone());
        let build = move |form: &Form| -> Built {
            let source = if form.get("way") == "usb" {
                object([
                    ("kind", "usb".into()),
                    ("driver", form.get("driver").into()),
                ])
            } else {
                object([
                    ("kind", "server".into()),
                    ("address", form.required("address", &texts)?.into()),
                    ("name", form.required("name", &texts)?.into()),
                ])
            };
            let minutes = optional_number(form, "minutes", &texts)?.as_u64();
            let body = object([
                ("source", source),
                ("after_secs", minutes.map(|minutes| minutes * 60).into()),
                (
                    "min_charge_pct",
                    form.number::<u8>("charge", &texts)?.into(),
                ),
                ("cut_outlets", form.is_on("cut").into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["host", "ups"]).body(body);
            let call = Call::Plain(request.on(host.as_deref()));
            run(Operation::new(job.clone(), call).outdates(&[Topic::Ups]))
        };
        Form::new(Icon::Plug, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "ups-note"))
            .preset("way", way)
            .preset("driver", driver)
    }

    pub(super) fn install_update(&self, version: &str) -> Form {
        let ui = self.ui;
        let title = say!(ui, "job-update", version = version);
        let body = object([("version", version.into())]);
        let request = ApiRequest::new(Method::POST, &["host", "update"]).body(body);
        let call = Call::Plain(request.on(self.app.host.as_deref()));
        let operation = Operation::new(title.clone(), call).outdates(&[Topic::Update]);
        let build = move |_: &Form| run(operation.clone());
        let submit = say!(ui, "update-install");
        Form::new(Icon::Download, title, submit, Vec::new(), build)
            .note(Tone::Accent, say!(ui, "update-note"))
    }
}
