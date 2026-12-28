//! Dialogs that ask for something. They only describe their fields, so that all of them look and
//! behave alike.

use std::collections::BTreeSet;

use iced::widget::{Column, checkbox, column, container, pick_list, row, space, text_editor};
use iced::{Alignment, Border, Length, Padding};
use serde_json::Value;
use zeroize::Zeroize;

use crate::app::Message;
use crate::icons::Icon;
use crate::say;
use crate::theme::{self, faded};
use crate::ui::{CONTROL_RADIUS, Kind, LINE, Tone, Ui, View};

/// One of several values, with its name for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

pub fn choice(value: impl Into<String>, label: impl Into<String>) -> Choice {
    Choice {
        value: value.into(),
        label: label.into(),
    }
}

pub enum Input {
    Text(String),
    Secret(String),
    Area(text_editor::Content),
    /// From a list.
    Choice(Vec<Choice>, Option<usize>),
    /// The same with everything visible.
    Pills(Vec<Choice>, usize),
    Many(Vec<Choice>, BTreeSet<usize>),
    Toggle(bool),
    /// Amount and unit.
    Memory(String, bool),
    /// Path of a file of this computer. One that is written has a suggested name.
    File(String, Option<String>),
}

/// A field is only there while another one has one of these values, or none of them.
pub struct Condition {
    field: &'static str,
    values: &'static [&'static str],
    is_one: bool,
}

pub struct Field {
    pub name: &'static str,
    label: String,
    hint: Option<String>,
    placeholder: String,
    input: Input,
    conditions: Vec<Condition>,
    step: usize,
}

impl Field {
    pub fn new(name: &'static str, label: String, input: Input) -> Self {
        Self {
            name,
            label,
            hint: None,
            placeholder: String::new(),
            input,
            conditions: Vec::new(),
            step: 0,
        }
    }

    pub fn text(name: &'static str, label: String, value: impl Into<String>) -> Self {
        Self::new(name, label, Input::Text(value.into()))
    }

    pub fn secret(name: &'static str, label: String) -> Self {
        Self::new(name, label, Input::Secret(String::new()))
    }

    pub fn toggle(name: &'static str, label: String, is_on: bool) -> Self {
        Self::new(name, label, Input::Toggle(is_on))
    }

    /// The first one is selected.
    pub fn choice(name: &'static str, label: String, choices: Vec<Choice>) -> Self {
        let first = (!choices.is_empty()).then_some(0);
        Self::new(name, label, Input::Choice(choices, first))
    }

    pub fn pills(name: &'static str, label: String, choices: Vec<Choice>) -> Self {
        Self::new(name, label, Input::Pills(choices, 0))
    }

    #[must_use]
    pub fn hint(mut self, hint: String) -> Self {
        self.hint = Some(hint);
        self
    }

    #[must_use]
    pub fn placeholder(mut self, placeholder: &str) -> Self {
        placeholder.clone_into(&mut self.placeholder);
        self
    }

