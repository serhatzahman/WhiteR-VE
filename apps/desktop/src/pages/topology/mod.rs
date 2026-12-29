//! A map of the cluster: what is outside, the networks, and the hosts with what runs on them. A
//! workload that is dropped on another host moves there.

mod scene;
mod survey;

use std::collections::HashSet;
use std::rc::Rc;

use iced::widget::{Canvas, canvas, column, container, responsive, row, stack, text};
use iced::{Alignment, Color, Length, Padding, Size};
use whiter_core::{FlowVerdict, Workload, WorkloadStatus};

use scene::{Ground, Hand, Scene, link_name, segment_name};
use survey::{Link, Survey, links};

pub use survey::Key;

use crate::app::{self, App, Page};
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::pages::overview::condition;
use crate::pages::workload::{
    addresses, cpu_share, first_console, is_template, kind_name, status, used_memory, view_menu,
};
use crate::say;
use crate::shell::page_head;
use crate::ui::{BAR, GAP, INSET, Kind, RADIUS, Tone, Ui, View, framed, joined, share};

#[derive(Debug, Clone)]
pub enum Message {
    Choose(Key),
    Clear,
    Search(String),
    /// Shows all workloads of a host in one network.
    Expand(String, Link),
    Drop {
        vmid: u32,
        node: String,
    },
}

#[derive(Default)]
pub struct Topology {
    chosen: Option<Key>,
    search: String,
    expanded: HashSet<(String, Link)>,
    cache: canvas::Cache,
}

impl Topology {
    pub fn repaint(&self) {
        self.cache.clear();
    }

    pub fn clear(&mut self) {
        self.chosen = None;
    }

    /// Returns what has to happen elsewhere.
    pub fn update(&mut self, message: Message) -> Option<app::Message> {
        match message {
            Message::Choose(key) if self.chosen.as_ref() == Some(&key) => self.clear(),
            Message::Choose(key) => self.chosen = Some(key),
            Message::Clear => self.clear(),
            Message::Search(search) => {
                self.search = search;
                self.clear();
            }
            Message::Expand(host, link) => {
                self.expanded.insert((host, link));
            }
            Message::Drop { vmid, node } => {
                return Some(app::Message::Ask(Dialog::Migrate(vmid, Some(node))));
            }
        }
        None
    }
}

/// The color of a network, which it has wherever it is named.
pub fn color_of(app: &App, network: &str) -> Color {
    let mut known = app.data.networks.all().iter();
    let index = known.position(|known| known.network.name == network);
    let color = index.and_then(|index| app.tokens.networks.get(index));
    color.copied().unwrap_or(app.tokens.muted)
}

const DOCK: f32 = 76.0;

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let state = &app.topology;
    let search = ui.search(&state.search, |search| {
        app::Message::Topology(Message::Search(search))
    });
    let hint = ui.body(say!(ui, "map-hint")).color(ui.tokens.muted);
    let shown = app.data.workloads.all().iter();
    let shown = shown.filter(|one| app.shows(&one.project_id) && !is_template(one));
    let hosts = app.data.cluster.value.as_ref();
    let name = say!(
        ui,
        "topology-verdict",
        workloads = shown.count(),
        hosts = hosts.map_or(0, |cluster| cluster.nodes.len()),
        networks = app.data.networks.all().len()
    );
    let head = page_head(app, name, Some(hint.into()), vec![search]);
    let map = responsive(move |size| view_map(app, size));
    column![head, map].spacing(16).into()
}

