//! Dialogs about who may sign in, and how.

use std::collections::BTreeSet;

use serde_json::Value;
use whiter_client::{ApiRequest, Method, SsoSettings};
use whiter_core::{UserPublicView, UserRole};

use super::{Built, Maker, run};
use crate::data::Topic;
use crate::form::{Field, Form, Input, choice, object};
use crate::icons::Icon;
use crate::say;
use crate::ui::Tone;
use crate::work::{Call, Operation};

const EVERY: &str = "*";
/// Those who do not see everything anyway.
const LIMITED: &[&str] = &["operator", "read_only"];

fn role_id(role: UserRole) -> &'static str {
    match role {
        UserRole::Admin => "admin",
        UserRole::Operator => "operator",
        UserRole::ReadOnly => "read_only",
    }
}

fn is_everywhere(projects: &[String]) -> bool {
    projects.iter().any(|project| project == EVERY)
}

fn projects_of(form: &Form) -> Vec<String> {
    if form.get("role") == "admin" || form.is_on("every") {
        vec![EVERY.to_owned()]
    } else {
        form.many("projects")
    }
}

/// Changes what somebody may do. Everything has to be sent.
pub fn put_user(user: &UserPublicView, disabled: bool, title: String) -> Operation {
    let role = role_id(user.role);
    change_user(user, role, user.allowed_projects.clone(), disabled, title)
}

fn change_user(
    user: &UserPublicView,
    role: &str,
    projects: Vec<String>,
    disabled: bool,
    title: String,
) -> Operation {
    let body = object([
        ("role", role.into()),
        ("allowed_projects", projects.into()),
        ("disabled", disabled.into()),
    ]);
    let request = ApiRequest::new(Method::PUT, &["auth", "users", &user.username]).body(body);
    Operation::new(title, Call::Plain(request)).outdates(&[Topic::Users])
}

