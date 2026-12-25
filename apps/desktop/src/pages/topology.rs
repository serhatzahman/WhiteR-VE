//! Hosts, their workloads, and the networks between them. A workload that is dropped on another
//! host moves there.

use std::collections::BTreeMap;

use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{column, row, space};
use iced::{Alignment, Color, Length, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};
use whiter_core::{FlowVerdict, NicNetwork, Workload, WorkloadStatus};

use crate::app::{self, App};
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::pages::overview::kind_name;
use crate::say;
use crate::theme::{self, Tokens, faded};
use crate::ui::{View, share};

const CHIP: Size = Size::new(172.0, 42.0);
const GAP: f32 = 10.0;
const HEAD: f32 = 62.0;
const NODE_PADDING: f32 = 14.0;
const NETWORK: Size = Size::new(190.0, 46.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Compute,
    Networks,
    Flows,
}

#[derive(Debug, Clone)]
pub enum Message {
    Toggle(Layer, bool),
    Select(u32),
    Drop { vmid: u32, node: String },
}

pub struct Topology {
    hidden: Vec<Layer>,
    cache: canvas::Cache,
}

impl Default for Topology {
    fn default() -> Self {
        Self {
            hidden: vec![Layer::Flows],
            cache: canvas::Cache::new(),
        }
    }
}

impl Topology {
    pub fn repaint(&mut self) {
        self.cache.clear();
    }

    fn shows(&self, layer: Layer) -> bool {
        !self.hidden.contains(&layer)
    }

    /// Returns what has to happen elsewhere.
    pub fn update(&mut self, message: Message) -> Option<app::Message> {
        self.cache.clear();
        match message {
            Message::Toggle(layer, is_shown) => {
                self.hidden.retain(|hidden| *hidden != layer);
                if !is_shown {
                    self.hidden.push(layer);
                }
                None
            }
            Message::Select(vmid) => Some(app::Message::Select(vmid)),
            Message::Drop { vmid, node } => {
                Some(app::Message::Ask(Dialog::Migrate(vmid, Some(node))))
            }
        }
    }
}

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let state = &app.topology;
    let layers = [
        (Layer::Compute, say!(ui, "layer-compute")),
        (Layer::Networks, say!(ui, "layer-networks")),
        (Layer::Flows, say!(ui, "layer-flows")),
    ];
    let mut head = row![
        ui.icon(Icon::Waypoints, 16.0, ui.tokens.accent),
        ui.title(say!(ui, "tab-topology")),
        space::horizontal(),
    ]
    .spacing(14)
    .align_y(Alignment::Center);
    for (layer, name) in layers {
        let toggle = move |is_shown| app::Message::Topology(Message::Toggle(layer, is_shown));
        head = head.push(ui.toggle(name, state.shows(layer), Some(toggle)));
    }
    let scene = Scene::new(app);
    let content: View<'_> = if scene.nodes.is_empty() {
        ui.empty(Icon::Loader, say!(ui, "loading"))
    } else {
        let height = scene.height;
        let canvas = Canvas::new(scene).width(Length::Fill).height(height);
        ui.scroll(canvas).height(Length::Fill).into()
    };
    let hint = if app.can_operate() && app.data.nodes().len() > 1 {
        say!(ui, "topology-hint")
    } else {
        say!(ui, "topology-hint-select")
    };
    let content = column![head, ui.line(), content, ui.small(hint)].spacing(12);
    ui.card(content).height(Length::Fill).into()
}

struct Chip {
    vmid: u32,
    name: String,
    detail: String,
    tone: Color,
    load: Option<f32>,
    networks: Vec<usize>,
    can_move: bool,
}

struct Node {
    name: String,
    detail: String,
    is_online: bool,
    cpu: f32,
    memory: f32,
    chips: Vec<Chip>,
}

/// Decisions of the firewalls about a workload lately.
#[derive(Clone, Copy, Default)]
struct Flows {
    accepted: usize,
    dropped: usize,
}

