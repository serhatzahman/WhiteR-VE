//! Where everything on the map is, and how it is drawn: a row for every network, a column for
//! every host.

use std::collections::HashSet;
use std::rc::Rc;

use iced::advanced::text::Alignment as Side;
use iced::widget::canvas::{self, Frame, Geometry, LineDash, Path, Stroke};
use iced::{Color, Font, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};
use whiter_core::{Workload, WorkloadStatus};

use super::Message;
use super::survey::{Key, Link, Survey, links};
use crate::app::{self, App};
use crate::icons::Icon;
use crate::pages::overview::condition;
use crate::pages::workload::{is_template, kind_icon, status};
use crate::say;
use crate::theme::{self, Tokens, faded};
use crate::ui::{CONTROL_RADIUS, RADIUS, Tone, Ui, share, width_of};

/// Room for the frame of what is chosen.
const EDGE: f32 = 1.0;
/// The name of a host with its state, and the names of the columns beside it.
const HEAD: f32 = 56.0;
/// Between two hosts.
const HOST_GAP: f32 = 12.0;
/// Between two rows.
const ROW_GAP: f32 = 26.0;
/// The name of a network, and what is outside.
const PLATE: f32 = 32.0;
const PLATE_RADIUS: f32 = 4.0;
const CHIP: f32 = 32.0;
const CHIP_GAP: f32 = 8.0;
/// Before the name of a workload, and behind what follows it.
const CHIP_LEFT: f32 = 36.0;
const CHIP_RIGHT: f32 = 12.0;
/// From the edge of a host to the line that leads down to its workloads.
const DROP: f32 = 16.0;
/// Between that line and the workloads, and between them and the other edge.
const INSET: f32 = 14.0;
/// From the line of a network down to the workloads.
const BELOW: f32 = 30.0;
const WORDS: f32 = 18.0;
/// More than these in one place are only shown when asked for.
const MANY: usize = 18;
const FEW_MORE: usize = 4;
/// What does not belong to the choice.
const FAINT: f32 = 0.32;

pub struct Chip {
    pub vmid: u32,
    host: String,
    icon: Icon,
    name: String,
    /// What it does, if it does not simply run.
    value: String,
    tone: Color,
    /// A ring instead of a dot.
    is_off: bool,
    /// Its other networks.
    ports: Vec<Color>,
    is_published: bool,
    is_isolated: bool,
    can_move: bool,
}

impl Chip {
    /// What stands behind the name.
    fn beside(&self) -> f32 {
        let value = if self.value.is_empty() {
            0.0
        } else {
            width_of(&self.value, 13.0, theme::TEXT) + 7.0
        };
        let globe = if self.is_published { 22.0 } else { 0.0 };
        self.ports.len() as f32 * 15.0 + globe + 18.0 + value
    }
}

/// How something on the map looks.
enum Look {
    Outside {
        icon: Icon,
        name: String,
        about: String,
    },
    Network {
        name: String,
        /// What is known about it, below its name.
        lines: Vec<(String, Color)>,
        color: Color,
    },
    /// A row that is not a network of the cluster.
    Lane {
        name: String,
        lines: Vec<(String, Color)>,
    },
    Host {
        name: String,
        tone: Tone,
        state: String,
        /// Names, values, and shares.
        load: Vec<(String, String, f32)>,
    },
    Chip(Chip),
    /// Shows the rest of a lane.
    More(String),
    /// Something that every host has, which is not a workload.
    Note(String),
}

impl Look {
    /// How wide it wishes to be, with a little room to spare: rounding must not cut a name.
    fn width(&self) -> f32 {
        let strong = |words: &str| width_of(words, 14.0, theme::MEDIUM);
        2.0 + match self {
            Self::Outside { name, about, .. } => {
                CHIP_LEFT + strong(name) + 7.0 + width_of(about, 13.0, theme::TEXT) + CHIP_RIGHT
            }
            Self::Network { name, .. } | Self::Lane { name, .. } => strong(name) + 22.0,
            Self::Chip(chip) => CHIP_LEFT + strong(&chip.name) + chip.beside() + CHIP_RIGHT,
            Self::More(name) => width_of(name, 13.0, theme::MEDIUM) + 24.0,
            Self::Note(name) => CHIP_LEFT + strong(name) + CHIP_RIGHT,
            Self::Host { .. } => 0.0,
        }
    }

    fn lines(&self) -> usize {
        match self {
            Self::Network { lines, .. } | Self::Lane { lines, .. } => lines.len(),
            _ => 0,
        }
    }
}

struct Item {
    key: Key,
    area: Rectangle,
    look: Look,
}

impl Item {
    fn can_be_chosen(&self) -> bool {
        !matches!(self.look, Look::Lane { .. } | Look::Note(_))
    }
}

/// A network on its way from what is outside to the hosts, or down to the workloads of one host.
struct Line {
    /// It is as clear as the clearest of them.
    keys: Vec<Key>,
    points: Vec<Point>,
    color: Color,
    is_dashed: bool,
}

impl Line {
    fn path(&self) -> Path {
        Path::new(|path| {
            for (index, point) in self.points.iter().enumerate() {
                if index == 0 {
                    path.move_to(*point);
                } else {
                    path.line_to(*point);
                }
            }
        })
    }
}

struct Frames {
    name: String,
    area: Rectangle,
    /// Instead of workloads.
    note: Option<String>,
}

