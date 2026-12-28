//! Tags and notes, and what can be done with several workloads at once.

use std::collections::BTreeSet;

use iced::widget::text_editor::Content;
use serde_json::Value;
use whiter_client::{ApiRequest, Guarded, Method};
use whiter_core::{Labels, Workload};

use super::{Built, Maker, run};
use crate::data::Topic;
use crate::form::{Field, Form, Input, Messages, Mistake, choice, object};
use crate::icons::Icon;
use crate::say;
use crate::ui::Tone;
use crate::work::{Call, Operation};

/// Tags may contain spaces, so only commas and lines separate them.
fn read_tags(text: &str) -> BTreeSet<String> {
    let tags = text.split([',', '\n']).map(str::trim);
    let tags = tags.filter(|tag| !tag.is_empty());
    tags.map(str::to_owned).collect()
}

/// What was typed into the field for tags. The server has the same rules.
pub(super) fn tags(form: &Form, texts: &Messages) -> Result<BTreeSet<String>, Mistake> {
    let labels = Labels {
        tags: read_tags(&form.get("tags")),
        notes: String::new(),
    };
    match labels.validate() {
        Ok(()) => Ok(labels.tags),
        Err(_) => Err(Mistake {
            field: "tags",
            message: texts.tags.clone(),
        }),
    }
}

pub(super) fn as_json(labels: &Labels) -> Value {
    let tags: Vec<&str> = labels.tags.iter().map(String::as_str).collect();
    object([
        ("tags", tags.into()),
        ("notes", labels.notes.as_str().into()),
    ])
}

fn about(vmid: u32, method: Method, verb: &str) -> ApiRequest {
    ApiRequest::new(method, &["workloads", &vmid.to_string(), verb])
}

fn put(vmid: u32, labels: &Labels) -> Call {
    Call::Plain(about(vmid, Method::PUT, "labels").body(as_json(labels)))
}

impl<'a> Maker<'a> {
    pub(super) fn tag_field(&self, label: String, value: String) -> Field {
        let ui = self.ui;
        let known = self.app.data.tags();
        let field = Field::text("tags", label, value);
        if known.is_empty() {
            return field.hint(say!(ui, "tags-hint"));
        }
        let known: Vec<String> = known.into_iter().take(12).collect();
        field.hint(say!(ui, "tags-known", tags = known.join(", ")))
    }