struct Scene<'a> {
    cache: &'a canvas::Cache,
    tokens: Tokens,
    nodes: Vec<Node>,
    networks: Vec<(String, String)>,
    flows: BTreeMap<u32, Flows>,
    compute: bool,
    columns: usize,
    height: f32,
}

/// Where a host and its workloads are.
struct Placed {
    frame: Rectangle,
    chips: Vec<Rectangle>,
}

fn bridges(workload: &Workload) -> Vec<String> {
    let machines = workload.vm.iter().flat_map(|vm| &vm.nics);
    let machines = machines.filter_map(|nic| match &nic.network {
        NicNetwork::Bridge { bridge, .. } => Some(bridge.clone()),
        _ => None,
    });
    let containers = workload
        .container
        .iter()
        .flat_map(|container| &container.nics);
    machines
        .chain(containers.map(|nic| nic.bridge.clone()))
        .collect()
}

impl<'a> Scene<'a> {
    fn new(app: &'a App) -> Self {
        let ui = app.ui();
        let state = &app.topology;
        let shows_networks = state.shows(Layer::Networks);
        let shown = || {
            let all = app.data.workloads.all().iter();
            all.filter(|workload| app.shows(&workload.project_id))
        };
        let mut networks: Vec<(String, String)> = Vec::new();
        if shows_networks {
            for known in app.data.networks.all() {
                let address = known.network.address.as_ref().map(ToString::to_string);
                let detail = address.unwrap_or_else(|| known.network.description.clone());
                networks.push((known.network.name.clone(), detail));
            }
            // Those that exist without the cluster.
            for bridge in shown().flat_map(bridges) {
                if !networks.iter().any(|(name, _)| *name == bridge) {
                    networks.push((bridge, String::new()));
                }
            }
        }
        let mut flows: BTreeMap<u32, Flows> = BTreeMap::new();
        if state.shows(Layer::Flows) {
            for flow in &app.data.live.flows {
                let known = flows.entry(flow.event.vmid).or_default();
                match flow.event.verdict {
                    FlowVerdict::Accept => known.accepted += 1,
                    FlowVerdict::Drop => known.dropped += 1,
                }
            }
        }
        let overview = app.data.cluster.value.as_ref();
        let nodes = app.data.nodes().iter().map(|node| {
            let mut chips: Vec<Chip> = shown()
                .filter(|workload| workload.node == node.name)
                .map(|workload| {
                    let usage = app.data.live.usage.get(&workload.vmid);
                    let (tone, _) = super::overview::status(ui, workload.status);
                    let own = bridges(workload);
                    let own = networks
                        .iter()
                        .enumerate()
                        .filter(|(_, (name, _))| own.contains(name));
                    Chip {
                        vmid: workload.vmid,
                        name: workload.name.clone(),
                        detail: format!("{} {}", kind_name(workload.kind), workload.vmid),
                        tone: ui.tone(tone),
                        load: usage.map(|usage| usage.cpu_pct / 100.0),
                        networks: own.map(|(index, _)| index).collect(),
                        can_move: app.can_operate()
                            && workload.migration.is_none()
                            && workload.status != WorkloadStatus::Migrating,
                    }
                })
                .collect();
            chips.sort_by_key(|chip| chip.vmid);
            let known =
                overview.and_then(|all| all.nodes.iter().find(|one| one.node.name == node.name));
            let used = share(node.memory_used_mib as f64, node.memory_total_mib as f64);
            Node {
                name: node.name.clone(),
                detail: format!("CPU {:.0}%   RAM {:.0}%", node.cpu_usage_pct, used * 100.0),
                is_online: known.is_none_or(|known| known.online) && !node.maintenance_mode,
                cpu: node.cpu_usage_pct / 100.0,
                memory: used,
                chips,
            }
        });
        let nodes: Vec<Node> = nodes.collect();
        // Two or three workloads next to each other, depending on how many hosts there are.
        let columns = match nodes.len() {
            0 | 1 => 6,
            2 => 3,
            3 => 2,
            _ => 1,
        };
        let mut scene = Self {
            cache: &state.cache,
            tokens: ui.tokens,
            nodes,
            networks,
            flows,
            compute: state.shows(Layer::Compute),
            columns,
            height: 0.0,
        };
        let bottom = scene
            .place(1200.0)
            .into_iter()
            .map(|placed| placed.frame.y + placed.frame.height);
        let bottom = bottom.fold(0.0, f32::max);
        let networks = if scene.networks.is_empty() {
            0.0
        } else {
            140.0
        };
        scene.height = (bottom + networks + 20.0).max(420.0);
        scene
    }

