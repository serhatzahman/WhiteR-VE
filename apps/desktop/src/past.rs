//! What hosts and workloads used in the past, as graphs.

use chrono::{DateTime, Local};
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{column, container, row, space};
use iced::{Alignment, Color, Length, Point, Rectangle, Renderer, Size, Theme, mouse};
use whiter_core::{HistoryPoint, HistoryRange, HistoryView, Workload};

use crate::app::{self, App};
use crate::chart::{self, round_top};
use crate::i18n::Language;
use crate::icons::Icon;
use crate::say;
use crate::theme::{self, faded};
use crate::ui::{INSET, Tone, Ui, View, bytes, mebibytes, percent, whole_number};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Cpu,
    Memory,
    Disk,
    Network,
    Power,
}

/// Whose past it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    /// All of them together.
    Hosts,
    Workload(u32),
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Of the selected workload.
    Range(HistoryRange),
    /// Of the hosts, or how they are doing right now.
    HostRange(Option<HistoryRange>),
    HostMetric(Metric),
    /// Some time has passed.
    Refresh,
    Loaded(u32, Subject, HistoryRange, Result<HistoryView, String>),
}

type Answer = (Subject, HistoryRange, Result<HistoryView, String>);

pub struct Past {
    pub range: HistoryRange,
    pub host_range: Option<HistoryRange>,
    host_metric: Metric,
    /// The last answers about a workload and about the hosts.
    workload: Option<Answer>,
    hosts: Option<Answer>,
}

impl Default for Past {
    fn default() -> Self {
        Self {
            range: HistoryRange::default(),
            host_range: None,
            host_metric: Metric::Cpu,
            workload: None,
            hosts: None,
        }
    }
}

impl Past {
    pub fn update(&mut self, message: Message) {
        match message {
            Message::Range(range) => self.range = range,
            Message::HostRange(range) => self.host_range = range,
            Message::HostMetric(metric) => self.host_metric = metric,
            Message::Refresh => {}
            Message::Loaded(_, subject, range, result) => {
                let known = match subject {
                    Subject::Hosts => &mut self.hosts,
                    Subject::Workload(_) => &mut self.workload,
                };
                // What was known before is still better than nothing.
                let is_known = matches!(known, Some((of, during, Ok(_)))
                    if *of == subject && *during == range);
                if result.is_ok() || !is_known {
                    *known = Some((subject, range, result));
                }
            }
        }
    }

    fn answer(&self, subject: Subject, range: HistoryRange) -> Option<&Answer> {
        let known = match subject {
            Subject::Hosts => &self.hosts,
            Subject::Workload(_) => &self.workload,
        };
        let known = known.as_ref();
        known.filter(|(of, during, _)| *of == subject && *during == range)
    }
}

fn range_name(ui: Ui<'_>, range: HistoryRange) -> String {
    match range {
        HistoryRange::Hour => say!(ui, "range-hour"),
        HistoryRange::Day => say!(ui, "range-day"),
        HistoryRange::Week => say!(ui, "range-week"),
        HistoryRange::Month => say!(ui, "range-month"),
        HistoryRange::Year => say!(ui, "range-year"),
    }
}

fn metric_name(ui: Ui<'_>, metric: Metric) -> String {
    match metric {
        Metric::Cpu => "CPU".to_owned(),
        Metric::Memory => say!(ui, "memory"),
        Metric::Disk => say!(ui, "device-disk"),
        Metric::Network => say!(ui, "network"),
        Metric::Power => say!(ui, "power"),
    }
}

pub fn view_workload<'a>(app: &'a App, workload: &Workload) -> View<'a> {
    let ui = app.ui();
    let state = &app.past;
    let ranges = HistoryRange::ALL.map(|range| {
        let message = app::Message::Past(Message::Range(range));
        (range_name(ui, range), range == state.range, message)
    });
    let content = match state.answer(Subject::Workload(workload.vmid), state.range) {
        None => ui.empty(Icon::Loader, say!(ui, "loading")),
        Some((_, _, Err(error))) => ui.notice(Icon::TriangleAlert, Tone::Err, error.clone()),
        Some((_, _, Ok(view))) if view.points.is_empty() => {
            ui.empty(Icon::Activity, say!(ui, "history-empty"))
        }
        Some((_, _, Ok(view))) => {
            // The server counts every processor on its own.
            let whole = f32::from(workload.vcpus.max(1));
            let graph = |metric| container(graph(ui, view, metric, whole, None)).height(172);
            column![
                row![graph(Metric::Cpu), graph(Metric::Memory)].spacing(2.0 * INSET),
                row![graph(Metric::Disk), graph(Metric::Network)].spacing(2.0 * INSET),
            ]
            .spacing(INSET)
            .into()
        }
    };
    ui.section(say!(ui, "measurements"), ui.pills(ranges.into()), content)
        .into()
}