    #[must_use]
    pub fn when(mut self, field: &'static str, values: &'static [&'static str]) -> Self {
        self.conditions.push(Condition {
            field,
            values,
            is_one: true,
        });
        self
    }

    #[must_use]
    pub fn unless(mut self, field: &'static str, values: &'static [&'static str]) -> Self {
        self.conditions.push(Condition {
            field,
            values,
            is_one: false,
        });
        self
    }

    /// For dialogs with several pages.
    #[must_use]
    pub fn on_step(mut self, step: usize) -> Self {
        self.step = step;
        self
    }
}

#[derive(Debug, Clone)]
pub enum Edit {
    Text(usize, String),
    Area(usize, text_editor::Action),
    Select(usize, usize),
    Mark(usize, usize, bool),
    Toggle(usize, bool),
    Unit(usize, bool),
    Browse(usize),
    Step(usize),
    Submit,
}

/// Why something cannot be sent yet, with the field where it is.
pub struct Mistake {
    pub field: &'static str,
    pub message: String,
}

type Build = Box<dyn Fn(&Form) -> Result<Message, Mistake>>;

pub struct Form {
    pub icon: Icon,
    pub title: String,
    pub note: Option<(Tone, String)>,
    pub submit: String,
    pub is_dangerous: bool,
    /// Names of the pages, if there are several.
    pub steps: Vec<String>,
    step: usize,
    fields: Vec<Field>,
    mistake: Option<Mistake>,
    build: Build,
}

impl Drop for Form {
    fn drop(&mut self) {
        for field in &mut self.fields {
            if let Input::Secret(value) = &mut field.input {
                value.zeroize();
            }
        }
    }
}

impl Form {
    pub fn new(
        icon: Icon,
        title: String,
        submit: String,
        fields: Vec<Field>,
        build: impl Fn(&Self) -> Result<Message, Mistake> + 'static,
    ) -> Self {
        Self {
            icon,
            title,
            note: None,
            submit,
            is_dangerous: false,
            steps: Vec::new(),
            step: 0,
            fields,
            mistake: None,
            build: Box::new(build),
        }
    }

    #[must_use]
    pub fn note(mut self, tone: Tone, note: String) -> Self {
        self.note = Some((tone, note));
        self
    }

    /// The button is red, and says what will happen.
    #[must_use]
    pub fn dangerous(mut self) -> Self {
        self.is_dangerous = true;
        self
    }

    #[must_use]
    pub fn with_steps(mut self, steps: Vec<String>) -> Self {
        self.steps = steps;
        self
    }

    /// A value from the beginning on.
    #[must_use]
    pub fn preset(mut self, name: &str, value: &str) -> Self {
        for field in self.fields.iter_mut().filter(|field| field.name == name) {
            let at = |choices: &[Choice]| choices.iter().position(|one| one.value == value);
            match &mut field.input {
                Input::Text(text) | Input::Secret(text) | Input::File(text, _) => {
                    value.clone_into(text)
                }
                Input::Choice(choices, selected) => *selected = at(choices).or(*selected),
                Input::Pills(choices, selected) => *selected = at(choices).unwrap_or(*selected),
                Input::Toggle(is_on) => *is_on = value == "true",
                Input::Area(content) => *content = text_editor::Content::with_text(value),
                Input::Many(choices, marked) => {
                    marked.extend(
                        value
                            .split(',')
                            .filter_map(|value| choices.iter().position(|one| one.value == value)),
                    );
                }
                Input::Memory(..) => {}
            }
        }
        self
    }

    /// Returns what has to be done once everything is complete.
    pub fn edit(&mut self, edit: Edit) -> Option<Message> {
        self.mistake = None;
        match edit {
            Edit::Text(at, new) => match self.fields.get_mut(at).map(|field| &mut field.input) {
                Some(Input::Text(value) | Input::Secret(value) | Input::File(value, _)) => {
                    value.zeroize();
                    *value = new;
                }
                Some(Input::Memory(value, _)) => {
                    *value = new.chars().filter(char::is_ascii_digit).take(8).collect();
                }
                _ => {}
            },
            Edit::Area(at, action) => {
                if let Some(Input::Area(content)) =
                    self.fields.get_mut(at).map(|field| &mut field.input)
                {
                    content.perform(action);
                }
            }
            Edit::Select(at, new) => match self.fields.get_mut(at).map(|field| &mut field.input) {
                Some(Input::Choice(_, selected)) => *selected = Some(new),
                Some(Input::Pills(_, selected)) => *selected = new,
                _ => {}
            },
            Edit::Mark(at, one, is_marked) => {
                if let Some(Input::Many(_, marked)) =
                    self.fields.get_mut(at).map(|field| &mut field.input)
                {
                    if is_marked {
                        marked.insert(one);
                    } else {
                        marked.remove(&one);
                    }
                }
            }
            Edit::Toggle(at, new) => {
                if let Some(Input::Toggle(is_on)) =
                    self.fields.get_mut(at).map(|field| &mut field.input)
                {
                    *is_on = new;
                }
            }
            Edit::Unit(at, new) => {
                if let Some(Input::Memory(value, is_gib)) =
                    self.fields.get_mut(at).map(|field| &mut field.input)
                    && *is_gib != new
                {
                    // The amount stays the same, if it can be written in the other unit.
                    let amount: u64 = value.parse().unwrap_or(0);
                    *value = if new {
                        amount.div_ceil(1024)
                    } else {
                        amount * 1024
                    }
                    .to_string();
                    *is_gib = new;
                }
            }
            Edit::Browse(at) => {
                if let Some(Input::File(_, suggestion)) =
                    self.fields.get(at).map(|field| &field.input)
                {
                    return Some(Message::Browse(at, suggestion.clone()));
                }
            }
            Edit::Step(step) => self.step = step.min(self.steps.len().saturating_sub(1)),
            Edit::Submit => match (self.build)(self) {
                Ok(message) => return Some(message),
                Err(mistake) => {
                    let field = self.fields.iter().find(|field| field.name == mistake.field);
                    self.step = field.map_or(self.step, |field| field.step);
                    self.mistake = Some(mistake);
                }
            },
        }
        None
    }

    fn find(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|field| field.name == name)
    }

    fn is_shown(&self, field: &Field) -> bool {
        field.conditions.iter().all(|condition| {
            let value = self.get(condition.field);
            condition.values.contains(&value.as_str()) == condition.is_one
        })
    }

    /// Value of a field, which is empty if it is not shown.
    pub fn get(&self, name: &str) -> String {
        let Some(field) = self.find(name).filter(|field| self.is_shown(field)) else {
            return String::new();
        };
        match &field.input {
            Input::Text(value) | Input::File(value, _) => value.trim().to_owned(),
            Input::Secret(value) => value.clone(),
            Input::Area(content) => content.text(),
            Input::Choice(choices, selected) => selected
                .and_then(|at| choices.get(at))
                .map(|choice| choice.value.clone())
                .unwrap_or_default(),
            Input::Pills(choices, selected) => choices
                .get(*selected)
                .map(|choice| choice.value.clone())
                .unwrap_or_default(),
            Input::Many(choices, marked) => {
                let marked = marked.iter().filter_map(|at| choices.get(*at));
                let marked: Vec<&str> = marked.map(|choice| choice.value.as_str()).collect();
                marked.join(",")
            }
            Input::Toggle(is_on) => is_on.to_string(),
            Input::Memory(value, is_gib) => {
                format!("{value} {}", if *is_gib { "GB" } else { "MB" })
            }
        }
    }

    pub fn is_on(&self, name: &str) -> bool {
        self.get(name) == "true"
    }

    /// Every marked value.
    pub fn many(&self, name: &str) -> Vec<String> {
        let all = self.get(name);
        let parts = all
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty());
        parts.map(str::to_owned).collect()
    }

