//! Networks, tunnels, published services, traffic, and who may use the API.

use chrono::Utc;
use iced::widget::{column, row, space};
use iced::{Alignment, Length, Padding};
use whiter_core::{FlowDirection, FlowVerdict, LOCAL_DOMAIN, Segment};

use crate::app::{App, Message};
use crate::data::{AuditRecord, Certificate, NetworkState, RouteState, TunnelState};
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::shell::page_head;
use crate::ui::{GAP, Kind, Tone, Ui, View, local_time};
use crate::{say, shell};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Networks,
    Private,
    Routes,
    Traffic,
    Assistants,
}

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let sections = [
        (say!(ui, "networks"), Section::Networks),
        (say!(ui, "private-networks"), Section::Private),
        (say!(ui, "routes"), Section::Routes),
        (say!(ui, "traffic"), Section::Traffic),
        (say!(ui, "assistants"), Section::Assistants),
    ]
    .map(|(name, section)| (name, section == app.network, Message::Network(section)));
    let content = match app.network {
        Section::Networks => view_networks(app),
        Section::Private => column![view_tailnet(app), view_tunnels(app)]
            .spacing(GAP)
            .into(),
        Section::Routes => view_routes(app),
        Section::Traffic => view_traffic(app),
        Section::Assistants => view_assistants(app),
    };
    let verdict = say!(
        ui,
        "network-verdict",
        networks = app.data.networks.all().len(),
        services = app.data.routes.all().len()
    );
    column![
        page_head(app, verdict, None, Vec::new()),
        ui.tabs(sections.into()),
        ui.page(content),
    ]
    .spacing(16)
    .into()
}

fn add(app: &App, is_allowed: bool, dialog: Dialog) -> View<'_> {
    let ui = app.ui();
    let message = is_allowed.then_some(Message::Ask(dialog));
    ui.button(Some(Icon::Plus), say!(ui, "add"), Kind::Primary, message)
}

fn remove(app: &App, is_allowed: bool, dialog: Dialog) -> Option<View<'_>> {
    let ui = app.ui();
    let message = Some(Message::Ask(dialog));
    is_allowed.then(|| ui.icon_button(Icon::Trash2, say!(ui, "remove"), message))
}

/// Entries, or why there are none.
fn list<'a>(
    app: &'a App,
    error: Option<&'a String>,
    entries: Vec<View<'a>>,
    empty: (Icon, String),
) -> View<'a> {
    let ui = app.ui();
    match error {
        Some(error) => ui.notice(Icon::TriangleAlert, Tone::Err, error.clone()),
        None if entries.is_empty() => ui.empty(empty.0, empty.1),
        None => ui.list(entries),
    }
}

fn view_networks(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.networks;
    let entries = slot
        .all()
        .iter()
        .map(|state| view_network(app, state))
        .collect();
    let empty = (Icon::Network, say!(ui, "networks-empty"));
    let content = list(app, slot.error.as_ref(), entries, empty);
    let add = add(app, app.is_admin(), Dialog::Network);
    ui.section(say!(ui, "networks"), add, content).into()
}

fn view_network<'a>(app: &'a App, state: &'a NetworkState) -> View<'a> {
    let ui = app.ui();
    let network = &state.network;
    let segment = match &network.segment {
        Segment::Internal => say!(ui, "segment-internal"),
        Segment::Uplink { interface } => format!("{} {interface}", say!(ui, "segment-uplink")),
        Segment::Vlan { interface, vlan } => format!("VLAN {vlan}, {interface}"),
        Segment::Vxlan { vni, peers, .. } => format!("VXLAN {vni}, {}", peers.len() + 1),
    };
    let mut detail = segment;
    if let Some(address) = &network.address {
        detail = format!("{detail}, {address}");
    }
    if !network.description.is_empty() {
        detail = format!("{detail}, {}", network.description);
    }
    if let Some(error) = &state.error {
        detail.clone_from(error);
    }
    let tone = state_tone(state.active, state.error.as_ref());
    let mut right = Vec::new();
    if network.nat {
        right.push(ui.badge("NAT", Tone::Neutral));
    }
    if network.dhcp.is_some() {
        let count = say!(ui, "dhcp-leases", count = state.leases.len());
        right.push(ui.badge(count, Tone::Neutral));
    }
    if network.vlan_aware {
        right.push(ui.badge(say!(ui, "vlan-aware"), Tone::Neutral));
    }
    let project = network
        .project_id
        .clone()
        .unwrap_or_else(|| say!(ui, "all-projects"));
    right.push(ui.badge(project, Tone::Neutral));
    right.extend(remove(
        app,
        app.is_admin(),
        Dialog::DeleteNetwork(network.name.clone()),
    ));
    let entry = ui.entry(Icon::Network, tone, network.name.clone(), detail, right);
    if state.leases.is_empty() {
        return entry;
    }
    let mut lines = column![entry].spacing(5);
    for lease in &state.leases {
        let name = format!("{}.{LOCAL_DOMAIN}", lease.name);
        let line = row![
            space::horizontal().width(22),
            ui.body(name).width(Length::Fill),
            ui.small(lease.mac.as_str()).width(150),
            ui.small(lease.address.to_string()).width(110),
        ]
        .spacing(9)
        .align_y(Alignment::Center);
        lines = lines.push(line);
    }
    // The line below does not touch the last of them.
    lines.push(space::vertical().height(5)).into()
}