const HEIGHT: f32 = 196.0;

/// The hosts right now or, for administrators, in the past.
pub fn view_hosts(app: &App) -> View<'_> {
    let ui = app.ui();
    let state = &app.past;
    let send = |message| app::Message::Past(message);
    let Some(range) = state.host_range.filter(|_| app.is_admin()) else {
        let live = view_live(app);
        let ranges: View<'_> = if app.is_admin() {
            view_host_ranges(app)
        } else {
            space::horizontal().width(0).into()
        };
        return ui.section(say!(ui, "measurements"), ranges, live).into();
    };
    let metrics = [
        Metric::Cpu,
        Metric::Memory,
        Metric::Disk,
        Metric::Network,
        Metric::Power,
    ]
    .map(|metric| {
        let message = send(Message::HostMetric(metric));
        let is_chosen = metric == state.host_metric;
        (metric_name(ui, metric), is_chosen, message)
    });
    let content = match state.answer(Subject::Hosts, range) {
        None => ui.empty(Icon::Loader, say!(ui, "loading")),
        Some((_, _, Err(error))) => ui.notice(Icon::TriangleAlert, Tone::Err, error.clone()),
        Some((_, _, Ok(view))) if view.points.is_empty() => {
            ui.empty(Icon::Activity, say!(ui, "history-empty"))
        }
        Some((_, _, Ok(view))) => {
            let top = (state.host_metric == Metric::Cpu).then_some(100.0);
            graph(ui, view, state.host_metric, 1.0, top)
        }
    };
    let content = column![
        row![ui.pills(metrics.into())],
        container(content).height(HEIGHT - 48.0)
    ];
    let ranges = view_host_ranges(app);
    ui.section(say!(ui, "measurements"), ranges, content.spacing(14))
        .into()
}

fn view_host_ranges(app: &App) -> View<'_> {
    let ui = app.ui();
    let current = app.past.host_range;
    let send = |range| app::Message::Past(Message::HostRange(range));
    let mut ranges = vec![(say!(ui, "range-live"), current.is_none(), send(None))];
    ranges.extend(HistoryRange::ALL.map(|range| {
        let is_chosen = current == Some(range);
        (range_name(ui, range), is_chosen, send(Some(range)))
    }));
    ui.pills(ranges)
}

fn view_live(app: &App) -> View<'_> {
    let ui = app.ui();
    let history = &app.data.live.history;
    let cpu = history.iter().map(|sample| sample.cpu_pct).collect();
    let iops = history.iter().map(|sample| sample.iops).collect();
    let places = crate::data::HISTORY;
    let name = say!(ui, "chart-cpu");
    let tokens = ui.tokens;
    let cpu = chart::line(ui, (name, tokens.cpu), cpu, places, Some(100.0), percent);
    let name = say!(ui, "chart-iops");
    let iops = chart::line(ui, (name, tokens.disk), iops, places, None, whole_number);
    row![cpu, iops].spacing(2.0 * INSET).height(HEIGHT).into()
}

struct Line {
    name: String,
    color: Color,
    /// One for every step of the time that is shown.
    values: Vec<Option<f32>>,
}

struct Graph {
    metric: Metric,
    range: HistoryRange,
    since: u64,
    step: u64,
    lines: Vec<Line>,
    top: f32,
    language: Language,
    ui: Colors,
}

#[derive(Clone, Copy)]
struct Colors {
    grid: Color,
    text: Color,
    strong: Color,
    surface: Color,
    frame: Color,
}

fn amount(language: Language, metric: Metric, value: f32) -> String {
    match metric {
        Metric::Cpu => percent(language, value),
        Metric::Memory => mebibytes(language, value as u64),
        Metric::Disk | Metric::Network => match language {
            Language::Tr => format!("{}/sn", bytes(language, value as u64)),
            Language::En => format!("{}/s", bytes(language, value as u64)),
        },
        Metric::Power => format!("{value:.0} W"),
    }
}

