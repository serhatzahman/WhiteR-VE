//! The cells of a terminal, drawn with a font whose letters all have the same width.

use iced::keyboard::{self, Key};
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::{Color, Length, Point, Rectangle, Renderer, Size, Theme, mouse, window};
use whiter_console::{Cell, Color as CellColor, Modifiers, Terminal};

use super::{Event, keys};
use crate::app;
use crate::theme::{self, Tokens, faded};
use crate::ui::{Ui, View};

const FONT: f32 = 14.0;
/// JetBrains Mono, whose letters are 600 of 1000 units wide.
const CELL: Size = Size::new(FONT * 0.6, 19.0);
const PADDING: f32 = 8.0;

pub fn view<'a>(
    ui: Ui<'a>,
    terminal: &'a Terminal,
    cache: &'a canvas::Cache,
    id: window::Id,
) -> View<'a> {
    let program = Cells {
        terminal,
        cache,
        tokens: ui.tokens,
        id,
    };
    Canvas::new(program)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

struct Cells<'a> {
    terminal: &'a Terminal,
    cache: &'a canvas::Cache,
    tokens: Tokens,
    id: window::Id,
}

/// Row and column.
type Place = (u16, u16);

#[derive(Default)]
pub struct State {
    /// Where a selection begins and ends.
    selection: Option<(Place, Place)>,
    is_selecting: bool,
    /// Parts of lines that were not scrolled yet.
    scrolled: f32,
    /// What the server was told last.
    told: Option<(u16, u16)>,
}

fn color(color: CellColor, default: Color, is_bright: bool) -> Color {
    const NAMED: [u32; 16] = [
        0x1A_1A1A, 0xEF_4444, 0x10_B981, 0xF5_9E0B, 0x3B_82F6, 0xA7_8BFA, 0x22_D3EE, 0xD4_D4D4,
        0x6B_7280, 0xF8_7171, 0x34_D399, 0xFB_BF24, 0x60_A5FA, 0xC4_B5FD, 0x67_E8F9, 0xFF_FFFF,
    ];
    let of = |rgb: u32| {
        let [_, r, g, b] = rgb.to_be_bytes();
        Color::from_rgb8(r, g, b)
    };
    match color {
        CellColor::Default => default,
        CellColor::Rgb(r, g, b) => Color::from_rgb8(r, g, b),
        CellColor::Idx(index @ 0..=15) => {
            let index = if is_bright && index < 8 {
                index + 8
            } else {
                index
            };
            NAMED
                .get(usize::from(index))
                .map_or(default, |rgb| of(*rgb))
        }
        // Six steps for each of the three colors.
        CellColor::Idx(index @ 16..=231) => {
            let index = index - 16;
            let step = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
            Color::from_rgb8(step(index / 36), step(index / 6 % 6), step(index % 6))
        }
        CellColor::Idx(index) => {
            let gray = 8 + 10 * (index - 232);
            Color::from_rgb8(gray, gray, gray)
        }
    }
}

/// How a cell looks, apart from its letter.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    text: Color,
    fill: Option<Color>,
    is_bold: bool,
    is_underlined: bool,
}