fn state_tone(is_active: bool, error: Option<&String>) -> Tone {
    match (is_active, error) {
        (_, Some(_)) => Tone::Err,
        (true, None) => Tone::Ok,
        (false, None) => Tone::Neutral,
    }
}

fn view_tailnet(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.tailnet;
    let is_member = slot
        .value
        .as_ref()
        .is_some_and(|tailnet| tailnet.state == "Running");
    let mut actions = row![].spacing(7);
    if app.is_admin() {
        actions = actions.push(ui.secondary(
            Icon::Waypoints,
            say!(ui, "tailnet-join"),
            Message::Ask(Dialog::Tailnet),
        ));
        if is_member {
            let leave = Message::Ask(Dialog::LeaveTailnet);
            actions = actions.push(ui.danger(Icon::LogOut, say!(ui, "tailnet-leave"), leave));
        }
    }
    let content = if let Some(error) = &slot.error {
        ui.notice(Icon::Info, Tone::Neutral, error.clone())
    } else if let Some(tailnet) = &slot.value {
        let addresses = tailnet.addresses.iter().map(ToString::to_string);
        let mut facts = vec![(say!(ui, "state"), tailnet.state.clone())];
        if let Some(name) = &tailnet.dns_name {
            facts.push(("MagicDNS".to_owned(), name.trim_end_matches('.').to_owned()));
        }
        if let Some(name) = &tailnet.tailnet {
            facts.push(("Tailnet".to_owned(), name.clone()));
        }
        facts.push((
            say!(ui, "addresses"),
            addresses.collect::<Vec<_>>().join(", "),
        ));
        let peers = format!("{} / {}", tailnet.peers_online, tailnet.peers_total);
        facts.push((say!(ui, "peers-online"), peers));
        let mut content = column![ui.facts(facts)].spacing(10);
        for warning in &tailnet.warnings {
            content = content.push(ui.notice(Icon::TriangleAlert, Tone::Warn, warning.clone()));
        }
        content.into()
    } else {
        ui.empty(Icon::Loader, say!(ui, "loading"))
    };
    ui.section("Tailscale / Headscale".to_owned(), actions, content)
        .into()
}

fn view_tunnels(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.tunnels;
    let entries = slot
        .all()
        .iter()
        .map(|state| view_tunnel(app, state))
        .collect();
    let empty = (Icon::Shield, say!(ui, "tunnels-empty"));
    let content = list(app, slot.error.as_ref(), entries, empty);
    let add = add(app, app.is_admin(), Dialog::Tunnel);
    ui.section("WireGuard".to_owned(), add, content).into()
}

fn view_tunnel<'a>(app: &'a App, state: &'a TunnelState) -> View<'a> {
    let ui = app.ui();
    let tunnel = &state.tunnel;
    let detail = match &state.error {
        Some(error) => error.clone(),
        None => format!("{}, UDP {}", tunnel.address, tunnel.listen_port),
    };
    let tone = state_tone(state.active, state.error.as_ref());
    let copy = Some(Message::Copy(tunnel.public_key.clone()));
    let mut right = vec![ui.icon_button(Icon::Copy, say!(ui, "copy-public-key"), copy)];
    right.extend(remove(
        app,
        app.is_admin(),
        Dialog::DeleteTunnel(tunnel.name.clone()),
    ));
    let mut lines = column![ui.entry(Icon::Shield, tone, tunnel.name.clone(), detail, right)];
    for peer in &tunnel.peers {
        let status = state
            .status
            .iter()
            .find(|status| status.public_key == peer.public_key);
        let seen = status.and_then(|status| status.last_handshake);
        let now = u64::try_from(Utc::now().timestamp()).unwrap_or(0);
        // A connection that is used exchanges new keys every two minutes.
        let is_alive = seen.is_some_and(|seen| now.saturating_sub(seen) < 180);
        let traffic = status.map_or_else(String::new, |status| {
            format!(
                "{} / {}",
                ui.bytes(status.received_bytes),
                ui.bytes(status.sent_bytes)
            )
        });
        let color = ui.tone(if is_alive { Tone::Ok } else { Tone::Neutral });
        let endpoint = status.and_then(|status| status.endpoint.as_deref());
        let endpoint = endpoint.or(peer.endpoint.as_deref()).unwrap_or("-");
        let line = row![
            space::horizontal().width(22),
            ui.dot(color),
            ui.body(peer.name.as_str()).width(150),
            ui.small(endpoint).width(Length::Fill),
            ui.small(traffic),
        ]
        .spacing(9)
        .align_y(Alignment::Center);
        lines = lines.push(line);
    }
    lines.spacing(5).into()
}