/// Value at the top, which is round in the unit that is shown.
fn top_of(metric: Metric, highest: f32) -> f32 {
    let (mut unit, mut least) = match metric {
        Metric::Cpu | Metric::Power => return round_top(highest, 10.0),
        // Counted in mebibytes.
        Metric::Memory => (1.0, 100.0),
        Metric::Disk | Metric::Network => (1024.0, 10.0),
    };
    while highest / unit >= 1000.0 {
        unit *= 1024.0;
        least = 1.0;
    }
    round_top(highest / unit, least) * unit
}

/// `whole` is how many times over the CPU was counted.
fn graph<'a>(
    ui: Ui<'a>,
    view: &HistoryView,
    metric: Metric,
    whole: f32,
    top: Option<f32>,
) -> View<'a> {
    type Read = fn(&HistoryPoint) -> Option<f32>;
    let tokens = ui.tokens;
    let [_, _, network, power, _] = tokens.networks;
    // The second line of a graph steps back behind the first one.
    let (own, second) = (
        match metric {
            Metric::Cpu => tokens.cpu,
            Metric::Memory => tokens.memory,
            Metric::Disk => tokens.disk,
            Metric::Network => network,
            Metric::Power => power,
        },
        tokens.muted,
    );
    let lines: Vec<(String, Color, Read)> = match metric {
        Metric::Cpu => vec![
            (say!(ui, "chart-average"), own, |point| point.cpu_pct),
            (say!(ui, "chart-peak"), second, |point| point.cpu_max_pct),
        ],
        Metric::Memory => vec![(String::new(), own, |point| point.memory_mib)],
        Metric::Disk => vec![
            (say!(ui, "chart-read"), own, |point| point.disk_read),
            (say!(ui, "chart-written"), second, |point| {
                point.disk_written
            }),
        ],
        Metric::Network => vec![
            (say!(ui, "chart-received"), own, |point| point.net_received),
            (say!(ui, "chart-sent"), second, |point| point.net_sent),
        ],
        Metric::Power => vec![(String::new(), own, |point| point.watts)],
    };
    let scale = if metric == Metric::Cpu { whole } else { 1.0 };
    let language = ui.text.language();
    let step = view.step_secs.max(1);
    let count = usize::try_from(view.until.saturating_sub(view.since) / step).unwrap_or(0);
    let lines: Vec<Line> = lines
        .into_iter()
        .map(|(name, color, read)| {
            let mut values = vec![None; count.min(2000)];
            for point in &view.points {
                let index = point.at.saturating_sub(view.since) / step;
                let index = usize::try_from(index).unwrap_or(usize::MAX);
                if let Some(value) = values.get_mut(index) {
                    *value = read(point).map(|value| value / scale);
                }
            }
            Line {
                name,
                color,
                values,
            }
        })
        .collect();
    let all = || lines.iter().flat_map(|line| line.values.iter().flatten());
    if all().next().is_none() {
        let hint = match metric {
            Metric::Power => say!(ui, "watts-unknown"),
            _ => say!(ui, "history-empty"),
        };
        return ui.empty(Icon::Activity, hint);
    }
    let highest = all().copied().fold(0.0, f32::max);

    let mut values = Vec::new();
    for line in &lines {
        // Not every host has a fresh value at every moment.
        let latest = line.values.iter().rev().take(3).flatten().next();
        let latest =
            latest.map_or_else(|| "–".to_owned(), |value| amount(language, metric, *value));
        if !line.name.is_empty() {
            let name = row![ui.dot(line.color), ui.small(line.name.clone())];
            values.push(name.spacing(6).align_y(Alignment::Center).into());
        }
        values.push(ui.number(latest, 16.0).into());
    }
    let head = chart::head(ui, metric_name(ui, metric), values);
    let graph = Graph {
        metric,
        range: view.range,
        since: view.since,
        step,
        lines,
        top: top.unwrap_or_else(|| top_of(metric, highest)),
        language,
        ui: Colors {
            grid: tokens.border,
            text: tokens.muted,
            strong: tokens.text,
            surface: tokens.float,
            frame: tokens.float_line,
        },
    };
    column![
        head,
        Canvas::new(graph).width(Length::Fill).height(Length::Fill)
    ]
    .spacing(6)
    .width(Length::Fill)
    .into()
}