impl Maker<'_> {
    fn user_named(&self, name: &str) -> Option<&UserPublicView> {
        let mut users = self.app.data.users.all().iter();
        users.find(|user| user.username == name)
    }

    /// What somebody may do, and where.
    fn rights_fields(&self, roles: &[&str], role: &str, projects: &[String]) -> Vec<Field> {
        let ui = self.ui;
        let names = [
            choice("operator", say!(ui, "role-operator")),
            choice("read_only", say!(ui, "role-read-only")),
            choice("admin", say!(ui, "role-admin")),
        ];
        let names: Vec<_> = names
            .into_iter()
            .filter(|name| roles.contains(&name.value.as_str()))
            .collect();
        let known = names.iter().position(|name| name.value == role);
        let all = self.projects();
        let marked = all.iter().enumerate();
        let marked = marked.filter(|(_, project)| projects.contains(&project.value));
        let marked: BTreeSet<usize> = marked.map(|(at, _)| at).collect();
        let role = Input::Pills(names, known.unwrap_or(0));
        vec![
            Field::new("role", say!(ui, "role"), role),
            Field::toggle("every", say!(ui, "all-projects"), is_everywhere(projects))
                .when("role", LIMITED),
            Field::new(
                "projects",
                say!(ui, "token-projects"),
                Input::Many(all, marked),
            )
            .when("role", LIMITED)
            .when("every", &["false"]),
        ]
    }

    pub(super) fn user(&self) -> Form {
        let ui = self.ui;
        let name = Field::text("name", say!(ui, "username"), "");
        let has_sso = self.app.data.sso.value.as_ref();
        let has_sso = has_sso.is_some_and(|sso| sso.settings.is_some());
        let name = if has_sso {
            name.hint(say!(ui, "user-name-sso"))
        } else {
            name
        };
        let password = Field::secret("password", say!(ui, "password"));
        let mut fields = vec![name, password.hint(say!(ui, "user-password-hint"))];
        fields.extend(self.rights_fields(&["operator", "read_only", "admin"], "operator", &[]));
        let title = say!(ui, "user-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let title = format!("{job}: {name}");
            let body = object([
                ("username", name.into()),
                ("password", form.required("password", &texts)?.into()),
                ("role", form.get("role").into()),
                ("allowed_projects", projects_of(form).into()),
                ("must_change_password", true.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["auth", "users"]).body(body);
            run(Operation::new(title, Call::Plain(request)).outdates(&[Topic::Users]))
        };
        Form::new(Icon::Users, title, say!(ui, "create"), fields, build)
    }

    pub(super) fn edit_user(&self, name: &str) -> Option<Form> {
        let ui = self.ui;
        let user = self.user_named(name)?.clone();
        let roles = ["operator", "read_only", "admin"];
        let fields = self.rights_fields(&roles, role_id(user.role), &user.allowed_projects);
        let title = format!("{}: {name}", say!(ui, "user-access"));
        let job = title.clone();
        let build = move |form: &Form| -> Built {
            let (role, projects) = (form.get("role"), projects_of(form));
            let job = job.clone();
            run(change_user(&user, &role, projects, user.disabled, job))
        };
        let form = Form::new(Icon::Users, title, say!(ui, "save"), fields, build);
        Some(form.note(Tone::Accent, say!(ui, "user-change-note")))
    }

    pub(super) fn reset_user(&self, name: &str) -> Option<Form> {
        let ui = self.ui;
        let user = self.user_named(name)?;
        let password = Field::secret("password", say!(ui, "password"));
        let mut fields = vec![password.hint(say!(ui, "user-password-hint"))];
        if user.mfa_enabled {
            let forget = Field::toggle("forget", say!(ui, "user-forget-factor"), false);
            fields.push(forget.hint(say!(ui, "user-forget-factor-hint")));
        }
        let title = format!("{}: {name}", say!(ui, "user-reset"));
        let (texts, job, name) = (self.texts.clone(), title.clone(), name.to_owned());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("password", form.required("password", &texts)?.into()),
                ("forget_second_factor", form.is_on("forget").into()),
            ]);
            let path = ["auth", "users", &name, "reset"];
            let request = ApiRequest::new(Method::POST, &path).body(body);
            run(Operation::new(job.clone(), Call::Plain(request)).outdates(&[Topic::Users]))
        };
        let submit = say!(ui, "user-reset");
        let form = Form::new(Icon::KeyRound, title, submit, fields, build);
        Some(form.note(Tone::Warn, say!(ui, "user-reset-note")))
    }

    pub(super) fn disable_user(&self, name: &str) -> Option<Form> {
        let ui = self.ui;
        let title = format!("{}: {name}", say!(ui, "user-disable"));
        let operation = put_user(self.user_named(name)?, true, title.clone());
        let note = say!(ui, "user-disable-note");
        Some(self.confirm(Icon::Ban, title, note, say!(ui, "disable"), operation))
    }

    pub(super) fn sso(&self) -> Form {
        let ui = self.ui;
        let known = self.app.data.sso.value.as_ref();
        let known = known.and_then(|sso| sso.settings.as_ref());
        let endpoint = self.app.session.as_ref().map(|one| one.client.endpoint());
        let address = known.map_or(endpoint.unwrap_or_default(), |known| &known.address);
        let of = |read: fn(&SsoSettings) -> String, usual: &str| {
            known.map_or_else(|| usual.to_owned(), read)
        };
        let secret = Field::secret("secret", say!(ui, "sso-secret"));
        let secret = match known {
            Some(_) => secret.hint(say!(ui, "secret-keep-hint")),
            None => secret,
        };
        let new_users = known.and_then(|known| known.new_users.as_ref());
        let role = new_users.map_or("read_only", |new| role_id(new.role));
        let projects = new_users.map_or(&[][..], |new| &new.allowed_projects);
        let mut fields = vec![
            Field::text(
                "name",
                say!(ui, "name"),
                of(|sso| sso.name.clone(), "Google"),
            )
            .hint(say!(ui, "sso-name-hint")),
            Field::text(
                "issuer",
                say!(ui, "sso-issuer"),
                of(|sso| sso.issuer.clone(), "https://accounts.google.com"),
            )
            .hint(say!(ui, "sso-issuer-hint")),
            Field::text(
                "client",
                say!(ui, "sso-client"),
                of(|sso| sso.client_id.clone(), ""),
            ),
            secret,
            Field::text("address", say!(ui, "sso-address"), address)
                .hint(say!(ui, "sso-address-hint")),
            Field::text(
                "domains",
                say!(ui, "sso-domains"),
                of(|sso| sso.domains.join(", "), ""),
            )
            .placeholder("example.com")
            .hint(say!(ui, "sso-domains-hint")),
            Field::toggle(
                "trust",
                say!(ui, "sso-trust"),
                known.is_some_and(|sso| sso.trust_emails),
            )
            .hint(say!(ui, "sso-trust-hint")),
            Field::toggle("create", say!(ui, "sso-create"), new_users.is_some())
                .hint(say!(ui, "sso-create-hint"))
                .unless("domains", &[""]),
        ];
        let access = self.rights_fields(LIMITED, role, projects);
        fields.extend(
            access
                .into_iter()
                .map(|field| field.when("create", &["true"])),
        );

        let title = say!(ui, "sso");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let new_users = if form.is_on("create") {
                object([
                    ("role", form.get("role").into()),
                    ("allowed_projects", projects_of(form).into()),
                ])
            } else {
                Value::Null
            };
            let mut body = object([
                ("name", form.required("name", &texts)?.into()),
                ("issuer", form.required("issuer", &texts)?.into()),
                ("client_id", form.required("client", &texts)?.into()),
                ("address", form.required("address", &texts)?.into()),
                ("domains", form.many("domains").into()),
                ("trust_emails", form.is_on("trust").into()),
                ("new_users", new_users),
            ]);
            // Without it, the present one stays.
            let secret = form.get("secret");
            if let (Some(body), false) = (body.as_object_mut(), secret.is_empty()) {
                body.insert("client_secret".to_owned(), secret.into());
            }
            let request = ApiRequest::new(Method::PUT, &["auth", "sso", "settings"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Sso, Topic::SsoOffer]))
        };
        let address = format!("{}/api/v1/auth/sso/callback", address.trim_end_matches('/'));
        Form::new(Icon::Globe, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "sso-note", address = address))
    }
}