fn view_routes(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.routes;
    let entries = slot
        .all()
        .iter()
        .filter(|state| app.shows(&state.route.project_id));
    let entries = entries.map(|state| view_route(app, state)).collect();
    let empty = (Icon::Globe, say!(ui, "routes-empty"));
    let content = list(app, slot.error.as_ref(), entries, empty);
    let can_add = app.can_operate() && !app.data.workloads.all().is_empty();
    let add = add(app, can_add, Dialog::Route);
    ui.section(say!(ui, "routes"), add, content).into()
}

fn view_route<'a>(app: &'a App, state: &'a RouteState) -> View<'a> {
    let ui = app.ui();
    let route = &state.route;
    let name = match (&route.domain, &route.tailnet) {
        (Some(domain), _) if route.https => format!("https://{domain}"),
        (Some(domain), _) => format!("http://{domain}"),
        (None, Some(tailnet)) => format!("Tailnet :{}", tailnet.port),
        (None, None) => format!(":{}", route.port),
    };
    let workload = app.data.workload(route.vmid);
    let workload = workload.map_or_else(|| route.vmid.to_string(), |known| known.name.clone());
    let upstream = state.upstream.as_deref().unwrap_or("-");
    let mut detail = format!("{workload}:{}, {upstream}", route.port);
    let mut right = Vec::new();
    match &state.certificate {
        Some(Certificate::Valid { expires_utc }) => {
            let until = say!(ui, "certificate-until", time = local_time(expires_utc));
            right.push(ui.badge(until, Tone::Ok));
        }
        Some(Certificate::Pending) => {
            right.push(ui.badge(say!(ui, "certificate-pending"), Tone::Warn));
        }
        Some(Certificate::Failed { error }) => {
            right.push(ui.badge(say!(ui, "certificate-failed"), Tone::Err));
            detail.clone_from(error);
        }
        None => {}
    }
    if route.tailnet.is_some() {
        let is_ok = state.tailnet_error.is_none();
        right.push(ui.badge("Tailnet", if is_ok { Tone::Ok } else { Tone::Err }));
    }
    if let Some(error) = &state.tailnet_error {
        detail.clone_from(error);
    }
    let tone = if state.upstream.is_some() {
        Tone::Ok
    } else {
        Tone::Warn
    };
    right.extend(remove(
        app,
        app.can_operate(),
        Dialog::DeleteRoute(route.id, name.clone()),
    ));
    ui.entry(Icon::Globe, tone, name, detail, right)
}

fn view_traffic(app: &App) -> View<'_> {
    let ui = app.ui();
    let flows = app
        .data
        .live
        .flows
        .iter()
        .filter(|flow| app.shows(&flow.project_id));
    let entries: Vec<_> = flows
        .take(100)
        .map(|flow| {
            let event = &flow.event;
            let end = |address: Option<std::net::IpAddr>, port: Option<u16>| {
                let address = address.map_or_else(|| "?".to_owned(), |known| known.to_string());
                port.map_or_else(|| address.clone(), |port| format!("{address}:{port}"))
            };
            let source = end(event.source, event.source_port);
            let destination = end(event.destination, event.destination_port);
            let (tone, verdict) = match event.verdict {
                FlowVerdict::Accept => (Tone::Ok, say!(ui, "flow-accepted")),
                FlowVerdict::Drop => (Tone::Err, say!(ui, "flow-dropped")),
            };
            let direction = match event.direction {
                FlowDirection::In => say!(ui, "flow-in"),
                FlowDirection::Out => say!(ui, "flow-out"),
            };
            let name = app
                .data
                .workload(event.vmid)
                .map(|known| known.name.as_str());
            row![
                ui.small(local_time(&event.timestamp_utc)).width(130),
                ui.name(name.unwrap_or("?")).width(140),
                ui.small(direction).width(60),
                ui.small(event.protocol.as_str()).width(50),
                ui.small(format!("{source} → {destination}"))
                    .width(Length::Fill),
                ui.badge(verdict, tone),
            ]
            .spacing(10)
            .padding(Padding::from([7, 0]))
            .align_y(Alignment::Center)
            .into()
        })
        .collect();
    let empty = (Icon::Activity, say!(ui, "traffic-empty"));
    let content = list(app, None, entries, empty);
    let nothing = space::horizontal().width(0);
    ui.section(say!(ui, "traffic"), nothing, content).into()
}