fn view_map(app: &App, size: Size) -> View<'_> {
    let ui = app.ui();
    let state = &app.topology;
    let map = Survey::new(app);
    if map.hosts.is_empty() {
        return ui.empty(Icon::Loader, say!(ui, "loading"));
    }
    // What was chosen may be gone, or belong to another project.
    let chosen = state.chosen.as_ref().filter(|key| map.has(key));
    let lit = match chosen {
        Some(key) => Some(map.reach(key)),
        None if state.search.trim().is_empty() => None,
        None => Some(map.matching(app, &state.search)),
    };
    let scene = Scene::new(app, &map, lit, &state.expanded, size.width - BAR);
    let scene = Rc::new(scene);
    let height = scene.height.max(size.height - DOCK - 2.0 * GAP);
    let ground = Canvas::new(Ground(Rc::clone(&scene)));
    let hand = Canvas::new(Hand(scene));
    let stage = stack![
        ground.width(Length::Fill).height(height),
        hand.width(Length::Fill).height(height),
    ];
    let stage = container(stage).padding(Padding::ZERO.right(BAR));
    let dock: View<'_> = match chosen {
        Some(key) => {
            let tokens = ui.tokens;
            let dock = view_dock(app, &map, key, size.width);
            container(dock)
                .padding(Padding::from([0.0, INSET]))
                .center_y(DOCK)
                .style(move |_| framed(tokens.float, tokens.float_line, RADIUS))
                .into()
        }
        None => view_idle(app, &map),
    };
    let dock = container(dock).padding(Padding::from([GAP, 0.0]).right(BAR));
    column![ui.scroll(stage).height(Length::Fill), dock].into()
}

fn view_idle<'a>(app: &'a App, map: &Survey<'_>) -> View<'a> {
    let ui = app.ui();
    let hint = if app.can_operate() && map.hosts.len() > 1 {
        say!(ui, "topology-hint")
    } else {
        say!(ui, "map-nothing-chosen")
    };
    row![
        ui.icon(Icon::MousePointer2, 16.0, ui.tokens.muted),
        ui.small(hint),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}

// What is known about the choice

/// Something about it, with the most important first: there may not be room for everything.
struct Fact<'a> {
    name: String,
    value: View<'a>,
    /// How wide it is compared with the others.
    parts: u16,
}

struct Dock<'a> {
    name: String,
    state: Option<(Tone, String)>,
    about: String,
    facts: Vec<Fact<'a>>,
    actions: Vec<View<'a>>,
}

