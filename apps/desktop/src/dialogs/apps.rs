//! Installing and updating applications.

use serde_json::{Map, Value};
use whiter_client::{ApiRequest, AppSetting, AppSettingKind, Method};

use super::{Maker, run};
use crate::data::Topic;
use crate::form::{Field, Form, Input, choice, object, optional};
use crate::icons::Icon;
use crate::pages::apps::words;
use crate::say;
use crate::ui::Tone;
use crate::work::{Call, Operation};

/// Names of the fields for the settings, which are only known when the program runs.
pub const SLOTS: [&str; 12] = [
    "app-0", "app-1", "app-2", "app-3", "app-4", "app-5", "app-6", "app-7", "app-8", "app-9",
    "app-10", "app-11",
];

impl Maker<'_> {
    /// `None` if the server does not offer it any more.
    pub(super) fn install_app(&self, id: &str) -> Option<Form> {
        let ui = self.ui;
        let offers = self.app.data.apps.all();
        let offer = offers.iter().find(|offer| offer.id == id)?;
        let mut fields = vec![
            Field::text("name", say!(ui, "name"), offer.id.clone()),
            Field::choice("project", say!(ui, "project"), self.projects()),
        ];
        if self.app.data.nodes().len() > 1 {
            let mut nodes = vec![choice("", say!(ui, "node-automatic"))];
            nodes.extend(self.nodes());
            fields.push(Field::choice("node", say!(ui, "node"), nodes));
        }
        fields.extend([
            Field::choice("pool", say!(ui, "storage-pool"), self.pools()),
            Field::text("disk", say!(ui, "disk-gib"), offer.disk_gib.to_string())
                .hint(say!(ui, "app-disk-hint")),
        ]);
        let asked = offer.settings.iter().filter(|one| one.label.is_some());
        let asked: Vec<(&'static str, AppSetting)> =
            SLOTS.into_iter().zip(asked.cloned()).collect();
        fields.extend(
            asked
                .iter()
                .map(|(slot, setting)| self.setting(slot, setting)),
        );

        let title = say!(ui, "app-install-title", name = offer.name);
        let (id, job) = (offer.id.clone(), title.clone());
        let texts = self.texts.clone();
        let must_accept = say!(ui, "app-must-accept");
        let build = move |form: &Form| {
            let mut values = Map::new();
            for (slot, setting) in &asked {
                let value = match setting.kind {
                    AppSettingKind::Agreement if form.is_on(slot) => "true".to_owned(),
                    AppSettingKind::Agreement => {
                        return Err(super::Mistake {
                            field: slot,
                            message: must_accept.clone(),
                        });
                    }
                    // Without one, the application keeps these files itself.
                    AppSettingKind::Share if form.get(slot).is_empty() => continue,
                    _ => form.required(slot, &texts)?,
                };
                values.insert(setting.name.clone(), value.into());
            }
            let body = object([
                ("name", form.required("name", &texts)?.into()),
                ("project_id", form.required("project", &texts)?.into()),
                ("node", optional(form.get("node"))),
                ("pool", form.required("pool", &texts)?.into()),
                ("disk_gib", form.number::<u32>("disk", &texts)?.into()),
                ("values", Value::Object(values)),
            ]);
            let request = ApiRequest::new(Method::POST, &["apps", &id, "install"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[
                Topic::Workloads,
                Topic::Apps,
                Topic::Installed,
                Topic::Quotas,
                Topic::Pools,
                Topic::Secrets,
            ]))
        };
        let form = Form::new(Icon::Store, title, say!(ui, "app-install"), fields, build);
        Some(match &offer.after {
            Some(after) => {
                let note = say!(ui, "app-after", what = words(ui, after));
                form.note(Tone::Accent, note)
            }
            None => form,
        })
    }

    fn setting(&self, slot: &'static str, setting: &AppSetting) -> Field {
        let ui = self.ui;
        let label = setting.label.as_ref().map(|label| words(ui, label));
        let label = label.unwrap_or_default().to_owned();
        let default = setting.default.clone().unwrap_or_default();
        match setting.kind {
            AppSettingKind::Password => {
                Field::secret(slot, label).hint(say!(ui, "app-password-hint"))
            }
            AppSettingKind::Agreement => {
                let field = Field::toggle(slot, label, false);
                field.hint(setting.url.clone().unwrap_or_default())
            }
            AppSettingKind::Choice => {
                let options = setting.options.iter();
                let first = options.clone().position(|one| *one == default);
                let options = options
                    .map(|one| choice(one.clone(), one.clone()))
                    .collect();
                Field::new(slot, label, Input::Choice(options, first.or(Some(0))))
            }
            AppSettingKind::Share => {
                let mut shares = vec![choice("", say!(ui, "app-share-none"))];
                shares.extend(self.app.data.shares.all().iter().map(|known| {
                    let share = &known.share;
                    let label = format!("{} ({}, {})", share.name, share.project_id, share.node);
                    choice(share.name.clone(), label)
                }));
                Field::choice(slot, label, shares).hint(say!(ui, "app-share-hint"))
            }
            AppSettingKind::Timezone => Field::text(slot, label, super::timezone()),
            _ => Field::text(slot, label, default),
        }
    }

    pub(super) fn update_stack(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "app-update-title", name = workload.name);
        let job = title.clone();
        let build = move |form: &Form| {
            let path = ["workloads", &vmid.to_string(), "update"];
            let body = object([("safe", form.is_on("safe").into())]);
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation
                .outdates(&[Topic::AppUpdates])
                .summed_up(describe_update))
        };
        let safe = Field::toggle("safe", say!(ui, "app-update-safe"), true);
        let fields = vec![safe.hint(say!(ui, "app-update-safe-hint"))];
        let form = Form::new(
            Icon::RefreshCw,
            title,
            say!(ui, "app-update"),
            fields,
            build,
        );
        Some(form.note(Tone::Accent, say!(ui, "app-update-note")))
    }
}

/// A snapshot that could not be deleted needs room until someone does it.
fn describe_update(text: &crate::i18n::Translator, answer: &Value) -> String {
    if answer.get("kept_snapshot").is_some_and(Value::is_string) {
        text.get(crate::key!("app-snapshot-kept"))
    } else {
        text.get(crate::key!("job-done"))
    }
}