    pub(super) fn labels(&self, vmid: u32) -> Option<Form> {
        let ui = self.ui;
        let workload = self.workload(vmid)?;
        let title = say!(ui, "job-labels", name = workload.name);
        let labels = &workload.labels;
        let known: Vec<&str> = labels.tags.iter().map(String::as_str).collect();
        let notes = Input::Area(Content::with_text(&labels.notes));
        let fields = vec![
            self.tag_field(say!(ui, "tags"), known.join(", ")),
            Field::new("notes", say!(ui, "notes"), notes).hint(say!(ui, "notes-hint")),
        ];
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let labels = Labels {
                tags: tags(form, &texts)?,
                notes: form.get("notes").trim_end().to_owned(),
            };
            run(Operation::new(job.clone(), put(vmid, &labels)))
        };
        Some(Form::new(Icon::Tag, title, say!(ui, "save"), fields, build))
    }

    /// Those that still exist. `None` if there are none.
    fn chosen(&self, vmids: &[u32]) -> Option<Vec<&'a Workload>> {
        let all = vmids.iter().filter_map(|vmid| self.workload(*vmid));
        let all: Vec<_> = all.collect();
        (!all.is_empty()).then_some(all)
    }

    pub(super) fn stop_many(&self, vmids: &[u32]) -> Option<Form> {
        let ui = self.ui;
        let chosen = self.chosen(vmids)?;
        let title = say!(ui, "many-stop");
        let names: Vec<&str> = chosen.iter().map(|one| one.name.as_str()).collect();
        let note = say!(ui, "many-stop-note", names = names.join(", "));
        let steps = chosen.iter().map(|one| {
            let stop = Call::Guarded(Guarded::stop(one, false));
            (one.name.clone(), stop)
        });
        let operation = Operation::each(title.clone(), steps.collect(), true);
        Some(self.confirm(Icon::Power, title, note, say!(ui, "stop"), operation))
    }

    pub(super) fn snapshot_many(&self, vmids: &[u32]) -> Option<Form> {
        let ui = self.ui;
        let title = say!(ui, "many-snapshot");
        let fields = vec![
            Field::text("about", say!(ui, "description"), "").placeholder(&say!(ui, "optional")),
        ];
        let names = names(&self.chosen(vmids)?);
        let job = title.clone();
        let build = move |form: &Form| -> Built {
            let steps = names.iter().map(|(vmid, name)| {
                let body = object([
                    ("name", Value::Null),
                    ("description", form.get("about").into()),
                ]);
                let request = about(*vmid, Method::POST, "snapshots").body(body);
                (name.clone(), Call::Plain(request))
            });
            let operation = Operation::each(job.clone(), steps.collect(), false);
            run(operation.outdates(&[Topic::Pools]))
        };
        let form = Form::new(Icon::Camera, title, say!(ui, "snapshot"), fields, build);
        let note = say!(ui, "snapshot-note");
        Some(form.note(
            Tone::Accent,
            format!("{note} {}", say!(ui, "many-one-by-one")),
        ))
    }

    pub(super) fn back_up_many(&self, vmids: &[u32]) -> Option<Form> {
        let ui = self.ui;
        let title = say!(ui, "many-back-up");
        let fields = vec![Field::choice(
            "repository",
            say!(ui, "repository"),
            self.repositories(),
        )];
        let names = names(&self.chosen(vmids)?);
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let repository = form.required("repository", &texts)?;
            let steps = names.iter().map(|(vmid, name)| {
                let body = object([("repository", repository.as_str().into())]);
                let request = about(*vmid, Method::POST, "backup").body(body);
                (name.clone(), Call::Plain(request))
            });
            let operation = Operation::each(job.clone(), steps.collect(), false);
            run(operation.outdates(&[Topic::Repositories]))
        };
        let form = Form::new(Icon::Archive, title, say!(ui, "back-up"), fields, build);
        let note = say!(ui, "back-up-note");
        Some(form.note(
            Tone::Accent,
            format!("{note}. {}", say!(ui, "many-one-by-one")),
        ))
    }

    /// Adds and removes tags. Those that only some of them have stay where they are.
    pub(super) fn label_many(&self, vmids: &[u32]) -> Option<Form> {
        let ui = self.ui;
        let title = say!(ui, "many-label");
        let chosen = self.chosen(vmids)?;
        let present: BTreeSet<&String> = chosen.iter().flat_map(|one| &one.labels.tags).collect();
        let present: Vec<_> = present
            .into_iter()
            .map(|tag| choice(tag.as_str(), tag.as_str()))
            .collect();
        let mut fields = vec![self.tag_field(say!(ui, "tags-add"), String::new())];
        if !present.is_empty() {
            let present = Input::Many(present, BTreeSet::new());
            fields.push(Field::new("gone", say!(ui, "tags-remove"), present));
        }
        let known = chosen.iter().map(|one| {
            let name = one.name.clone();
            (one.vmid, name, one.labels.clone())
        });
        let known: Vec<(u32, String, Labels)> = known.collect();
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let added = tags(form, &texts)?;
            let gone: BTreeSet<String> = form.many("gone").into_iter().collect();
            let steps = known.iter().map(|(vmid, name, labels)| {
                let mut labels = labels.clone();
                labels.tags.retain(|tag| !gone.contains(tag));
                labels.tags.extend(added.iter().cloned());
                (name.clone(), put(*vmid, &labels))
            });
            run(Operation::each(job.clone(), steps.collect(), false))
        };
        Some(Form::new(Icon::Tag, title, say!(ui, "save"), fields, build))
    }
}

fn names(chosen: &[&Workload]) -> Vec<(u32, String)> {
    let names = chosen.iter().map(|one| (one.vmid, one.name.clone()));
    names.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_commas_and_lines_separate_tags() {
        let tags = read_tags(" ev, home lab,\nev ,, iş");
        let tags: Vec<&str> = tags.iter().map(String::as_str).collect();
        assert_eq!(tags, ["ev", "home lab", "iş"]);
    }
}
