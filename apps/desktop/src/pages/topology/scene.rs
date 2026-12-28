//! Where everything on the map is, and how it is drawn.

use std::collections::HashSet;
use std::rc::Rc;

use iced::advanced::text::{self, Alignment as Side, Paragraph as _};
use iced::widget::canvas::{self, Frame, Geometry, LineDash, Path, Stroke};
use iced::{Color, Font, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};
use whiter_core::{Workload, WorkloadStatus};

use super::Message;
use super::survey::{Key, Link, Survey, links};
use crate::app::{self, App};
use crate::icons::Icon;
use crate::pages::overview::condition;
use crate::pages::workload::{cpu_share, is_template, is_up, kind_icon, status};
use crate::say;
use crate::theme::{self, Tokens, faded};
use crate::ui::{CONTROL_RADIUS, Tone, Ui, share};

/// Between the edge and what is on the map.
const EDGE: f32 = 20.0;
/// Where the columns begin, below their names.
const TOP: f32 = 48.0;
/// Between two things in one column.
const GAP: f32 = 14.0;
/// The things at the side stay above this line if there is room, so that a long list of
/// workloads does not hide them.
const LOW: f32 = TOP + 460.0;
const HEAD: f32 = 62.0;
const LANE: f32 = 34.0;
const CHIP: f32 = 36.0;
const CHIP_GAP: f32 = 7.0;
/// Between the frame of a host and its workloads.
const INSET: f32 = 14.0;
/// More than these in one place are only shown when asked for.
const MANY: usize = 18;
const FEW_MORE: usize = 4;
/// What does not belong to the choice.
const FAINT: f32 = 0.28;

pub struct Chip {
    pub vmid: u32,
    host: String,
    icon: Icon,
    name: String,
    value: String,
    tone: Color,
    /// Its other networks.
    ports: Vec<Color>,
    is_published: bool,
    is_up: bool,
    is_isolated: bool,
    can_move: bool,
}

/// How something on the map looks.
enum Look {
    Outside {
        icon: Icon,
        color: Color,
        name: String,
        about: String,
    },
    Network {
        name: String,
        about: String,
        color: Color,
        is_broken: bool,
        marks: Vec<&'static str>,
    },
    Host {
        name: String,
        tone: Tone,
        state: String,
        /// Names, values, and shares.
        load: Vec<(String, String, f32)>,
    },
    Lane {
        name: String,
        count: usize,
        port: Option<Color>,
    },
    Chip(Chip),
    /// Shows the rest of a lane.
    More(String),
}

struct Item {
    key: Key,
    area: Rectangle,
    look: Look,
}

impl Item {
    fn can_be_chosen(&self) -> bool {
        !matches!(self.look, Look::Lane { .. })
    }
}

struct Line {
    from: Key,
    to: Key,
    points: [Point; 2],
    /// Where it goes on horizontally.
    until: Option<f32>,
    color: Color,
    is_dashed: bool,
}

struct Frames {
    name: String,
    area: Rectangle,
    /// Heights of the lines between its parts.
    lines: Vec<f32>,
    /// Instead of workloads.
    note: Option<String>,
}

pub struct Scene<'a> {
    cache: &'a canvas::Cache,
    tokens: Tokens,
    titles: Vec<(f32, String, String)>,
    hosts: Vec<Frames>,
    items: Vec<Item>,
    lines: Vec<Line>,
    /// What belongs to the choice, if there is one.
    lit: Option<HashSet<Key>>,
    chosen: Option<Key>,
    pub height: f32,
}

/// Places of the columns.
struct Columns {
    outside: Rectangle,
    networks: Rectangle,
    hosts: Rectangle,
}

