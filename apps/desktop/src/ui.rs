//! Building blocks that all pages share.

use iced::widget::{
    Space, button, column, container, mouse_area, opaque, progress_bar, row, rule, scrollable,
    space, stack, text, text_input, toggler, tooltip,
};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Shadow, Vector};

use crate::app::Message;
use crate::i18n::{Language, Translator};
use crate::icons::Icon;
use crate::theme::{self, Tokens, faded};

pub type View<'a> = Element<'a, Message>;

pub const RADIUS: f32 = 10.0;
pub const CONTROL_RADIUS: f32 = 6.0;
/// Between a card and what is in it.
pub const INSET: f32 = 20.0;
/// Room for the scroll bar on the right side of every page.
pub const BAR: f32 = 14.0;
/// Between two cards.
pub const GAP: f32 = 16.0;

/// What every page needs to draw itself.
#[derive(Clone, Copy)]
pub struct Ui<'a> {
    pub tokens: Tokens,
    pub text: &'a Translator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Ok,
    Warn,
    Err,
    Accent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

impl<'a> Ui<'a> {
    pub fn tone(&self, tone: Tone) -> Color {
        match tone {
            Tone::Neutral => self.tokens.muted,
            Tone::Ok => self.tokens.ok,
            Tone::Warn => self.tokens.warn,
            Tone::Err => self.tokens.err,
            Tone::Accent => self.tokens.accent,
        }
    }