/// One row of the map.
struct Row {
    /// What the workloads of this row use. The row of the VPNs has none.
    link: Option<Link>,
    key: Key,
    look: Look,
    color: Color,
    is_dashed: bool,
    /// Whether a line connects what is in it.
    has_wire: bool,
    outside: Vec<(Key, Look)>,
}

pub struct Scene<'a> {
    cache: &'a canvas::Cache,
    tokens: Tokens,
    titles: Vec<(f32, String)>,
    hosts: Vec<Frames>,
    items: Vec<Item>,
    lines: Vec<Line>,
    /// What belongs to the choice, if there is one.
    lit: Option<HashSet<Key>>,
    chosen: Option<Key>,
    pub height: f32,
}

/// Where the columns begin, and how wide they are.
struct Columns {
    outside: (f32, f32),
    networks: (f32, f32),
    hosts: Vec<(f32, f32)>,
}

impl Columns {
    fn new(width: f32, hosts: usize) -> Self {
        let (first, second, gap) = if width < 900.0 {
            (124.0, 128.0, 22.0)
        } else {
            (170.0, 168.0, 30.0)
        };
        let networks = EDGE + first + gap;
        let start = networks + second + 16.0;
        let count = hosts.max(1) as f32;
        let each = (width - EDGE - start - HOST_GAP * (count - 1.0)) / count;
        // With many hosts the names are cut before the columns overlap.
        let each = each.max(150.0).round();
        let hosts = (0..hosts).map(|index| {
            let x = start + index as f32 * (each + HOST_GAP);
            (x.round(), each)
        });
        Self {
            outside: (EDGE, first),
            networks: (networks, second),
            hosts: hosts.collect(),
        }
    }
}

/// As much of a text as there is room for.
fn fit(content: &str, size: f32, font: Font, width: f32) -> String {
    if width_of(content, size, font) <= width {
        return content.to_owned();
    }
    let letters: Vec<char> = content.chars().collect();
    let short = |count: usize| {
        let start: String = letters.iter().take(count).collect();
        format!("{}…", start.trim_end())
    };
    let (mut fits, mut too_long) = (0, letters.len());
    while fits + 1 < too_long {
        let middle = fits.midpoint(too_long);
        if width_of(&short(middle), size, font) <= width {
            fits = middle;
        } else {
            too_long = middle;
        }
    }
    short(fits)
}

pub fn segment_name(ui: Ui<'_>, network: Option<&whiter_client::NetworkState>) -> String {
    use whiter_core::Segment;
    match network.map(|known| &known.network.segment) {
        None => say!(ui, "network-other"),
        Some(Segment::Internal) => say!(ui, "segment-internal"),
        Some(Segment::Uplink { interface }) => {
            format!("{}, {interface}", say!(ui, "segment-uplink"))
        }
        Some(Segment::Vlan { interface, vlan }) => format!("VLAN {vlan}, {interface}"),
        Some(Segment::Vxlan { vni, .. }) => format!("VXLAN {vni}"),
    }
}

pub fn link_name(ui: Ui<'_>, link: &Link) -> String {
    match link {
        Link::Network(name) => name.clone(),
        Link::Host => say!(ui, "through-host"),
        Link::Nowhere => say!(ui, "network-isolated"),
    }
}

impl<'a> Scene<'a> {
    pub fn new(
        app: &'a App,
        map: &Survey<'_>,
        lit: Option<HashSet<Key>>,
        expanded: &HashSet<(String, Link)>,
        width: f32,
    ) -> Self {
        let ui = app.ui();
        let columns = Columns::new(width, map.hosts.len());
        let mut scene = Self {
            cache: &app.topology.cache,
            tokens: ui.tokens,
            titles: vec![
                (columns.outside.0, say!(ui, "map-outside")),
                (columns.networks.0, say!(ui, "networks")),
            ],
            hosts: Vec::new(),
            items: Vec::new(),
            lines: Vec::new(),
            lit,
            chosen: app.topology.chosen.clone(),
            height: 0.0,
        };
        scene.place_heads(app, map, &columns);
        let mut top = HEAD + 10.0;
        for row in scene.rows(ui, map) {
            top = scene.place_row(app, map, expanded, &columns, row, top) + ROW_GAP;
        }
        let end = top - ROW_GAP + 20.0;
        for (host, (x, width)) in map.hosts.iter().zip(&columns.hosts) {
            let size = Size::new(*width, end - EDGE);
            scene.hosts.push(Frames {
                name: host.name().to_owned(),
                area: Rectangle::new(Point::new(*x, EDGE), size),
                note: host.lanes.is_empty().then(|| say!(ui, "host-empty")),
            });
        }
        scene.height = end + EDGE;
        scene
    }

    fn color_of(&self, map: &Survey<'_>, network: &str) -> Color {
        let index = map.networks.iter().position(|one| one.name == network);
        let color = index.and_then(|index| self.tokens.networks.get(index));
        color.copied().unwrap_or(self.tokens.muted)
    }

