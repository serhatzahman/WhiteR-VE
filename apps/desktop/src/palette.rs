//! Everything that can be reached with a few letters.

use iced::widget::{column, container, row};
use iced::{Alignment, Length, Padding};

use crate::app::{self, App, Page};
use crate::dialogs::{Dialog, New};
use crate::icons::Icon;
use crate::pages::workload::kind_icon;
use crate::ui::{Ui, View};
use crate::{say, shell};

pub const INPUT: &str = "palette";
const SHOWN: usize = 9;

#[derive(Debug, Clone)]
pub enum Message {
    Open,
    Search(String),
    Move(i32),
    Choose(usize),
    Confirm,
}

struct Entry {
    icon: Icon,
    name: String,
    detail: String,
    message: app::Message,
}

pub struct Palette {
    query: String,
    entries: Vec<Entry>,
    selected: usize,
}

impl Palette {
    pub fn new(app: &App) -> Self {
        let ui = app.ui();
        let mut entries = Vec::new();
        for (index, page) in Page::ALL.into_iter().enumerate() {
            let (icon, name) = shell::page_name(ui, page);
            entries.push(Entry {
                icon,
                name,
                detail: format!("Ctrl+{}", index + 1),
                message: app::Message::Go(page),
            });
        }
        if app.can_operate() {
            let new = [
                (Icon::Monitor, say!(ui, "create-vm"), New::Vm),
                (Icon::Container, say!(ui, "create-ct"), New::Container),
                (Icon::Layers, say!(ui, "create-stack"), New::Stack),
            ];
            entries.extend(new.into_iter().map(|(icon, name, new)| Entry {
                icon,
                name,
                detail: say!(ui, "create"),
                message: app::Message::Ask(Dialog::Create(new)),
            }));
        }
        for workload in app.data.workloads.all() {
            entries.push(Entry {
                icon: kind_icon(workload.kind),
                name: format!("{} {}", workload.vmid, workload.name),
                detail: format!("{} · {}", workload.project_id, workload.node),
                message: app::Message::Select(workload.vmid),
            });
        }
        Self {
            query: String::new(),
            entries,
            selected: 0,
        }
    }

    fn found(&self) -> impl Iterator<Item = &Entry> {
        let words: Vec<String> = self.query.split_whitespace().map(lower).collect();
        let found = self.entries.iter().filter(move |entry| {
            let text = lower(&format!("{} {}", entry.name, entry.detail));
            words.iter().all(|word| text.contains(word))
        });
        found.take(SHOWN)
    }

    /// Returns what was chosen.
    pub fn update(&mut self, message: Message) -> Option<app::Message> {
        match message {
            Message::Open => {}
            Message::Search(query) => {
                self.query = query;
                self.selected = 0;
            }
            Message::Move(by) => {
                let last = self.found().count().saturating_sub(1);
                let step = by.unsigned_abs() as usize;
                self.selected = if by < 0 {
                    self.selected.saturating_sub(step)
                } else {
                    (self.selected + step).min(last)
                };
            }
            Message::Choose(index) => {
                return self.found().nth(index).map(|entry| entry.message.clone());
            }
            Message::Confirm => return self.update(Message::Choose(self.selected)),
        }
        None
    }

    pub fn view<'a>(&'a self, ui: Ui<'a>) -> View<'a> {
        let send = app::Message::Palette;
        let hint = say!(ui, "palette-hint");
        let input = ui
            .input(&hint, &self.query, move |query| {
                send(Message::Search(query))
            })
            .id(INPUT)
            .on_submit(send(Message::Confirm))
            .size(15)
            .padding(12);
        let entries = self.found().enumerate().map(|(index, entry)| {
            let line = row![
                ui.icon(entry.icon, 16.0, ui.tokens.muted),
                ui.name(entry.name.as_str()).width(Length::Fill),
                ui.small(entry.detail.as_str()),
            ]
            .spacing(10)
            .align_y(Alignment::Center);
            let is_selected = index == self.selected;
            ui.choice(line, is_selected, send(Message::Choose(index)))
                .into()
        });
        let mut list = column(entries).spacing(2);
        if self.found().next().is_none() {
            list = list.push(ui.empty(Icon::Search, say!(ui, "nothing-found")));
        }
        column![input, container(list).padding(Padding::ZERO.top(8))]
            .padding(10)
            .into()
    }
}

/// The two letters i of Turkish are taken for one, because nobody thinks about them here.
fn lower(text: &str) -> String {
    let text = text.replace(['İ', 'I', 'ı'], "i");
    text.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_letters_are_enough() {
        let entry = |name: &str, vmid| Entry {
            icon: Icon::Container,
            name: name.to_owned(),
            detail: String::new(),
            message: app::Message::Select(vmid),
        };
        let mut palette = Palette {
            query: String::new(),
            entries: vec![
                entry("100 WEB-SITE", 100),
                entry("101 İzleme", 101),
                entry("102 db", 102),
            ],
            selected: 0,
        };
        let chosen = |message: Option<app::Message>| match message {
            Some(app::Message::Select(vmid)) => vmid,
            _ => 0,
        };
        assert!(
            palette
                .update(Message::Search("site 100".to_owned()))
                .is_none()
        );
        assert_eq!(chosen(palette.update(Message::Confirm)), 100);
        palette.update(Message::Search("izle".to_owned()));
        assert_eq!(chosen(palette.update(Message::Confirm)), 101);
        palette.update(Message::Search(String::new()));
        palette.update(Message::Move(1));
        palette.update(Message::Move(9));
        assert_eq!(chosen(palette.update(Message::Confirm)), 102);
        palette.update(Message::Move(-9));
        assert_eq!(chosen(palette.update(Message::Confirm)), 100);
        palette.update(Message::Search("nothing".to_owned()));
        assert!(palette.update(Message::Confirm).is_none());
    }
}
