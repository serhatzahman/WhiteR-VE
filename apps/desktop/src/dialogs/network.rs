//! Dialogs about networks and about who may use the API.

use std::collections::BTreeSet;

use serde_json::Value;
use whiter_client::{ApiRequest, Method};

use super::{Built, Maker, optional_number, run};
use crate::data::Topic;
use crate::form::{Field, Form, Input, choice, object, optional};
use crate::icons::Icon;
use crate::say;
use crate::shell::TOKEN;
use crate::ui::Tone;
use crate::work::{Call, Operation};

/// Things that people separate by commas or spaces.
fn list(text: &str) -> Value {
    let parts = text.split([',', ' ', '\n']).map(str::trim);
    let parts = parts.filter(|part| !part.is_empty()).map(str::to_owned);
    parts.collect::<Vec<_>>().into()
}

impl Maker<'_> {
    pub(super) fn network(&self) -> Form {
        let ui = self.ui;
        let kinds = vec![
            choice("internal", say!(ui, "segment-internal")),
            choice("uplink", say!(ui, "segment-uplink")),
            choice("vlan", "VLAN"),
            choice("vxlan", "VXLAN"),
        ];
        let mut projects = vec![choice("", say!(ui, "all-projects"))];
        projects.extend(self.projects());
        let fields = vec![
            Field::text("name", say!(ui, "name"), "").placeholder("vmbr1"),
            Field::text("about", say!(ui, "description"), ""),
            Field::choice("project", say!(ui, "project"), projects),
            Field::pills("type", say!(ui, "segment"), kinds),
            Field::text("interface", say!(ui, "interface"), "")
                .placeholder("eno1")
                .when("type", &["uplink", "vlan"]),
            Field::text("tag", "VLAN".to_owned(), "").when("type", &["vlan"]),
            Field::text("vni", "VNI".to_owned(), "").when("type", &["vxlan"]),
            Field::text("local", say!(ui, "vxlan-local"), "")
                .placeholder("10.0.0.1")
                .when("type", &["vxlan"]),
            Field::text("peers", say!(ui, "vxlan-peers"), "")
                .placeholder("10.0.0.2, 10.0.0.3")
                .when("type", &["vxlan"]),
            Field::text("address", say!(ui, "host-address"), "")
                .placeholder("10.10.0.1/24")
                .hint(say!(ui, "host-address-hint")),
            Field::toggle("nat", "NAT".to_owned(), false).hint(say!(ui, "nat-hint")),
            Field::toggle("dhcp", say!(ui, "dhcp"), false).hint(say!(ui, "dhcp-hint")),
            Field::text("first", say!(ui, "dhcp-first"), "")
                .placeholder("10.10.0.100")
                .hint(say!(ui, "dhcp-range-hint"))
                .when("dhcp", &["true"]),
            Field::text("last", say!(ui, "dhcp-last"), "")
                .placeholder("10.10.0.199")
                .when("dhcp", &["true"]),
            Field::toggle("aware", say!(ui, "vlan-aware"), false),
            Field::text("mtu", "MTU".to_owned(), "").placeholder(&say!(ui, "automatic")),
        ];
        let title = say!(ui, "network-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let kind = form.get("type");
            let segment = match kind.as_str() {
                "uplink" => object([
                    ("type", kind.into()),
                    ("interface", form.required("interface", &texts)?.into()),
                ]),
                "vlan" => object([
                    ("type", kind.into()),
                    ("interface", form.required("interface", &texts)?.into()),
                    ("vlan", form.number::<u16>("tag", &texts)?.into()),
                ]),
                "vxlan" => object([
                    ("type", kind.into()),
                    ("vni", form.number::<u32>("vni", &texts)?.into()),
                    ("local", form.required("local", &texts)?.into()),
                    ("peers", list(&form.required("peers", &texts)?)),
                ]),
                _ => object([("type", kind.into())]),
            };
            let dhcp = if form.is_on("dhcp") {
                object([
                    ("first", optional(form.get("first"))),
                    ("last", optional(form.get("last"))),
                ])
            } else {
                Value::Null
            };
            let body = object([
                ("project_id", optional(form.get("project"))),
                ("description", form.get("about").into()),
                ("segment", segment),
                ("vlan_aware", form.is_on("aware").into()),
                ("address", optional(form.get("address"))),
                ("nat", form.is_on("nat").into()),
                ("dhcp", dhcp),
                ("mtu", optional_number(form, "mtu", &texts)?),
            ]);
            let request = ApiRequest::new(Method::PUT, &["networks", &name]).body(body);
            let operation = Operation::new(format!("{job}: {name}"), Call::Plain(request));
            run(operation.outdates(&[Topic::Networks]))
        };
        Form::new(Icon::Network, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn tunnel(&self) -> Form {
        let ui = self.ui;
        let fields = vec![
            Field::text("name", say!(ui, "name"), "wg0"),
            Field::text("address", say!(ui, "address"), "10.99.0.1/24"),
            Field::text("port", say!(ui, "port"), "51820"),
            Field::text("peer", say!(ui, "peer-name"), "").placeholder(&say!(ui, "optional")),
            Field::text("key", say!(ui, "peer-key"), "").hint(say!(ui, "peer-key-hint")),
            Field::text("endpoint", say!(ui, "peer-endpoint"), "")
                .placeholder("vpn.example.com:51820"),
            Field::text("allowed", say!(ui, "peer-networks"), "").placeholder("10.99.0.2/32"),
        ];
        let title = say!(ui, "tunnel-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let mut peers = Vec::new();
            let peer = form.get("peer");
            if !peer.is_empty() {
                peers.push(object([
                    ("name", peer.into()),
                    ("public_key", form.required("key", &texts)?.into()),
                    ("endpoint", optional(form.get("endpoint"))),
                    ("allowed_ips", list(&form.required("allowed", &texts)?)),
                    ("keepalive_secs", 25.into()),
                ]));
            }
            let body = object([
                ("address", form.required("address", &texts)?.into()),
                ("listen_port", form.number::<u16>("port", &texts)?.into()),
                ("peers", peers.into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["wireguard", &name]).body(body);
            let operation = Operation::new(format!("{job}: {name}"), Call::Plain(request));
            run(operation.outdates(&[Topic::Tunnels]))
        };
        Form::new(Icon::Shield, title, say!(ui, "save"), fields, build)
            .note(Tone::Accent, say!(ui, "tunnel-note"))
    }

    pub(super) fn tailnet(&self) -> Form {
        let ui = self.ui;
        let fields = vec![
            Field::secret("key", say!(ui, "tailscale-key")).placeholder("tskey-auth-..."),
            Field::text("server", say!(ui, "login-server"), "")
                .placeholder("https://headscale.example.com")
                .hint(say!(ui, "login-server-hint")),
            Field::text("hostname", say!(ui, "host-name"), "").placeholder(&say!(ui, "optional")),
            Field::toggle("dns", "MagicDNS".to_owned(), true),
            Field::toggle("routes", say!(ui, "accept-routes"), false),
            Field::text("advertise", say!(ui, "advertise-routes"), "").placeholder("10.0.0.0/24"),
            Field::toggle("exit", say!(ui, "exit-node"), false),
            Field::toggle("ssh", "Tailscale SSH".to_owned(), false),
        ];
        let title = say!(ui, "tailnet-join");
        let (job, host) = (title.clone(), self.app.host.clone());
        let build = move |form: &Form| -> Built {
            let body = object([
                ("auth_key", optional(form.get("key"))),
                ("login_server", optional(form.get("server"))),
                ("hostname", optional(form.get("hostname"))),
                ("accept_dns", form.is_on("dns").into()),
                ("accept_routes", form.is_on("routes").into()),
                ("advertise_routes", list(&form.get("advertise"))),
                ("advertise_exit_node", form.is_on("exit").into()),
                ("ssh", form.is_on("ssh").into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["tailscale"]).on(host.as_deref());
            let operation = Operation::new(job.clone(), Call::Plain(request.body(body)));
            run(operation.outdates(&[Topic::Tailnet]))
        };
        Form::new(Icon::Waypoints, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn route(&self) -> Form {
        let ui = self.ui;
        let workloads = self.app.data.workloads.all().iter().map(|workload| {
            choice(
                workload.vmid.to_string(),
                format!("{} {}", workload.vmid, workload.name),
            )
        });
        let fields = vec![
            Field::choice("vmid", say!(ui, "workload"), workloads.collect()),
            Field::text("port", say!(ui, "route-port"), "80"),
            Field::text("domain", say!(ui, "public-domain"), "").placeholder("app.example.com"),
            Field::toggle("https", say!(ui, "route-https"), true),
            Field::text("tailnet", say!(ui, "route-tailnet"), "")
                .placeholder("443")
                .hint(say!(ui, "route-tailnet-hint")),
            Field::text("target", say!(ui, "route-target"), "")
                .placeholder(&say!(ui, "automatic"))
                .hint(say!(ui, "route-target-hint")),
        ];
        let title = say!(ui, "route-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let domain = form.get("domain");
            let port = optional_number(form, "tailnet", &texts)?;
            let tailnet = if port.is_null() {
                Value::Null
            } else {
                object([("port", port)])
            };
            let body = object([
                ("vmid", form.number::<u32>("vmid", &texts)?.into()),
                ("port", form.number::<u16>("port", &texts)?.into()),
                ("https", (!domain.is_empty() && form.is_on("https")).into()),
                ("domain", optional(domain)),
                ("tailnet", tailnet),
                ("target_address", optional(form.get("target"))),
            ]);
            let request = ApiRequest::new(Method::POST, &["proxy", "routes"]).body(body);
            let operation = Operation::new(job.clone(), Call::Plain(request));
            run(operation.outdates(&[Topic::Routes]))
        };
        Form::new(Icon::Globe, title, say!(ui, "save"), fields, build)
    }

    pub(super) fn token(&self) -> Form {
        let ui = self.ui;
        let scopes = vec![
            choice("read_only", say!(ui, "role-read-only")),
            choice("operator", say!(ui, "role-operator")),
            choice("admin", say!(ui, "role-admin")),
            choice("notices", say!(ui, "scope-notices")),
        ];
        let projects = Input::Many(self.projects(), BTreeSet::new());
        let fields = vec![
            Field::text("name", say!(ui, "name"), "").placeholder("assistant"),
            Field::pills("scope", say!(ui, "token-scope"), scopes),
            Field::new("projects", say!(ui, "token-projects"), projects)
                .hint(say!(ui, "token-projects-hint")),
            Field::toggle("mcp", say!(ui, "token-mcp"), true).hint(say!(ui, "token-mcp-hint")),
            Field::text("days", say!(ui, "token-days"), "90"),
        ];
        let title = say!(ui, "token-add");
        let (texts, job) = (self.texts.clone(), title.clone());
        let build = move |form: &Form| -> Built {
            let name = form.required("name", &texts)?;
            let title = format!("{job}: {name}");
            let body = object([
                ("name", name.into()),
                ("scope", form.get("scope").into()),
                ("projects", form.many("projects").into()),
                ("mcp", form.is_on("mcp").into()),
                ("days", form.number::<u16>("days", &texts)?.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["auth", "tokens"]).body(body);
            let operation = Operation::new(title, Call::Plain(request));
            run(operation.outdates(&[Topic::Tokens]).reveals(TOKEN, "token"))
        };
        Form::new(Icon::Bot, title, say!(ui, "create"), fields, build)
    }
}