    /// The names of the hosts, at the top of their columns.
    fn place_heads(&mut self, app: &App, map: &Survey<'_>, columns: &Columns) {
        let ui = app.ui();
        for (host, (x, width)) in map.hosts.iter().zip(&columns.hosts) {
            let name = host.name().to_owned();
            let (tone, state) = condition(ui, host.known);
            let live = app.data.nodes().iter().find(|live| live.name == name);
            let live = live.filter(|_| host.known.online);
            let load = live.map_or_else(Vec::new, |live| {
                let memory = share(live.memory_used_mib as f64, live.memory_total_mib as f64);
                vec![
                    (
                        say!(ui, "processor"),
                        ui.percent(live.cpu_usage_pct),
                        live.cpu_usage_pct / 100.0,
                    ),
                    (say!(ui, "memory"), ui.percent(memory * 100.0), memory),
                ]
            });
            self.items.push(Item {
                key: Key::Host(name.clone()),
                area: Rectangle::new(Point::new(*x, EDGE), Size::new(*width, HEAD - EDGE)),
                look: Look::Host {
                    name,
                    tone,
                    state,
                    load,
                },
            });
        }
    }

    /// The networks, then what does without one, then the ways in from outside.
    fn rows(&self, ui: Ui<'_>, map: &Survey<'_>) -> Vec<Row> {
        let tokens = self.tokens;
        let mut rows: Vec<Row> = Vec::new();
        for network in &map.networks {
            let about = network.about;
            let known = about.map(|about| &about.network);
            let marks = [
                (known.is_some_and(|one| one.nat), "NAT"),
                (known.is_some_and(|one| one.dhcp.is_some()), "DHCP"),
                (known.is_some_and(|one| one.vlan_aware), "VLAN"),
            ];
            let marks = marks.into_iter().filter(|(is_so, _)| *is_so);
            let marks: Vec<_> = marks.map(|(_, name)| name).collect();
            let address = known.and_then(|one| one.address.as_ref());
            let first = address.map_or_else(|| segment_name(ui, about), ToString::to_string);
            let mut lines = vec![(first, tokens.muted)];
            if !marks.is_empty() {
                lines.push((marks.join(", "), tokens.muted));
            }
            if network.is_broken() {
                lines.push((say!(ui, "inactive"), tokens.err));
            }
            let cards = map.cards.iter();
            let cards = cards.filter(|card| card.networks.contains(&network.name));
            let outside = cards.map(|card| {
                let (icon, about) = if card.is_tunnel {
                    (Icon::ArrowRightLeft, say!(ui, "map-tunnel"))
                } else {
                    (Icon::Plug, say!(ui, "map-card"))
                };
                let name = card.name.clone();
                (Key::Card(name.clone()), Look::Outside { icon, name, about })
            });
            let color = self.color_of(map, &network.name);
            rows.push(Row {
                link: Some(Link::Network(network.name.clone())),
                key: Key::Network(network.name.clone()),
                look: Look::Network {
                    name: network.name.clone(),
                    lines,
                    color,
                },
                color,
                is_dashed: network.is_broken(),
                has_wire: true,
                outside: outside.collect(),
            });
        }
        let others = [
            (Link::Host, say!(ui, "map-shared-about"), true),
            (Link::Nowhere, say!(ui, "map-isolated-about"), false),
        ];
        for (link, about, has_wire) in others {
            let mut lanes = map.hosts.iter().flat_map(|host| &host.lanes);
            if !lanes.any(|(known, _)| *known == link) {
                continue;
            }
            rows.push(Row {
                key: Key::Lane(String::new(), link.clone()),
                look: Look::Lane {
                    name: link_name(ui, &link),
                    lines: vec![(about, tokens.muted)],
                },
                link: Some(link),
                color: tokens.muted,
                is_dashed: false,
                has_wire,
                outside: Vec::new(),
            });
        }
        if !map.ways.is_empty() {
            let outside = map.ways.iter().map(|way| {
                let look = Look::Outside {
                    icon: Icon::Lock,
                    name: way.name.clone(),
                    about: say!(ui, "map-devices", count = way.devices),
                };
                (Key::Way(way.name.clone()), look)
            });
            let is_fine = map.ways.iter().all(|way| way.tone == Tone::Ok);
            rows.push(Row {
                link: None,
                key: Key::Lane("*".to_owned(), Link::Host),
                look: Look::Lane {
                    name: say!(ui, "map-management"),
                    lines: vec![(say!(ui, "map-management-about"), tokens.muted)],
                },
                color: if is_fine { tokens.muted } else { tokens.warn },
                is_dashed: true,
                has_wire: true,
                outside: outside.collect(),
            });
        }
        rows
    }

    /// What a host has in a row, with the keys that light the line down to it.
    fn cell(
        &self,
        app: &App,
        map: &Survey<'_>,
        expanded: &HashSet<(String, Link)>,
        row: &Row,
        host: &super::survey::Host<'_>,
    ) -> (Vec<(Key, Look)>, Vec<Key>) {
        let ui = app.ui();
        let name = host.name().to_owned();
        let Some(link) = &row.link else {
            let ways = map.ways.iter().filter(|way| way.host == name);
            let ways: Vec<Key> = ways.map(|way| Key::Way(way.name.clone())).collect();
            if ways.is_empty() {
                return (Vec::new(), ways);
            }
            let note = Look::Note(say!(ui, "map-web-ui"));
            return (vec![(Key::Host(name), note)], ways);
        };
        let here = host.lanes.iter().find(|(known, _)| known == link);
        let here = here.map_or(&[][..], |(_, here)| here.as_slice());
        if here.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let key = Key::Lane(name.clone(), link.clone());
        let is_short = here.len() > MANY + FEW_MORE
            && !expanded.contains(&(name, link.clone()))
            && app.topology.search.trim().is_empty();
        let shown = if is_short { MANY } else { here.len() };
        let looks = here.iter().take(shown).map(|one| {
            let chip = self.chip(app, map, one);
            (Key::Workload(one.vmid), Look::Chip(chip))
        });
        let mut looks: Vec<(Key, Look)> = looks.collect();
        if is_short {
            let rest = say!(ui, "map-more", count = here.len() - shown);
            looks.push((key.clone(), Look::More(rest)));
        }
        (looks, vec![key])
    }