    pub fn required(&self, name: &'static str, ui: &Messages) -> Result<String, Mistake> {
        let value = self.get(name);
        if value.is_empty() {
            return Err(Mistake {
                field: name,
                message: ui.required.clone(),
            });
        }
        Ok(value)
    }

    pub fn number<T: std::str::FromStr>(
        &self,
        name: &'static str,
        ui: &Messages,
    ) -> Result<T, Mistake> {
        let value = self.required(name, ui)?;
        value.replace(',', ".").parse().map_err(|_| Mistake {
            field: name,
            message: ui.number.clone(),
        })
    }

    /// As the server wants it, with the unit that was chosen.
    pub fn memory(&self, name: &'static str, ui: &Messages) -> Result<Value, Mistake> {
        let text = self.get(name);
        let (amount, unit) = text.split_once(' ').unwrap_or_default();
        let amount: u64 = amount.parse().unwrap_or(0);
        if amount == 0 {
            return Err(Mistake {
                field: name,
                message: ui.number.clone(),
            });
        }
        Ok(object([
            ("value", Value::from(amount)),
            ("unit", Value::from(unit)),
        ]))
    }

    pub fn view<'a>(&'a self, ui: Ui<'a>) -> View<'a> {
        let has_steps = self.steps.len() > 1;
        let is_last = !has_steps || self.step + 1 == self.steps.len();
        let mut body = column![].spacing(14).width(Length::Fill);
        if let Some((tone, note)) = &self.note {
            let icon = match tone {
                Tone::Err | Tone::Warn => Icon::TriangleAlert,
                _ => Icon::Info,
            };
            body = body.push(ui.notice(icon, *tone, note.clone()));
        }
        for (at, field) in self.fields.iter().enumerate() {
            if (!has_steps || field.step == self.step) && self.is_shown(field) {
                body = body.push(self.view_field(ui, at, field));
            }
        }
        let head = row![
            ui.icon(self.icon, 18.0, ui.tokens.muted),
            ui.title(self.title.as_str()),
            space::horizontal(),
            ui.icon_button(Icon::X, say!(ui, "close"), Some(Message::CloseDialog)),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let mut content = Column::new().push(container(head).padding(Padding::from([14, 20])));
        content = content.push(ui.line());
        if has_steps {
            content = content.push(self.view_steps(ui));
            content = content.push(ui.line());
        }
        let body = ui.scroll(container(body).padding(20));
        content = content
            .push(container(body).max_height(560))
            .push(ui.line());

        let mut foot = row![space::horizontal()].spacing(8);
        foot = foot.push(ui.button(
            None,
            say!(ui, "cancel"),
            Kind::Ghost,
            Some(Message::CloseDialog),
        ));
        if has_steps && self.step > 0 {
            let back = Message::Form(Edit::Step(self.step - 1));
            foot = foot.push(ui.button(None, say!(ui, "back"), Kind::Secondary, Some(back)));
        }
        let (label, kind, message) = if is_last {
            let kind = if self.is_dangerous {
                Kind::Danger
            } else {
                Kind::Primary
            };
            (self.submit.clone(), kind, Edit::Submit)
        } else {
            (say!(ui, "next"), Kind::Primary, Edit::Step(self.step + 1))
        };
        foot = foot.push(ui.button(None, label, kind, Some(Message::Form(message))));
        content
            .push(container(foot).padding(Padding::from([12, 20])))
            .into()
    }

    fn view_steps<'a>(&'a self, ui: Ui<'a>) -> View<'a> {
        let steps = self.steps.iter().enumerate().map(|(at, name)| {
            let (color, line) = if at == self.step {
                (ui.tokens.text, ui.tokens.accent)
            } else {
                (ui.tokens.muted, ui.tokens.border)
            };
            let name = row![
                ui.name((at + 1).to_string()).color(color),
                ui.name(name.as_str()).color(color),
            ]
            .spacing(7);
            let mark = container(space::horizontal())
                .height(2)
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(line.into()),
                    ..container::Style::default()
                });
            iced::widget::mouse_area(column![name, mark].spacing(7).width(Length::Fill))
                .on_press(Message::Form(Edit::Step(at)))
                .interaction(iced::mouse::Interaction::Pointer)
                .into()
        });
        container(row(steps).spacing(12))
            .padding(Padding::from([12, 20]))
            .into()
    }

    fn view_field<'a>(&'a self, ui: Ui<'a>, at: usize, field: &'a Field) -> View<'a> {
        let input: View<'a> = match &field.input {
            Input::Toggle(is_on) => {
                let on_toggle = move |new| Message::Form(Edit::Toggle(at, new));
                ui.toggle(field.label.clone(), *is_on, Some(on_toggle))
            }
            Input::Text(value) => ui
                .input(&field.placeholder, value, move |new| {
                    Message::Form(Edit::Text(at, new))
                })
                .on_submit(Message::Form(Edit::Submit))
                .into(),
            Input::Secret(value) => ui
                .input(&field.placeholder, value, move |new| {
                    Message::Form(Edit::Text(at, new))
                })
                .on_submit(Message::Form(Edit::Submit))
                .secure(true)
                .into(),
            Input::File(value, _) => {
                let browse = Message::Form(Edit::Browse(at));
                let path = ui.input(&field.placeholder, value, move |new| {
                    Message::Form(Edit::Text(at, new))
                });
                let browse = ui.secondary(Icon::FolderKanban, say!(ui, "browse"), browse);
                row![path, browse]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .into()
            }
            Input::Area(content) => view_area(ui, at, content, &field.placeholder),
            Input::Choice(choices, selected) => {
                let selected = selected.and_then(|at| choices.get(at)).cloned();
                pick(ui, choices, selected, move |new| {
                    Message::Form(Edit::Select(at, new))
                })
            }
            Input::Pills(choices, selected) => {
                let pills = choices.iter().enumerate().map(|(one, choice)| {
                    let message = Message::Form(Edit::Select(at, one));
                    (choice.label.clone(), one == *selected, message)
                });
                ui.pills(pills.collect())
            }
            Input::Many(choices, _) if choices.is_empty() => {
                ui.small(say!(ui, "nothing-to-choose")).into()
            }
            Input::Many(choices, marked) => {
                let boxes = choices.iter().enumerate().map(|(one, choice)| {
                    let on_toggle = move |new| Message::Form(Edit::Mark(at, one, new));
                    tick(ui, choice.label.clone(), marked.contains(&one), on_toggle)
                });
                iced::widget::column(boxes).spacing(8).into()
            }
            Input::Memory(value, is_gib) => {
                let units = [("GB", true), ("MB", false)].map(|(label, unit)| {
                    let message = Message::Form(Edit::Unit(at, unit));
                    (label.to_owned(), unit == *is_gib, message)
                });
                row![
                    ui.input("", value, move |new| Message::Form(Edit::Text(at, new)))
                        .font(theme::MONO),
                    ui.pills(units.into()),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .into()
            }
        };
        let mut content = column![].spacing(6).width(Length::Fill);
        if !matches!(field.input, Input::Toggle(_)) {
            content = content.push(ui.name(field.label.as_str()));
        }
        content = content.push(input);
        let mistake = self
            .mistake
            .as_ref()
            .filter(|mistake| mistake.field == field.name);
        if let Some(mistake) = mistake {
            content = content.push(ui.small(mistake.message.as_str()).color(ui.tokens.err));
        } else if let Some(hint) = &field.hint {
            content = content.push(ui.small(hint.as_str()));
        }
        content.into()
    }
}