    fn place(&self, width: f32) -> Vec<Placed> {
        let node_width =
            CHIP.width * self.columns as f32 + GAP * (self.columns - 1) as f32 + NODE_PADDING * 2.0;
        let gap = 34.0;
        let per_row = (((width + gap) / (node_width + gap)).floor() as usize).max(1);
        let used = self.nodes.len().min(per_row) as f32;
        let left = ((width - used * node_width - (used - 1.0) * gap) / 2.0).max(4.0);
        let mut top = 10.0;
        let mut placed = Vec::new();
        for nodes in self.nodes.chunks(per_row) {
            let mut lowest: f32 = 0.0;
            for (index, node) in nodes.iter().enumerate() {
                let origin = Point::new(left + index as f32 * (node_width + gap), top);
                let shown = if self.compute { node.chips.len() } else { 0 };
                let rows = shown.div_ceil(self.columns).max(1);
                let height = HEAD + rows as f32 * (CHIP.height + GAP) + NODE_PADDING - GAP;
                let chips = (0..shown).map(|chip| {
                    let column = (chip % self.columns) as f32;
                    let row = (chip / self.columns) as f32;
                    let place = Vector::new(
                        NODE_PADDING + column * (CHIP.width + GAP),
                        HEAD + row * (CHIP.height + GAP),
                    );
                    Rectangle::new(origin + place, CHIP)
                });
                placed.push(Placed {
                    frame: Rectangle::new(origin, Size::new(node_width, height)),
                    chips: chips.collect(),
                });
                lowest = lowest.max(height);
            }
            top += lowest + gap;
        }
        placed
    }

    fn place_networks(&self, size: Size, bottom: f32) -> Vec<Rectangle> {
        let count = self.networks.len() as f32;
        let gap = 26.0;
        let width = count * NETWORK.width + (count - 1.0) * gap;
        let scale = (size.width / width.max(1.0)).min(1.0);
        let left = (size.width - width * scale) / 2.0;
        let places = (0..self.networks.len()).map(|index| {
            let x = left + index as f32 * (NETWORK.width + gap) * scale;
            let size = Size::new(NETWORK.width * scale, NETWORK.height);
            Rectangle::new(Point::new(x, bottom + 74.0), size)
        });
        places.collect()
    }

    /// Workload below the pointer with its host.
    fn chip_at(&self, places: &[Placed], pointer: Point) -> Option<(usize, usize)> {
        places.iter().enumerate().find_map(|(node, placed)| {
            let chip = placed
                .chips
                .iter()
                .position(|chip| chip.contains(pointer))?;
            Some((node, chip))
        })
    }

    fn text(&self, frame: &mut Frame, content: String, at: Point, size: f32, color: Color) {
        let font = if size > 11.5 {
            theme::MEDIUM
        } else {
            theme::TEXT
        };
        frame.fill_text(canvas::Text {
            content,
            position: at,
            color,
            size: size.into(),
            font,
            align_y: iced::alignment::Vertical::Center,
            ..canvas::Text::default()
        });
    }

    fn frame(&self, frame: &mut Frame, area: Rectangle, radius: f32, fill: Color, line: Color) {
        let path = Path::rounded_rectangle(area.position(), area.size(), radius.into());
        frame.fill(&path, fill);
        frame.stroke(&path, Stroke::default().with_color(line).with_width(1.0));
    }