    /// Returns where the row ends.
    fn place_row(
        &mut self,
        app: &App,
        map: &Survey<'_>,
        expanded: &HashSet<(String, Link)>,
        columns: &Columns,
        row: Row,
        top: f32,
    ) -> f32 {
        let wire = top + PLATE / 2.0;
        let mut bottom = top + PLATE + 6.0 + row.look.lines() as f32 * WORDS;
        let mut lines: Vec<Line> = Vec::new();
        let line = |keys: Vec<Key>, points: Vec<Point>| Line {
            keys,
            points,
            color: row.color,
            is_dashed: row.is_dashed,
        };
        // Everything that lights the line of the row.
        let mut users: Vec<Key> = Vec::new();
        for (host, (x, width)) in map.hosts.iter().zip(&columns.hosts) {
            let (looks, keys) = self.cell(app, map, expanded, &row, host);
            if looks.is_empty() {
                continue;
            }
            let (left, right) = (x + DROP + INSET, x + width - INSET);
            let (mut at, mut line_top) = (left, wire + BELOW);
            for (key, look) in looks {
                let wish = look.width().min(right - left);
                if at > left && at + wish > right {
                    at = left;
                    line_top += CHIP + CHIP_GAP;
                }
                let area = Rectangle::new(Point::new(at, line_top), Size::new(wish, CHIP));
                self.items.push(Item { key, area, look });
                at += wish + CHIP_GAP;
            }
            let end = line_top + CHIP;
            bottom = bottom.max(end);
            let drop = x + DROP;
            users.extend(keys.iter().cloned());
            lines.push(line(
                keys,
                vec![Point::new(drop, wire), Point::new(drop, end)],
            ));
        }
        let mut start = columns.networks.0;
        let turn = columns.outside.0 + columns.outside.1 + 12.0;
        for (index, (key, look)) in row.outside.into_iter().enumerate() {
            let width = look.width().min(columns.outside.1);
            let place = Point::new(columns.outside.0, top + index as f32 * (PLATE + 8.0));
            let area = Rectangle::new(place, Size::new(width, PLATE));
            let end = Point::new(area.x + area.width, area.center_y());
            if index == 0 {
                start = end.x;
                users.push(key.clone());
            } else {
                // Further ones join the line of the first.
                let way = vec![end, Point::new(turn, end.y), Point::new(turn, wire)];
                lines.push(line(vec![key.clone()], way));
            }
            bottom = bottom.max(area.y + area.height);
            self.items.push(Item { key, area, look });
        }
        let width = row.look.width().min(columns.networks.1);
        let place = Point::new(columns.networks.0, top);
        let last = columns.hosts.last();
        let end = last.map_or(place.x + width, |(x, width)| x + width - 7.0);
        if matches!(row.key, Key::Network(_)) {
            users = vec![row.key.clone()];
        }
        if row.has_wire {
            let whole = vec![Point::new(start, wire), Point::new(end, wire)];
            self.lines.push(line(users, whole));
            self.lines.extend(lines);
        }
        self.items.push(Item {
            key: row.key,
            area: Rectangle::new(place, Size::new(width, PLATE)),
            look: row.look,
        });
        bottom
    }

    fn chip(&self, app: &App, map: &Survey<'_>, one: &Workload) -> Chip {
        let ui = app.ui();
        let (tone, state) = status(ui, one);
        let further = links(one).into_iter().skip(1);
        let ports = further.filter_map(|link| match link {
            Link::Network(name) => Some(self.color_of(map, &name)),
            _ => None,
        });
        let mut routes = app.data.routes.all().iter();
        Chip {
            vmid: one.vmid,
            host: one.node.clone(),
            icon: kind_icon(one.kind),
            name: one.name.clone(),
            value: if tone == Tone::Ok {
                String::new()
            } else {
                state
            },
            tone: ui.tone(tone),
            is_off: tone == Tone::Neutral,
            ports: ports.collect(),
            is_published: routes.any(|known| known.route.vmid == one.vmid),
            is_isolated: one.status == WorkloadStatus::Isolated,
            can_move: app.can_operate()
                && map.hosts.len() > 1
                && one.migration.is_none()
                && !is_template(one)
                && one.status != WorkloadStatus::Migrating,
        }
    }

    fn area_of(&self, key: &Key) -> Option<Rectangle> {
        let item = self.items.iter().find(|item| item.key == *key);
        item.map(|item| item.area)
    }

    fn at(&self, pointer: Point) -> Option<&Item> {
        let mut items = self.items.iter().filter(|item| item.can_be_chosen());
        items.find(|item| item.area.contains(pointer))
    }

    fn chip_of(&self, vmid: u32) -> Option<&Chip> {
        self.items.iter().find_map(|item| match &item.look {
            Look::Chip(chip) if chip.vmid == vmid => Some(chip),
            _ => None,
        })
    }