impl Columns {
    fn new(width: f32) -> Self {
        let inner = width - 2.0 * EDGE;
        let is_narrow = inner < 900.0;
        let (first, second, gap) = if is_narrow {
            (140.0, 172.0, 38.0)
        } else {
            (164.0, 208.0, 58.0)
        };
        let column = |x: f32, width: f32| {
            let place = Point::new(x.round(), TOP);
            Rectangle::new(place, Size::new(width.max(1.0).round(), 0.0))
        };
        let networks = EDGE + first + gap;
        let hosts = networks + second + gap;
        Self {
            outside: column(EDGE, first),
            networks: column(networks, second),
            hosts: column(hosts, width - EDGE - hosts),
        }
    }
}

/// Puts things below each other, each as near as possible to the height it wishes to have. All of
/// them end above `until` if there is room.
fn settle(items: &[(f32, Option<f32>)], from: f32, until: f32) -> Vec<f32> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    let wish = |index: usize| items.get(index).and_then(|(_, wish)| *wish);
    let height = |index: usize| items.get(index).map_or(0.0, |(height, _)| *height);
    order.sort_by(|one, other| {
        let far = |index| wish(index).unwrap_or(f32::INFINITY);
        far(*one).total_cmp(&far(*other))
    });
    let mut tops = vec![from; items.len()];
    let mut next = from;
    for index in &order {
        let place = wish(*index).map_or(next, |wish| wish - height(*index) / 2.0);
        if let Some(top) = tops.get_mut(*index) {
            *top = place.max(next).round();
            next = *top + height(*index) + GAP;
        }
    }
    let whole: f32 = items.iter().map(|(height, _)| height + GAP).sum();
    let mut end = until.max(from + whole - GAP);
    for index in order.iter().rev() {
        if let Some(top) = tops.get_mut(*index) {
            *top = top.min(end - height(*index));
            end = *top - GAP;
        }
    }
    tops
}

fn mean(values: &[f32]) -> Option<f32> {
    (!values.is_empty()).then(|| values.iter().sum::<f32>() / values.len() as f32)
}

type Paragraph = <Renderer as text::Renderer>::Paragraph;