    fn bar(&self, frame: &mut Frame, at: Point, width: f32, share: f32) {
        let track = Path::rounded_rectangle(at, Size::new(width, 3.0), 1.5.into());
        frame.fill(&track, self.tokens.border);
        let share = share.clamp(0.0, 1.0);
        if share > 0.0 {
            let done = Size::new((width * share).max(3.0), 3.0);
            let done = Path::rounded_rectangle(at, done, 1.5.into());
            frame.fill(&done, self.tokens.load(share));
        }
    }

    fn draw_chip(&self, frame: &mut Frame, chip: &Chip, area: Rectangle, is_hot: bool) {
        let tokens = &self.tokens;
        let line = if is_hot { tokens.accent } else { tokens.border };
        self.frame(frame, area, 8.0, tokens.elevated, line);
        let dot = Point::new(area.x + 13.0, area.y + 14.0);
        frame.fill(&Path::circle(dot, 3.5), chip.tone);
        let name: String = if chip.name.chars().count() > 19 {
            chip.name.chars().take(18).chain(['…']).collect()
        } else {
            chip.name.clone()
        };
        self.text(
            frame,
            name,
            Point::new(area.x + 23.0, area.y + 14.0),
            12.0,
            tokens.text,
        );
        let detail = Point::new(area.x + 23.0, area.y + 29.0);
        self.text(frame, chip.detail.clone(), detail, 10.5, tokens.muted);
        if let Some(load) = chip.load {
            self.bar(frame, Point::new(area.x + 104.0, area.y + 28.0), 56.0, load);
        }
        if let Some(flows) = self.flows.get(&chip.vmid) {
            let right = area.x + area.width - 8.0;
            let mut mark = |x: f32, count: usize, color: Color| {
                if count > 0 {
                    frame.fill(&Path::circle(Point::new(x, area.y), 9.0), color);
                    frame.fill_text(canvas::Text {
                        content: count.min(99).to_string(),
                        position: Point::new(x, area.y),
                        color: Color::WHITE,
                        size: 9.5.into(),
                        font: theme::MONO_STRONG,
                        align_x: iced::advanced::text::Alignment::Center,
                        align_y: iced::alignment::Vertical::Center,
                        ..canvas::Text::default()
                    });
                }
            };
            mark(right - 20.0, flows.accepted, faded(tokens.ok, 1.0));
            mark(right, flows.dropped, faded(tokens.err, 1.0));
        }
    }