    /// The host on which something would be dropped.
    fn host_at(&self, pointer: Point) -> Option<&Frames> {
        self.hosts.iter().find(|host| host.area.contains(pointer))
    }

    fn strength(&self, key: &Key) -> f32 {
        let is_lit = self.lit.as_ref().is_none_or(|lit| lit.contains(key));
        if is_lit { 1.0 } else { FAINT }
    }

    fn reach(&self, line: &Line) -> f32 {
        let strengths = line.keys.iter().map(|key| self.strength(key));
        strengths.fold(FAINT, f32::max)
    }
}

// Drawing

/// `share` of a color on another one.
fn mixed(color: Color, ground: Color, share: f32) -> Color {
    let mix = |one: f32, other: f32| one * share + other * (1.0 - share);
    Color::from_rgb(
        mix(color.r, ground.r),
        mix(color.g, ground.g),
        mix(color.b, ground.b),
    )
}

/// Draws with the same strength until something else is wanted.
struct Pen<'f> {
    frame: &'f mut Frame,
    tokens: Tokens,
    strength: f32,
}

impl Pen<'_> {
    fn shade(&self, color: Color) -> Color {
        faded(color, color.a * self.strength)
    }

    /// With a line of one pixel that is not blurred. What is faint still covers the lines below.
    fn sheet(&mut self, area: Rectangle, radius: f32, fill: Color, line: Color, width: f32) {
        let inset = width / 2.0;
        let place = area.position() + Vector::new(inset, inset);
        let size = Size::new(area.width - width, area.height - width);
        let path = Path::rounded_rectangle(place, size, radius.into());
        if fill.a > 0.0 {
            self.frame.fill(&path, fill);
        }
        let stroke = Stroke::default().with_color(self.shade(line));
        self.frame.stroke(&path, stroke.with_width(width));
    }

    fn words(&mut self, content: String, at: Point, look: (f32, Font, Color), side: Side) {
        let (size, font, color) = look;
        self.frame.fill_text(canvas::Text {
            content,
            position: at,
            color: self.shade(color),
            size: size.into(),
            font,
            align_x: side,
            align_y: iced::alignment::Vertical::Center,
            ..canvas::Text::default()
        });
    }

    fn icon(&mut self, icon: Icon, center: Point, size: f32, color: Color) {
        let place = center - Vector::new(size / 2.0, size / 2.0);
        let svg = iced::advanced::svg::Svg::new(icon.handle());
        let svg = svg.color(faded(color, 1.0)).opacity(self.strength);
        let area = Rectangle::new(place, Size::new(size, size));
        self.frame.draw_svg(area, svg);
    }

    /// A state: a dot, or a ring for what is switched off.
    fn mark(&mut self, center: Point, color: Color, is_off: bool) {
        let color = self.shade(color);
        if is_off {
            let ring = Path::circle(center, 3.25);
            let stroke = Stroke::default().with_color(color);
            self.frame.stroke(&ring, stroke.with_width(1.5));
        } else {
            self.frame.fill(&Path::circle(center, 4.0), color);
        }
    }

    fn line(&mut self, line: &Line) {
        let color = self.shade(line.color);
        let mut stroke = Stroke::default().with_color(color).with_width(2.0);
        if line.is_dashed {
            stroke.line_dash = LineDash {
                segments: &[5.0, 5.0],
                offset: 0,
            };
        }
        self.frame.stroke(&line.path(), stroke);
    }

    /// The name of a row on a plate, with what is known about it below.
    fn plate(
        &mut self,
        area: Rectangle,
        name: &str,
        lines: &[(String, Color)],
        look: (Color, Color),
    ) {
        let tokens = self.tokens;
        let (fill, color) = look;
        let fill = mixed(fill, tokens.canvas, self.strength);
        let path = Path::rounded_rectangle(area.position(), area.size(), PLATE_RADIUS.into());
        self.frame.fill(&path, fill);
        let strong = (14.0, theme::MEDIUM, color);
        let name = fit(name, strong.0, strong.1, area.width - 22.0);
        let place = Point::new(area.x + 11.0, area.center_y());
        self.words(name, place, strong, Side::Left);
        let mut middle = area.y + area.height + 6.0 + WORDS / 2.0;
        for (words, color) in lines {
            let small = (13.0, theme::TEXT, *color);
            self.words(words.clone(), Point::new(area.x, middle), small, Side::Left);
            middle += WORDS;
        }
    }

    fn item(&mut self, item: &Item, area: Rectangle, is_chosen: bool, is_hot: bool) {
        let tokens = self.tokens;
        let (edge, width) = match (is_chosen, is_hot) {
            (true, _) => (tokens.accent, 2.0),
            (false, true) => (tokens.muted, 1.0),
            (false, false) => (tokens.border, 1.0),
        };
        match &item.look {
            Look::Outside { icon, name, about } => {
                self.sheet(area, CONTROL_RADIUS, tokens.surface, edge, width);
                self.entry(area, *icon, name, about);
            }
            Look::Network { name, lines, color } => {
                let fill = mixed(*color, tokens.canvas, 0.16);
                self.plate(area, name, lines, (fill, *color));
                if is_chosen {
                    self.sheet(area, PLATE_RADIUS, Color::TRANSPARENT, edge, width);
                }
            }
            Look::Lane { name, lines } => {
                self.plate(area, name, lines, (tokens.pressed, tokens.secondary));
            }
            Look::Host {
                name,
                tone,
                state,
                load,
            } => self.host(area, name, *tone, state, load, is_chosen || is_hot),
            Look::Chip(chip) => self.chip(chip, area, is_chosen, is_hot),
            Look::More(name) => {
                self.sheet(area, CONTROL_RADIUS, tokens.surface, edge, width);
                let look = (13.0, theme::MEDIUM, tokens.secondary);
                self.words(name.clone(), area.center(), look, Side::Center);
            }
            Look::Note(name) => {
                let fill = mixed(tokens.elevated, tokens.surface, self.strength);
                self.sheet(area, CONTROL_RADIUS, fill, tokens.border, 1.0);
                self.entry(area, Icon::Globe, name, "");
            }
        }
    }

    /// A symbol, a name, and a few words about it in one line.
    fn entry(&mut self, area: Rectangle, icon: Icon, name: &str, about: &str) {
        let tokens = self.tokens;
        let middle = area.center_y();
        self.icon(icon, Point::new(area.x + 20.0, middle), 16.0, tokens.muted);
        let left = area.x + CHIP_LEFT;
        let room = area.x + area.width - CHIP_RIGHT - left;
        let strong = (14.0, theme::MEDIUM, tokens.text);
        let name = fit(name, strong.0, strong.1, room);
        let end = left + width_of(&name, strong.0, strong.1) + 7.0;
        self.words(name, Point::new(left, middle), strong, Side::Left);
        let room = area.x + area.width - CHIP_RIGHT - end;
        if !about.is_empty() && room > 24.0 {
            let small = (13.0, theme::TEXT, tokens.muted);
            let about = fit(about, small.0, small.1, room);
            self.words(about, Point::new(end, middle), small, Side::Left);
        }
    }

    fn host(
        &mut self,
        area: Rectangle,
        name: &str,
        tone: Tone,
        state: &str,
        load: &[(String, String, f32)],
        is_marked: bool,
    ) {
        let tokens = self.tokens;
        let middle = area.center_y();
        let left = area.x + DROP;
        let mut right = area.x + area.width - INSET;
        let (mark, words) = match tone {
            Tone::Ok => (tokens.ok, tokens.secondary),
            Tone::Warn => (tokens.warn, tokens.warn),
            Tone::Err => (tokens.err, tokens.err),
            Tone::Neutral | Tone::Accent => (tokens.muted, tokens.secondary),
        };
        let small = (13.0, theme::TEXT, words);
        let state_width = 15.0 + width_of(state, small.0, small.1);
        let color = if is_marked {
            tokens.accent
        } else {
            tokens.text
        };
        let strong = (17.0, theme::STRONG, color);
        let label = (13.0, theme::NARROW, tokens.muted);
        let value = (13.0, theme::MEDIUM, tokens.text);
        let needed: f32 = load
            .iter()
            .map(|(name, amount, _)| {
                width_of(name, label.0, label.1) + width_of(amount, value.0, value.1) + 21.0
            })
            .sum();
        let name_width = width_of(name, strong.0, strong.1);
        // The load is left out before the name is cut.
        if left + name_width + 12.0 + state_width + 16.0 + needed <= right {
            for (name, amount, share) in load.iter().rev() {
                let color = if tokens.is_high(*share) {
                    tokens.warn
                } else {
                    tokens.text
                };
                let look = (value.0, value.1, color);
                self.words(amount.clone(), Point::new(right, middle), look, Side::Right);
                right -= width_of(amount, look.0, look.1) + 5.0;
                self.words(name.clone(), Point::new(right, middle), label, Side::Right);
                right -= width_of(name, label.0, label.1) + 16.0;
            }
        }
        let has_state = left + name_width.min(90.0) + 12.0 + state_width <= right;
        let room = right - left - if has_state { 12.0 + state_width } else { 0.0 };
        let name = fit(name, strong.0, strong.1, room);
        let end = left + width_of(&name, strong.0, strong.1) + 12.0;
        self.words(name, Point::new(left, middle), strong, Side::Left);
        if has_state {
            self.mark(Point::new(end + 4.0, middle), mark, tone == Tone::Neutral);
            let place = Point::new(end + 15.0, middle);
            self.words(state.to_owned(), place, small, Side::Left);
        }
    }

    fn chip(&mut self, chip: &Chip, area: Rectangle, is_chosen: bool, is_hot: bool) {
        let tokens = self.tokens;
        let fill = if is_hot {
            tokens.pressed
        } else {
            tokens.elevated
        };
        let fill = mixed(fill, tokens.surface, self.strength);
        let (edge, width) = if is_chosen {
            (tokens.accent, 2.0)
        } else {
            (tokens.border, 1.0)
        };
        self.sheet(area, CONTROL_RADIUS, fill, edge, width);
        let middle = area.center_y();
        self.icon(
            chip.icon,
            Point::new(area.x + 20.0, middle),
            16.0,
            tokens.muted,
        );
        let mut right = area.x + area.width - CHIP_RIGHT;
        if !chip.value.is_empty() {
            let color = if chip.is_isolated {
                tokens.err
            } else {
                tokens.muted
            };
            let look = (13.0, theme::TEXT, color);
            let place = Point::new(right, middle);
            self.words(chip.value.clone(), place, look, Side::Right);
            right -= width_of(&chip.value, look.0, look.1) + 7.0;
        }
        self.mark(Point::new(right - 4.0, middle), chip.tone, chip.is_off);
        right -= 18.0;
        if chip.is_published {
            self.icon(
                Icon::Globe,
                Point::new(right - 7.0, middle),
                15.0,
                tokens.muted,
            );
            right -= 22.0;
        }
        for color in &chip.ports {
            // A ring in the color of the network, because it is not a state.
            let port = Path::circle(Point::new(right - 4.0, middle), 3.0);
            let stroke = Stroke::default().with_color(self.shade(*color));
            self.frame.stroke(&port, stroke.with_width(2.0));
            right -= 15.0;
        }
        let left = area.x + CHIP_LEFT;
        let look = (14.0, theme::MEDIUM, tokens.text);
        let name = fit(&chip.name, look.0, look.1, right - left);
        self.words(name, Point::new(left, middle), look, Side::Left);
    }
}