    fn label(
        &self,
        content: impl text::IntoFragment<'a>,
        size: f32,
        font: Font,
        color: Color,
    ) -> text::Text<'a> {
        text(content).size(size).font(font).color(color)
    }

    pub fn title(&self, content: impl text::IntoFragment<'a>) -> text::Text<'a> {
        self.label(content, 15.0, theme::STRONG, self.tokens.text)
    }

    /// What a page is about.
    pub fn heading(&self, content: impl text::IntoFragment<'a>) -> text::Text<'a> {
        self.label(content, 22.0, theme::BOLD, self.tokens.text)
    }

    pub fn body(&self, content: impl text::IntoFragment<'a>) -> text::Text<'a> {
        self.label(content, 13.5, theme::TEXT, self.tokens.secondary)
    }

    pub fn name(&self, content: impl text::IntoFragment<'a>) -> text::Text<'a> {
        self.label(content, 13.5, theme::MEDIUM, self.tokens.text)
    }

    pub fn small(&self, content: impl text::IntoFragment<'a>) -> text::Text<'a> {
        self.label(content, 12.5, theme::TEXT, self.tokens.muted)
    }

    pub fn mono(&self, content: impl text::IntoFragment<'a>) -> text::Text<'a> {
        self.label(content, 12.5, theme::MONO, self.tokens.secondary)
    }

    pub fn number(&self, content: impl text::IntoFragment<'a>, size: f32) -> text::Text<'a> {
        self.label(content, size, theme::STRONG, self.tokens.text)
    }

    pub fn icon(&self, icon: Icon, size: f32, color: Color) -> View<'a> {
        icon.view(size, color).into()
    }

    pub fn dot(&self, color: Color) -> View<'a> {
        container(Space::new())
            .width(8)
            .height(8)
            .style(move |_| container::Style {
                background: Some(color.into()),
                border: Border::default().rounded(4),
                ..container::Style::default()
            })
            .into()
    }

    /// A state with its name, because colors alone do not tell enough.
    pub fn state(&self, tone: Tone, name: String) -> View<'a> {
        let color = match tone {
            Tone::Ok | Tone::Accent => self.tokens.secondary,
            other => self.tone(other),
        };
        row![self.mark(tone), self.small(name).color(color)]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
    }

    /// Hollow for what does not run.
    pub fn mark(&self, tone: Tone) -> View<'a> {
        let color = self.tone(tone);
        if tone != Tone::Neutral {
            return self.dot(color);
        }
        container(Space::new())
            .width(8)
            .height(8)
            .style(move |_| container::Style {
                border: Border::default().rounded(4).width(1.5).color(color),
                ..container::Style::default()
            })
            .into()
    }

    /// The usual frame around things that belong together.
    pub fn card(&self, content: impl Into<View<'a>>) -> container::Container<'a, Message> {
        let tokens = self.tokens;
        container(content)
            .padding(INSET)
            .width(Length::Fill)
            .style(move |_| framed(tokens.surface, tokens.border, RADIUS))
    }

    /// The top of a page: its name, more about it, and what can be done.
    pub fn page_head(
        &self,
        name: String,
        about: Option<View<'a>>,
        actions: Vec<View<'a>>,
    ) -> View<'a> {
        let mut name = column![self.heading(name)].spacing(4);
        if let Some(about) = about {
            name = name.push(about);
        }
        let mut head = row![name.width(Length::Fill)].spacing(8);
        for action in actions {
            head = head.push(action);
        }
        head.padding(Padding::ZERO.right(BAR)).into()
    }

    /// A symbol in a small square.
    pub fn tile(&self, icon: Icon, color: Color) -> View<'a> {
        let fill = self.tokens.elevated;
        container(self.icon(icon, 16.0, color))
            .center(32)
            .style(move |_| container::Style {
                background: Some(fill.into()),
                border: Border::default().rounded(CONTROL_RADIUS),
                ..container::Style::default()
            })
            .into()
    }

    /// With a heading, and something on the right side of it.
    pub fn section(
        &self,
        title: String,
        actions: impl Into<View<'a>>,
        content: impl Into<View<'a>>,
    ) -> container::Container<'a, Message> {
        let head = row![self.title(title), space::horizontal(), actions.into(),]
            .spacing(8)
            .align_y(Alignment::Center);
        self.card(column![head, content.into()].spacing(14))
    }

    pub fn badge(&self, content: impl text::IntoFragment<'a>, tone: Tone) -> View<'a> {
        let color = match tone {
            Tone::Neutral => self.tokens.secondary,
            other => self.tone(other),
        };
        let (fill, line) = match tone {
            Tone::Neutral => (self.tokens.elevated, self.tokens.border),
            _ => (faded(color, 0.10), faded(color, 0.35)),
        };
        container(self.label(content, 11.5, theme::MEDIUM, color))
            .padding(Padding::from([2, 8]))
            .style(move |_| framed(fill, line, 4.0))
            .into()
    }

    /// Without a message it cannot be pressed.
    pub fn button(
        &self,
        icon: Option<Icon>,
        label: String,
        kind: Kind,
        message: Option<Message>,
    ) -> View<'a> {
        let color = self.button_text(kind, message.is_some());
        let label = text(label).size(13).font(theme::MEDIUM).color(color);
        let mut content = row![].spacing(7).align_y(Alignment::Center);
        if let Some(icon) = icon {
            content = content.push(icon.view(15.0, color));
        }
        button(content.push(label))
            .padding(Padding::from([7, 12]))
            .style(self.button_style(kind))
            .on_press_maybe(message)
            .into()
    }

    pub fn primary(&self, icon: Icon, label: String, message: Message) -> View<'a> {
        self.button(Some(icon), label, Kind::Primary, Some(message))
    }

    pub fn secondary(&self, icon: Icon, label: String, message: Message) -> View<'a> {
        self.button(Some(icon), label, Kind::Secondary, Some(message))
    }

    pub fn danger(&self, icon: Icon, label: String, message: Message) -> View<'a> {
        self.button(Some(icon), label, Kind::Danger, Some(message))
    }

    /// Only a symbol, so that its meaning appears next to the pointer.
    pub fn icon_button(&self, icon: Icon, hint: String, message: Option<Message>) -> View<'a> {
        let color = match message {
            Some(_) => self.tokens.secondary,
            None => faded(self.tokens.muted, 0.4),
        };
        let button = button(icon.view(15.0, color))
            .padding(7)
            .style(self.button_style(Kind::Ghost))
            .on_press_maybe(message);
        self.with_hint(button, hint)
    }

    pub fn with_hint(&self, content: impl Into<View<'a>>, hint: String) -> View<'a> {
        let tokens = self.tokens;
        let hint = container(self.label(hint, 12.5, theme::TEXT, tokens.secondary))
            .padding(Padding::from([5, 9]))
            .max_width(320)
            .style(move |_| framed(tokens.elevated, tokens.platinum, 6.0));
        tooltip(content, hint, tooltip::Position::Bottom)
            .gap(4)
            .into()
    }

    fn button_text(&self, kind: Kind, is_enabled: bool) -> Color {
        let color = match kind {
            Kind::Primary => self.tokens.on_accent,
            Kind::Secondary => self.tokens.text,
            Kind::Ghost => self.tokens.secondary,
            Kind::Danger => self.tokens.err,
        };
        if is_enabled {
            color
        } else {
            faded(color, 0.45)
        }
    }

    pub fn button_style(
        &self,
        kind: Kind,
    ) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'a {
        let tokens = self.tokens;
        move |_, status| {
            let is_hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let is_disabled = matches!(status, button::Status::Disabled);
            let (fill, line) = match kind {
                Kind::Primary if is_disabled => (faded(tokens.accent, 0.35), Color::TRANSPARENT),
                Kind::Primary if is_hot => (faded(tokens.accent, 0.85), Color::TRANSPARENT),
                Kind::Primary => (tokens.accent, Color::TRANSPARENT),
                Kind::Secondary if is_disabled => (tokens.surface, tokens.border),
                Kind::Secondary if is_hot => (tokens.elevated, tokens.muted),
                Kind::Secondary => (tokens.surface, tokens.platinum),
                Kind::Ghost if is_hot => (tokens.elevated, Color::TRANSPARENT),
                Kind::Ghost => (Color::TRANSPARENT, Color::TRANSPARENT),
                Kind::Danger if is_disabled => (Color::TRANSPARENT, faded(tokens.err, 0.2)),
                Kind::Danger if is_hot => (faded(tokens.err, 0.12), tokens.err),
                Kind::Danger => (Color::TRANSPARENT, faded(tokens.err, 0.45)),
            };
            button::Style {
                background: Some(fill.into()),
                text_color: tokens.text,
                border: Border::default()
                    .rounded(CONTROL_RADIUS)
                    .width(1)
                    .color(line),
                ..button::Style::default()
            }
        }
    }

    /// One of several choices is active.
    pub fn pills(&self, choices: Vec<(String, bool, Message)>) -> View<'a> {
        let tokens = self.tokens;
        let pills = choices.into_iter().map(|(label, is_active, message)| {
            let color = if is_active { tokens.text } else { tokens.muted };
            button(text(label).size(13).font(theme::MEDIUM).color(color))
                .padding(Padding::from([5, 12]))
                .style(move |_, status| {
                    let is_hot = matches!(status, button::Status::Hovered);
                    let fill = match (is_active, is_hot) {
                        (true, _) => tokens.surface,
                        (false, true) => faded(tokens.platinum, 0.3),
                        (false, false) => Color::TRANSPARENT,
                    };
                    let line = if is_active {
                        tokens.platinum
                    } else {
                        Color::TRANSPARENT
                    };
                    button::Style {
                        background: Some(fill.into()),
                        border: Border::default().rounded(6).width(1).color(line),
                        ..button::Style::default()
                    }
                })
                .on_press(message)
                .into()
        });
        container(row(pills).spacing(2))
            .padding(2)
            .style(move |_| framed(tokens.elevated, tokens.elevated, CONTROL_RADIUS))
            .into()
    }

    /// The parts of a page. A line is below the one that is open.
    pub fn tabs(&self, tabs: Vec<(String, bool, Message)>) -> View<'a> {
        let tokens = self.tokens;
        let tabs = tabs.into_iter().map(|(name, is_open, message)| {
            let mark = if is_open {
                tokens.accent
            } else {
                Color::TRANSPARENT
            };
            let mark = container(space::horizontal())
                .height(2)
                .style(move |_| container::Style {
                    background: Some(mark.into()),
                    ..container::Style::default()
                });
            let name = text(name).size(13.5).font(theme::MEDIUM);
            let tab = column![container(name).padding(Padding::from([9, 0])), mark];
            button(container(tab).width(Length::Shrink))
                .padding(0)
                .style(move |_, status| button::Style {
                    text_color: match status {
                        _ if is_open => tokens.text,
                        button::Status::Hovered | button::Status::Pressed => tokens.secondary,
                        _ => tokens.muted,
                    },
                    ..button::Style::default()
                })
                .on_press(message)
                .into()
        });
        let line = container(self.line()).padding(Padding::ZERO.right(BAR));
        column![row(tabs).spacing(24), line].into()
    }

    /// A row that can be selected as a whole.
    pub fn choice(
        &self,
        content: impl Into<View<'a>>,
        is_active: bool,
        message: Message,
    ) -> button::Button<'a, Message> {
        let tokens = self.tokens;
        button(content)
            .width(Length::Fill)
            .padding(Padding::from([8, 10]))
            .style(move |_, status| {
                let is_hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
                let fill = match (is_active, is_hot) {
                    (true, _) => tokens.elevated,
                    (false, true) => faded(tokens.elevated, 0.6),
                    (false, false) => Color::TRANSPARENT,
                };
                button::Style {
                    background: Some(fill.into()),
                    text_color: tokens.text,
                    border: Border::default().rounded(CONTROL_RADIUS),
                    ..button::Style::default()
                }
            })
            .on_press(message)
    }

    /// A share between 0 and 1.
    pub fn bar(&self, share: f32, width: impl Into<Length>) -> View<'a> {
        self.bar_of(share, self.tokens.load(share), width)
    }

    pub fn bar_of(&self, share: f32, color: Color, width: impl Into<Length>) -> View<'a> {
        let track = self.tokens.border;
        let share = if share.is_finite() { share } else { 0.0 };
        container(
            progress_bar(0.0..=1.0, share.clamp(0.0, 1.0))
                .girth(4)
                .style(move |_| progress_bar::Style {
                    background: track.into(),
                    bar: color.into(),
                    border: Border::default().rounded(2),
                }),
        )
        .width(width)
        .into()
    }

    pub fn input(
        &self,
        placeholder: &str,
        value: &str,
        on_input: impl Fn(String) -> Message + 'a,
    ) -> text_input::TextInput<'a, Message> {
        let tokens = self.tokens;
        text_input(placeholder, value)
            .on_input(on_input)
            .size(13.5)
            .padding(Padding::from([7, 11]))
            .style(move |_, status| {
                let line = match status {
                    text_input::Status::Focused { .. } => tokens.accent,
                    text_input::Status::Hovered => tokens.muted,
                    _ => tokens.platinum,
                };
                text_input::Style {
                    background: tokens.canvas.into(),
                    border: Border::default()
                        .rounded(CONTROL_RADIUS)
                        .width(1)
                        .color(line),
                    icon: tokens.muted,
                    placeholder: tokens.muted,
                    value: tokens.text,
                    selection: faded(tokens.accent, 0.3),
                }
            })
    }

    pub fn toggle(
        &self,
        label: String,
        is_on: bool,
        on_toggle: Option<impl Fn(bool) -> Message + 'a>,
    ) -> View<'a> {
        let tokens = self.tokens;
        toggler(is_on)
            .label(label)
            .text_size(13.5)
            .size(18)
            .spacing(9)
            .on_toggle_maybe(on_toggle)
            .style(move |_, status| {
                let is_on = match status {
                    toggler::Status::Active { is_toggled }
                    | toggler::Status::Hovered { is_toggled }
                    | toggler::Status::Disabled { is_toggled } => is_toggled,
                };
                let (track, knob) = if is_on {
                    (tokens.accent, tokens.on_accent)
                } else {
                    (tokens.platinum, tokens.surface)
                };
                toggler::Style {
                    background: track.into(),
                    background_border_width: 0.0,
                    background_border_color: Color::TRANSPARENT,
                    foreground: knob.into(),
                    foreground_border_width: 0.0,
                    foreground_border_color: Color::TRANSPARENT,
                    text_color: Some(tokens.secondary),
                    border_radius: None,
                    padding_ratio: 0.12,
                }
            })
            .into()
    }

    pub fn line(&self) -> View<'a> {
        let color = self.tokens.border;
        rule::horizontal(1)
            .style(move |_| rule::Style {
                color,
                radius: 0.0.into(),
                fill_mode: rule::FillMode::Full,
                snap: true,
            })
            .into()
    }

    /// For lists that have nothing in them.
    pub fn empty(&self, icon: Icon, message: String) -> View<'a> {
        let content = column![
            self.icon(icon, 26.0, self.tokens.platinum),
            self.small(message).align_x(Alignment::Center),
        ]
        .spacing(10)
        .align_x(Alignment::Center);
        container(content)
            .center_x(Length::Fill)
            .padding(Padding::from([26, 16]))
            .into()
    }

    /// A line in a list: what it is, more about it, and what can be done.
    pub fn entry(
        &self,
        icon: Icon,
        tone: Tone,
        name: String,
        detail: String,
        right: Vec<View<'a>>,
    ) -> View<'a> {
        let mut about = column![self.name(name)].spacing(2).width(Length::Fill);
        if !detail.is_empty() {
            about = about.push(self.small(detail));
        }
        let color = match tone {
            // The color of the accent would not tell anything here.
            Tone::Accent => self.tokens.muted,
            other => self.tone(other),
        };
        let mut line = row![self.icon(icon, 16.0, color), about]
            .spacing(12)
            .align_y(Alignment::Center);
        for part in right {
            line = line.push(part);
        }
        container(line)
            .padding(Padding::from([10, 0]))
            .width(Length::Fill)
            .into()
    }

    /// Entries with lines between them.
    pub fn list(&self, entries: Vec<View<'a>>) -> View<'a> {
        let mut list = column![];
        for (index, entry) in entries.into_iter().enumerate() {
            if index > 0 {
                list = list.push(self.line());
            }
            list = list.push(entry);
        }
        list.into()
    }

    /// Two columns with names and values.
    pub fn facts(&self, facts: Vec<(String, String)>) -> View<'a> {
        let facts = facts.into_iter();
        let facts = facts.map(|(name, value)| (name, self.name(value).into()));
        self.fact_lines(facts.collect())
    }

    pub fn fact_lines(&self, facts: Vec<(String, View<'a>)>) -> View<'a> {
        let lines = facts.into_iter().map(|(name, value)| {
            let line = row![
                self.body(name)
                    .color(self.tokens.muted)
                    .width(Length::FillPortion(2)),
                container(value).width(Length::FillPortion(3)),
            ];
            let line = line.spacing(12).align_y(Alignment::Center);
            container(line).padding(Padding::from([8, 0])).into()
        });
        self.list(lines.collect())
    }

    /// How much of something is used, below its name and the amount.
    pub fn meter(&self, name: String, value: String, share: f32, color: Color) -> View<'a> {
        column![
            row![
                self.small(name),
                space::horizontal(),
                self.name(value).size(13)
            ],
            self.bar_of(share, color, Length::Fill),
        ]
        .spacing(8)
        .width(Length::Fill)
        .into()
    }

    /// `23%`, or `%23` as it is written in Turkish.
    pub fn percent(&self, value: f32) -> String {
        percent(self.text.language(), value)
    }

    pub fn decimal(&self, value: f64, digits: usize) -> String {
        decimal(self.text.language(), format!("{value:.digits$}"))
    }

    pub fn bytes(&self, count: u64) -> String {
        bytes(self.text.language(), count)
    }

    pub fn mebibytes(&self, count: u64) -> String {
        mebibytes(self.text.language(), count)
    }

    pub fn notice(&self, icon: Icon, tone: Tone, content: String) -> View<'a> {
        let color = self.tone(tone);
        let line = row![
            self.icon(icon, 15.0, color),
            self.body(content).size(13).width(Length::Fill),
        ]
        .spacing(9)
        .align_y(Alignment::Center);
        container(line)
            .padding(Padding::from([9, 12]))
            .width(Length::Fill)
            .style(move |_| framed(faded(color, 0.07), faded(color, 0.3), CONTROL_RADIUS))
            .into()
    }

    pub fn scroll(&self, content: impl Into<View<'a>>) -> scrollable::Scrollable<'a, Message> {
        let tokens = self.tokens;
        scrollable(content)
            .direction(scrollable::Direction::Vertical(
                scrollable::Scrollbar::new().width(6).scroller_width(6),
            ))
            .style(move |theme, status| {
                let mut style = scrollable::default(theme, status);
                let is_hot = !matches!(status, scrollable::Status::Active { .. });
                let color = if is_hot {
                    tokens.muted
                } else {
                    tokens.platinum
                };
                style.vertical_rail.background = None;
                style.vertical_rail.scroller.background = color.into();
                style.vertical_rail.scroller.border = Border::default().rounded(3);
                style
            })
    }

    /// The part of a page that moves, with a place for the scroll bar beside the cards.
    pub fn page(&self, content: impl Into<View<'a>>) -> View<'a> {
        let inset = Padding::ZERO.right(BAR).bottom(28);
        self.scroll(container(content).padding(inset))
            .height(Length::Fill)
            .into()
    }

    /// In front of everything else, which cannot be used in the meantime.
    pub fn dialog(
        &self,
        base: impl Into<View<'a>>,
        content: impl Into<View<'a>>,
        width: f32,
        on_leave: Message,
    ) -> View<'a> {
        let tokens = self.tokens;
        let shade = if tokens.is_dark { 0.72 } else { 0.35 };
        let panel = container(content)
            .max_width(width)
            .style(move |_| container::Style {
                shadow: Shadow {
                    color: faded(Color::BLACK, 0.5),
                    offset: Vector::new(0.0, 12.0),
                    blur_radius: 40.0,
                },
                ..framed(tokens.surface, tokens.platinum, RADIUS)
            });
        let layer = container(opaque(panel))
            .center(Length::Fill)
            .padding(32)
            .style(move |_| container::Style {
                background: Some(faded(Color::BLACK, shade).into()),
                ..container::Style::default()
            });
        stack![base.into(), opaque(mouse_area(layer).on_press(on_leave))].into()
    }
}