fn local(at: u64) -> DateTime<Local> {
    let at = i64::try_from(at).unwrap_or_default();
    DateTime::from_timestamp(at, 0)
        .unwrap_or_default()
        .with_timezone(&Local)
}

impl Graph {
    /// Below the axis, where there is little room.
    fn mark(&self, at: u64) -> String {
        let format = match self.range {
            HistoryRange::Hour | HistoryRange::Day => "%H:%M",
            HistoryRange::Week | HistoryRange::Month => "%d.%m",
            HistoryRange::Year => "%m.%Y",
        };
        local(at).format(format).to_string()
    }

    fn moment(&self, at: u64) -> String {
        let format = match self.range {
            HistoryRange::Year => "%d.%m.%Y",
            _ => "%d.%m. %H:%M",
        };
        local(at).format(format).to_string()
    }

    fn draw_all(&self, frame: &mut Frame, pointer: Option<Point>) {
        use iced::advanced::text::Alignment as Side;

        const HEAD: f32 = chart::TOP;
        let size = frame.size();
        let count = self.lines.first().map_or(0, |line| line.values.len());
        let left = 0.0;
        let (width, height) = (size.width, size.height - HEAD - 20.0);
        if width < 40.0 || height < 20.0 || count == 0 {
            return;
        }
        let text = |content, x, y, color, side| canvas::Text {
            content,
            position: Point::new(x, y),
            color,
            size: 12.0.into(),
            font: theme::TEXT,
            align_x: side,
            align_y: iced::alignment::Vertical::Center,
            ..canvas::Text::default()
        };
        for share in [0.0, 0.5, 1.0] {
            let y = HEAD + height * (1.0 - share);
            let grid = Path::line(Point::new(left, y), Point::new(size.width, y));
            let stroke = Stroke::default().with_color(self.ui.grid).with_width(1.0);
            frame.stroke(&grid, stroke);
        }
        let name = amount(self.language, self.metric, self.top);
        frame.fill_text(text(
            name,
            size.width,
            HEAD - 9.0,
            self.ui.text,
            Side::Right,
        ));
        let place = |index: usize| left + width * (index as f32 + 0.5) / count as f32;
        let time = |index: usize| self.since + index as u64 * self.step;
        let marks: u64 = 4;
        for mark in 0..=marks {
            let share = mark as f32 / marks as f32;
            let at = self.since + self.step * count as u64 * mark / marks;
            let side = match mark {
                0 => Side::Left,
                mark if mark == marks => Side::Right,
                _ => Side::Center,
            };
            let y = HEAD + height + 12.0;
            let name = self.mark(at);
            frame.fill_text(text(name, left + width * share, y, self.ui.text, side));
        }
        let level = |value: f32| HEAD + height * (1.0 - (value / self.top).clamp(0.0, 1.0));
        // The first one is the most important, so that it covers the others.
        for (order, line) in self.lines.iter().enumerate().rev() {
            for part in parts(&line.values) {
                let points: Vec<Point> = part
                    .iter()
                    .map(|(index, value)| Point::new(place(*index), level(*value)))
                    .collect();
                let (Some(first), Some(last)) = (points.first(), points.last()) else {
                    continue;
                };
                if points.len() == 1 {
                    frame.fill(&Path::circle(*first, 1.6), line.color);
                    continue;
                }
                if order == 0 {
                    let area = Path::new(|path| {
                        path.move_to(Point::new(first.x, HEAD + height));
                        points.iter().for_each(|point| path.line_to(*point));
                        path.line_to(Point::new(last.x, HEAD + height));
                        path.close();
                    });
                    frame.fill(&area, faded(line.color, 0.12));
                }
                let curve = Path::new(|path| {
                    path.move_to(*first);
                    points.iter().skip(1).for_each(|point| path.line_to(*point));
                });
                let stroke = chart::stroke(line.color);
                let width = if order == 0 { 2.0 } else { 1.5 };
                frame.stroke(&curve, stroke.with_width(width));
            }
        }

        let Some(pointer) = pointer.filter(|pointer| pointer.x >= left) else {
            return;
        };
        let index = ((pointer.x - left) / width * count as f32) as usize;
        let index = index.min(count - 1);
        let x = place(index);
        let mark = Path::line(Point::new(x, HEAD), Point::new(x, HEAD + height));
        frame.stroke(
            &mark,
            Stroke::default().with_color(faded(self.ui.text, 0.6)),
        );
        let mut lines = vec![(self.moment(time(index)), self.ui.strong)];
        for line in &self.lines {
            let value = line.values.get(index).copied().flatten();
            let name = value.map_or_else(
                || "–".to_owned(),
                |value| amount(self.language, self.metric, value),
            );
            let name = format!("{} {name}", line.name);
            lines.push((name.trim().to_owned(), line.color));
            if let Some(value) = value {
                frame.fill(&Path::circle(Point::new(x, level(value)), 3.0), line.color);
            }
        }
        let longest = lines.iter().map(|(line, _)| line.chars().count()).max();
        let panel = Size::new(
            longest.unwrap_or(0) as f32 * 6.6 + 18.0,
            lines.len() as f32 * 17.0 + 10.0,
        );
        let start = if x > size.width / 2.0 {
            x - panel.width - 9.0
        } else {
            x + 9.0
        };
        let start = Point::new(start, HEAD);
        let shape = Path::rounded_rectangle(start, panel, 8.0.into());
        frame.fill(&shape, self.ui.surface);
        frame.stroke(&shape, Stroke::default().with_color(self.ui.frame));
        for (index, (line, color)) in lines.into_iter().enumerate() {
            let y = start.y + 13.5 + index as f32 * 17.0;
            frame.fill_text(text(line, start.x + 9.0, y, color, Side::Left));
        }
    }
}