impl Scene<'_> {
    fn draw_all(&self, frame: &mut Frame) {
        let tokens = self.tokens;
        let mut pen = Pen {
            frame,
            tokens,
            strength: 1.0,
        };
        for host in &self.hosts {
            let key = Key::Host(host.name.clone());
            pen.strength = self.strength(&key);
            let edge = if self.chosen.as_ref() == Some(&key) {
                (tokens.accent, 2.0)
            } else {
                (tokens.border, 1.0)
            };
            pen.sheet(host.area, RADIUS, tokens.surface, edge.0, edge.1);
            if let Some(note) = &host.note {
                let look = (13.0, theme::TEXT, tokens.muted);
                let end = host.area.y + host.area.height - 18.0;
                let place = Point::new(host.area.x + DROP, end);
                pen.words(note.clone(), place, look, Side::Left);
            }
        }
        pen.strength = 1.0;
        for (x, name) in &self.titles {
            let look = (13.0, theme::NARROW, tokens.muted);
            pen.words(name.clone(), Point::new(*x, HEAD / 2.0), look, Side::Left);
        }
        // The clear ones lie on top of the faint ones where they cross.
        let (clear, faint): (Vec<_>, Vec<_>) =
            (self.lines.iter()).partition(|line| self.reach(line) >= 1.0);
        for line in faint.into_iter().chain(clear) {
            pen.strength = self.reach(line);
            pen.line(line);
        }
        for item in &self.items {
            pen.strength = self.strength(&item.key);
            let is_chosen = self.chosen.as_ref() == Some(&item.key);
            pen.item(item, item.area, is_chosen, false);
        }
    }
}