fn view_area<'a>(
    ui: Ui<'a>,
    at: usize,
    content: &'a text_editor::Content,
    placeholder: &'a str,
) -> View<'a> {
    let tokens = ui.tokens;
    text_editor(content)
        .placeholder(placeholder)
        .on_action(move |action| Message::Form(Edit::Area(at, action)))
        .font(theme::MONO)
        .size(13)
        .height(180)
        .padding(10)
        .style(move |_, status| text_editor::Style {
            background: tokens.surface.into(),
            border: Border::default()
                .rounded(CONTROL_RADIUS)
                .width(1)
                .color(match status {
                    text_editor::Status::Focused { .. } => tokens.accent,
                    text_editor::Status::Hovered => tokens.muted,
                    _ => tokens.platinum,
                }),
            placeholder: tokens.muted,
            value: tokens.text,
            selection: faded(tokens.accent, 0.3),
        })
        .into()
}

/// A list that opens. Tells which entry was chosen.
pub fn pick<'a>(
    ui: Ui<'a>,
    choices: &[Choice],
    selected: Option<Choice>,
    on_select: impl Fn(usize) -> Message + 'a,
) -> View<'a> {
    let tokens = ui.tokens;
    let known = choices.to_vec();
    let list = pick_list(choices.to_vec(), selected, move |choice: Choice| {
        on_select(known.iter().position(|one| *one == choice).unwrap_or(0))
    });
    list.placeholder(say!(ui, "choose"))
        .text_size(14)
        .text_line_height(LINE)
        .padding(Padding::from([9, 12]))
        .width(Length::Fill)
        .style(move |_, status| pick_list::Style {
            text_color: tokens.text,
            placeholder_color: tokens.muted,
            handle_color: tokens.muted,
            background: tokens.surface.into(),
            border: Border::default()
                .rounded(CONTROL_RADIUS)
                .width(1)
                .color(match status {
                    pick_list::Status::Active => tokens.platinum,
                    _ => tokens.muted,
                }),
        })
        .menu_style(move |_| iced::widget::overlay::menu::Style {
            background: tokens.float.into(),
            border: Border::default()
                .rounded(CONTROL_RADIUS)
                .width(1)
                .color(tokens.float_line),
            text_color: tokens.secondary,
            selected_text_color: tokens.text,
            selected_background: tokens.pressed.into(),
            shadow: iced::Shadow::default(),
        })
        .into()
}