/// What belongs together, between times without a value.
fn parts(values: &[Option<f32>]) -> Vec<Vec<(usize, f32)>> {
    let mut parts = Vec::new();
    let mut part = Vec::new();
    for (index, value) in values.iter().enumerate() {
        match value {
            Some(value) => part.push((index, *value)),
            None if part.is_empty() => {}
            None => parts.push(std::mem::take(&mut part)),
        }
    }
    parts.push(part);
    parts
}

impl canvas::Program<app::Message> for Graph {
    type State = ();

    fn update(
        &self,
        (): &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<app::Message>> {
        chart::follow_pointer(event, bounds, cursor)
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
    fn scales_are_round_in_their_unit() {
        assert_eq!(
            amount(Language::En, Metric::Memory, top_of(Metric::Memory, 1700.0)),
            "2.0 GB"
        );
        assert_eq!(
            amount(Language::En, Metric::Memory, top_of(Metric::Memory, 130.0)),
            "200 MB"
        );
        assert_eq!(
            amount(Language::En, Metric::Network, top_of(Metric::Network, 0.0)),
            "10 KB/s"
        );
        let top = top_of(Metric::Disk, 3.4e6);
        assert_eq!(amount(Language::Tr, Metric::Disk, top), "5,0 MB/sn");
        let top = top_of(Metric::Cpu, 0.0);
        assert_eq!(amount(Language::Tr, Metric::Cpu, top), "%10");
    }

    #[test]
    fn gaps_are_not_bridged() {
        let values = [None, Some(1.0), Some(2.0), None, None, Some(3.0)];
        let expected = vec![vec![(1, 1.0), (2, 2.0)], vec![(5, 3.0)]];
        assert_eq!(parts(&values), expected);
        assert_eq!(parts(&[None]), vec![vec![]]);
    }

    #[test]
    fn old_answers_do_not_replace_what_is_shown() {
        let mut past = Past::default();
        let (vm, day) = (Subject::Workload(100), HistoryRange::Day);
        past.update(Message::Loaded(1, vm, day, Ok(HistoryView::default())));
        past.update(Message::Loaded(1, vm, day, Err("no answer".to_owned())));
        assert!(matches!(past.answer(vm, day), Some((_, _, Ok(_)))));
        assert!(past.answer(Subject::Workload(101), day).is_none());
        assert!(past.answer(vm, HistoryRange::Hour).is_none());
        past.update(Message::Loaded(1, Subject::Hosts, day, Err(String::new())));
        assert!(past.answer(Subject::Hosts, day).is_some());
    }
}