/// Everything that stays where it is.
pub struct Ground<'a>(pub Rc<Scene<'a>>);

impl canvas::Program<app::Message> for Ground<'_> {
    type State = ();

    fn draw(
        &self,
        (): &(),
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let scene = &self.0;
        let draw = |frame: &mut Frame| scene.draw_all(frame);
        vec![scene.cache.draw(renderer, bounds.size(), draw)]
    }
}

/// What is below the pointer, in a layer of its own: a workload that is dragged covers the
/// others.
pub struct Hand<'a>(pub Rc<Scene<'a>>);

#[derive(Default)]
pub struct Held {
    at: Option<(Point, Option<Key>)>,
    is_moving: bool,
}

impl Hand<'_> {
    /// The workload that is held, while it moves.
    fn dragged(&self, held: &Held) -> Option<&Chip> {
        match &held.at {
            Some((_, Some(Key::Workload(vmid)))) if held.is_moving => self.0.chip_of(*vmid),
            _ => None,
        }
    }

    fn target(&self, chip: &Chip, pointer: Point) -> Option<&Frames> {
        let host = self.0.host_at(pointer);
        host.filter(|host| host.name != chip.host)
    }

    fn release(&self, held: &Held, pointer: Point) -> Option<Message> {
        if let Some(chip) = self.dragged(held) {
            let node = self.target(chip, pointer)?.name.clone();
            let vmid = chip.vmid;
            return Some(Message::Drop { vmid, node });
        }
        let pressed = held.at.as_ref()?.1.as_ref();
        let item = self.0.at(pointer);
        match (item, pressed) {
            (Some(item), Some(pressed)) if item.key == *pressed => match (&item.look, &item.key) {
                (Look::More(_), Key::Lane(host, link)) => {
                    Some(Message::Expand(host.clone(), link.clone()))
                }
                _ => Some(Message::Choose(item.key.clone())),
            },
            // Beside everything.
            (None, None) if self.0.chosen.is_some() => Some(Message::Clear),
            _ => None,
        }
    }
}