pub fn framed(fill: Color, line: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(fill)),
        border: Border::default().rounded(radius).width(1).color(line),
        ..container::Style::default()
    }
}

/// Bytes as people write them.
pub fn bytes(language: Language, count: u64) -> String {
    let mut value = count as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if value < 1000.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    // One more digit tells something about small numbers only.
    if unit == "B" || value >= 10.0 {
        format!("{value:.0} {unit}")
    } else {
        format!("{} {unit}", decimal(language, format!("{value:.1}")))
    }
}

pub fn mebibytes(language: Language, count: u64) -> String {
    bytes(language, count.saturating_mul(1024 * 1024))
}

fn decimal(language: Language, number: String) -> String {
    match language {
        Language::Tr => number.replace('.', ","),
        Language::En => number,
    }
}

pub fn percent(language: Language, value: f32) -> String {
    // Rounded before, because -0.0 has a sign.
    let value = value.round() as i64;
    match language {
        Language::Tr => format!("%{value}"),
        Language::En => format!("{value}%"),
    }
}

/// With a mark between the thousands.
pub fn whole_number(language: Language, value: f32) -> String {
    let digits = format!("{:.0}", value.max(0.0));
    let mark = match language {
        Language::Tr => '.',
        Language::En => ',',
    };
    let mut result = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            result.push(mark);
        }
        result.push(digit);
    }
    result
}