pub fn tick<'a>(
    ui: Ui<'a>,
    label: String,
    is_marked: bool,
    on_toggle: impl Fn(bool) -> Message + 'a,
) -> View<'a> {
    let tokens = ui.tokens;
    checkbox(is_marked)
        .label(label)
        .size(16)
        .text_size(14)
        .on_toggle(on_toggle)
        .style(move |_, _| checkbox::Style {
            background: if is_marked {
                tokens.accent
            } else {
                tokens.surface
            }
            .into(),
            icon_color: tokens.on_accent,
            border: Border::default().rounded(4).width(1).color(if is_marked {
                tokens.accent
            } else {
                tokens.platinum
            }),
            text_color: Some(tokens.secondary),
        })
        .into()
}

/// Texts for mistakes, which are needed after the language is not at hand any more.
#[derive(Clone)]
pub struct Messages {
    pub required: String,
    pub number: String,
    pub tags: String,
}

impl Messages {
    pub fn new(ui: Ui<'_>) -> Self {
        Self {
            required: say!(ui, "field-required"),
            number: say!(ui, "field-number"),
            tags: say!(ui, "tags-wrong"),
        }
    }
}

pub fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    // Fields without a value are left out, so that the server uses its own default.
    let fields = fields.into_iter().filter(|(_, value)| !value.is_null());
    Value::from_iter(fields.map(|(name, value)| (name.to_owned(), value)))
}

/// Empty text means that nothing was chosen.
pub fn optional(text: String) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        Value::from(text)
    }
}