impl canvas::Program<app::Message> for Hand<'_> {
    type State = Held;

    fn update(
        &self,
        held: &mut Held,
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
                let key = self.0.at(pointer).map(|item| item.key.clone());
                *held = Held {
                    at: Some((pointer, key)),
                    is_moving: false,
                };
                Some(canvas::Action::capture())
            }
            mouse::Event::CursorMoved { .. } => {
                if let (Some((from, Some(Key::Workload(vmid)))), Some(pointer)) =
                    (&held.at, pointer)
                {
                    let can_move = self.0.chip_of(*vmid).is_some_and(|chip| chip.can_move);
                    held.is_moving |= can_move && pointer.distance(*from) > 6.0;
                }
                pointer.map(|_| canvas::Action::request_redraw())
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                let held = std::mem::take(held);
                held.at.as_ref()?;
                let message = pointer.and_then(|pointer| self.release(&held, pointer));
                Some(
                    message.map_or_else(canvas::Action::request_redraw, |message| {
                        canvas::Action::publish(app::Message::Topology(message)).and_capture()
                    }),
                )
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        held: &Held,
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let Some(pointer) = cursor.position_in(bounds) else {
            return Vec::new();
        };
        let scene = &self.0;
        let tokens = scene.tokens;
        let mut frame = Frame::new(renderer, bounds.size());
        let mut pen = Pen {
            frame: &mut frame,
            tokens,
            strength: 1.0,
        };
        if let Some(chip) = self.dragged(held) {
            if let Some(host) = self.target(chip, pointer) {
                let fill = faded(tokens.accent, 0.08);
                pen.sheet(host.area, RADIUS, fill, tokens.accent, 2.0);
            }
            let area = scene.area_of(&Key::Workload(chip.vmid));
            let size = Size::new(area.map_or(200.0, |area| area.width), CHIP);
            let place = pointer - Vector::new(24.0, CHIP / 2.0);
            pen.chip(chip, Rectangle::new(place, size), true, false);
        } else if let Some(item) = scene.at(pointer)
            && scene.chosen.as_ref() != Some(&item.key)
        {
            let (area, radius) = match &item.look {
                Look::Host { name, .. } => {
                    let host = scene.hosts.iter().find(|host| host.name == *name);
                    (host.map_or(item.area, |host| host.area), RADIUS)
                }
                Look::Network { .. } => (item.area, PLATE_RADIUS),
                _ => (item.area, CONTROL_RADIUS),
            };
            pen.sheet(area, radius, Color::TRANSPARENT, tokens.muted, 1.0);
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        held: &Held,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let Some(pointer) = cursor.position_in(bounds) else {
            return mouse::Interaction::default();
        };
        if held.is_moving {
            return mouse::Interaction::Grabbing;
        }
        match self.0.at(pointer) {
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use iced::widget::canvas::Program;

    use super::*;

    #[test]
    fn nothing_on_the_map_covers_something_else() {
        let app = crate::sample::app();
        let map = Survey::new(&app);
        for width in [760.0, 1100.0, 1600.0] {
            let scene = Scene::new(&app, &map, None, &HashSet::new(), width);
            let heads = scene.items.iter();
            let heads = heads.filter(|item| matches!(item.look, Look::Host { .. }));
            assert_eq!(heads.count(), map.hosts.len());
            for (index, one) in scene.items.iter().enumerate() {
                assert!(
                    one.area.y + one.area.height <= scene.height,
                    "{:?}",
                    one.key
                );
                for other in scene.items.iter().skip(index + 1) {
                    let covers = one.area.intersects(&other.area);
                    assert!(!covers, "{:?} covers {:?} at {width}", one.key, other.key);
                }
            }
        }
    }

    #[test]
    fn long_names_are_cut() {
        let name = "a-workload-with-a-very-long-name";
        let short = fit(name, 13.0, theme::MEDIUM, 90.0);
        assert!(short.ends_with('…') && width_of(&short, 13.0, theme::MEDIUM) <= 90.0);
        assert_eq!(fit("web-01", 13.0, theme::MEDIUM, 90.0), "web-01");
    }

    #[test]
    fn a_workload_is_chosen_or_dropped_on_another_host() -> Result<(), &'static str> {
        let app = crate::sample::app();
        let map = Survey::new(&app);
        let scene = Scene::new(&app, &map, None, &HashSet::new(), 1100.0);
        let bounds = Rectangle::with_size(Size::new(1100.0, scene.height));
        let chip = scene.area_of(&Key::Workload(100)).ok_or("no workload")?;
        let base = scene.area_of(&Key::Workload(106)).ok_or("no template")?;
        let other = scene.hosts.iter().find(|host| host.name == "pve-02");
        let other = other.ok_or("no other host")?.area.center();
        let hand = Hand(Rc::new(scene));
        let mut state = Held::default();
        let mut send = |event, at: Point| {
            let event = canvas::Event::Mouse(event);
            let cursor = mouse::Cursor::Available(at);
            let action = hand.update(&mut state, &event, bounds, cursor);
            action.and_then(|action| action.into_inner().0)
        };
        let down = mouse::Event::ButtonPressed(mouse::Button::Left);
        let up = mouse::Event::ButtonReleased(mouse::Button::Left);
        let moved = |position| mouse::Event::CursorMoved { position };
        // Without a movement it is only chosen.
        send(down, chip.center());
        assert!(matches!(
            send(up, chip.center()),
            Some(app::Message::Topology(Message::Choose(Key::Workload(100))))
        ));
        send(down, chip.center());
        send(moved(other), other);
        let dropped = send(up, other);
        assert!(matches!(
            dropped,
            Some(app::Message::Topology(Message::Drop { vmid: 100, node })) if node == "pve-02"
        ));
        // Back to where it was means nothing, and a template stays where it is.
        send(down, chip.center());
        send(moved(other), other);
        assert!(send(up, base.center()).is_none());
        send(down, base.center());
        send(moved(other), other);
        assert!(send(up, other).is_none());
        Ok(())
    }
}