impl Cells<'_> {
    fn look(&self, cell: &Cell) -> Look {
        let mut text = color(cell.fgcolor(), self.tokens.text, cell.bold());
        let mut fill = match cell.bgcolor() {
            CellColor::Default => None,
            other => Some(color(other, self.tokens.canvas, false)),
        };
        if cell.inverse() {
            let old = fill.unwrap_or(self.tokens.canvas);
            fill = Some(text);
            text = old;
        }
        if cell.dim() {
            text = faded(text, 0.6);
        }
        Look {
            text,
            fill,
            is_bold: cell.bold(),
            is_underlined: cell.underline(),
        }
    }

    fn at(place: Place) -> Point {
        let (row, col) = place;
        Point::new(
            PADDING + f32::from(col) * CELL.width,
            PADDING + f32::from(row) * CELL.height,
        )
    }

    /// Rows and columns.
    fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.terminal.screen().size();
        (rows.get(), cols.get())
    }

    fn place(&self, pointer: Point) -> Place {
        let (rows, cols) = self.size();
        let row = ((pointer.y - PADDING) / CELL.height).max(0.0) as u16;
        let col = ((pointer.x - PADDING) / CELL.width).max(0.0) as u16;
        (
            row.min(rows.saturating_sub(1)),
            col.min(cols.saturating_sub(1)),
        )
    }

    fn draw_run(&self, frame: &mut Frame, start: Place, width: u16, text: &str, look: Look) {
        let at = Self::at(start);
        let width = f32::from(width) * CELL.width;
        if let Some(fill) = look.fill {
            frame.fill_rectangle(at, Size::new(width, CELL.height), fill);
        }
        if look.is_underlined {
            let y = at.y + CELL.height - 2.5;
            let line = Path::line(Point::new(at.x, y), Point::new(at.x + width, y));
            frame.stroke(&line, Stroke::default().with_color(look.text));
        }
        if text.trim().is_empty() {
            return;
        }
        frame.fill_text(canvas::Text {
            content: text.to_owned(),
            position: Point::new(at.x, at.y + 1.0),
            color: look.text,
            size: FONT.into(),
            line_height: iced::Pixels(CELL.height).into(),
            font: if look.is_bold {
                theme::MONO_STRONG
            } else {
                theme::MONO
            },
            // Letters are not joined, and others come from the fonts of the system.
            shaping: if text.is_ascii() {
                iced::advanced::text::Shaping::Basic
            } else {
                iced::advanced::text::Shaping::Advanced
            },
            ..canvas::Text::default()
        });
    }

    fn draw_all(&self, frame: &mut Frame) {
        let screen = self.terminal.screen();
        let (rows, cols) = self.size();
        for row in 0..rows {
            let mut run: Option<(u16, u16, String, Look)> = None;
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let look = self.look(cell);
                let text = if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                };
                let width = if cell.is_wide() { 2 } else { 1 };
                // Other letters could have another width, so that each of them stands alone.
                let is_plain = text.is_ascii();
                match &mut run {
                    Some((start, length, content, known))
                        if *known == look && is_plain && content.is_ascii() =>
                    {
                        debug_assert_eq!(*start + *length, col);
                        *length += width;
                        content.push_str(text);
                    }
                    _ => {
                        if let Some((start, length, content, look)) = run.take() {
                            self.draw_run(frame, (row, start), length, &content, look);
                        }
                        run = Some((col, width, text.to_owned(), look));
                    }
                }
            }
            if let Some((start, length, content, look)) = run {
                self.draw_run(frame, (row, start), length, &content, look);
            }
        }
        if !screen.hide_cursor() && screen.scrollback() == 0 {
            let place = screen.cursor_position();
            let at = Self::at(place);
            frame.fill_rectangle(at, CELL, faded(self.tokens.accent, 0.55));
        }
    }

    /// From the beginning to the end, even if it was selected backwards.
    fn selected(state: &State) -> Option<(Place, Place)> {
        let (from, to) = state.selection?;
        (from != to).then(|| if from <= to { (from, to) } else { (to, from) })
    }

    fn press(&self, state: &mut State, event: &keyboard::Event) -> Option<Event> {
        let keyboard::Event::KeyPressed {
            key,
            modifiers,
            text,
            ..
        } = event
        else {
            return None;
        };
        let modifiers = Modifiers {
            shift: modifiers.shift(),
            alt: modifiers.alt(),
            control: modifiers.control(),
        };
        match key {
            Key::Named(keyboard::key::Named::F11) => return Some(Event::Fullscreen),
            Key::Named(keyboard::key::Named::Insert) if modifiers.shift => {
                return Some(Event::Paste);
            }
            Key::Named(named) => {
                if let Some(key) = keys::terminal_key(*named) {
                    return Some(Event::Input(self.terminal.encode_key(key, modifiers)));
                }
            }
            Key::Character(letter) if modifiers.control && modifiers.shift => {
                match letter.to_lowercase().as_str() {
                    "c" => {
                        let ((row, col), (last_row, last_col)) = Self::selected(state)?;
                        let screen = self.terminal.screen();
                        let content = screen.contents_between(row, col, last_row, last_col + 1);
                        return Some(Event::Copy(content));
                    }
                    "v" => return Some(Event::Paste),
                    _ => {}
                }
            }
            Key::Character(letter) if modifiers.control && !modifiers.alt => {
                return Some(Event::Input(self.terminal.encode_text(letter, modifiers)));
            }
            _ => {}
        }
        let text = text
            .as_ref()
            .filter(|text| !text.chars().any(char::is_control))?;
        // The right Alt key arrives as both, and the letter already contains it.
        let modifiers = Modifiers {
            alt: modifiers.alt && !modifiers.control,
            ..Modifiers::default()
        };
        Some(Event::Input(self.terminal.encode_text(text, modifiers)))
    }
}

