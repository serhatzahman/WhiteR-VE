//! The course of a value over the last minutes.

use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{column, row, space};
use iced::{Alignment, Color, Length, Point, Rectangle, Renderer, Theme, mouse};

use crate::app::Message;
use crate::i18n::Language;
use crate::theme::{self, faded};
use crate::ui::{Ui, View};

struct Chart {
    values: Vec<f32>,
    /// Places for values, filled from the right.
    places: usize,
    /// Value at the top.
    top: f32,
    color: Color,
    grid: Color,
    text: Color,
    language: Language,
    write: Write,
}

/// How a value is shown to people.
type Write = fn(Language, f32) -> String;

/// A round number that no value exceeds.
pub fn round_top(highest: f32, least: f32) -> f32 {
    let highest = highest.max(least);
    let step = 10_f32.powf(highest.log10().floor());
    let steps = [1.0, 2.0, 5.0, 10.0].map(|factor| factor * step);
    steps
        .into_iter()
        .find(|top| *top >= highest)
        .unwrap_or(highest)
}

pub fn line<'a>(
    ui: Ui<'a>,
    (name, color): (String, Color),
    values: Vec<f32>,
    places: usize,
    top: Option<f32>,
    write: Write,
) -> View<'a> {
    let language = ui.text.language();
    let latest = values.last().copied();
    let latest = latest.map_or_else(|| "–".to_owned(), |value| write(language, value));
    let highest = values.iter().copied().fold(0.0, f32::max);
    let chart = Chart {
        places,
        top: top.unwrap_or_else(|| round_top(highest, 10.0)),
        color,
        grid: ui.tokens.border,
        text: ui.tokens.muted,
        language,
        write,
        values,
    };
    let head = row![ui.small(name), space::horizontal(), ui.number(latest, 13.0)]
        .align_y(Alignment::Center);
    column![
        head,
        Canvas::new(chart).width(Length::Fill).height(Length::Fill)
    ]
    .spacing(6)
    .width(Length::Fill)
    .into()
}

impl Chart {
    fn draw_all(&self, frame: &mut Frame, pointer: Option<Point>) {
        let size = frame.size();
        let left = 46.0;
        // The last point is a whole circle.
        let right = size.width - 4.0;
        let (width, height) = (right - left, size.height - 10.0);
        if width < 20.0 || height < 20.0 {
            return;
        }
        for share in [0.0, 0.5, 1.0] {
            let y = 5.0 + height * (1.0 - share);
            let grid = Path::line(Point::new(left, y), Point::new(size.width, y));
            frame.stroke(
                &grid,
                Stroke::default().with_color(self.grid).with_width(1.0),
            );
            frame.fill_text(canvas::Text {
                content: (self.write)(self.language, self.top * share),
                position: Point::new(left - 8.0, y),
                color: self.text,
                size: 11.0.into(),
                font: theme::TEXT,
                align_x: iced::advanced::text::Alignment::Right,
                align_y: iced::alignment::Vertical::Center,
                ..canvas::Text::default()
            });
        }
        let step = width / (self.places.max(2) - 1) as f32;
        let start = right - step * self.values.len().saturating_sub(1) as f32;
        let place = |index: usize, value: f32| {
            let share = (value / self.top).clamp(0.0, 1.0);
            Point::new(start + step * index as f32, 5.0 + height * (1.0 - share))
        };
        let points = || {
            self.values
                .iter()
                .enumerate()
                .map(|(at, value)| place(at, *value))
        };
        let (Some(first), Some(last)) = (points().next(), points().next_back()) else {
            return;
        };
        let curve = Path::new(|path| {
            path.move_to(first);
            points().skip(1).for_each(|point| path.line_to(point));
        });
        let area = Path::new(|path| {
            path.move_to(Point::new(first.x, 5.0 + height));
            points().for_each(|point| path.line_to(point));
            path.line_to(Point::new(last.x, 5.0 + height));
            path.close();
        });
        frame.fill(&area, faded(self.color, 0.10));
        frame.stroke(
            &curve,
            Stroke::default().with_color(self.color).with_width(1.6),
        );
        frame.fill(&Path::circle(last, 2.6), self.color);

        let Some(pointer) = pointer.filter(|pointer| pointer.x >= start - step) else {
            return;
        };
        let index = ((pointer.x - start) / step).round().max(0.0) as usize;
        if let Some(value) = self.values.get(index) {
            let point = place(index, *value);
            let mark = Path::line(Point::new(point.x, 5.0), Point::new(point.x, 5.0 + height));
            frame.stroke(&mark, Stroke::default().with_color(faded(self.text, 0.6)));
            frame.fill(&Path::circle(point, 3.2), self.color);
            let is_right = point.x > size.width / 2.0;
            frame.fill_text(canvas::Text {
                content: (self.write)(self.language, *value),
                position: Point::new(point.x + if is_right { -8.0 } else { 8.0 }, 14.0),
                color: self.color,
                size: 12.0.into(),
                font: theme::STRONG,
                align_x: if is_right {
                    iced::advanced::text::Alignment::Right
                } else {
                    iced::advanced::text::Alignment::Left
                },
                align_y: iced::alignment::Vertical::Center,
                ..canvas::Text::default()
            });
        }
    }
}

/// Draws a graph again when the pointer moves over it.
pub fn follow_pointer(
    event: &canvas::Event,
    bounds: Rectangle,
    cursor: mouse::Cursor,
) -> Option<canvas::Action<Message>> {
    let is_move = matches!(
        event,
        canvas::Event::Mouse(mouse::Event::CursorMoved { .. })
    );
    (is_move && cursor.is_over(bounds)).then(canvas::Action::request_redraw)
}

impl canvas::Program<Message> for Chart {
    type State = ();

    fn update(
        &self,
        (): &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        follow_pointer(event, bounds, cursor)
    }

    fn draw(
        &self,
        (): &Self::State,
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        self.draw_all(&mut frame, cursor.position_in(bounds));
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_is_round() {
        assert_eq!(round_top(0.0, 10.0), 10.0);
        assert_eq!(round_top(130.0, 10.0), 200.0);
        assert_eq!(round_top(4200.0, 10.0), 5000.0);
    }
}