fn width_of(content: &str, size: f32, font: Font) -> f32 {
    let paragraph = Paragraph::with_text(text::Text {
        content,
        bounds: Size::INFINITE,
        size: size.into(),
        line_height: text::LineHeight::default(),
        font,
        align_x: Side::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: text::Shaping::default(),
        wrapping: text::Wrapping::None,
    });
    paragraph.min_bounds().width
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
        let columns = Columns::new(width);
        let mut scene = Self {
            cache: &app.topology.cache,
            tokens: ui.tokens,
            titles: Vec::new(),
            hosts: Vec::new(),
            items: Vec::new(),
            lines: Vec::new(),
            lit,
            chosen: app.topology.chosen.clone(),
            height: 0.0,
        };
        let count = |count: usize| {
            if count > 0 {
                count.to_string()
            } else {
                String::new()
            }
        };
        scene.titles = vec![
            (columns.outside.x, say!(ui, "map-outside"), String::new()),
            (
                columns.networks.x,
                say!(ui, "networks"),
                count(map.networks.len()),
            ),
            (columns.hosts.x, say!(ui, "hosts"), count(map.hosts.len())),
        ];
        let hosts = scene.place_hosts(app, map, expanded, columns.hosts);
        let sides = scene.place_sides(ui, map, &columns);
        scene.height = hosts.max(sides) + EDGE;
        scene
    }

    fn color_of(&self, map: &Survey<'_>, network: &str) -> Color {
        let index = map.networks.iter().position(|one| one.name == network);
        let color = index.and_then(|index| self.tokens.networks.get(index));
        color.copied().unwrap_or(self.tokens.muted)
    }

    /// Returns where the last one ends.
    fn place_hosts(
        &mut self,
        app: &App,
        map: &Survey<'_>,
        expanded: &HashSet<(String, Link)>,
        column: Rectangle,
    ) -> f32 {
        let ui = app.ui();
        let mut top = TOP;
        for host in &map.hosts {
            let name = host.name().to_owned();
            let start = top;
            let (tone, state) = condition(ui, host.known);
            let live = app.data.nodes().iter().find(|live| live.name == name);
            let live = live.filter(|_| host.known.online);
            let load = live.map_or_else(Vec::new, |live| {
                let memory = share(live.memory_used_mib as f64, live.memory_total_mib as f64);
                vec![
                    (
                        "CPU".to_owned(),
                        ui.percent(live.cpu_usage_pct),
                        live.cpu_usage_pct / 100.0,
                    ),
                    (say!(ui, "memory"), ui.percent(memory * 100.0), memory),
                ]
            });
            self.items.push(Item {
                key: Key::Host(name.clone()),
                area: Rectangle::new(Point::new(column.x, top), Size::new(column.width, HEAD)),
                look: Look::Host {
                    name: name.clone(),
                    tone,
                    state,
                    load,
                },
            });
            top += HEAD;
            let mut lines = Vec::new();
            for (link, here) in &host.lanes {
                lines.push(top);
                let key = Key::Lane(name.clone(), link.clone());
                let port = match link {
                    Link::Network(network) => Some(self.color_of(map, network)),
                    _ => None,
                };
                let area = Size::new(column.width, LANE);
                self.items.push(Item {
                    key: key.clone(),
                    area: Rectangle::new(Point::new(column.x, top), area),
                    look: Look::Lane {
                        name: link_name(ui, link),
                        count: here.len(),
                        port,
                    },
                });
                top += LANE;
                let is_short = here.len() > MANY + FEW_MORE
                    && !expanded.contains(&(name.clone(), link.clone()))
                    && app.topology.search.trim().is_empty();
                let shown = if is_short { MANY } else { here.len() };
                let looks = here.iter().take(shown).map(|one| {
                    let chip = self.chip(app, map, one);
                    (Key::Workload(one.vmid), Look::Chip(chip))
                });
                let mut looks: Vec<(Key, Look)> = looks.collect();
                if is_short {
                    let rest = say!(ui, "map-more", count = here.len() - shown);
                    looks.push((key, Look::More(rest)));
                }
                let inner = column.width - 2.0 * INSET;
                let per_row = if inner >= 400.0 { 2 } else { 1 };
                let width = (inner - CHIP_GAP * (per_row - 1) as f32) / per_row as f32;
                let rows = looks.len().div_ceil(per_row);
                for (index, (key, look)) in looks.into_iter().enumerate() {
                    let place = Vector::new(
                        INSET + (index % per_row) as f32 * (width + CHIP_GAP),
                        (index / per_row) as f32 * (CHIP + CHIP_GAP),
                    );
                    let place = Point::new(column.x, top) + place;
                    let area = Rectangle::new(place, Size::new(width, CHIP));
                    self.items.push(Item { key, area, look });
                }
                top += rows as f32 * (CHIP + CHIP_GAP) - CHIP_GAP + INSET;
            }
            let note = host.lanes.is_empty().then(|| say!(ui, "workloads-empty"));
            if note.is_some() {
                lines.push(top);
                top += 48.0;
            }
            let size = Size::new(column.width, top - start);
            self.hosts.push(Frames {
                name,
                area: Rectangle::new(Point::new(column.x, start), size),
                lines,
                note,
            });
            top += EDGE;
        }
        top - EDGE
    }

    fn chip(&self, app: &App, map: &Survey<'_>, one: &Workload) -> Chip {
        let ui = app.ui();
        let (tone, state) = status(ui, one);
        let load = cpu_share(app, one).filter(|_| tone == Tone::Ok);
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
            value: load.map_or(state, |load| ui.percent(load * 100.0)),
            tone: ui.tone(tone),
            ports: ports.collect(),
            is_published: routes.any(|known| known.route.vmid == one.vmid),
            is_up: is_up(one),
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

    /// Networks and what is outside, beside what they are connected to. Returns where the last
    /// one ends.
    fn place_sides(&mut self, ui: Ui<'_>, map: &Survey<'_>, columns: &Columns) -> f32 {
        let tokens = self.tokens;
        let lanes_of = |scene: &Self, network: &str| {
            let hosts = map.hosts.iter();
            let lanes = hosts
                .map(|host| Key::Lane(host.name().to_owned(), Link::Network(network.to_owned())));
            let lanes = lanes.filter_map(|key| Some((scene.area_of(&key)?, key)));
            lanes.collect::<Vec<_>>()
        };
        let first = map.hosts.first().map(|host| host.name());
        let has_way = map.ways.iter().any(|way| Some(way.host.as_str()) == first);
        // The line of the VPN passes above the networks.
        let start = if has_way {
            TOP + HEAD / 2.0 + 2.0 * GAP
        } else {
            TOP
        };

        let looks: Vec<(f32, Look)> = map
            .networks
            .iter()
            .map(|network| {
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
                let is_broken = network.is_broken();
                let detail = match (is_broken, address) {
                    (true, _) => say!(ui, "inactive"),
                    (false, Some(address)) => address.to_string(),
                    (false, None) => segment_name(ui, about),
                };
                let height = if marks.is_empty() { 58.0 } else { 82.0 };
                let look = Look::Network {
                    name: network.name.clone(),
                    about: detail,
                    color: self.color_of(map, &network.name),
                    is_broken,
                    marks,
                };
                (height, look)
            })
            .collect();
        let wishes: Vec<_> = map
            .networks
            .iter()
            .zip(&looks)
            .map(|(network, (height, _))| {
                let ends = lanes_of(self, &network.name).into_iter();
                let ends: Vec<f32> = ends.map(|(area, _)| area.center_y()).collect();
                (*height, mean(&ends))
            })
            .collect();
        let mut low = TOP;
        let tops = settle(&wishes, start, LOW);
        for ((network, (height, look)), top) in map.networks.iter().zip(looks).zip(tops) {
            low = low.max(top + height);
            let size = Size::new(columns.networks.width, height);
            self.items.push(Item {
                key: Key::Network(network.name.clone()),
                area: Rectangle::new(Point::new(columns.networks.x, top), size),
                look,
            });
        }

        let outside = Size::new(columns.outside.width, 58.0);
        let ways: Vec<_> = map
            .ways
            .iter()
            .map(|way| {
                let host = self.area_of(&Key::Host(way.host.clone()));
                (outside.height, host.map(|area| area.center_y()))
            })
            .collect();
        let mut next = TOP;
        for (way, top) in map.ways.iter().zip(settle(&ways, TOP, LOW)) {
            next = next.max(top + outside.height + 2.0 * GAP);
            self.items.push(Item {
                key: Key::Way(way.name.clone()),
                area: Rectangle::new(Point::new(columns.outside.x, top), outside),
                look: Look::Outside {
                    icon: Icon::ShieldCheck,
                    color: ui.tone(way.tone),
                    name: way.name.clone(),
                    about: say!(ui, "map-devices", count = way.devices),
                },
            });
        }
        let cards: Vec<_> = map
            .cards
            .iter()
            .map(|card| {
                let networks = card.networks.iter();
                let networks = networks.filter_map(|name| {
                    let area = self.area_of(&Key::Network(name.clone()))?;
                    Some(area.center_y())
                });
                (outside.height, mean(&networks.collect::<Vec<_>>()))
            })
            .collect();
        for (card, top) in map.cards.iter().zip(settle(&cards, next, LOW)) {
            low = low.max(top + outside.height);
            let (icon, about) = if card.is_tunnel {
                (Icon::Waypoints, say!(ui, "map-other-hosts"))
            } else {
                (Icon::Plug, say!(ui, "map-card"))
            };
            self.items.push(Item {
                key: Key::Card(card.name.clone()),
                area: Rectangle::new(Point::new(columns.outside.x, top), outside),
                look: Look::Outside {
                    icon,
                    color: tokens.secondary,
                    name: card.name.clone(),
                    about,
                },
            });
        }

        // The lines between all of them.
        let mut lines = Vec::new();
        for network in &map.networks {
            let key = Key::Network(network.name.clone());
            let Some(area) = self.area_of(&key) else {
                continue;
            };
            let color = self.color_of(map, &network.name);
            let is_dashed = network.is_broken();
            let (left, right) = (left_of(area), right_of(area));
            let cards = map.cards.iter();
            for card in cards.filter(|card| card.networks.contains(&network.name)) {
                let from = Key::Card(card.name.clone());
                if let Some(card) = self.area_of(&from) {
                    lines.push(Line {
                        from,
                        to: key.clone(),
                        points: [right_of(card), left],
                        until: None,
                        color,
                        is_dashed,
                    });
                }
            }
            for (lane, to) in lanes_of(self, &network.name) {
                lines.push(Line {
                    from: key.clone(),
                    to,
                    points: [right, left_of(lane)],
                    until: None,
                    color,
                    is_dashed,
                });
            }
        }
        for way in &map.ways {
            let (from, to) = (Key::Way(way.name.clone()), Key::Host(way.host.clone()));
            let (Some(start), Some(end)) = (self.area_of(&from), self.area_of(&to)) else {
                continue;
            };
            let end = left_of(end);
            lines.push(Line {
                from,
                to,
                points: [right_of(start), Point::new(columns.networks.x, end.y)],
                until: Some(end.x),
                color: ui.tone(way.tone),
                is_dashed: true,
            });
        }
        self.lines = lines;
        low.max(next - 2.0 * GAP)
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
}

fn left_of(area: Rectangle) -> Point {
    Point::new(area.x, area.center_y())
}

fn right_of(area: Rectangle) -> Point {
    Point::new(area.x + area.width, area.center_y())
}

// Drawing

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

    /// With a line of one pixel that is not blurred.
    fn sheet(&mut self, area: Rectangle, radius: f32, fill: Color, line: Color, width: f32) {
        let inset = width / 2.0;
        let place = area.position() + Vector::new(inset, inset);
        let size = Size::new(area.width - width, area.height - width);
        let path = Path::rounded_rectangle(place, size, radius.into());
        self.frame.fill(&path, fill);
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

    fn tile(&mut self, icon: Icon, center: Point, color: Color, fill: Color) {
        let size = Size::new(32.0, 32.0);
        let path = Path::rounded_rectangle(
            center - Vector::new(16.0, 16.0),
            size,
            CONTROL_RADIUS.into(),
        );
        let fill = self.shade(fill);
        self.frame.fill(&path, fill);
        self.icon(icon, center, 16.0, color);
    }

    /// Hollow for what does not run.
    fn dot(&mut self, center: Point, color: Color, is_hollow: bool) {
        let color = self.shade(color);
        if is_hollow {
            let stroke = Stroke::default().with_color(color).with_width(1.5);
            self.frame.stroke(&Path::circle(center, 3.4), stroke);
        } else {
            self.frame.fill(&Path::circle(center, 4.0), color);
        }
    }

    fn line(&mut self, line: &Line) {
        let [from, to] = line.points;
        let middle = f32::midpoint(from.x, to.x);
        let path = Path::new(|path| {
            path.move_to(from);
            path.bezier_curve_to(Point::new(middle, from.y), Point::new(middle, to.y), to);
        });
        // The dashes of all that go to the same host begin at the same place.
        // As a part of the curves they would fill the gaps of one another.
        let rest = line
            .until
            .map(|until| Path::line(to, Point::new(until, to.y)));
        let color = self.shade(faded(line.color, 0.8));
        let mut stroke = Stroke::default().with_color(color).with_width(1.6);
        if line.is_dashed {
            stroke.line_dash = LineDash {
                segments: &[5.0, 4.0],
                offset: 0,
            };
        }
        self.frame.stroke(&path, stroke);
        if let Some(rest) = rest {
            self.frame.stroke(&rest, stroke);
        }
    }

    /// Name and details beside a symbol.
    fn about(&mut self, area: Rectangle, middle: f32, name: &str, about: &str, color: Color) {
        let left = area.x + 54.0;
        let room = area.width - 54.0 - 10.0;
        let name = fit(name, 13.5, theme::STRONG, room);
        let about = fit(about, 12.5, theme::TEXT, room);
        let strong = (13.5, theme::STRONG, self.tokens.text);
        self.words(name, Point::new(left, middle - 9.0), strong, Side::Left);
        let small = (12.5, theme::TEXT, color);
        self.words(about, Point::new(left, middle + 9.0), small, Side::Left);
    }

    fn item(&mut self, item: &Item, area: Rectangle, is_chosen: bool, is_hot: bool) {
        let tokens = self.tokens;
        let (edge, width) = match (is_chosen, is_hot) {
            (true, _) => (tokens.accent, 2.0),
            (false, true) => (tokens.muted, 1.0),
            (false, false) => (tokens.platinum, 1.0),
        };
        match &item.look {
            Look::Outside {
                icon,
                color,
                name,
                about,
            } => {
                self.sheet(area, 8.0, tokens.surface, edge, width);
                let tile = Point::new(area.x + 28.0, area.center_y());
                self.tile(*icon, tile, *color, tokens.elevated);
                self.about(area, area.center_y(), name, about, tokens.muted);
            }
            Look::Network {
                name,
                about,
                color,
                is_broken,
                marks,
            } => {
                self.sheet(area, 8.0, tokens.surface, edge, width);
                let tile = Point::new(area.x + 28.0, area.center_y());
                let (icon, color, words) = if *is_broken {
                    (Icon::TriangleAlert, tokens.err, tokens.err)
                } else {
                    (Icon::Network, *color, tokens.muted)
                };
                self.tile(icon, tile, color, faded(color, 0.16));
                self.about(area, area.y + 29.0, name, about, words);
                let mut left = area.x + 54.0;
                for mark in marks {
                    let look = (11.0, theme::MEDIUM, tokens.secondary);
                    let size = Size::new(width_of(mark, look.0, look.1).ceil() + 12.0, 18.0);
                    let place = Rectangle::new(Point::new(left, area.y + 54.0), size);
                    self.sheet(place, 4.0, tokens.surface, tokens.platinum, 1.0);
                    self.words((*mark).to_owned(), place.center(), look, Side::Center);
                    left += size.width + 5.0;
                }
            }
            Look::Host {
                name,
                tone,
                state,
                load,
            } => self.host(area, name, *tone, state, load, is_chosen || is_hot),
            Look::Lane { name, count, port } => {
                let middle = area.center_y() + 1.0;
                if let Some(color) = port {
                    let center = left_of(area);
                    self.frame.fill(&Path::circle(center, 7.0), tokens.surface);
                    let color = self.shade(*color);
                    self.frame.fill(&Path::circle(center, 5.0), color);
                }
                let left = area.x + INSET;
                let look = (12.5, theme::MEDIUM, tokens.secondary);
                let room = area.width - 60.0;
                let name = fit(name, look.0, look.1, room);
                let end = left + width_of(&name, look.0, look.1) + 8.0;
                self.words(name, Point::new(left, middle), look, Side::Left);
                let look = (12.5, theme::TEXT, tokens.muted);
                let count = count.to_string();
                self.words(count, Point::new(end, middle), look, Side::Left);
            }
            Look::Chip(chip) => self.chip(chip, area, is_chosen, is_hot),
            Look::More(name) => {
                self.sheet(area, CONTROL_RADIUS, tokens.surface, edge, width);
                let look = (13.0, theme::MEDIUM, tokens.secondary);
                self.words(name.clone(), area.center(), look, Side::Center);
            }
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
        let tile = Point::new(area.x + INSET + 16.0, area.center_y());
        self.tile(Icon::Server, tile, tokens.secondary, tokens.elevated);
        let left = area.x + INSET + 43.0;
        let middle = area.center_y();
        let color = if is_marked {
            tokens.accent
        } else {
            tokens.text
        };
        let look = (14.0, theme::STRONG, color);
        let room = area.width - 57.0 - if load.is_empty() { INSET } else { 190.0 };
        let name = fit(name, look.0, look.1, room);
        self.words(name, Point::new(left, middle - 9.0), look, Side::Left);
        let color = match tone {
            Tone::Ok => tokens.ok,
            Tone::Warn => tokens.warn,
            Tone::Err => tokens.err,
            Tone::Neutral | Tone::Accent => tokens.muted,
        };
        let dot = Point::new(left + 4.0, middle + 9.0);
        self.dot(dot, color, tone == Tone::Neutral);
        let look = (12.5, theme::TEXT, tokens.muted);
        let state = fit(state, look.0, look.1, room - 14.0);
        self.words(
            state,
            Point::new(left + 14.0, middle + 9.0),
            look,
            Side::Left,
        );

        let right = area.x + area.width - INSET;
        for (index, (name, value, share)) in load.iter().enumerate() {
            let y = middle - 10.0 + index as f32 * 20.0;
            self.words(name.clone(), Point::new(right - 172.0, y), look, Side::Left);
            let value_look = (12.5, theme::MEDIUM, tokens.secondary);
            self.words(value.clone(), Point::new(right, y), value_look, Side::Right);
            let bar = Point::new(right - 114.0, y - 2.0);
            let mut part = |width: f32, color: Color| {
                let color = self.shade(color);
                let path = Path::rounded_rectangle(bar, Size::new(width, 4.0), 2.0.into());
                self.frame.fill(&path, color);
            };
            part(70.0, tokens.border);
            if *share > 0.0 {
                part((70.0 * share.min(1.0)).max(4.0), tokens.load(*share));
            }
        }
    }

    fn chip(&mut self, chip: &Chip, area: Rectangle, is_chosen: bool, is_hot: bool) {
        let tokens = self.tokens;
        let (edge, width) = match (is_chosen, chip.is_isolated, is_hot) {
            (true, ..) => (tokens.accent, 2.0),
            (_, true, _) => (faded(tokens.err, 0.7), 1.0),
            (_, _, true) => (tokens.muted, 1.0),
            _ => (tokens.border, 1.0),
        };
        let fill = if chip.is_up {
            tokens.elevated
        } else {
            tokens.surface
        };
        // Without what is behind it, even if it is faint.
        self.sheet(
            area,
            CONTROL_RADIUS,
            tokens.surface,
            Color::TRANSPARENT,
            1.0,
        );
        let fill = self.shade(fill);
        self.sheet(area, CONTROL_RADIUS, fill, edge, width);
        let middle = area.center_y();
        self.icon(
            chip.icon,
            Point::new(area.x + 19.0, middle),
            16.0,
            tokens.muted,
        );
        let mut right = area.x + area.width - 15.0;
        self.dot(Point::new(right, middle), chip.tone, !chip.is_up);
        right -= 12.0;
        let color = if chip.is_isolated {
            tokens.err
        } else {
            tokens.muted
        };
        let look = (12.5, theme::TEXT, color);
        self.words(
            chip.value.clone(),
            Point::new(right, middle),
            look,
            Side::Right,
        );
        right -= width_of(&chip.value, look.0, look.1) + 8.0;
        if chip.is_published {
            self.icon(
                Icon::Globe,
                Point::new(right - 7.0, middle),
                14.0,
                tokens.muted,
            );
            right -= 22.0;
        }
        for color in &chip.ports {
            self.dot(Point::new(right - 4.0, middle), *color, false);
            right -= 14.0;
        }
        let left = area.x + 35.0;
        let look = (13.0, theme::MEDIUM, tokens.text);
        let name = fit(&chip.name, look.0, look.1, right - left);
        self.words(name, Point::new(left, middle), look, Side::Left);
    }
}

impl Scene<'_> {
    fn draw_all(&self, frame: &mut Frame) {
        let tokens = self.tokens;
        let size = frame.size();
        let mut y = 12.0;
        while y < size.height {
            let mut x = 12.0;
            while x < size.width {
                frame.fill_rectangle(Point::new(x, y), Size::new(1.5, 1.5), tokens.border);
                x += 22.0;
            }
            y += 22.0;
        }
        let mut pen = Pen {
            frame,
            tokens,
            strength: 1.0,
        };
        for (x, name, count) in &self.titles {
            let look = (13.0, theme::MEDIUM, tokens.secondary);
            // The dots do not go through the words.
            let whole = width_of(name, look.0, look.1) + width_of(count, look.0, look.1) + 16.0;
            let place = Point::new(x - 4.0, 14.0);
            let size = Size::new(whole, 20.0);
            pen.frame.fill_rectangle(place, size, tokens.surface);
            let end = x + width_of(name, look.0, look.1) + 7.0;
            pen.words(name.clone(), Point::new(*x, 24.0), look, Side::Left);
            let look = (13.0, theme::TEXT, tokens.muted);
            pen.words(count.clone(), Point::new(end, 24.0), look, Side::Left);
        }
        for line in &self.lines {
            pen.strength = self.strength(&line.from).min(self.strength(&line.to));
            pen.line(line);
        }
        for host in &self.hosts {
            let key = Key::Host(host.name.clone());
            pen.strength = self.strength(&key);
            let edge = if self.chosen.as_ref() == Some(&key) {
                (tokens.accent, 2.0)
            } else {
                (tokens.platinum, 1.0)
            };
            pen.sheet(host.area, 10.0, tokens.surface, edge.0, edge.1);
            let line = pen.shade(tokens.border);
            for y in &host.lines {
                let place = Point::new(host.area.x + 1.0, *y);
                let size = Size::new(host.area.width - 2.0, 1.0);
                pen.frame.fill_rectangle(place, size, line);
            }
            if let (Some(note), Some(y)) = (&host.note, host.lines.first()) {
                let look = (12.5, theme::TEXT, tokens.muted);
                let place = Point::new(host.area.x + INSET, y + 24.0);
                pen.words(note.clone(), place, look, Side::Left);
            }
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
                pen.sheet(host.area, 10.0, fill, tokens.accent, 2.0);
            }
            let size = Size::new(240.0, CHIP);
            let place = pointer - Vector::new(24.0, CHIP / 2.0);
            pen.chip(chip, Rectangle::new(place, size), true, false);
        } else if let Some(item) = scene.at(pointer)
            && scene.chosen.as_ref() != Some(&item.key)
        {
            let (area, radius) = match &item.look {
                Look::Host { .. } => (item.area, 10.0),
                Look::Chip(_) | Look::More(_) => (item.area, CONTROL_RADIUS),
                _ => (item.area, 8.0),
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
    fn things_beside_each_other_do_not_overlap() {
        // The second one wishes to be above the first, and the third one has no wish.
        let items = [(50.0, Some(300.0)), (50.0, Some(290.0)), (50.0, None)];
        let tops = settle(&items, 48.0, 1000.0);
        assert_eq!(tops, [329.0, 265.0, 393.0]);
        // Near the end they move up again.
        assert_eq!(settle(&items, 48.0, 300.0), [186.0, 122.0, 250.0]);
        // Without enough room they begin at the top.
        assert_eq!(settle(&items, 48.0, 60.0), [112.0, 48.0, 176.0]);
        assert!(settle(&[], 0.0, 0.0).is_empty());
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