    fn draw_all(&self, frame: &mut Frame) {
        let tokens = &self.tokens;
        let places = self.place(frame.width());
        let bottom = places
            .iter()
            .map(|placed| placed.frame.y + placed.frame.height);
        let bottom = bottom.fold(0.0, f32::max);
        let networks = self.place_networks(frame.size(), bottom);
        for (node, placed) in self.nodes.iter().zip(&places) {
            let area = placed.frame;
            // Lines first, so that everything else covers them.
            for (chip, own) in node.chips.iter().zip(&placed.chips) {
                for network in chip.networks.iter().filter_map(|at| networks.get(*at)) {
                    let from = Point::new(own.center_x(), own.y + own.height);
                    let to = Point::new(network.center_x(), network.y);
                    let middle = (area.y + area.height + to.y) / 2.0;
                    let curve = Path::new(|path| {
                        path.move_to(from);
                        path.bezier_curve_to(
                            Point::new(from.x, middle),
                            Point::new(to.x, middle),
                            to,
                        );
                    });
                    let color = faded(tokens.accent, 0.28);
                    frame.stroke(&curve, Stroke::default().with_color(color).with_width(1.2));
                }
            }
        }
        for (node, placed) in self.nodes.iter().zip(&places) {
            let area = placed.frame;
            let fill = faded(
                tokens.surface,
                if self.networks.is_empty() { 1.0 } else { 0.6 },
            );
            self.frame(frame, area, 12.0, fill, tokens.platinum);
            let color = if node.is_online {
                tokens.ok
            } else {
                tokens.warn
            };
            frame.fill(
                &Path::circle(Point::new(area.x + 20.0, area.y + 21.0), 4.0),
                color,
            );
            let name = Point::new(area.x + 32.0, area.y + 21.0);
            self.text(frame, node.name.clone(), name, 14.0, tokens.text);
            let detail = Point::new(area.x + 14.0, area.y + 43.0);
            if area.width > 260.0 {
                self.text(frame, node.detail.clone(), detail, 10.5, tokens.muted);
                let right = area.x + area.width - NODE_PADDING;
                self.bar(
                    frame,
                    Point::new(right - 150.0, area.y + 36.0),
                    150.0,
                    node.cpu,
                );
                self.bar(
                    frame,
                    Point::new(right - 150.0, area.y + 46.0),
                    150.0,
                    node.memory,
                );
            } else {
                self.text(frame, node.detail.clone(), detail, 10.5, tokens.muted);
            }
            for (chip, area) in node.chips.iter().zip(&placed.chips) {
                self.draw_chip(frame, chip, *area, false);
            }
        }
        for ((name, detail), area) in self.networks.iter().zip(&networks) {
            self.frame(
                frame,
                *area,
                10.0,
                tokens.surface,
                faded(tokens.accent, 0.5),
            );
            let has_detail = !detail.is_empty();
            let y = area.y + if has_detail { 16.0 } else { area.height / 2.0 };
            self.text(
                frame,
                name.clone(),
                Point::new(area.x + 14.0, y),
                12.5,
                tokens.text,
            );
            if has_detail {
                let detail: String = detail.chars().take(28).collect();
                let at = Point::new(area.x + 14.0, area.y + 32.0);
                self.text(frame, detail, at, 10.5, tokens.muted);
            }
        }
    }
}

/// A workload that is held with the mouse.
#[derive(Default)]
pub struct Drag {
    held: Option<Held>,
}

struct Held {
    node: usize,
    chip: usize,
    from: Point,
    is_moving: bool,
}