/// Different facts about one thing.
pub fn joined<const N: usize>(parts: [&str; N]) -> String {
    let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join(" · ")
}

pub fn share(part: f64, whole: f64) -> f32 {
    if whole > 0.0 {
        (part / whole) as f32
    } else {
        0.0
    }
}

/// A point in time of the server in the time zone of this computer.
pub fn local_time(utc: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(utc).map_or_else(
        |_| utc.to_owned(),
        |time| {
            let time = time.with_timezone(&chrono::Local);
            time.format("%d.%m.%Y %H:%M").to_string()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_short() {
        let (tr, en) = (Language::Tr, Language::En);
        assert_eq!(bytes(en, 0), "0 B");
        assert_eq!(bytes(en, 1536), "1.5 KB");
        assert_eq!(bytes(tr, 1536), "1,5 KB");
        assert_eq!(mebibytes(en, 4096), "4.0 GB");
        assert_eq!(mebibytes(en, 512), "512 MB");
        assert_eq!(bytes(en, 5 << 40), "5.0 TB");
        assert_eq!(bytes(en, 5000 << 40), "5000 TB");
        assert_eq!(percent(tr, 22.6), "%23");
        assert_eq!(percent(en, -0.0), "0%");
        assert_eq!(whole_number(tr, 1_234_567.0), "1.234.567");
        assert_eq!(whole_number(en, 736.0), "736");
        assert_eq!(joined(["100", "", "KVM"]), "100 · KVM");
        assert_eq!(share(1.0, 0.0), 0.0);
        assert_eq!(local_time("not a time"), "not a time");
    }
}