fn view_assistants(app: &App) -> View<'_> {
    let ui = app.ui();
    let nothing = || space::horizontal().width(0);
    let slot = &app.data.tokens;
    let tokens = slot.all().iter().map(|token| {
        let icon = if token.mcp { Icon::Bot } else { Icon::KeyRound };
        let expires = local_time(&token.expires_utc.to_rfc3339());
        let until = say!(ui, "valid-until", time = expires);
        let projects = token.projects.join(", ");
        let detail = format!("{}, {projects}, {until}", token.username);
        let scope = match token.scope.as_str() {
            "admin" => say!(ui, "role-admin"),
            "operator" => say!(ui, "role-operator"),
            "notices" => say!(ui, "scope-notices"),
            _ => say!(ui, "role-read-only"),
        };
        let mut right = vec![ui.badge(scope, Tone::Neutral)];
        if token.mcp {
            right.push(ui.badge("MCP", Tone::Neutral));
        }
        right.extend(remove(
            app,
            true,
            Dialog::DeleteToken(token.id, token.name.clone()),
        ));
        let is_valid = token.expires_utc > Utc::now();
        let tone = if is_valid { Tone::Ok } else { Tone::Err };
        ui.entry(icon, tone, token.name.clone(), detail, right)
    });
    let empty = (Icon::Bot, say!(ui, "tokens-empty"));
    let tokens = list(app, slot.error.as_ref(), tokens.collect(), empty);
    let tokens = column![
        ui.notice(Icon::Info, Tone::Neutral, say!(ui, "mcp-note")),
        tokens
    ];
    let add = add(app, true, Dialog::Token);
    let tokens = ui.section(say!(ui, "tokens"), add, tokens.spacing(8));

    let open = app
        .data
        .open_approvals()
        .map(|ticket| shell::approval(app, ticket));
    let empty = (Icon::ShieldCheck, say!(ui, "approvals-empty"));
    let open = list(
        app,
        app.data.approvals.error.as_ref(),
        open.collect(),
        empty,
    );
    let approvals = ui.section(say!(ui, "approvals"), nothing(), open);

    let slot = &app.data.audit;
    let records = slot
        .value
        .as_ref()
        .map(|page| page.records.as_slice())
        .unwrap_or_default();
    let records = records
        .iter()
        .filter(|record| record.outcome != "intent")
        .take(60);
    let records = records.map(|record| view_record(app, record)).collect();
    let empty = (Icon::History, say!(ui, "audit-empty"));
    let audit = list(app, slot.error.as_ref(), records, empty);
    let audit = ui.section(say!(ui, "detail-audit"), nothing(), audit);
    row![
        column![tokens, approvals]
            .spacing(GAP)
            .width(Length::FillPortion(1)),
        column![audit].width(Length::FillPortion(1)),
    ]
    .spacing(GAP)
    .into()
}

/// Only what has not worked needs a word.
pub fn failure<'a>(ui: Ui<'a>, outcome: &str) -> Option<View<'a>> {
    let word = match outcome {
        "succeeded" => return None,
        "denied" => say!(ui, "outcome-denied"),
        _ => say!(ui, "outcome-failed"),
    };
    Some(ui.badge(word, Tone::Err))
}

fn view_record<'a>(app: &'a App, record: &'a AuditRecord) -> View<'a> {
    let ui = app.ui();
    let mut right = Vec::new();
    if record.via_mcp {
        right.push(ui.badge("MCP", Tone::Neutral));
    }
    if record.jit_approved {
        right.push(ui.badge("JIT", Tone::Warn));
    }
    let failure = failure(ui, &record.outcome);
    let tone = failure.as_ref().map_or(Tone::Neutral, |_| Tone::Err);
    right.extend(failure);
    let time = local_time(&record.timestamp_utc);
    let detail = format!(
        "{}, {time}, {}",
        record.actor,
        app.describe_target(&record.target)
    );
    let icon = if record.via_mcp {
        Icon::Bot
    } else {
        Icon::User
    };
    let name = format!("#{} {}", record.sequence, record.action);
    ui.entry(icon, tone, name, detail, right)
}