fn fact(ui: Ui<'_>, name: String, value: String) -> Fact<'_> {
    let value = ui.body(value).color(ui.tokens.text);
    let value = value.wrapping(text::Wrapping::None).into();
    Fact {
        name,
        value,
        parts: 1,
    }
}

fn problem(ui: Ui<'_>, error: Option<String>) -> Option<Fact<'_>> {
    let error = error?;
    let value = ui.body(error).color(ui.tokens.err);
    Some(Fact {
        name: say!(ui, "map-problem"),
        value: value.into(),
        // The server explains it with a sentence.
        parts: 2,
    })
}

fn measure(ui: Ui<'_>, name: String, value: String, share: f32) -> Fact<'_> {
    let value = ui.body(value).color(ui.tokens.text);
    let value = value.wrapping(text::Wrapping::None);
    let value = column![value, ui.bar(share, 112)].spacing(5).into();
    Fact {
        name,
        value,
        parts: 1,
    }
}

fn view_dock<'a>(app: &'a App, map: &Survey<'a>, key: &Key, width: f32) -> View<'a> {
    let ui = app.ui();
    let Some(dock) = describe(app, map, key) else {
        return view_idle(app, map);
    };
    let mut about = row![].spacing(10).align_y(Alignment::Center);
    if let Some((tone, name)) = dock.state {
        about = about.push(ui.state(tone, name));
    }
    let about = about.push(ui.small(dock.about).wrapping(text::Wrapping::None));
    let name = ui.title(dock.name);
    let name = column![name.wrapping(text::Wrapping::None), about].spacing(3);
    let is_narrow = width < 900.0;
    let name = container(name)
        .width(if is_narrow { 210 } else { 290 })
        .clip(true);
    // As many as fit between the name and the actions.
    let room = width - if is_narrow { 470.0 } else { 640.0 };
    let shown = (room / 118.0).max(1.0) as usize;
    let mut facts = row![].spacing(20);
    for fact in dock.facts.into_iter().take(shown) {
        let parts = fact.parts;
        let fact = column![ui.small(fact.name), fact.value].spacing(2);
        facts = facts.push(container(fact).width(Length::FillPortion(parts)).clip(true));
    }
    let clear = Some(app::Message::Topology(Message::Clear));
    let mut line = row![name, facts.width(Length::Fill)]
        .spacing(8)
        .align_y(Alignment::Center);
    for action in dock.actions {
        line = line.push(action);
    }
    line.push(ui.icon_button(Icon::X, say!(ui, "map-clear"), clear))
        .into()
}

fn go(ui: Ui<'_>, name: String, page: Page) -> View<'_> {
    ui.button(None, name, Kind::Secondary, Some(app::Message::Go(page)))
}

fn describe<'a>(app: &'a App, map: &Survey<'a>, key: &Key) -> Option<Dock<'a>> {
    let ui = app.ui();
    let state = |is_active: bool| {
        if is_active {
            (Tone::Ok, say!(ui, "active"))
        } else {
            (Tone::Err, say!(ui, "inactive"))
        }
    };
    match key {
        Key::Workload(vmid) => {
            let one = map.all.iter().find(|one| one.vmid == *vmid)?;
            Some(describe_workload(app, one))
        }
        Key::Network(name) => {
            let network = map.networks.iter().find(|one| one.name == *name)?;
            let known = network.about.map(|about| &about.network);
            let link = Link::Network(name.clone());
            let used = map.all.iter().filter(|one| links(one).contains(&link));
            let address = known.and_then(|one| one.address.as_ref());
            let address = match address {
                Some(address) => fact(ui, say!(ui, "address"), address.to_string()),
                None => fact(ui, say!(ui, "address"), say!(ui, "none")),
            };
            let mut facts = Vec::new();
            facts.extend(problem(ui, network.about.and_then(|one| one.error.clone())));
            let segment = segment_name(ui, network.about);
            facts.push(fact(ui, say!(ui, "segment"), segment));
            facts.push(address);
            let count = used.count().to_string();
            facts.push(fact(ui, say!(ui, "workloads"), count));
            if let Some(about) = network.about.filter(|one| one.network.dhcp.is_some()) {
                let leases = about.leases.len().to_string();
                facts.push(fact(ui, "DHCP".to_owned(), leases));
            }
            Some(Dock {
                name: name.clone(),
                state: network.about.map(|about| state(about.active)),
                about: known.map_or_else(String::new, |one| one.description.clone()),
                facts,
                actions: vec![go(ui, say!(ui, "networks"), Page::Network)],
            })
        }
        Key::Host(name) => {
            let host = map.hosts.iter().find(|one| one.name() == name)?;
            let live = app.data.nodes().iter().find(|one| one.name == *name);
            let mut facts = Vec::new();
            if let Some(live) = live.filter(|_| host.known.online) {
                let cpu = ui.percent(live.cpu_usage_pct);
                let load = live.cpu_usage_pct / 100.0;
                facts.push(measure(ui, say!(ui, "processor"), cpu, load));
                let (used, whole) = (live.memory_used_mib, live.memory_total_mib);
                let load = share(used as f64, whole as f64);
                let memory = format!("{} / {}", ui.mebibytes(used), ui.mebibytes(whole));
                facts.push(measure(ui, say!(ui, "memory"), memory, load));
                let health = ui.percent(f32::from(live.smart_health_pct));
                facts.push(fact(ui, say!(ui, "disk-health"), health));
            }
            let here = host.lanes.iter().flat_map(|(_, here)| here);
            let here: Vec<_> = here.filter(|one| !is_template(one)).collect();
            let running = here.iter();
            let running = running.filter(|one| one.status == WorkloadStatus::Running);
            let running = say!(
                ui,
                "running-of",
                running = running.count(),
                all = here.len()
            );
            facts.push(fact(ui, say!(ui, "workloads"), running));
            Some(Dock {
                name: name.clone(),
                state: Some(condition(ui, host.known)),
                about: String::new(),
                facts,
                actions: Vec::new(),
            })
        }
        Key::Card(name) => {
            let card = map.cards.iter().find(|one| one.name == *name)?;
            let about = if card.is_tunnel {
                say!(ui, "map-other-hosts")
            } else {
                say!(ui, "map-card")
            };
            Some(Dock {
                name: name.clone(),
                state: None,
                about,
                facts: vec![fact(ui, say!(ui, "networks"), card.networks.join(", "))],
                actions: Vec::new(),
            })
        }
        Key::Way(name) => {
            let way = map.ways.iter().find(|one| one.name == *name)?;
            let mut facts = Vec::new();
            facts.extend(problem(ui, way.error.clone()));
            let address = way.address.clone().unwrap_or_default();
            facts.push(fact(ui, say!(ui, "address"), address));
            facts.push(fact(ui, say!(ui, "node"), way.host.clone()));
            Some(Dock {
                name: name.clone(),
                state: Some((way.tone, state(way.tone == Tone::Ok).1)),
                about: joined([&way.kind, &say!(ui, "map-devices", count = way.devices)]),
                facts,
                actions: vec![go(ui, "VPN".to_owned(), Page::Network)],
            })
        }
        Key::Lane(..) => None,
    }
}

fn describe_workload<'a>(app: &'a App, one: &'a Workload) -> Dock<'a> {
    let ui = app.ui();
    let mut facts = Vec::new();
    if let Some(load) = cpu_share(app, one) {
        let words = ui.percent(load * 100.0);
        facts.push(measure(ui, say!(ui, "processor"), words, load));
    }
    if let Some(used) = used_memory(app, one) {
        let whole = one.memory.to_mib();
        let words = format!("{} / {}", ui.mebibytes(used), ui.mebibytes(whole));
        let load = share(used as f64, whole as f64);
        facts.push(measure(ui, say!(ui, "memory"), words, load));
    }
    let networks: Vec<String> = links(one).iter().map(|link| link_name(ui, link)).collect();
    facts.push(fact(ui, say!(ui, "network"), networks.join(", ")));
    if let Some(address) = addresses(app, one).into_iter().next() {
        facts.push(fact(ui, say!(ui, "address"), address));
    }
    let routes = app.data.routes.all().iter();
    for known in routes.filter(|known| known.route.vmid == one.vmid).take(1) {
        let port = known.route.tailnet.map(|service| service.port);
        let port = port.map_or_else(String::new, |port| format!("Tailscale :{port}"));
        let name = known.route.domain.clone().unwrap_or(port);
        facts.push(fact(ui, say!(ui, "published-as"), name));
    }
    // What the firewall has decided lately.
    let flows = app.data.live.flows.iter();
    let flows = flows.filter(|flow| flow.event.vmid == one.vmid);
    let (accepted, dropped): (Vec<_>, Vec<_>) =
        flows.partition(|flow| flow.event.verdict == FlowVerdict::Accept);
    if !accepted.is_empty() || !dropped.is_empty() {
        let (accepted, dropped) = (accepted.len(), dropped.len());
        let counts = say!(ui, "map-flows", accepted = accepted, dropped = dropped);
        facts.push(fact(ui, say!(ui, "traffic"), counts));
    }
    let details = app::Message::Select(one.vmid);
    let details = ui.button(None, say!(ui, "details"), Kind::Secondary, Some(details));
    let mut actions = vec![details];
    if app.can_operate() && one.status == WorkloadStatus::Running {
        let open = Some(app::Message::Open(first_console(one)));
        actions.push(ui.icon_button(Icon::Terminal, say!(ui, "console"), open));
    }
    actions.push(view_menu(app, one, Kind::Ghost));
    Dock {
        name: one.name.clone(),
        state: Some(status(ui, one)),
        about: joined([
            &one.vmid.to_string(),
            kind_name(one.kind),
            &one.project_id,
            &one.node,
        ]),
        facts,
        actions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_click_clears_the_choice() {
        let mut state = Topology::default();
        let key = || Key::Network("vmbr0".to_owned());
        assert!(state.update(Message::Choose(key())).is_none());
        assert_eq!(state.chosen, Some(key()));
        state.update(Message::Choose(key()));
        assert_eq!(state.chosen, None);
        state.update(Message::Choose(key()));
        // A search shows something else.
        state.update(Message::Search("web".to_owned()));
        assert_eq!(state.chosen, None);
        let node = "pve-02".to_owned();
        let moved = state.update(Message::Drop { vmid: 100, node });
        assert!(matches!(
            moved,
            Some(app::Message::Ask(Dialog::Migrate(100, Some(_))))
        ));
    }
}