impl canvas::Program<app::Message> for Cells<'_> {
    type State = State;

    fn update(
        &self,
        state: &mut State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<app::Message>> {
        let publish = |event| {
            let message = app::Message::Console(self.id, event);
            Some(canvas::Action::publish(message).and_capture())
        };
        let cells = |length: f32, cell: f32| ((length - PADDING * 2.0) / cell).max(1.0) as u16;
        let size = (
            cells(bounds.width, CELL.width),
            cells(bounds.height, CELL.height),
        );
        if state.told != Some(size) {
            state.told = Some(size);
            let (cols, rows) = size;
            return publish(Event::Resized(cols, rows));
        }
        match event {
            canvas::Event::Keyboard(event) => {
                let event = self.press(state, event)?;
                if matches!(event, Event::Input(_)) {
                    state.selection = None;
                }
                publish(event)
            }
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let place = self.place(cursor.position_in(bounds)?);
                state.selection = Some((place, place));
                state.is_selecting = true;
                Some(canvas::Action::request_redraw())
            }
            canvas::Event::Mouse(mouse::Event::CursorMoved { .. }) if state.is_selecting => {
                let place = self.place(cursor.position_in(bounds)?);
                if let Some((_, to)) = &mut state.selection {
                    *to = place;
                }
                Some(canvas::Action::request_redraw())
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                state.is_selecting = false;
                None
            }
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                cursor.position_in(bounds)?;
                publish(Event::Paste)
            }
            canvas::Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                cursor.position_in(bounds)?;
                state.scrolled += match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y * 3.0,
                    mouse::ScrollDelta::Pixels { y, .. } => y / CELL.height,
                };
                let lines = state.scrolled.trunc();
                state.scrolled -= lines;
                if lines == 0.0 {
                    None
                } else {
                    publish(Event::Scroll(lines as i32))
                }
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &State,
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let cells = self
            .cache
            .draw(renderer, bounds.size(), |frame| self.draw_all(frame));
        let mut all = vec![cells];
        if let Some(((row, col), (last_row, last_col))) = Self::selected(state) {
            let (_, cols) = self.size();
            let mut frame = Frame::new(renderer, bounds.size());
            for line in row..=last_row {
                let start = if line == row { col } else { 0 };
                let end = if line == last_row { last_col + 1 } else { cols };
                let width = f32::from(end.saturating_sub(start)) * CELL.width;
                let at = Self::at((line, start));
                let color = faded(self.tokens.accent, 0.3);
                frame.fill_rectangle(at, Size::new(width, CELL.height), color);
            }
            all.push(frame.into_geometry());
        }
        all
    }

    fn mouse_interaction(
        &self,
        _: &State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor.is_over(bounds) {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::None
        }
    }
}