impl canvas::Program<app::Message> for Scene<'_> {
    type State = Drag;

    fn update(
        &self,
        state: &mut Drag,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<app::Message>> {
        let canvas::Event::Mouse(event) = event else {
            return None;
        };
        let pointer = cursor.position_in(bounds);
        match event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let pointer = pointer?;
                let (node, chip) = self.chip_at(&self.place(bounds.width), pointer)?;
                state.held = Some(Held {
                    node,
                    chip,
                    from: pointer,
                    is_moving: false,
                });
                Some(canvas::Action::capture())
            }
            mouse::Event::CursorMoved { .. } => {
                if let (Some(held), Some(pointer)) = (&mut state.held, pointer) {
                    let chip = self
                        .nodes
                        .get(held.node)
                        .and_then(|node| node.chips.get(held.chip));
                    let can_move = chip.is_some_and(|chip| chip.can_move) && self.nodes.len() > 1;
                    held.is_moving |= can_move && pointer.distance(held.from) > 6.0;
                }
                pointer.map(|_| canvas::Action::request_redraw())
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                let held = state.held.take()?;
                let vmid = self.nodes.get(held.node)?.chips.get(held.chip)?.vmid;
                let message = if held.is_moving {
                    let pointer = pointer?;
                    let places = self.place(bounds.width);
                    let to = places
                        .iter()
                        .position(|placed| placed.frame.contains(pointer));
                    let to = to.filter(|to| *to != held.node)?;
                    let node = self.nodes.get(to)?.name.clone();
                    Message::Drop { vmid, node }
                } else {
                    Message::Select(vmid)
                };
                Some(canvas::Action::publish(app::Message::Topology(message)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &Drag,
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let base = self
            .cache
            .draw(renderer, bounds.size(), |frame| self.draw_all(frame));
        let mut top = Frame::new(renderer, bounds.size());
        if let Some(pointer) = cursor.position_in(bounds) {
            let places = self.place(bounds.width);
            let held = state.held.as_ref().filter(|held| held.is_moving);
            if let Some(held) = held {
                let target = places
                    .iter()
                    .enumerate()
                    .find(|(_, one)| one.frame.contains(pointer));
                if let Some((_, target)) = target.filter(|(index, _)| *index != held.node) {
                    let area = target.frame;
                    let path = Path::rounded_rectangle(area.position(), area.size(), 12.0.into());
                    top.fill(&path, faded(self.tokens.accent, 0.08));
                    let line = Stroke::default()
                        .with_color(self.tokens.accent)
                        .with_width(2.0);
                    top.stroke(&path, line);
                }
                let chip = self
                    .nodes
                    .get(held.node)
                    .and_then(|node| node.chips.get(held.chip));
                if let Some(chip) = chip {
                    let at = pointer - Vector::new(CHIP.width / 2.0, CHIP.height / 2.0);
                    self.draw_chip(&mut top, chip, Rectangle::new(at, CHIP), true);
                }
            } else if let Some((node, chip)) = self.chip_at(&places, pointer) {
                let area = places.get(node).and_then(|placed| placed.chips.get(chip));
                let chip = self.nodes.get(node).and_then(|node| node.chips.get(chip));
                if let (Some(area), Some(chip)) = (area, chip) {
                    self.draw_chip(&mut top, chip, *area, true);
                }
            }
        }
        vec![base, top.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &Drag,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let Some(pointer) = cursor.position_in(bounds) else {
            return mouse::Interaction::default();
        };
        if state.held.as_ref().is_some_and(|held| held.is_moving) {
            return mouse::Interaction::Grabbing;
        }
        match self.chip_at(&self.place(bounds.width), pointer) {
            Some(_) => mouse::Interaction::Grab,
            None => mouse::Interaction::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use iced::widget::canvas::Program;

    use super::*;

    fn press(event: mouse::Event) -> canvas::Event {
        canvas::Event::Mouse(event)
    }

    #[test]
    fn a_workload_is_dropped_on_another_host() -> Result<(), &'static str> {
        let app = crate::sample::app();
        let scene = Scene::new(&app);
        let bounds = Rectangle::with_size(Size::new(1300.0, scene.height));
        let places = scene.place(bounds.width);
        let (first, second) = match places.as_slice() {
            [first, second, ..] => (first, second),
            _ => return Err("two hosts are needed"),
        };
        let chip = first.chips.first().ok_or("a workload is needed")?;
        let vmid = scene
            .nodes
            .first()
            .and_then(|node| node.chips.first())
            .map(|chip| chip.vmid);
        let vmid = vmid.ok_or("a workload is needed")?;
        let mut state = Drag::default();
        let mut send = |event, at: Point| {
            let action = scene.update(
                &mut state,
                &press(event),
                bounds,
                mouse::Cursor::Available(at),
            );
            action.and_then(|action| action.into_inner().0)
        };
        let (down, up) = (
            mouse::Event::ButtonPressed(mouse::Button::Left),
            mouse::Event::ButtonReleased(mouse::Button::Left),
        );
        let moved = |position| mouse::Event::CursorMoved { position };
        // Without a movement it is only selected.
        send(down, chip.center());
        let selected = send(up, chip.center());
        assert!(matches!(
            selected,
            Some(app::Message::Topology(Message::Select(chosen))) if chosen == vmid
        ));
        send(down, chip.center());
        send(moved(second.frame.center()), second.frame.center());
        let dropped = send(up, second.frame.center());
        let Some(app::Message::Topology(Message::Drop { vmid: chosen, node })) = dropped else {
            return Err("it has not moved");
        };
        assert_eq!(
            (chosen, Some(&node)),
            (vmid, scene.nodes.get(1).map(|node| &node.name))
        );
        // Back to where it was means nothing.
        send(down, chip.center());
        send(moved(second.frame.center()), second.frame.center());
        assert!(send(up, first.frame.center()).is_none());
        Ok(())
    }
}
